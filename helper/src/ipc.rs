//! The channel between the running helper and programs started in its
//! terminals: git asking for the GitHub token, and `ferro store`.
//!
//! It is a Unix socket only the current user can open. One JSON line in,
//! one JSON line out.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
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

/// Binds the socket at `path`, readable and writable by the owner only.
pub fn bind(path: &Path) -> Result<UnixListener, String> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(path);
    let listener =
        UnixListener::bind(path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("could not protect {}: {e}", path.display()))?;
    Ok(listener)
}

/// Answers requests forever, one connection at a time per task.
pub async fn serve<H, F>(listener: UnixListener, handler: H)
where
    H: Fn(Request) -> F + Clone + Send + 'static,
    F: std::future::Future<Output = Response> + Send,
{
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let handler = handler.clone();
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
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
        });
    }
}

/// Sends one request to the helper named by `FERROCODE_SOCK`, saying which
/// repository the asking terminal works on.
pub fn ask(request: &Request) -> Result<Response, String> {
    let path = std::env::var_os(SOCKET_ENV)
        .ok_or_else(|| "this only works inside a ferrocode terminal".to_string())?;
    let mut stream = std::os::unix::net::UnixStream::connect(&path)
        .map_err(|e| format!("could not reach the ferrocode helper: {e}"))?;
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
    stream
        .write_all(json.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("unreadable answer from the helper: {e}"))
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
