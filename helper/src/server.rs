//! `ferrocoded serve`: what the editor in the browser talks to.
//!
//! One HTTP server on 127.0.0.1. `/ws` is a WebSocket carrying the messages
//! of `ferrocode_core::protocol`; `/artifacts/<id>` downloads a stored
//! build. Both need the pairing secret, and the WebSocket also refuses
//! pages from other origins.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use ferrocode_core::git::short;
use ferrocode_core::protocol::{ClientMsg, Identity, ServerMsg, TreeFile, PROTOCOL_VERSION};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::access::{self, Reading};
use crate::artifacts::{self, ArtifactStore, Origin};
use crate::github::TreeItem;
use crate::gitstore::{base64, http_origin, token_is_for, INHERITED, ISOLATION};
use crate::ipc::{self, Request, Response as IpcResponse};
use crate::sync::Syncer;
use crate::terminal::{Follower, Output, Terminal};
use crate::workspace::{Feeds, OpenParams, Workspace};
use crate::Common;

pub struct ServeOptions {
    pub port: u16,
    /// Repositories are mounted at `<mount_root>/<repo>`.
    pub mount_root: Option<PathBuf>,
    /// Where else the editor is served, as given to `--allow-origin`: the
    /// address of the page, for example `https://you.github.io/ferrocode/`.
    /// The editor served by `trunk serve` is always allowed.
    pub origins: Vec<String>,
}

pub const DEFAULT_PORT: u16 = 7717;
/// How much of the terminal's recent output is kept: for an editor that
/// attaches to it later (after a reload, say), and all that a program
/// printing without end can take up here.
const KEPT_OUTPUT: usize = 256 * 1024;
/// How many messages of terminal output may wait for one editor to take
/// them. Output printed meanwhile waits in the terminal, not in a queue.
const WAITING_OUTPUT: usize = 4;
/// How long reading in a newly mounted folder may go unanswered before the
/// log says what the wait is probably for: the system asking a person.
const SLOW_ANSWER: Duration = Duration::from_secs(3);
/// How long a new shell waits to learn whether the folder can be read, so
/// that it can say so above its first prompt.
const NOTICE_WAIT: Duration = Duration::from_millis(1500);
/// Shown where an editor was not sent everything, because the terminal
/// printed more than is kept before the editor took it.
const SKIPPED_OUTPUT: &[u8] = b"\x1b[0m\r\n\x1b[2m[... earlier output skipped ...]\x1b[0m\r\n";

/// The shell working in the folder. It belongs to the folder rather than to
/// the editor that started it: editors come and go (reloading the page is
/// enough) and attach to the shell that is running.
struct SharedTerm {
    /// Tells shells apart, in the log and when one replaces another.
    number: u64,
    output: Arc<Output>,
    /// Empty only for the instant between the terminal being announced and
    /// its shell having started.
    terminal: OnceLock<Terminal>,
}

impl SharedTerm {
    /// Ends the shell, if it is still running, and says so to the editors
    /// showing it.
    fn end(&self) {
        if let Some(terminal) = self.terminal.get() {
            terminal.kill();
        }
        self.output.end(None);
    }
}

/// Passes what a shell prints on to one editor, as that editor's terminal
/// `id`, for as long as the shell runs.
async fn forward(mut follower: Follower, id: u32, to: mpsc::Sender<ServerMsg>) {
    loop {
        let step = follower.next().await;
        if !step.bytes.is_empty() {
            let data = if step.skipped {
                base64(&[SKIPPED_OUTPUT, &step.bytes].concat())
            } else {
                base64(&step.bytes)
            };
            if to.send(ServerMsg::TermOutput { id, data }).await.is_err() {
                return;
            }
        }
        if let Some(code) = step.ended {
            let _ = to.send(ServerMsg::TermExit { id, code }).await;
            return;
        }
    }
}

/// A terminal as one editor shows it.
struct Showing {
    term: Arc<SharedTerm>,
    forwarder: Option<JoinHandle<()>>,
}

impl Showing {
    /// Lets what is on its way to the editor arrive: the forwarder stops by
    /// itself once it has passed on the shell's end.
    fn finish(mut self) {
        self.forwarder.take();
    }
}

impl Drop for Showing {
    fn drop(&mut self) {
        if let Some(forwarder) = self.forwarder.take() {
            forwarder.abort();
        }
    }
}

/// Where `trunk serve` serves the editor.
const DEFAULT_PAGES: [&str; 2] = ["http://localhost:8080/", "http://127.0.0.1:8080/"];

/// A page that may connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// What a browser says the page is when it connects (the `Origin`
    /// header): scheme, host and port, without a path.
    pub origin: String,
    /// The page's own address, which the pairing secret is appended to.
    pub address: String,
    /// The page is on this computer.
    pub local: bool,
}

/// Reads the address of a page the editor is served at, with or without a
/// path: `https://example.org`, `https://you.github.io/ferrocode/`.
pub fn parse_page(text: &str) -> Result<Page, String> {
    let wrong = |why: &str| format!("\"{text}\" is not the address of a page: {why}");
    let text = text.trim();
    let (scheme, rest) = text
        .split_once("://")
        .ok_or_else(|| wrong("it has to start with https:// or http://"))?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(wrong("it has to start with https:// or http://"));
    }
    if rest.contains(['?', '#']) {
        return Err(wrong("leave out everything from ? or # on"));
    }
    let (host, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    let host = host.to_ascii_lowercase();
    // Browsers leave the usual port out of what they report.
    let usual_port = if scheme == "https" { ":443" } else { ":80" };
    let host = host.strip_suffix(usual_port).unwrap_or(&host);
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !name.ends_with(']') || host.starts_with('[') => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                if !host.starts_with('[') {
                    return Err(wrong("the port has to be a number"));
                }
                host
            } else {
                name
            }
        }
        _ => host,
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']');
    if name.is_empty() || !host.chars().all(plain) {
        return Err(wrong(
            "it has no host name, or one with characters a host name cannot have",
        ));
    }
    if path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(wrong("there is a space in it"));
    }
    // A folder is addressed with the `/` after it; a file (`index.html`) is not.
    let file = path
        .rsplit('/')
        .next()
        .is_some_and(|last| last.contains('.'));
    let slash = if path.ends_with('/') || file { "" } else { "/" };
    let local = name == "localhost"
        || name == "[::1]"
        || name.strip_prefix("127.").is_some_and(|rest| {
            rest.split('.').count() == 3 && rest.split('.').all(|part| part.parse::<u8>().is_ok())
        });
    Ok(Page {
        origin: format!("{scheme}://{host}"),
        address: format!("{scheme}://{host}{path}{slash}"),
        local,
    })
}

/// The pages that may connect: the ones asked for first, then the editor
/// served by `trunk serve`.
fn allowed_pages(asked: &[String]) -> Result<Vec<Page>, String> {
    let mut pages: Vec<Page> = Vec::new();
    let defaults = DEFAULT_PAGES.iter().map(|page| page.to_string());
    for text in asked.iter().cloned().chain(defaults) {
        let page = parse_page(&text).map_err(|error| format!("--allow-origin: {error}"))?;
        if !pages.iter().any(|known| known.address == page.address) {
            pages.push(page);
        }
    }
    Ok(pages)
}

/// A repository that is mounted, and what keeps it in step with editors.
struct Session {
    workspace: Arc<Workspace>,
    syncer: Arc<Syncer>,
    tasks: Vec<JoinHandle<()>>,
    /// Whether this machine lets the helper, and so the commands in the
    /// terminal, read the folder: `None` until that has been found out.
    reading: watch::Sender<Option<Reading>>,
}

struct App {
    port: u16,
    pages: Vec<Page>,
    secret: String,
    cache_dir: PathBuf,
    mount_root: PathBuf,
    common: Common,
    exe: PathBuf,
    bin_dir: PathBuf,
    socket_path: PathBuf,
    /// To every connected editor.
    out: broadcast::Sender<ServerMsg>,
    session: RwLock<Option<Arc<Session>>>,
    /// Held while a repository is being opened or closed.
    switching: tokio::sync::Mutex<()>,
    artifacts: ArtifactStore,
    /// GitHub address and token from the last editor that sent one.
    github: RwLock<Option<(String, String)>>,
    /// The shell working in the folder, once an editor has asked for one.
    terminal: Mutex<Option<Arc<SharedTerm>>>,
    /// The application this helper was started from, when there is one. On
    /// macOS its privacy settings decide what the terminal may read.
    started_from: Option<String>,
}

impl App {
    fn session(&self) -> Option<Arc<Session>> {
        self.session.read().unwrap().clone()
    }
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// The pairing secret: made once, kept in a file only the user can read.
fn pairing_secret(cache_dir: &std::path::Path) -> Result<String, String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let path = cache_dir.join("pairing-secret");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let existing = existing.trim().to_string();
        if existing.len() == 32 && existing.bytes().all(|b| b.is_ascii_hexdigit()) {
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            return Ok(existing);
        }
    }
    let secret = crate::mount::random_hex::<16>()?;
    let _ = std::fs::remove_file(&path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("could not create {}: {e}", path.display()))?;
    std::io::Write::write_all(&mut file, secret.as_bytes()).map_err(|e| e.to_string())?;
    Ok(secret)
}

fn tree_items(tree: Vec<TreeFile>) -> Vec<TreeItem> {
    tree.into_iter()
        .map(|file| TreeItem {
            kind: if file.mode == "160000" {
                "commit"
            } else {
                "blob"
            }
            .to_string(),
            path: file.path,
            mode: file.mode,
            sha: file.sha,
            size: file.size,
        })
        .collect()
}

pub async fn serve(options: ServeOptions, common: Common) -> Result<(), String> {
    let cache_dir = common.cache_dir()?;
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("could not create {}: {e}", cache_dir.display()))?;
    let secret = pairing_secret(&cache_dir)?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("could not find this program's own path: {e}"))?;

    // `ferro` in the terminal is this same program.
    let bin_dir = cache_dir.join("bin");
    std::fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
    let link = bin_dir.join("ferro");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&exe, &link)
        .map_err(|e| format!("could not create {}: {e}", link.display()))?;

    let mut socket_path = cache_dir
        .join("run")
        .join(format!("h-{}.sock", std::process::id()));
    if socket_path.as_os_str().len() > 100 {
        // Unix socket paths are limited to about 104 bytes.
        socket_path = PathBuf::from(format!(
            "/tmp/ferrocode-{}.sock",
            crate::mount::random_hex::<8>()?
        ));
    }
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let ipc_listener = ipc::bind(&socket_path)?;

    let mount_root = match options.mount_root {
        Some(root) => root,
        None => std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("ferrocode"))
            .ok_or_else(|| "HOME is not set; pass --mount-root".to_string())?,
    };
    let pages = allowed_pages(&options.origins)?;

    let (out, _) = broadcast::channel(4096);
    let app = Arc::new(App {
        port: options.port,
        pages,
        secret,
        artifacts: ArtifactStore::open(&cache_dir.join("artifacts"))?,
        cache_dir,
        mount_root,
        common,
        exe,
        bin_dir,
        socket_path,
        out: out.clone(),
        session: RwLock::new(None),
        switching: tokio::sync::Mutex::new(()),
        github: RwLock::new(None),
        terminal: Mutex::new(None),
        started_from: access::started_from(),
    });

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", app.port))
        .await
        .map_err(|e| {
            format!(
                "could not listen on 127.0.0.1:{}: {e} (is another ferrocoded running?)",
                app.port
            )
        })?;
    crate::logging::forward_to(out);

    let ipc_app = Arc::clone(&app);
    let ipc_task = tokio::spawn(ipc::serve(ipc_listener, move |request| {
        let app = Arc::clone(&ipc_app);
        async move { handle_ipc(&app, request).await }
    }));

    log::info!(
        "listening on 127.0.0.1:{} for the editor at {}",
        app.port,
        app.pages
            .iter()
            .map(|page| page.address.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    for page in app.pages.iter().filter(|page| !page.local) {
        if page.origin.starts_with("http://") {
            log::warn!(
                "{} is not served over https: whoever is on the network between it and this \
                 computer can change that page, and the page is given this terminal and your \
                 GitHub token",
                page.address
            );
        } else {
            log::info!(
                "{} is not on this computer: the browser may ask whether that page may reach \
                 this one, and whoever can change that page is given this terminal",
                page.address
            );
        }
    }
    log::info!(
        "repositories are mounted under {}",
        app.mount_root.display()
    );
    if let Some(from) = &app.started_from {
        log::info!(
            "started from {from}: what the terminal may read is decided by macOS's privacy \
             settings for {from}"
        );
    }
    log::info!(
        "downloads, changed files and stored builds are kept in {}",
        app.cache_dir.display()
    );
    // Printed, not logged: log lines are also shown in connected editors.
    eprintln!(
        "\nTo connect the editor, open it once with this address (it remembers the pairing):\n\n{}\n\nPress Ctrl+C to stop.\n",
        pairing_addresses(&app.pages, app.port, &app.secret)
    );

    let router = Router::new()
        .route("/", get(|| async { "ferrocode helper\n" }))
        .route("/ws", get(ws_handler))
        .route("/artifacts/{id}", get(download))
        .with_state(Arc::clone(&app));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    let shutdown = async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => log::info!("Ctrl+C received"),
            _ = terminate.recv() => log::info!("asked to terminate"),
        }
    };
    let served = tokio::select! {
        result = axum::serve(listener, router) => result.map_err(|e| format!("the server stopped: {e}")),
        () = shutdown => Ok(()),
    };

    let _switching = app.switching.lock().await;
    close_session(&app, "the helper is stopping", false).await;
    ipc_task.abort();
    let _ = std::fs::remove_file(&app.socket_path);
    log::info!("stopped");
    served
}

// ---- requests from programs in the terminal -------------------------------------

async fn handle_ipc(app: &Arc<App>, request: Request) -> IpcResponse {
    match request {
        Request::Credential { protocol, host } => {
            let Some(session) = app.session() else {
                return IpcResponse::error("no repository is open");
            };
            let repo_url = &session.workspace.git_url;
            match session.workspace.token() {
                Some(token) if token_is_for(repo_url, &protocol, &host) => {
                    log::info!(
                        "git asked for the GitHub token to talk to {protocol}://{host}; handed over from memory"
                    );
                    IpcResponse {
                        ok: true,
                        username: Some("x-access-token".to_string()),
                        password: Some(token.to_string()),
                        ..Default::default()
                    }
                }
                Some(_) => {
                    log::warn!(
                        "git asked for a password for {protocol}://{host}; the token is only given to {}",
                        http_origin(repo_url)
                            .map_or("the repository's own address".to_string(), |(scheme, host)| format!(
                                "{scheme}://{host}"
                            ))
                    );
                    IpcResponse::error("the token is not for this address")
                }
                None => {
                    log::info!(
                        "git asked for a password for {protocol}://{host}; the editor has not given a token"
                    );
                    IpcResponse::error("no token")
                }
            }
        }
        Request::Store { staged, name } => {
            let Some(session) = app.session() else {
                return IpcResponse::error("no repository is open");
            };
            let workspace = &session.workspace;
            let head = workspace.head();
            let origin = Origin {
                repo: format!("{}/{}", workspace.owner, workspace.repo),
                branch: head.branch.unwrap_or_else(|| workspace.branch.clone()),
                modified: workspace.store.is_dirty(&workspace.folder).await,
                commit: head.sha,
            };
            match app.artifacts.register(&staged, &name, origin) {
                Ok(artifact) => {
                    let _ = app.out.send(ServerMsg::Artifacts {
                        items: app.artifacts.list(),
                    });
                    IpcResponse::ok(format!(
                        "stored {} ({}, {} bytes) from commit {}{}; it is listed in the editor's Builds panel",
                        artifact.name,
                        artifact.kind,
                        artifact.size,
                        short(&artifact.commit),
                        if artifact.modified { " plus uncommitted changes" } else { "" }
                    ))
                }
                Err(error) => IpcResponse::error(error),
            }
        }
    }
}

// ---- opening and closing a repository -------------------------------------------

struct OpenRequest {
    owner: String,
    repo: String,
    branch: String,
    head_sha: String,
    git_url: String,
    api_base: String,
    github_token: Option<String>,
    identity: Option<Identity>,
    tree: Vec<TreeFile>,
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Unmounts the open repository, if any. The caller holds `switching`.
async fn close_session(app: &Arc<App>, reason: &str, already_unmounted: bool) {
    let Some(session) = app.session.write().unwrap().take() else {
        return;
    };
    for task in &session.tasks {
        task.abort();
    }
    // The shell works in the folder, so it goes first.
    if let Some(term) = app.terminal.lock().unwrap().take() {
        if !term.output.has_ended() {
            log::info!(
                "shell {}: ending it along with the folder it works in",
                term.number
            );
        }
        term.end();
    }
    let _ = app.out.send(ServerMsg::Closed {
        reason: reason.to_string(),
    });
    // Give the shells a moment to go, or the folder is busy.
    tokio::time::sleep(Duration::from_millis(300)).await;
    session.syncer.save();
    session.workspace.close(already_unmounted).await;
}

async fn open_session(app: &Arc<App>, request: OpenRequest) -> Result<Arc<Session>, String> {
    if !safe_name(&request.owner) || !safe_name(&request.repo) {
        return Err("that is not a repository name".to_string());
    }
    if request.branch.is_empty() || request.branch.starts_with('-') || request.branch.contains("..")
    {
        return Err("that is not a branch name".to_string());
    }
    if request.head_sha.len() != 40 || !request.head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("that is not a commit id".to_string());
    }
    // Git accepts addresses that run programs; only plain ones are taken.
    let plain = ["https://", "http://", "file://"]
        .iter()
        .any(|scheme| request.git_url.starts_with(scheme));
    if !plain || request.git_url.contains(char::is_whitespace) {
        return Err(format!(
            "\"{}\" is not a repository address this helper will use",
            request.git_url
        ));
    }
    let _switching = app.switching.lock().await;
    if let Some(token) = &request.github_token {
        *app.github.write().unwrap() = Some((request.api_base.clone(), token.clone()));
    }

    if let Some(session) = app.session() {
        let workspace = &session.workspace;
        let same_place = workspace.owner == request.owner
            && workspace.repo == request.repo
            && workspace.branch == request.branch;
        let same_token = workspace.token() == request.github_token.as_deref();
        if same_place && same_token {
            log::info!(
                "an editor attached to {}/{} on {}, which is already mounted",
                request.owner,
                request.repo,
                request.branch
            );
            if let Some(identity) = &request.identity {
                if let Err(error) = workspace
                    .store
                    .set_identity(&identity.name, &identity.email)
                    .await
                {
                    log::warn!("could not set who commits are attributed to: {error}");
                }
            }
            let head = workspace.head();
            let unpushed = head.upstream.as_deref() != Some(head.sha.as_str());
            if head.sha != request.head_sha
                && !unpushed
                && head.branch.as_deref() == Some(request.branch.as_str())
            {
                workspace
                    .move_to(&request.head_sha, Some(tree_items(request.tree)))
                    .await?;
            }
            return Ok(session);
        }
        close_session(
            app,
            &if same_place {
                "the GitHub token changed".to_string()
            } else {
                format!("an editor opened {}/{}", request.owner, request.repo)
            },
            false,
        )
        .await;
    }

    let (workspace, feeds) = Workspace::open(OpenParams {
        owner: request.owner.clone(),
        repo: request.repo.clone(),
        git_url: request.git_url,
        api_base: request.api_base,
        token: request.github_token,
        branch: Some(request.branch),
        head_sha: Some(request.head_sha),
        items: Some(tree_items(request.tree)),
        cache_dir: app.cache_dir.clone(),
        folder: app.mount_root.join(&request.repo),
        read_ahead: app.common.read_ahead(),
        attr_cache_secs: app.common.attr_cache_secs,
        prefetch: app.common.prefetch,
        identity: request
            .identity
            .map(|identity| (identity.name, identity.email)),
    })
    .await?;
    let workspace = Arc::new(workspace);
    if let Err(error) = workspace.store.set_credential_helper(&app.exe).await {
        log::warn!("git in the folder will not be able to use the GitHub token: {error}");
    }
    let syncer = Syncer::new(Arc::clone(&workspace), app.out.clone());
    let Feeds {
        changes,
        mut mount_signals,
    } = feeds;

    let mut tasks = vec![tokio::spawn(Arc::clone(&syncer).run(changes))];
    // Notice commits, pulls, pushes and branch switches made in the terminal.
    let (watched, out) = (Arc::clone(&workspace), app.out.clone());
    tasks.push(tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if let Some(state) = watched.poll_git().await {
                let _ = out.send(ServerMsg::GitHead {
                    sha: state.sha,
                    branch: state.branch,
                    upstream: state.upstream,
                });
            }
        }
    }));
    // Notice the folder being unmounted behind our back.
    let watcher_app = Arc::clone(app);
    let watched = Arc::clone(&workspace);
    tokio::spawn(async move {
        Feeds::unmounted_outside(&mut mount_signals).await;
        let _switching = watcher_app.switching.lock().await;
        let still_this_one = watcher_app
            .session()
            .is_some_and(|session| Arc::ptr_eq(&session.workspace, &watched));
        if still_this_one {
            log::warn!(
                "{} was unmounted from outside the helper",
                watched.folder.display()
            );
            close_session(&watcher_app, "the folder was unmounted", true).await;
        }
    });

    let session = Arc::new(Session {
        workspace,
        syncer,
        tasks,
        reading: watch::channel(None).0,
    });
    *app.session.write().unwrap() = Some(Arc::clone(&session));
    Ok(session)
}

// ---- HTTP -------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Auth {
    #[serde(default)]
    token: String,
}

/// Refuses requests that did not come to this machine by its own name
/// (a web page that points its own domain name at 127.0.0.1) or that lack
/// the pairing secret.
fn check(app: &App, headers: &HeaderMap, auth: &Auth) -> Result<(), (StatusCode, &'static str)> {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if host != format!("127.0.0.1:{}", app.port) && host != format!("localhost:{}", app.port) {
        return Err((StatusCode::FORBIDDEN, "wrong host\n"));
    }
    if !same(&auth.token, &app.secret) {
        return Err((
            StatusCode::UNAUTHORIZED,
            "wrong or missing pairing secret\n",
        ));
    }
    Ok(())
}

async fn download(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    Query(auth): Query<Auth>,
    headers: HeaderMap,
) -> Response {
    if let Err(refusal) = check(&app, &headers, &auth) {
        return refusal.into_response();
    }
    let Some((artifact, path)) = app.artifacts.find(&id) else {
        return (StatusCode::NOT_FOUND, "no such build\n").into_response();
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(error) => {
            log::error!("could not open {}: {error}", path.display());
            return (StatusCode::NOT_FOUND, "the file is gone\n").into_response();
        }
    };
    log::info!(
        "an editor is downloading {} ({} bytes)",
        artifact.name,
        artifact.size
    );
    let name: String = artifact
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, artifact.size)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from_stream(tokio_util::io::ReaderStream::new(file)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn ws_handler(
    State(app): State<Arc<App>>,
    Query(auth): Query<Auth>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Err(refusal) = check(&app, &headers, &auth) {
        log::warn!("refused a connection: {}", refusal.1.trim());
        return refusal.into_response();
    }
    // Browsers always say which page is connecting. Programs on this
    // machine do not, and they could read the secret file anyway.
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        if !app.pages.iter().any(|page| page.origin == origin) {
            log::warn!("refused a connection from the page {origin}; allow it with --allow-origin if it is yours");
            return (
                StatusCode::FORBIDDEN,
                "this page is not allowed to connect\n",
            )
                .into_response();
        }
    }
    upgrade
        .max_message_size(256 * 1024 * 1024)
        .max_frame_size(256 * 1024 * 1024)
        .on_upgrade(move |socket| connection(app, socket))
}

// ---- one editor -------------------------------------------------------------------

struct Connection {
    app: Arc<App>,
    /// To this editor only.
    direct: mpsc::UnboundedSender<ServerMsg>,
    /// For terminal output, which waits its turn here instead of piling up.
    term_out: mpsc::Sender<ServerMsg>,
    /// The terminals this editor shows, by its own number for each.
    showing: HashMap<u32, Showing>,
    /// Whether this editor has opened the repository that is mounted.
    attached: bool,
}

async fn connection(app: Arc<App>, socket: WebSocket) {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    log::info!("editor {number} connected");
    let (mut sink, mut stream) = socket.split();
    let (direct, mut direct_rx) = mpsc::unbounded_channel::<ServerMsg>();
    let (term_out, mut term_rx) = mpsc::channel::<ServerMsg>(WAITING_OUTPUT);
    let (closed_tx, mut closed_rx) = mpsc::unbounded_channel::<()>();
    let mut everyone = app.out.subscribe();

    let _ = direct.send(ServerMsg::Welcome {
        protocol: PROTOCOL_VERSION,
        version: env!("CARGO_PKG_VERSION").to_string(),
        platform: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
    });

    // Everything going to the editor passes through this one task.
    let writer = tokio::spawn(async move {
        loop {
            let message = tokio::select! {
                message = direct_rx.recv() => match message {
                    Some(message) => message,
                    None => break,
                },
                message = everyone.recv() => match message {
                    Ok(message) => {
                        if matches!(message, ServerMsg::Closed { .. }) {
                            let _ = closed_tx.send(());
                        }
                        message
                    }
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        log::warn!("editor {number} is not keeping up; {missed} message(s) to it were dropped");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                message = term_rx.recv() => match message {
                    Some(message) => message,
                    None => break,
                },
            };
            let Ok(json) = serde_json::to_string(&message) else {
                continue;
            };
            if sink.send(Message::Text(json.into())).await.is_err() {
                break;
            }
        }
    });

    let mut connection = Connection {
        app,
        direct,
        term_out,
        showing: HashMap::new(),
        attached: false,
    };
    loop {
        tokio::select! {
            frame = stream.next() => match frame {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<ClientMsg>(&text) {
                    Ok(message) => connection.handle(message).await,
                    Err(error) => {
                        log::warn!("editor {number} sent something unreadable: {error}");
                        connection.fail("understanding a message", error.to_string());
                    }
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            Some(()) = closed_rx.recv() => {
                // The folder went away, and with it the shell that was in it.
                connection.attached = false;
                for (_, showing) in connection.showing.drain() {
                    showing.finish();
                }
            }
        }
    }
    log::info!(
        "editor {number} disconnected{}",
        match connection.app.terminal.lock().unwrap().as_ref() {
            Some(term) if !term.output.has_ended() =>
                "; the terminal keeps running for when it comes back",
            _ => "",
        }
    );
    if let Some(session) = connection.app.session() {
        session.syncer.save();
    }
    drop(connection);
    writer.abort();
}

impl Connection {
    fn fail(&self, what: impl Into<String>, error: impl Into<String>) {
        let _ = self.direct.send(ServerMsg::Failed {
            what: what.into(),
            error: error.into(),
        });
    }

    /// The mounted repository, if this editor is the one working on it.
    fn session(&self, what: &str) -> Option<Arc<Session>> {
        let session = self.attached.then(|| self.app.session()).flatten();
        if session.is_none() {
            self.fail(what, "no repository is open in the helper");
        }
        session
    }

    /// The shell behind this editor's terminal `id`.
    fn shell(&self, id: u32) -> Option<&Terminal> {
        self.showing.get(&id)?.term.terminal.get()
    }

    /// Shows the folder's terminal to this editor as its terminal `id`:
    /// the shell that is running (with its recent output), or a new one.
    async fn open_terminal(&mut self, id: u32, cols: u16, rows: u16) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let Some(session) = self.session("opening a terminal") else {
            return;
        };
        if self.showing.contains_key(&id) {
            return;
        }
        // Found or announced in one step, so that two editors asking at the
        // same moment share one shell.
        let (term, starting) = {
            let mut current = self.app.terminal.lock().unwrap();
            match current.as_ref().filter(|term| !term.output.has_ended()) {
                Some(term) => (Arc::clone(term), false),
                None => {
                    let term = Arc::new(SharedTerm {
                        number: NEXT.fetch_add(1, Ordering::Relaxed),
                        output: Output::new(KEPT_OUTPUT),
                        terminal: OnceLock::new(),
                    });
                    *current = Some(Arc::clone(&term));
                    (term, true)
                }
            }
        };
        if starting {
            if let Err(error) = self.start_shell(&session, &term, cols, rows).await {
                log::error!("shell {}: {error}", term.number);
                self.fail("opening a terminal", error);
                term.end();
            }
        } else {
            log::info!(
                "shell {}: an editor attached to the running shell",
                term.number
            );
            if let Some(terminal) = term.terminal.get() {
                // A program that fills the screen draws it again when the
                // size changes.
                terminal.resize(cols.saturating_sub(1), rows);
                terminal.resize(cols, rows);
            }
        }
        let forwarder = tokio::spawn(forward(term.output.follow(), id, self.term_out.clone()));
        self.showing.insert(
            id,
            Showing {
                term,
                forwarder: Some(forwarder),
            },
        );
    }

    async fn start_shell(
        &self,
        session: &Session,
        term: &Arc<SharedTerm>,
        cols: u16,
        rows: u16,
    ) -> Result<(), String> {
        let workspace = &session.workspace;
        let app = &self.app;
        let target_dir = app
            .cache_dir
            .join("targets")
            .join(&workspace.owner)
            .join(&workspace.repo);
        let _ = std::fs::create_dir_all(&target_dir);
        let _ = std::fs::create_dir_all(app.artifacts.staging_dir());
        let path = match std::env::var("PATH") {
            Ok(path) => format!("{}:{path}", app.bin_dir.display()),
            Err(_) => app.bin_dir.display().to_string(),
        };
        let mut set: Vec<(String, String)> = ISOLATION
            .iter()
            // In a terminal, git may ask for a password.
            .filter(|(name, _)| *name != "GIT_TERMINAL_PROMPT")
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        set.extend([
            ("PATH".to_string(), path),
            ("TERM".to_string(), "xterm-256color".to_string()),
            ("COLORTERM".to_string(), "truecolor".to_string()),
            (
                "CARGO_TARGET_DIR".to_string(),
                target_dir.display().to_string(),
            ),
            (
                ipc::SOCKET_ENV.to_string(),
                app.socket_path.display().to_string(),
            ),
            (
                ipc::STAGING_ENV.to_string(),
                app.artifacts.staging_dir().display().to_string(),
            ),
            (
                "FERROCODE_REPO".to_string(),
                format!("{}/{}", workspace.owner, workspace.repo),
            ),
        ]);
        let banner = format!(
            "\x1b[2m{}/{} on {} · files download as they are read · git here ignores ~/.gitconfig\r\n\
             cargo builds into {}\r\n\
             keep a built file with: ferro store <file>\x1b[0m\r\n",
            workspace.owner,
            workspace.repo,
            workspace.branch,
            target_dir.display()
        );
        term.output.push(banner.as_bytes());
        self.warn_if_unreadable(session, term).await;

        // Off the async threads: starting the shell in the folder waits for
        // the folder, which those threads serve.
        let (number, folder, output) = (
            term.number,
            workspace.folder.clone(),
            Arc::clone(&term.output),
        );
        let spawned = tokio::task::spawn_blocking(move || {
            Terminal::spawn(number, &folder, &set, &INHERITED, cols, rows, output)
        })
        .await
        .unwrap_or_else(|error| Err(format!("could not start the terminal: {error}")));
        match spawned {
            Ok(terminal) => {
                let _ = term.terminal.set(terminal);
                // Closed while it was starting?
                if term.output.has_ended() {
                    term.end();
                }
                Ok(())
            }
            Err(error) => {
                let mut current = app.terminal.lock().unwrap();
                if current
                    .as_ref()
                    .is_some_and(|current| current.number == term.number)
                {
                    *current = None;
                }
                Err(error)
            }
        }
    }

    /// Finds out whether this machine lets the helper, and so the commands
    /// in the terminal, read the folder. When it does not, the log and this
    /// editor are told why and what to do about it.
    fn check_reading(&self, session: &Arc<Session>) {
        let (app, session, direct) = (
            Arc::clone(&self.app),
            Arc::clone(session),
            self.direct.clone(),
        );
        tokio::spawn(async move {
            let folder = session.workspace.folder.clone();
            let mut answer = access::try_reading(&folder);
            let reading = match tokio::time::timeout(SLOW_ANSWER, &mut answer).await {
                Ok(reading) => reading,
                Err(_) => {
                    log::warn!(
                        "reading {} has gone unanswered for {} seconds; if macOS is asking whether {} may \
                         access files on a network volume, allow it",
                        folder.display(),
                        SLOW_ANSWER.as_secs(),
                        app.started_from.as_deref().unwrap_or("an application")
                    );
                    answer.await
                }
            }
            .unwrap_or_else(|_| Reading::Failed("the check did not finish".to_string()));
            let still_open = app
                .session()
                .is_some_and(|current| Arc::ptr_eq(&current, &session));
            if !still_open {
                return;
            }
            match &reading {
                Reading::Allowed => log::debug!(
                    "{} can be read from here, so commands in the terminal can read it too",
                    folder.display()
                ),
                Reading::Refused => {
                    let refusal = access::refusal(app.started_from.as_deref(), &folder);
                    log::error!("{}", refusal.summary);
                    let _ = direct.send(ServerMsg::Failed {
                        what: "reading the mounted folder".to_string(),
                        error: refusal.summary,
                    });
                }
                Reading::Failed(error) => {
                    log::warn!("could not read {}: {error}", folder.display())
                }
            }
            session.reading.send_replace(Some(reading));
        });
    }

    /// Says in a new terminal that the machine is refusing to let the folder
    /// be read: above the first prompt when that is known by now, and as
    /// soon as it is found out otherwise.
    async fn warn_if_unreadable(&self, session: &Session, term: &Arc<SharedTerm>) {
        let notice =
            access::refusal(self.app.started_from.as_deref(), &session.workspace.folder).terminal;
        let mut reading = session.reading.subscribe();
        let known = tokio::time::timeout(NOTICE_WAIT, reading.wait_for(Option::is_some))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|known| known.clone());
        match known {
            Some(Reading::Refused) => term.output.push(notice.as_bytes()),
            Some(_) => {}
            None => {
                let output = Arc::clone(&term.output);
                tokio::spawn(async move {
                    let refused = reading
                        .wait_for(Option::is_some)
                        .await
                        .is_ok_and(|known| *known == Some(Reading::Refused));
                    if refused && !output.has_ended() {
                        output.push(notice.as_bytes());
                    }
                });
            }
        }
    }

    async fn handle(&mut self, message: ClientMsg) {
        match message {
            ClientMsg::Ping => {
                let _ = self.direct.send(ServerMsg::Pong);
            }
            ClientMsg::Open {
                owner,
                repo,
                branch,
                head_sha,
                git_url,
                api_base,
                github_token,
                identity,
                tree,
                changes,
            } => {
                log::info!(
                    "an editor asked for {owner}/{repo} on {branch} at {} ({} files, {} uncommitted change(s), {})",
                    short(&head_sha),
                    tree.len(),
                    changes.len(),
                    match &github_token {
                        Some(token) => format!("with a token of {} characters", token.len()),
                        None => "without a token".to_string(),
                    }
                );
                let request = OpenRequest {
                    owner,
                    repo,
                    branch,
                    head_sha,
                    git_url,
                    api_base,
                    github_token,
                    identity,
                    tree,
                };
                match open_session(&self.app, request).await {
                    Ok(session) => {
                        self.attached = true;
                        let workspace = &session.workspace;
                        let head = workspace.head();
                        let _ = self.direct.send(ServerMsg::Opened {
                            folder: workspace.folder.display().to_string(),
                            branch: workspace.branch.clone(),
                            head_sha: head.sha.clone(),
                        });
                        let _ = self.direct.send(ServerMsg::GitHead {
                            sha: head.sha,
                            branch: head.branch,
                            upstream: head.upstream,
                        });
                        self.check_reading(&session);
                        let done = session.syncer.reconcile(&changes).await;
                        log::info!(
                            "the editor and the folder are in step: {} change(s) written to the folder, {} sent to \
                             the editor, {} conflict(s)",
                            done.to_folder,
                            done.to_editor,
                            done.conflicts
                        );
                    }
                    Err(error) => {
                        log::error!("could not open the repository: {error}");
                        self.fail("opening the repository", error);
                    }
                }
            }
            ClientMsg::Close => {
                if self.attached {
                    let _switching = self.app.switching.lock().await;
                    close_session(&self.app, "closed from the editor", false).await;
                }
            }
            ClientMsg::Edit { path, content } => {
                let Some(session) = self.session("saving a change to the folder") else {
                    return;
                };
                let bytes = content.as_ref().map(String::as_bytes);
                match session.workspace.fs.apply_edit(&path, bytes) {
                    Ok(changed) => {
                        session.syncer.note_editor(&path, bytes);
                        if changed {
                            log::debug!(
                                "editor → folder: {path} {}",
                                match bytes {
                                    Some(bytes) => format!("({} bytes)", bytes.len()),
                                    None => "removed".to_string(),
                                }
                            );
                        }
                    }
                    Err(error) => {
                        log::warn!("could not write {path} to the folder: {error}");
                        self.fail(format!("writing {path} to the folder"), error);
                    }
                }
            }
            ClientMsg::Revert { path } => {
                let Some(session) = self.session("discarding a change in the folder") else {
                    return;
                };
                match session.workspace.fs.revert(&path) {
                    Ok(()) => {
                        session.syncer.forget(&path);
                        log::debug!("editor → folder: {path} put back to the commit's version");
                    }
                    Err(error) => self.fail(format!("discarding the change to {path}"), error),
                }
            }
            ClientMsg::Head { sha, tree } => {
                let Some(session) = self.session("moving the folder to a commit") else {
                    return;
                };
                if session.workspace.head().sha == sha {
                    return;
                }
                let head = session.workspace.head();
                if head.upstream.as_deref() != Some(head.sha.as_str()) {
                    log::warn!(
                        "the folder had commits that were never pushed; the editor has moved the branch to {}, \
                         and the files keep their contents",
                        short(&sha)
                    );
                }
                if let Err(error) = session
                    .workspace
                    .move_to(&sha, Some(tree_items(tree)))
                    .await
                {
                    log::error!("could not move the folder to {}: {error}", short(&sha));
                    self.fail("moving the folder to the new commit", error);
                }
            }
            ClientMsg::TermOpen { id, cols, rows } => self.open_terminal(id, cols, rows).await,
            ClientMsg::TermInput { id, data } => {
                if let Some(shell) = self.shell(id) {
                    shell.input(data.as_bytes());
                }
            }
            ClientMsg::TermResize { id, cols, rows } => {
                if let Some(shell) = self.shell(id) {
                    shell.resize(cols, rows);
                }
            }
            ClientMsg::TermClose { id } => {
                if let Some(showing) = self.showing.remove(&id) {
                    let term = &showing.term;
                    {
                        // Unless another shell has taken its place already.
                        let mut current = self.app.terminal.lock().unwrap();
                        if current
                            .as_ref()
                            .is_some_and(|current| current.number == term.number)
                        {
                            *current = None;
                        }
                    }
                    if !term.output.has_ended() {
                        log::info!("shell {}: closed from the editor", term.number);
                    }
                    term.end();
                }
            }
            ClientMsg::ArtifactsList => {
                let _ = self.direct.send(ServerMsg::Artifacts {
                    items: self.app.artifacts.list(),
                });
            }
            ClientMsg::ArtifactDelete { id } => match self.app.artifacts.delete(&id) {
                Ok(()) => {
                    let _ = self.app.out.send(ServerMsg::Artifacts {
                        items: self.app.artifacts.list(),
                    });
                }
                Err(error) => self.fail("deleting the build", error),
            },
            ClientMsg::ArtifactPublish { id } => {
                let Some((artifact, path)) = self.app.artifacts.find(&id) else {
                    self.fail("publishing the build", "no such build");
                    return;
                };
                let Some((api_base, token)) = self.app.github.read().unwrap().clone() else {
                    self.fail(
                        "publishing the build",
                        "the editor has not given a GitHub token",
                    );
                    return;
                };
                let (app, direct) = (Arc::clone(&self.app), self.direct.clone());
                tokio::spawn(async move {
                    match artifacts::publish(&api_base, &token, &artifact, &path).await {
                        Ok(url) => {
                            app.artifacts.set_published(&artifact.id, &url);
                            let _ = app.out.send(ServerMsg::ArtifactPublished {
                                id: artifact.id.clone(),
                                url,
                            });
                            let _ = app.out.send(ServerMsg::Artifacts {
                                items: app.artifacts.list(),
                            });
                        }
                        Err(error) => {
                            log::error!("could not publish {}: {error}", artifact.name);
                            let _ = direct.send(ServerMsg::Failed {
                                what: format!("publishing {}", artifact.name),
                                error,
                            });
                        }
                    }
                });
            }
        }
    }
}

/// What to open to pair the editor with this helper: one address for each
/// place the editor is served, the ones asked for with `--allow-origin`
/// first. `localhost` and `127.0.0.1` are the same page, so only the first
/// is shown.
fn pairing_addresses(pages: &[Page], port: u16, secret: &str) -> String {
    pages
        .iter()
        .filter(|page| page.address != DEFAULT_PAGES[1])
        .map(|page| format!("    {}#helper={port}:{secret}", page.address))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: &str) -> Page {
        parse_page(text).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn the_address_of_a_page_gives_what_browsers_call_it() {
        // (given, the origin a browser reports, the address to open, on this computer)
        for (given, origin, address, local) in [
            (
                "https://example.org",
                "https://example.org",
                "https://example.org/",
                false,
            ),
            (
                "https://example.org/",
                "https://example.org",
                "https://example.org/",
                false,
            ),
            (
                "  https://Example.ORG  ",
                "https://example.org",
                "https://example.org/",
                false,
            ),
            (
                "https://you.github.io/ferrocode",
                "https://you.github.io",
                "https://you.github.io/ferrocode/",
                false,
            ),
            (
                "https://you.github.io/ferrocode/",
                "https://you.github.io",
                "https://you.github.io/ferrocode/",
                false,
            ),
            (
                "https://example.org/tools/editor/index.html",
                "https://example.org",
                "https://example.org/tools/editor/index.html",
                false,
            ),
            // The usual port is not part of what a browser reports; any other is.
            (
                "https://example.org:443/x",
                "https://example.org",
                "https://example.org/x/",
                false,
            ),
            (
                "http://example.org:80",
                "http://example.org",
                "http://example.org/",
                false,
            ),
            (
                "https://example.org:8443",
                "https://example.org:8443",
                "https://example.org:8443/",
                false,
            ),
            (
                "http://10.0.0.7:8080/",
                "http://10.0.0.7:8080",
                "http://10.0.0.7:8080/",
                false,
            ),
            (
                "HTTP://localhost:8080",
                "http://localhost:8080",
                "http://localhost:8080/",
                true,
            ),
            (
                "http://127.0.0.1:9000/app",
                "http://127.0.0.1:9000",
                "http://127.0.0.1:9000/app/",
                true,
            ),
            (
                "http://[::1]:8080",
                "http://[::1]:8080",
                "http://[::1]:8080/",
                true,
            ),
            (
                "http://127.example.org",
                "http://127.example.org",
                "http://127.example.org/",
                false,
            ),
            (
                "https://localhost.example.org",
                "https://localhost.example.org",
                "https://localhost.example.org/",
                false,
            ),
        ] {
            let page = page(given);
            assert_eq!(page.origin, origin, "{given}");
            assert_eq!(page.address, address, "{given}");
            assert_eq!(page.local, local, "{given}");
        }
    }

    #[test]
    fn what_is_not_the_address_of_a_page_is_refused_with_the_reason() {
        for (given, reason) in [
            ("example.org", "has to start with https:// or http://"),
            ("ftp://example.org", "has to start with https:// or http://"),
            (
                "file:///Users/me/dist/index.html",
                "has to start with https:// or http://",
            ),
            ("*", "has to start with https:// or http://"),
            ("https://", "no host name"),
            ("https:///path", "no host name"),
            (
                "https://user@example.org",
                "characters a host name cannot have",
            ),
            ("https://exa mple.org", "characters a host name cannot have"),
            (
                "https://*.example.org",
                "characters a host name cannot have",
            ),
            ("https://example.org:port", "the port has to be a number"),
            (
                "https://example.org/#helper=7717:abc",
                "leave out everything from ? or # on",
            ),
            (
                "https://example.org/?x=1",
                "leave out everything from ? or # on",
            ),
            ("https://example.org/my app/", "there is a space in it"),
        ] {
            let error = parse_page(given).expect_err(given);
            assert!(error.contains(reason), "{given}: {error}");
            assert!(
                error.contains(given.trim()),
                "the message names what was given: {error}"
            );
        }
    }

    #[test]
    fn the_pages_asked_for_come_first_and_the_local_editor_is_always_allowed() {
        let pages = allowed_pages(&[]).unwrap();
        let origins: Vec<&str> = pages.iter().map(|page| page.origin.as_str()).collect();
        assert_eq!(origins, ["http://localhost:8080", "http://127.0.0.1:8080"]);
        assert!(pages.iter().all(|page| page.local));

        let asked = [
            "https://you.github.io/ferrocode".to_string(),
            // The same page twice, and one that is allowed anyway.
            "https://you.github.io/ferrocode/".to_string(),
            "http://localhost:8080".to_string(),
        ];
        let pages = allowed_pages(&asked).unwrap();
        let addresses: Vec<&str> = pages.iter().map(|page| page.address.as_str()).collect();
        assert_eq!(
            addresses,
            [
                "https://you.github.io/ferrocode/",
                "http://localhost:8080/",
                "http://127.0.0.1:8080/"
            ]
        );

        let error = allowed_pages(&["you.github.io".to_string()]).unwrap_err();
        assert!(error.starts_with("--allow-origin: "), "{error}");
    }

    #[test]
    fn the_pairing_address_is_given_for_each_place_the_editor_is_served() {
        let local = allowed_pages(&[]).unwrap();
        assert_eq!(
            pairing_addresses(&local, 7717, "s3cret"),
            "    http://localhost:8080/#helper=7717:s3cret"
        );

        let hosted = allowed_pages(&["https://you.github.io/ferrocode".to_string()]).unwrap();
        assert_eq!(
            pairing_addresses(&hosted, 7000, "s3cret"),
            "    https://you.github.io/ferrocode/#helper=7000:s3cret\n    http://localhost:8080/#helper=7000:s3cret"
        );
    }
}
