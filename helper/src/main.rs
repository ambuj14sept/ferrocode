//! ferrocoded: the native companion to ferrocode.
//!
//! `ferrocoded mount owner/repo <folder>` makes a GitHub repository appear
//! as a folder without cloning it. Folder listings are instant; a file's
//! contents are downloaded the first time a program reads it, so a build
//! downloads only what the compiler actually opens. The folder can be
//! written to, and git works in it.

mod access;
mod artifacts;
mod backend;
mod fetcher;
#[cfg(unix)]
mod fs;
mod github;
mod gitstore;
mod logging;
#[cfg(unix)]
mod mount;
mod pairing;
mod server;
mod standard;
mod sync;
#[cfg(all(test, unix))]
mod tests;
#[cfg(unix)]
mod workspace;

use std::path::PathBuf;
use std::time::Duration;

#[cfg(unix)]
use tokio::signal::unix::{signal, SignalKind};

use crate::backend::{Feeds, OpenParams, ReadAhead};
#[cfg(unix)]
use crate::workspace::Workspace;

const USAGE: &str = "\
ferrocoded: the native helper for the ferrocode editor

USAGE
    ferrocoded serve [options]
        Wait for the editor in the browser. It gets a real terminal on this
        machine, working in a folder that shows the repository it has open.

    ferrocoded mount <owner/repo | GitHub URL> <folder> [options]
        Without the editor: show a repository as a folder, without cloning it.

    ferro store <file> [--name <name>]
        In the editor's terminal: keep a built file. It is then listed in the
        editor, from where it can be downloaded or published to GitHub.

OPTIONS FOR serve
    --port <n>               Local port to listen on (default 7717)
    --mount-root <dir>       Repositories appear at <dir>/<owner>/<repo> (default ~/ferrocode)
    --standard-folders       Open repositories as plain Git working directories,
                             never mounting the on-demand folder
    --allow-origin <address> Also accept the editor served at this address, for
                             example https://you.github.io/ferrocode/ (the one
                             from `trunk serve`, http://localhost:8080, always is).
                             Enter the local one-time code in the Terminal panel.

OPTIONS FOR mount
    --branch <name>          Branch to show (default: the repository's default)

OPTIONS FOR BOTH
    --read-ahead-mb <n>      When a file is opened, also download up to this
                             much of what surrounds it (default 16). 0 downloads
                             exactly the files that are opened, one at a time.
    --attr-cache-secs <n>    How long the system may remember file sizes and
                             times without asking again (default 1)
    --no-prefetch            Do not download ahead of time the files that were
                             read in recent sessions with this repository
    --cache-dir <dir>        Where downloads and changed files are kept
                             (default ~/Library/Caches/ferrocode on macOS)
    --data-dir <dir>         Where the standard working directories are kept
                             (default ~/Library/Application Support/ferrocode
                             on macOS)
    --log-level <level>      error, warn, info (default), debug or trace

ENVIRONMENT
    GITHUB_TOKEN             For mount: needed for private repositories.
                             serve gets the token from the editor instead.

Stop with Ctrl+C; the folder is unmounted on the way out. Files you changed
are kept and come back the next time the repository is opened.
";

/// Options shared by every command.
pub struct Common {
    pub read_ahead_mb: u64,
    pub attr_cache_secs: u32,
    pub prefetch: bool,
    pub cache_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub log_level: log::LevelFilter,
}

impl Common {
    pub fn read_ahead(&self) -> ReadAhead {
        ReadAhead {
            max_bytes: self.read_ahead_mb * 1024 * 1024,
            max_files: 5000,
            max_file_bytes: 1024 * 1024,
        }
    }

    /// Where downloads, changed files and stored builds are kept. Made if
    /// it is not there yet, and then for this user only: it holds copies
    /// of what may be private repositories.
    pub fn cache_dir(&self) -> Result<PathBuf, String> {
        let dir = match &self.cache_dir {
            Some(dir) => dir.clone(),
            None => {
                #[cfg(target_os = "windows")]
                let dir = std::env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .map(|dir| dir.join("ferrocode").join("cache"));
                #[cfg(not(target_os = "windows"))]
                let dir = {
                    let home = std::env::var_os("HOME").map(PathBuf::from);
                    if cfg!(target_os = "macos") {
                        home.map(|home| home.join("Library/Caches/ferrocode"))
                    } else {
                        std::env::var_os("XDG_CACHE_HOME")
                            .map(PathBuf::from)
                            .or_else(|| home.map(|home| home.join(".cache")))
                            .map(|dir| dir.join("ferrocode"))
                    }
                };
                dir.ok_or_else(|| {
                    "could not tell where to keep the cache; pass --cache-dir".to_string()
                })?
            }
        };
        if !dir.exists() {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("could not make {} private: {e}", dir.display()))?;
            }
        }
        Ok(dir)
    }

    /// Where the helper keeps what must survive cache clears: the
    /// standard working directories, one per repository. Made if it is not
    /// there yet, and then for this user only.
    pub fn data_dir(&self) -> Result<PathBuf, String> {
        let dir = match &self.data_dir {
            Some(dir) => dir.clone(),
            None => {
                #[cfg(target_os = "windows")]
                let dir = std::env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .map(|dir| dir.join("ferrocode"));
                #[cfg(not(target_os = "windows"))]
                let dir = {
                    let home = std::env::var_os("HOME").map(PathBuf::from);
                    if cfg!(target_os = "macos") {
                        home.map(|home| home.join("Library/Application Support/ferrocode"))
                    } else {
                        std::env::var_os("XDG_DATA_HOME")
                            .map(PathBuf::from)
                            .or_else(|| home.map(|home| home.join(".local/share")))
                            .map(|dir| dir.join("ferrocode"))
                    }
                };
                dir.ok_or_else(|| {
                    "could not tell where to keep working directories; pass --data-dir".to_string()
                })?
            }
        };
        if !dir.exists() {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("could not make {} private: {e}", dir.display()))?;
            }
        }
        Ok(dir)
    }
}

enum Command {
    #[cfg(unix)]
    Mount {
        repo: String,
        folder: PathBuf,
        branch: Option<String>,
    },
    Serve(server::ServeOptions),
}

fn parse_args(args: &[String]) -> Result<(Command, Common), String> {
    let mut positional = Vec::new();
    #[cfg(unix)]
    let mut branch = None;
    let mut serve = server::ServeOptions {
        port: server::DEFAULT_PORT,
        mount_root: None,
        idle_unmount: server::IDLE_UNMOUNT,
        origins: Vec::new(),
        standard_folders: false,
    };
    let mut common = Common {
        read_ahead_mb: 16,
        attr_cache_secs: 1,
        prefetch: true,
        cache_dir: None,
        data_dir: None,
        log_level: log::LevelFilter::Info,
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| {
            iter.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        let number = |name: &str, text: String| {
            text.parse::<u64>()
                .map_err(|_| format!("{name} needs a whole number, got \"{text}\""))
        };
        match arg.as_str() {
            #[cfg(unix)]
            "--branch" => branch = Some(value("--branch")?),
            "--port" => {
                serve.port = u16::try_from(number("--port", value("--port")?)?)
                    .map_err(|_| "--port needs a number below 65536".to_string())?
            }
            "--mount-root" => serve.mount_root = Some(PathBuf::from(value("--mount-root")?)),
            "--standard-folders" => serve.standard_folders = true,
            "--idle-unmount-secs" => {
                serve.idle_unmount = Duration::from_secs(number(
                    "--idle-unmount-secs",
                    value("--idle-unmount-secs")?,
                )?)
            }
            "--allow-origin" => serve.origins.push(value("--allow-origin")?),
            "--read-ahead-mb" => {
                common.read_ahead_mb = number("--read-ahead-mb", value("--read-ahead-mb")?)?
            }
            "--attr-cache-secs" => {
                common.attr_cache_secs =
                    number("--attr-cache-secs", value("--attr-cache-secs")?)? as u32
            }
            "--no-prefetch" => common.prefetch = false,
            "--cache-dir" => common.cache_dir = Some(PathBuf::from(value("--cache-dir")?)),
            "--data-dir" => common.data_dir = Some(PathBuf::from(value("--data-dir")?)),
            "--log-level" => common.log_level = logging::parse_level(&value("--log-level")?)?,
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            other => positional.push(other.to_string()),
        }
    }
    let positional: Vec<&str> = positional.iter().map(String::as_str).collect();
    match positional.as_slice() {
        #[cfg(unix)]
        ["mount", repo, folder] => Ok((
            Command::Mount {
                repo: repo.to_string(),
                folder: PathBuf::from(folder),
                branch,
            },
            common,
        )),
        ["serve"] => Ok((Command::Serve(serve), common)),
        _ => {
            Err("expected: ferrocoded serve, or ferrocoded mount <owner/repo> <folder>".to_string())
        }
    }
}

#[cfg(unix)]
async fn mount_command(
    repo: String,
    folder: PathBuf,
    branch: Option<String>,
    common: Common,
) -> Result<(), String> {
    let repo = ferrocode_core::repo_ref::parse(&repo)?;
    let token = std::env::var("GITHUB_TOKEN").ok().filter(|t| !t.is_empty());
    match &token {
        Some(token) => log::info!(
            "using the token in GITHUB_TOKEN ({} characters)",
            token.len()
        ),
        None => log::info!("no GITHUB_TOKEN set; only public repositories can be opened"),
    }
    let (workspace, mut feeds) = Workspace::open(OpenParams {
        git_url: format!("https://github.com/{}/{}.git", repo.owner, repo.repo),
        api_base: github::DEFAULT_API_BASE.to_string(),
        token,
        branch: branch.or(repo.branch),
        head_sha: None,
        items: None,
        cache_dir: common.cache_dir()?,
        folder,
        read_ahead: common.read_ahead(),
        attr_cache_secs: common.attr_cache_secs,
        prefetch: common.prefetch,
        identity: None,
        owner: repo.owner,
        repo: repo.repo,
        data_dir: common.data_dir()?,
    })
    .await?;
    log::info!("Press Ctrl+C to unmount and stop.");

    let mut terminate = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    let unmounted_outside = tokio::select! {
        _ = tokio::signal::ctrl_c() => { log::info!("Ctrl+C received"); false }
        _ = terminate.recv() => { log::info!("asked to terminate"); false }
        _ = Feeds::unmounted_outside(&mut feeds.mount_signals) => {
            log::info!("the folder was unmounted from outside");
            true
        }
    };
    workspace.close(unmounted_outside).await;
    Ok(())
}

/// Commands run inside the editor's terminal, by the user (`ferro store`)
/// or by git (`ferrocoded credential`). They talk to the running helper
/// and need no runtime of their own.
fn terminal_command(args: &[String]) -> Option<i32> {
    use ferrocode_native::ipc;
    match args.first().map(String::as_str) {
        Some("credential") => Some(ipc::credential_command(
            args.get(1).map_or("", String::as_str),
        )),
        Some("store") => Some(ipc::store_command(&args[1..])),
        _ => None,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = terminal_command(&args) {
        std::process::exit(code);
    }
    // GUI launches often inherit only system paths. Keep the owner's PATH
    // first, then add standard locations before creating runtime threads.
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut paths: Vec<_> = std::env::split_paths(&inherited)
        .filter(|p| p.is_absolute())
        .collect();
    #[cfg(unix)]
    paths.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    #[cfg(windows)]
    for key in ["ProgramFiles", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(key) {
            paths.push(PathBuf::from(base).join(if key == "ProgramFiles" {
                r"Git\cmd"
            } else {
                r"Programs\Git\cmd"
            }));
        }
    }
    if let Ok(path) = std::env::join_paths(paths) {
        std::env::set_var("PATH", path);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the async runtime starts");
    runtime.block_on(run(args));
}

async fn run(args: Vec<String>) {
    if args.is_empty() || args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{USAGE}");
        return;
    }
    let (command, common) = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("error: {error}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    logging::init(common.log_level);
    let result = match command {
        #[cfg(unix)]
        Command::Mount {
            repo,
            folder,
            branch,
        } => mount_command(repo, folder, branch, common).await,
        Command::Serve(options) => server::serve(options, common).await,
    };
    if let Err(error) = result {
        log::error!("{error}");
        std::process::exit(1);
    }
}
