//! The channel between the running helper and programs started in its
//! terminals: git asking for the GitHub token, and `ferro store`.
//!
//! On macOS and Linux it is a Unix socket only the current user can open;
//! on Windows a named pipe, which only the current user may connect to.
//! One JSON line in, one JSON line out.

use std::io::BufRead;
#[cfg(unix)]
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
#[cfg(windows)]
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
#[cfg(unix)]
use tokio::net::UnixListener;

/// Environment variable that tells programs in a terminal where the socket is.
pub const SOCKET_ENV: &str = "FERROCODE_SOCK";
/// Environment variable naming the directory `ferro store` copies files into.
pub const STAGING_ENV: &str = "FERROCODE_STAGING";
/// Environment variable naming the repository the terminal works on, as
/// `owner/repo` — with several repositories mounted at once, it says which
/// one a request is about.
pub const REPO_ENV: &str = "FERROCODE_REPO";

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Git wants credentials to talk to `protocol://host`.
    Credential {
        protocol: String,
        host: String,
        /// The repository the asking terminal works on, `owner/repo`.
        #[serde(default)]
        repo: Option<String>,
    },
    /// A file has been copied to `staged`; keep it as an artifact.
    Store {
        staged: PathBuf,
        name: String,
        /// The repository the asking terminal works on, `owner/repo`.
        #[serde(default)]
        repo: Option<String>,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

impl Response {
    pub fn ok(message: impl Into<String>) -> Self {
        Response {
            ok: true,
            message: message.into(),
            ..Default::default()
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Response {
            ok: false,
            message: message.into(),
            ..Default::default()
        }
    }
}

/// The channel's listening end: a Unix socket on macOS and Linux, a named
/// pipe on Windows.
pub enum Listener {
    #[cfg(unix)]
    Socket(UnixListener),
    #[cfg(windows)]
    Pipe {
        name: String,
        server: NamedPipeServer,
    },
}

/// Binds the channel at `path`. On macOS and Linux that is a Unix socket
/// only the current user can open; on Windows the path only names the
/// channel — a pipe name is made from it, so neither a path-length limit
/// nor an odd path (spaces and the rest) reaches the pipe — and only the
/// current user may connect to it.
pub fn bind(path: &Path) -> Result<Listener, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)
            .map_err(|e| format!("could not open {}: {e}", path.display()))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("could not protect {}: {e}", path.display()))?;
        Ok(Listener::Socket(listener))
    }
    #[cfg(windows)]
    {
        let name = pipe_name(path);
        let server =
            private_pipe(&name, true).map_err(|e| format!("could not open the channel: {e}"))?;
        Ok(Listener::Pipe { name, server })
    }
}

/// Answers requests forever, one connection at a time per task.
pub async fn serve<H, F>(listener: Listener, handler: H)
where
    H: Fn(Request) -> F + Clone + Send + 'static,
    F: std::future::Future<Output = Response> + Send + 'static,
{
    match listener {
        #[cfg(unix)]
        Listener::Socket(listener) => loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let handler = handler.clone();
            tokio::spawn(answer(stream, handler));
        },
        #[cfg(windows)]
        Listener::Pipe { name, server } => {
            // One pipe instance serves one connection; the next is made as
            // this one is taken, and kept to this user alone.
            let mut server = server;
            loop {
                if let Err(error) = server.connect().await {
                    log::warn!("a bad connection came to the channel: {error}");
                    server = match private_pipe(&name, false) {
                        Ok(next) => next,
                        Err(error) => {
                            log::error!("could not keep the channel open: {error}");
                            return;
                        }
                    };
                    continue;
                }
                let handler = handler.clone();
                tokio::spawn(answer(server, handler));
                server = match private_pipe(&name, false) {
                    Ok(next) => next,
                    Err(error) => {
                        log::error!("could not keep the channel open: {error}");
                        return;
                    }
                };
            }
        }
    }
}

/// Reads one request, answers it, and is done.
async fn answer<H, F, T>(stream: T, handler: H)
where
    H: Fn(Request) -> F + Send + 'static,
    F: std::future::Future<Output = Response> + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    let (read, mut write) = tokio::io::split(stream);
    let mut line = String::new();
    if tokio::io::BufReader::new(read)
        .read_line(&mut line)
        .await
        .is_err()
    {
        return;
    }
    let response = match serde_json::from_str::<Request>(&line) {
        Ok(request) => handler(request).await,
        Err(error) => Response::error(format!("unreadable request: {error}")),
    };
    let mut json =
        serde_json::to_string(&response).unwrap_or_else(|_| "{\"ok\":false}".to_string());
    json.push('\n');
    let _ = write.write_all(json.as_bytes()).await;
}

/// Sends one request to the helper named by `FERROCODE_SOCK`, saying which
/// repository the asking terminal works on.
pub fn ask(request: &Request) -> Result<Response, String> {
    let where_ = std::env::var_os(SOCKET_ENV)
        .ok_or_else(|| "this only works inside a ferrocode terminal".to_string())?;
    // The terminal's environment says which repository this is about; with
    // several mounted, that is how the request finds the right one.
    let request = match request {
        Request::Credential { protocol, host, .. } => Request::Credential {
            protocol: protocol.clone(),
            host: host.clone(),
            repo: std::env::var(REPO_ENV).ok(),
        },
        Request::Store { staged, name, .. } => Request::Store {
            staged: staged.clone(),
            name: name.clone(),
            repo: std::env::var(REPO_ENV).ok(),
        },
    };
    let mut json = serde_json::to_string(&request).map_err(|e| e.to_string())?;
    json.push('\n');
    let line = send(&where_, json)?;
    serde_json::from_str(&line).map_err(|e| format!("unreadable answer from the helper: {e}"))
}

/// Writes one line to the channel and reads one back.
#[cfg(unix)]
fn send(where_: &std::ffi::OsStr, json: String) -> Result<String, String> {
    let mut stream = std::os::unix::net::UnixStream::connect(where_)
        .map_err(|e| format!("could not reach the ferrocode helper: {e}"))?;
    stream
        .write_all(json.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line)
}

/// Writes one line to the channel and reads one back. std has no
/// named-pipe client, so a small runtime of its own does the talking.
#[cfg(windows)]
fn send(where_: &std::ffi::OsStr, json: String) -> Result<String, String> {
    let name = pipe_name(Path::new(where_));
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("could not start the channel: {e}"))?
        .block_on(async move {
            let client = open_retrying(&name).await?;
            let (read, mut write) = tokio::io::split(client);
            write
                .write_all(json.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            let mut line = String::new();
            tokio::io::BufReader::new(read)
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?;
            Ok(line)
        })
}

/// Opens the pipe, waiting out a moment of busyness while another program
/// talks to the helper (it clears immediately).
#[cfg(windows)]
async fn open_retrying(name: &str) -> Result<NamedPipeClient, String> {
    let mut reported = None;
    for _ in 0..50 {
        match ClientOptions::new().open(name) {
            Ok(client) => return Ok(client),
            Err(error) => {
                reported = Some(error);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    }
    Err(format!(
        "could not reach the ferrocode helper: {}",
        reported.expect("an error was kept")
    ))
}

/// The pipe's name for a channel path: short, with no spaces and no
/// length limit, and stable for the same path — so a second helper over
/// the same cache is told the channel is already taken.
#[cfg(windows)]
fn pipe_name(path: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    format!("\\\\.\\pipe\\ferrocode-{:016x}", hasher.finish())
}

/// Apply the owner-only descriptor when creating every instance. Failure
/// must leave no open, less restrictive pipe for credentials.
#[cfg(windows)]
fn private_pipe(name: &str, first: bool) -> std::io::Result<NamedPipeServer> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    };
    let sddl: Vec<u16> = "D:P(A;;GA;;;OW)".encode_utf16().chain([0]).collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the terminated input, descriptor and attributes remain live
    // for CreateNamedPipeW. LocalFree releases the Windows-allocated buffer.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let server = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, std::ptr::addr_of_mut!(attrs).cast());
        LocalFree(descriptor);
        server
    }
}

/// `ferrocoded credential <operation>`: git's credential-helper protocol.
/// Only "get" does anything; the token is never stored by git.
pub fn credential_command(operation: &str) -> i32 {
    if operation != "get" {
        return 0;
    }
    let (mut protocol, mut host) = (String::new(), String::new());
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("protocol=") {
            protocol = value.to_string();
        }
        if let Some(value) = line.strip_prefix("host=") {
            host = value.to_string();
        }
    }
    match ask(&Request::Credential {
        protocol,
        host,
        repo: None,
    }) {
        Ok(Response {
            ok: true,
            username: Some(username),
            password: Some(password),
            ..
        }) => {
            println!("username={username}\npassword={password}");
            0
        }
        // No token for this host: say nothing and git moves on.
        _ => 0,
    }
}

/// `ferro store <file> [--name <name>]`: keep a built file as an artifact.
pub fn store_command(args: &[String]) -> i32 {
    let mut file = None;
    let mut name = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--name" => name = iter.next().cloned(),
            other if file.is_none() => file = Some(PathBuf::from(other)),
            other => {
                eprintln!("ferro store: unexpected argument {other}");
                return 2;
            }
        }
    }
    let Some(file) = file else {
        eprintln!("usage: ferro store <file> [--name <name>]");
        return 2;
    };
    let result = (|| -> Result<String, String> {
        let meta = std::fs::metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a file", file.display()));
        }
        let name = match name {
            Some(name) => name,
            None => file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .ok_or_else(|| format!("{} has no file name", file.display()))?,
        };
        if name.contains('/') || name.starts_with('.') {
            return Err(format!("\"{name}\" is not a usable name"));
        }
        let staging = std::env::var_os(STAGING_ENV)
            .map(PathBuf::from)
            .ok_or_else(|| "this only works inside a ferrocode terminal".to_string())?;
        // Copied by this process, not by the helper: the file may be inside
        // the folder the helper itself is serving.
        let staged = staging.join(format!("{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
        std::fs::copy(&file, &staged)
            .map_err(|e| format!("could not copy {}: {e}", file.display()))?;
        let response = ask(&Request::Store {
            staged: staged.clone(),
            name,
            repo: None,
        })?;
        if response.ok {
            Ok(response.message)
        } else {
            let _ = std::fs::remove_file(&staged);
            Err(response.message)
        }
    })();
    match result {
        Ok(message) => {
            println!("{message}");
            0
        }
        Err(error) => {
            eprintln!("ferro store: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The channel works end to end — from a path with spaces in it, as
    /// `ferro store` and `ferrocoded credential` must keep doing. The
    /// runtime has several threads because `ask` talks the way terminal
    /// programs do: synchronously, blocking its own thread.
    #[tokio::test(flavor = "multi_thread")]
    async fn requests_reach_the_helper_over_the_channel() {
        let dir = std::env::temp_dir().join(format!("ferrocode ipc {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("the channel.sock");
        let listener = bind(&socket).expect("the channel opens");

        let serving = tokio::spawn(async move {
            serve(listener, |request: Request| async move {
                match request {
                    Request::Credential { host, .. } => Response::ok(format!("asked about {host}")),
                    Request::Store { .. } => Response::error("not in this test"),
                }
            })
            .await;
        });

        // The client finds the channel the way terminal programs do.
        std::env::set_var(SOCKET_ENV, &socket);
        let answer = tokio::task::spawn_blocking(|| {
            ask(&Request::Credential {
                protocol: "https".into(),
                host: "github.com".into(),
                repo: None,
            })
        })
        .await
        .unwrap()
        .expect("an answer comes back");
        assert!(answer.ok, "{}", answer.message);
        assert_eq!(answer.message, "asked about github.com");

        serving.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
