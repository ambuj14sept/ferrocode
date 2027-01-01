//! `ferrocoded serve`: what the editor in the browser talks to.
//!
//! One HTTP server on 127.0.0.1. `/ws` is a WebSocket carrying the messages
//! of `ferrocode_core::protocol`; `/artifacts/<id>` downloads a stored
//! build. Both require single-use, origin-bound tickets from /pair.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as UrlPath, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use ferrocode_core::git::short;
use ferrocode_core::protocol::{
    ClientMsg, Identity, ServerMsg, TermTarget, TreeFile, PROTOCOL_VERSION,
};
use ferrocode_core::search::{text_matches, TextMatch};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::access::{self, Reading};
use crate::artifacts::{self, ArtifactStore, Origin};
use crate::backend::OpenParams;
use crate::backend::{Feeds, RepoBackend};
use crate::github::TreeItem;
use crate::gitstore::{base64, http_origin, token_is_for, INHERITED, ISOLATION};
use crate::standard;
use crate::sync::Syncer;
#[cfg(target_os = "macos")]
use crate::workspace::Workspace;
use crate::Common;
use ferrocode_native::ipc::{self, Request, Response as IpcResponse};
use ferrocode_native::terminal::{Follower, Output, Terminal};

pub struct ServeOptions {
    pub port: u16,
    /// Repositories are mounted at `<mount_root>/<owner>/<repo>`.
    pub mount_root: Option<PathBuf>,
    /// How long a folder with no editor attached and no command running in
    /// its shell is left mounted before it is unmounted.
    pub idle_unmount: Duration,
    /// Where else the editor is served, as given to `--allow-origin`: the
    /// address of the page, for example `https://you.github.io/ferrocode/`.
    /// The editor served by `trunk serve` is always allowed.
    pub origins: Vec<String>,
    /// Open repositories as plain Git working directories, never mounting
    /// the on-demand folder — for machines where mounting is not possible
    /// or not wanted.
    pub standard_folders: bool,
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

/// How often the idle check looks at a folder: every half minute is soon
/// enough for something that waits minutes.
const IDLE_CHECK: Duration = Duration::from_secs(30);
/// How long a folder with no editor attached and no command running in its
/// shell is left mounted before it is unmounted. (Shortened with
/// `--idle-unmount-secs`, mainly for tests.)
pub const IDLE_UNMOUNT: Duration = Duration::from_secs(10 * 60);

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
    stopping: AtomicBool,
}

impl SharedTerm {
    /// Ends the shell, if it is still running, and says so to the editors
    /// showing it.
    fn end(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        if let Some(terminal) = self.terminal.get() {
            // The native waiter sends the exit acknowledgement after reaping
            // the child. A restart must wait for that acknowledgement.
            terminal.kill();
        } else {
            self.output.end(None);
        }
    }

    fn available(&self) -> bool {
        !self.stopping.load(Ordering::SeqCst) && !self.output.has_ended()
    }
}

/// Owned by exactly one mounted repository. The number is unique across
/// mounts, so selecting a stale number cannot attach to a different shell.
struct Shells {
    // A second browser joining a newly listed shell must wait until the
    // PTY can actually receive input. Other mounts have their own lock.
    opening: tokio::sync::Mutex<()>,
    live: Mutex<BTreeMap<u64, Arc<SharedTerm>>>,
    out: broadcast::Sender<ServerMsg>,
}

impl Shells {
    fn new(out: broadcast::Sender<ServerMsg>) -> Arc<Self> {
        Arc::new(Self {
            opening: tokio::sync::Mutex::new(()),
            live: Mutex::new(BTreeMap::new()),
            out,
        })
    }

    fn list(live: &BTreeMap<u64, Arc<SharedTerm>>) -> ServerMsg {
        ServerMsg::Terminals {
            shells: live
                .values()
                .filter(|t| t.available())
                .map(|t| t.number)
                .collect(),
        }
    }

    fn snapshot(&self) -> ServerMsg {
        Self::list(&self.live.lock().unwrap())
    }

    // Reserve before spawning. Simultaneous first opens share one PTY.
    fn select(self: &Arc<Self>, target: TermTarget) -> Result<(Arc<SharedTerm>, bool), String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut live = self.live.lock().unwrap();
        let existing = match target {
            TermTarget::First => live.values().find(|t| t.available()),
            TermTarget::New => None,
            TermTarget::Join(number) => {
                let term = live
                    .get(&number)
                    .filter(|t| t.available())
                    .ok_or("That terminal is no longer running in this repository.")?;
                Some(term)
            }
        };
        if let Some(term) = existing {
            return Ok((Arc::clone(term), false));
        }
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let term = Arc::new(SharedTerm {
            number,
            output: Output::new(KEPT_OUTPUT),
            terminal: OnceLock::new(),
            stopping: AtomicBool::new(false),
        });
        live.insert(number, Arc::clone(&term));
        let _ = self.out.send(Self::list(&live));
        let output = Arc::clone(&term.output);
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            output.wait_for_end().await;
            if let Some(shells) = weak.upgrade() {
                let mut live = shells.live.lock().unwrap();
                if live.remove(&number).is_some() {
                    let _ = shells.out.send(Self::list(&live));
                }
            }
        });
        Ok((term, true))
    }

    fn running_command(&self) -> Option<String> {
        let terms: Vec<_> = self.live.lock().unwrap().values().cloned().collect();
        terms.iter().find_map(|term| shell_command(term))
    }

    fn end_all(&self) -> Vec<Arc<Output>> {
        let terms = std::mem::take(&mut *self.live.lock().unwrap());
        terms
            .into_values()
            .map(|term| {
                term.end();
                term.output.clone()
            })
            .collect()
    }
}

/// Passes what a shell prints on to one editor, as that editor's terminal
/// `id`, for as long as the shell runs.
async fn forward(
    mut follower: Follower,
    term: Arc<SharedTerm>,
    id: u32,
    to: mpsc::Sender<ServerMsg>,
) {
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
            // All viewers must distinguish a deliberate trash action from
            // a normal exit, even if the OS supplied a termination code.
            let code = if term.stopping.load(Ordering::SeqCst) {
                None
            } else {
                code
            };
            let _ = to.send(ServerMsg::TermExit { id, code }).await;
            return;
        }
    }
}

/// A terminal as one editor shows it.
struct Showing {
    id: u32,
    term: Arc<SharedTerm>,
    forwarder: Option<JoinHandle<()>>,
}

impl Showing {
    fn follow(id: u32, term: Arc<SharedTerm>, to: mpsc::Sender<ServerMsg>) -> Self {
        // Use the same ordered queue for acknowledgement, replay and exit.
        // A short-lived shell can otherwise exit before the page joins it.
        let shell = term.number;
        let reader = term.output.follow();
        let streamed = term.clone();
        let forwarder = tokio::spawn(async move {
            if to.send(ServerMsg::TermAttached { id, shell }).await.is_ok() {
                forward(reader, streamed, id, to).await;
            }
        });
        Self {
            id,
            term,
            forwarder: Some(forwarder),
        }
    }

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
    /// The editor page address.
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
/// Several of them can be mounted at once, one folder and one shell each;
/// one per repository, whatever branch.
struct Session {
    /// `owner/repo`: how editors and terminals name this repository.
    key: String,
    workspace: Arc<dyn RepoBackend>,
    syncer: Arc<Syncer>,
    tasks: Vec<JoinHandle<()>>,
    /// Whether this machine lets the helper, and so the commands in the
    /// terminal, read the folder: `None` until that has been found out.
    reading: watch::Sender<Option<Reading>>,
    /// What concerns this repository, to every editor attached to it.
    out: broadcast::Sender<ServerMsg>,
    /// How many editors (browser tabs) are attached to this repository.
    /// A folder nobody is looking at, with nothing running in its shell, is
    /// unmounted after a while (see the reaper in `open_session`).
    editors: AtomicUsize,
    /// Shared across paired editors, independent of their selected views.
    shells: Arc<Shells>,
    /// The search under way in this folder, by the id the editor gave it.
    /// A newer one (or a cancel, which stores 0) stops the old.
    search: AtomicU64,
}

/// Searches a session's folder for the query, streaming what is found to
/// every editor attached to it. A newer search (or a cancel) stops this
/// one; the last message says the search is over.
async fn run_search(
    session: Arc<Session>,
    id: u64,
    query: String,
    case_sensitive: bool,
    whole_word: bool,
) {
    let out = session.out.clone();
    let (files, truncated) = search_folder(
        session.workspace.search_root(),
        &query,
        case_sensitive,
        whole_word,
        &mut |path, matches| {
            if session.search.load(Ordering::Relaxed) != id {
                return false;
            }
            let _ = out.send(ServerMsg::SearchResults { id, path, matches });
            true
        },
    )
    .await;
    if session.search.load(Ordering::Relaxed) == id {
        let _ = out.send(ServerMsg::SearchDone {
            id,
            files,
            truncated,
        });
        log::info!("the search of {query:?} looked at {files} file(s)");
    }
}

/// How many matches one search stops at.
const SEARCH_LIMIT: usize = 1000;
/// Files bigger than this are not read.
const SEARCH_MAX_FILE: u64 = 2 * 1024 * 1024;

/// Walks the folder looking for the query, calling `on_file` with each
/// file that has matches (its repository path and them); `on_file`
/// returning false stops the walk. Returns how many files were looked at
/// and whether the match limit cut the search short.
pub(crate) async fn search_folder(
    root: crate::backend::SearchRoot<'_>,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
    on_file: &mut (dyn FnMut(String, Vec<TextMatch>) -> bool + Send),
) -> (usize, bool) {
    let mut files = 0;
    let mut found = 0;
    let mut visit = |path: String, bytes: Vec<u8>| {
        files += 1;
        if found >= SEARCH_LIMIT {
            return false;
        }
        let Some(text) = decode(&bytes) else {
            return true;
        };
        let matches = text_matches(&text, query, case_sensitive, whole_word);
        if matches.is_empty() {
            return true;
        }
        found += matches.len();
        on_file(path, matches)
    };
    match root {
        crate::backend::SearchRoot::Folder(folder) => walk(folder, &mut visit),
        #[cfg(unix)]
        crate::backend::SearchRoot::Mounted(fs) => {
            fs.visit_files(SEARCH_MAX_FILE as u32, &mut visit).await
        }
    }
    (files, found >= SEARCH_LIMIT)
}

/// Calls `on_file` with every regular file under `folder`, as a repository
/// path and its bytes. `.git` is skipped, as are big files and anything
/// that cannot be read.
fn walk(folder: &std::path::Path, on_file: &mut dyn FnMut(String, Vec<u8>) -> bool) {
    let mut stack = vec![(folder.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<_> = entries.flatten().collect();
        names.sort_by_key(|entry| entry.file_name());
        // Pushed in reverse so that popping takes them alphabetically.
        for entry in names.into_iter().rev() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name == ".git" {
                continue;
            }
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push((entry.path(), path));
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > SEARCH_MAX_FILE {
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            if !on_file(path, bytes) {
                return;
            }
        }
    }
}

/// A file's bytes as text, when they are text (and so worth searching).
fn decode(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(8 * 1024)];
    if head.contains(&0) {
        return None;
    }
    String::from_utf8(bytes.to_vec()).ok()
}

struct App {
    port: u16,
    pages: Vec<Page>,
    access: Arc<crate::pairing::Access>,
    cache_dir: PathBuf,
    /// Per-user application data, where the standard working directories
    /// live, away from the caches and mount points.
    data_dir: PathBuf,
    mount_root: PathBuf,
    /// Open repositories as plain Git working directories, never mounting
    /// the on-demand folder.
    standard_folders: bool,
    /// How long an idle folder stays mounted (see `reap_idle_folders`).
    idle_unmount: Duration,
    common: Common,
    exe: PathBuf,
    bin_dir: PathBuf,
    socket_path: PathBuf,
    /// To every connected editor.
    out: broadcast::Sender<ServerMsg>,
    /// The repositories that are mounted, by `owner/repo`.
    sessions: RwLock<HashMap<String, Arc<Session>>>,
    /// Held while a repository is being opened or closed.
    switching: tokio::sync::Mutex<()>,
    artifacts: ArtifactStore,
    /// The application this helper was started from, when there is one. On
    /// macOS its privacy settings decide what the terminal may read.
    started_from: Option<String>,
}

impl App {
    /// The session of one repository, by `owner/repo`.
    fn session(&self, key: &str) -> Option<Arc<Session>> {
        self.sessions.read().unwrap().get(key).cloned()
    }

    /// The only mounted repository, when there is exactly one: for
    /// programs in a terminal that did not say which one they mean.
    fn only_session(&self) -> Option<Arc<Session>> {
        let sessions = self.sessions.read().unwrap();
        (sessions.len() == 1)
            .then(|| sessions.values().next().cloned())
            .flatten()
    }

    /// The session a request from a terminal is about: the one its terminal
    /// works on, or the only one there is.
    fn session_for(&self, repo: Option<&str>) -> Option<Arc<Session>> {
        repo.map_or_else(|| self.only_session(), |key| self.session(key))
    }
}

/// Opens the repository's files the way this platform does: the on-demand
/// folder on macOS — falling back to a standard working directory when
/// mounting fails — and the standard working directory everywhere else.
async fn open_backend(
    app: &Arc<App>,
    params: OpenParams,
) -> Result<(Arc<dyn RepoBackend>, Feeds), String> {
    let forced = app.standard_folders || std::env::var_os("FERROCODE_STANDARD_FOLDERS").is_some();
    log::debug!(
        "opening {}/{}: {}",
        params.owner,
        params.repo,
        if forced {
            "a plain Git working directory (FERROCODE_STANDARD_FOLDERS)"
        } else {
            "this platform's usual way"
        }
    );
    #[cfg(target_os = "macos")]
    if !forced {
        match Workspace::open(params.clone()).await {
            Ok((workspace, feeds)) => return Ok((Arc::new(workspace), feeds)),
            Err(error) => log::warn!(
                "could not mount the on-demand folder ({error}); \
                 using a plain Git working directory instead"
            ),
        }
    }
    let (workspace, feeds) = standard::open(params, &app.exe, &app.socket_path).await?;
    Ok((workspace, feeds))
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

#[cfg(test)]
mod in_process;

fn routes(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(|| async { "ferrocode helper\n" }))
        .route("/pair", get(pair_handler))
        .route("/ws", get(ws_handler))
        .route("/artifacts/{id}", get(download).options(preflight))
        .with_state(app)
}

fn prepare_app(options: ServeOptions, common: Common) -> Result<Arc<App>, String> {
    let cache_dir = common.cache_dir()?;
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("could not create {}: {e}", cache_dir.display()))?;
    let data_dir = common.data_dir()?;
    let access = crate::pairing::Access::open(&data_dir)?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("could not find this program's own path: {e}"))?;

    // `ferro` in the terminal is this same program.
    let bin_dir = cache_dir.join("bin");
    std::fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let link = bin_dir.join("ferro");
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&exe, &link)
            .map_err(|e| format!("could not create {}: {e}", link.display()))?;
    }
    #[cfg(windows)]
    {
        // A symlink needs privileges Windows users do not always have, so
        // the program is copied there instead.
        let exe_link = bin_dir.join("ferro.exe");
        let _ = std::fs::remove_file(&exe_link);
        std::fs::copy(&exe, &exe_link)
            .map_err(|e| format!("could not create {}: {e}", exe_link.display()))?;
    }

    let mut socket_path = cache_dir
        .join("run")
        .join(format!("h-{}.sock", std::process::id()));
    #[cfg(unix)]
    if socket_path.as_os_str().len() > 100 {
        // Unix socket paths are limited to about 104 bytes.
        socket_path = PathBuf::from(format!(
            "/tmp/ferrocode-{}.sock",
            ferrocode_native::random::hex::<8>()?
        ));
    }
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let mount_root = match options.mount_root {
        Some(root) => root,
        None if !cfg!(target_os = "macos") => data_dir.join("mounts"),
        None => std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("ferrocode"))
            .ok_or_else(|| "HOME is not set; pass --mount-root".to_string())?,
    };
    let pages = match option_env!("FERROCODE_EDITOR_ORIGIN") {
        Some(origin) => {
            let page = parse_page(origin)?;
            if !origin.starts_with("https://") || page.origin != origin || page.local {
                return Err("Build requires an exact public HTTPS editor origin".into());
            }
            vec![page]
        }
        None => allowed_pages(&options.origins)?,
    };

    let (out, _) = broadcast::channel(4096);
    let app = Arc::new(App {
        port: options.port,
        pages,
        access,
        artifacts: ArtifactStore::open(&cache_dir.join("artifacts"))?,
        cache_dir,
        data_dir,
        mount_root,
        standard_folders: options.standard_folders,
        idle_unmount: options.idle_unmount,
        common,
        exe,
        bin_dir,
        socket_path,
        out,
        sessions: RwLock::new(HashMap::new()),
        switching: tokio::sync::Mutex::new(()),
        started_from: access::started_from(),
    });

    Ok(app)
}

pub async fn serve(options: ServeOptions, common: Common) -> Result<(), String> {
    // Reserve the port before replacing the CLI in a running helper's cache.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", options.port))
        .await
        .map_err(|e| {
            format!(
                "could not listen on 127.0.0.1:{}: {e} (is another ferrocoded running?)",
                options.port
            )
        })?;
    let app = prepare_app(options, common)?;
    let ipc_listener = ipc::bind(&app.socket_path)?;
    crate::logging::forward_to(app.out.clone());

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
    #[cfg(unix)]
    log::info!(
        "repositories are mounted under {}",
        app.mount_root.display()
    );
    log::info!(
        "working directories are kept under {}",
        app.data_dir.display()
    );
    if app.standard_folders || std::env::var_os("FERROCODE_STANDARD_FOLDERS").is_some() {
        log::info!("repositories are opened as plain Git working directories (--standard-folders)");
    }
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
    let (stop, stopping) = tokio::sync::oneshot::channel();
    app.access.control(stop);
    eprintln!("Open Terminal in the editor and request a code on port {}. Only enter a code if the origin and request match. Type revoke <id> or revoke all to disconnect browsers.", app.port);
    let router = routes(app.clone());
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    let shutdown = async move {
        tokio::select! {
            Ok(()) = stopping => log::info!("companion requested shutdown"),
            // The Windows desktop companion starts a console-less sidecar.
            // Failing to register a console handler is not a shutdown signal.
            Ok(()) = tokio::signal::ctrl_c() => log::info!("Ctrl+C received"),
            _ = async {
                #[cfg(unix)]
                terminate.recv().await;
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => log::info!("asked to terminate"),
        }
    };
    let served = tokio::select! {
        result = axum::serve(listener, router) => result.map_err(|e| format!("the server stopped: {e}")),
        () = shutdown => Ok(()),
    };

    let _switching = app.switching.lock().await;
    let keys: Vec<String> = app.sessions.read().unwrap().keys().cloned().collect();
    for key in keys {
        close_session(&app, &key, "the helper is stopping", false).await;
    }
    ipc_task.abort();
    #[cfg(unix)]
    let _ = std::fs::remove_file(&app.socket_path);
    log::info!("stopped");
    served
}

// ---- requests from programs in the terminal -------------------------------------

async fn handle_ipc(app: &Arc<App>, request: Request) -> IpcResponse {
    // Which repository the asking terminal works on; one is mounted per
    // repository, so this is how the request finds the right one.
    let repo = match &request {
        Request::Credential { repo, .. } => repo.clone(),
        Request::Store { repo, .. } => repo.clone(),
    };
    let Some(session) = app.session_for(repo.as_deref()) else {
        return IpcResponse::error("no repository is open");
    };
    match request {
        Request::Credential { protocol, host, .. } => {
            let repo_url = session.workspace.git_url();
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
        Request::Store { staged, name, .. } => {
            let workspace = &session.workspace;
            let head = workspace.head();
            let origin = Origin {
                repo: format!("{}/{}", workspace.owner(), workspace.repo()),
                branch: head
                    .branch
                    .unwrap_or_else(|| workspace.branch().to_string()),
                modified: workspace.is_dirty().await,
                commit: head.sha,
            };
            match app.artifacts.register(&staged, &name, origin) {
                Ok(artifact) => {
                    let _ = session.out.send(ServerMsg::Artifacts {
                        items: app.artifacts.list_for(&session.key),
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

/// Unmounts the repository named by `key`, if it is mounted. The caller
/// holds `switching`.
async fn close_session(app: &Arc<App>, key: &str, reason: &str, already_unmounted: bool) {
    let Some(session) = app.sessions.write().unwrap().remove(key) else {
        return;
    };
    for task in &session.tasks {
        task.abort();
    }
    let outputs = {
        let _opening = session.shells.opening.lock().await;
        session.shells.end_all()
    };
    let _ = session.out.send(ServerMsg::Closed {
        reason: reason.to_string(),
    });
    let drain = async {
        for output in outputs {
            output.wait_for_end().await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(5), drain)
        .await
        .is_err()
    {
        log::warn!("timed out waiting for shells to leave {key}");
    }
    session.syncer.save();
    session.workspace.close(already_unmounted).await;
}

/// What opening a repository led to.
enum OpenOutcome {
    Session(Arc<Session>),
    /// The repository is mounted on another branch; the editor is asked
    /// whether to switch the folder, and re-sends its open with force.
    BranchInUse {
        branch: String,
        folder: String,
    },
}

/// The command running in a session's shell, if one is.
fn session_command(session: &Session) -> Option<String> {
    session.shells.running_command()
}

/// The command running in a folder's shell, if one is.
fn shell_command(term: &SharedTerm) -> Option<String> {
    term.terminal.get().and_then(|shell| {
        shell
            .running_command()
            .or_else(|| cfg!(windows).then(|| "an unverified foreground task".into()))
    })
}

/// Unmounts folders nobody is looking at: no editor attached to the
/// repository, and no command running in its shell, for `idle`.
/// (Spawned separately from the session's own tasks: closing the session
/// aborts those, and this is the one doing the closing.)
fn reap_idle_folders(app: Arc<App>, session: Arc<Session>, idle: Duration) {
    tokio::spawn(async move {
        let mut idle_since = None;
        loop {
            tokio::time::sleep(IDLE_CHECK.min(idle)).await;
            // An editor may have re-attached, or the repository closed
            // another way: nothing to watch any more.
            let mounted = app
                .session(&session.key)
                .is_some_and(|current| Arc::ptr_eq(&current, &session));
            if !mounted {
                return;
            }
            let busy =
                session.editors.load(Ordering::SeqCst) > 0 || session_command(&session).is_some();
            if busy {
                idle_since = None;
                continue;
            }
            let since = *idle_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= idle {
                log::info!(
                    "{} has had no editor and no running command for {} minute(s); unmounting it",
                    session.key,
                    idle.as_secs() / 60,
                );
                let _switching = app.switching.lock().await;
                let still = app
                    .session(&session.key)
                    .is_some_and(|current| Arc::ptr_eq(&current, &session));
                if still
                    && (session.editors.load(Ordering::SeqCst) > 0
                        || session_command(&session).is_some())
                {
                    idle_since = None;
                    continue;
                }
                if still {
                    close_session(
                        &app,
                        &session.key,
                        "idle: no editor and no running command",
                        false,
                    )
                    .await;
                }
                return;
            }
        }
    });
}

/// The caller holds the switch lock until the editor is counted on the mount.
async fn open_session(
    app: &Arc<App>,
    request: OpenRequest,
    force: bool,
) -> Result<OpenOutcome, String> {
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
    if !plain
        || request.git_url.contains(char::is_whitespace)
        || request.git_url.contains(['\\', '?', '#'])
        || request.git_url.split_once("://").is_none_or(|(_, rest)| {
            rest.split('/')
                .next()
                .is_none_or(|host| host == "." || host == ".." || host.contains('@'))
        })
        || (option_env!("FERROCODE_EDITOR_ORIGIN").is_some()
            && !request.git_url.starts_with("https://"))
    {
        return Err(format!(
            "\"{}\" is not a repository address this helper will use",
            request.git_url
        ));
    }

    let key = format!("{}/{}", request.owner, request.repo);
    if let Some(session) = app.session(&key) {
        let workspace = &session.workspace;
        if workspace.git_url() != request.git_url || workspace.api_base() != request.api_base {
            return Err(format!(
                "{key} is already mounted from a different Git remote. Close that mount first."
            ));
        }
        let same_branch = workspace.branch() == request.branch.as_str();
        let same_token = workspace.token() == request.github_token.as_deref();
        if same_branch && same_token {
            log::info!(
                "an editor attached to {key} on {}, which is already mounted",
                request.branch
            );
            if let Some(identity) = &request.identity {
                if let Err(error) = workspace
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
            return Ok(OpenOutcome::Session(session));
        }
        if same_branch && !same_token {
            // A second browser must neither inherit different credentials
            // nor silently kill another editor's shells by replacing them.
            if session.editors.load(Ordering::SeqCst) > 0 || session_command(&session).is_some() {
                return Err(format!("{key} is mounted with different GitHub credentials. Use the same credentials in both browsers or close the original mount first."));
            }
            close_session(app, &key, "the GitHub token changed", false).await;
        } else if !force {
            // The folder is this repository on another branch; whoever is
            // looking at it is asked before it is switched.
            return Ok(OpenOutcome::BranchInUse {
                branch: workspace.branch().to_string(),
                folder: workspace.folder().display().to_string(),
            });
        } else {
            close_session(
                app,
                &key,
                &format!("an editor switched the folder to {}", request.branch),
                false,
            )
            .await;
        }
    }

    let (workspace, feeds) = open_backend(
        app,
        OpenParams {
            owner: request.owner.clone(),
            repo: request.repo.clone(),
            git_url: request.git_url,
            api_base: request.api_base,
            token: request.github_token,
            branch: Some(request.branch),
            head_sha: Some(request.head_sha),
            items: Some(tree_items(request.tree)),
            cache_dir: app.cache_dir.clone(),
            // One folder per repository, under its owner's name.
            folder: app.mount_root.join(&request.owner).join(&request.repo),
            read_ahead: app.common.read_ahead(),
            attr_cache_secs: app.common.attr_cache_secs,
            prefetch: app.common.prefetch,
            identity: request
                .identity
                .map(|identity| (identity.name, identity.email)),
            data_dir: app.data_dir.clone(),
        },
    )
    .await?;
    if let Err(error) = workspace.set_credential_helper(&app.exe).await {
        log::warn!("git in the folder will not be able to use the GitHub token: {error}");
    }
    // What concerns this repository goes to the editors attached to it,
    // and to nobody working on another one.
    let (session_out, _) = broadcast::channel(1024);
    let syncer = Syncer::new(Arc::clone(&workspace), session_out.clone());
    let Feeds {
        changes,
        mut mount_signals,
    } = feeds;

    let mut tasks = vec![tokio::spawn(Arc::clone(&syncer).run(changes))];
    // Notice commits, pulls, pushes and branch switches made in the terminal.
    let (watched, out) = (Arc::clone(&workspace), session_out.clone());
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
    let watched_key = key.clone();
    tokio::spawn(async move {
        Feeds::unmounted_outside(&mut mount_signals).await;
        let _switching = watcher_app.switching.lock().await;
        let still_mounted = watcher_app
            .session(&watched_key)
            .is_some_and(|session| Arc::ptr_eq(&session.workspace, &watched));
        if still_mounted {
            log::warn!(
                "{} was unmounted from outside the helper",
                watched.folder().display()
            );
            close_session(&watcher_app, &watched_key, "the folder was unmounted", true).await;
        }
    });

    let session = Arc::new(Session {
        key: key.clone(),
        workspace,
        syncer,
        tasks,
        reading: watch::channel(None).0,
        shells: Shells::new(session_out.clone()),
        out: session_out,
        editors: AtomicUsize::new(0),
        search: AtomicU64::new(0),
    });
    app.sessions
        .write()
        .unwrap()
        .insert(key, Arc::clone(&session));
    reap_idle_folders(Arc::clone(app), Arc::clone(&session), app.idle_unmount);
    Ok(OpenOutcome::Session(session))
}

// ---- HTTP -------------------------------------------------------------------------

fn check<'a>(app: &App, headers: &'a HeaderMap) -> Result<&'a str, StatusCode> {
    if headers.get_all(header::HOST).iter().count() != 1
        || headers.get_all(header::ORIGIN).iter().count() != 1
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let host = headers[header::HOST]
        .to_str()
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let origin = headers[header::ORIGIN]
        .to_str()
        .map_err(|_| StatusCode::FORBIDDEN)?;
    if host != format!("127.0.0.1:{}", app.port) && host != format!("localhost:{}", app.port)
        || !app.pages.iter().any(|p| p.origin == origin)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(origin)
}

async fn pair_handler(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Ok(origin) = check(&app, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let origin = origin.to_owned();
    upgrade
        .max_message_size(2048)
        .max_frame_size(2048)
        .on_upgrade(move |ws| async move {
            let Ok(_slot) = app.access.slots.try_acquire() else {
                return;
            };
            app.access.handshake(ws, origin).await;
        })
}

async fn preflight(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let Ok(origin) = check(&app, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    (
        StatusCode::NO_CONTENT,
        [
            ("access-control-allow-origin", origin),
            ("access-control-allow-methods", "GET"),
            ("access-control-allow-headers", "Authorization"),
            ("access-control-allow-private-network", "true"),
            ("vary", "Origin"),
        ],
    )
        .into_response()
}

async fn download(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    let Ok(origin) = check(&app, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("");
    let Some(mut lease) = app.access.take(origin, &format!("download/{id}"), token) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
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
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::VARY, "Origin")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from_stream(
            tokio_util::io::ReaderStream::new(file).take_until(async move {
                let _ = lease.changed().await;
            }),
        ))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn ws_handler(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Ok(origin) = check(&app, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(protocol) = headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|h| h.to_str().ok())
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(ticket) = protocol.strip_prefix("ferrocode.") else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(lease) = app.access.take(origin, "ws", ticket) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    upgrade
        .protocols([protocol.to_owned()])
        .max_message_size(256 * 1024 * 1024)
        .max_frame_size(256 * 1024 * 1024)
        .on_upgrade(move |socket| connection(app, socket, lease))
}

// ---- one editor -------------------------------------------------------------------

/// Passes what concerns one repository on to one editor, for as long as
/// the editor is attached to it.
async fn feed(mut receiver: broadcast::Receiver<ServerMsg>, to: mpsc::UnboundedSender<ServerMsg>) {
    loop {
        match receiver.recv().await {
            Ok(message) => {
                if to.send(message).is_err() {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(missed)) => {
                log::warn!("an editor is not keeping up; {missed} message(s) to it were dropped");
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

struct Connection {
    app: Arc<App>,
    /// To this editor only.
    direct: mpsc::UnboundedSender<ServerMsg>,
    /// For terminal output, which waits its turn here instead of piling up.
    term_out: mpsc::Sender<ServerMsg>,
    /// Only the selected shell is streamed. The others run in their folder.
    showing: Option<Showing>,
    /// The repository this editor works on. Others may be mounted for other
    /// editors. (Holding the session itself keeps its count of editors
    /// right: this editor is one of them until it lets go.)
    attached: Option<Arc<Session>>,
    /// Forwards what concerns the attached repository to this editor.
    session_feed: Option<JoinHandle<()>>,
}

async fn connection(app: Arc<App>, socket: WebSocket, mut lease: crate::pairing::Lease) {
    let mut writing = lease.clone();
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    log::info!("editor {number} connected");
    let (mut sink, mut stream) = socket.split();
    // Keep listening while Git is waiting on a network fetch. Cancelling
    // setup, revocation and navigating away all drop this connection's guard.
    let (guard, client) = watch::channel(());
    let (incoming, mut frames) = mpsc::channel(2);
    let mut reading = lease.clone();
    let reader = tokio::spawn(async move {
        loop {
            let frame = tokio::select! {
                _=reading.changed()=>break,
                frame=stream.next()=>frame,
            };
            match frame {
                Some(Ok(Message::Text(text))) => {
                    if incoming.send(text).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            }
        }
        drop(guard);
    });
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
    let mut writer = tokio::spawn(async move {
        loop {
            let message = tokio::select! {
                biased;
                _ = writing.changed() => {
                    // Tell an online browser why it lost access. Offline clients
                    // still learn of revocation when they next request a ticket.
                    let _ = sink.send(Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: 4001,
                        reason: "revoked".into(),
                    }))).await;
                    break;
                }
                message = direct_rx.recv() => match message {
                    Some(message) => {
                        // The attached repository's messages arrive this way;
                        // its folder going away ends the terminal with it.
                        if matches!(message, ServerMsg::Closed { .. }) {
                            let _ = closed_tx.send(());
                        }
                        message
                    }
                    None => break,
                },
                message = everyone.recv() => match message {
                    Ok(message) => message,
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
        showing: None,
        attached: None,
        session_feed: None,
    };
    loop {
        tokio::select! {
            biased;
            _=lease.changed()=>break,
            frame = frames.recv() => match frame {
                Some(text) => match serde_json::from_str::<ClientMsg>(&text) {
                    Ok(message @ ClientMsg::Open {..}) => standard::OPEN_CLIENT.scope(client.clone(),connection.handle(message)).await,
                    Ok(message) => connection.handle(message).await,
                    Err(error) => {
                        log::warn!("editor {number} sent something unreadable: {error}");
                        connection.fail("understanding a message", error.to_string());
                    }
                },
                None => break,
            },
            Some(()) = closed_rx.recv() => {
                // A queued close from a previous mount cannot detach a new one.
                if connection.attached_session().is_none() {
                    if let Some(showing) = connection.showing.take() {
                        showing.finish();
                    }
                    connection.detach();
                }
            }
        }
    }
    log::info!("editor {number} disconnected");
    if let Some(session) = connection.attached_session() {
        session.syncer.save();
    }
    connection.detach();
    drop(connection);
    reader.abort();
    // Give only the revoked connection a bounded chance to flush the close
    // frame, after detaching it from all shell and repository events.
    if lease.has_changed().is_ok()
        || tokio::time::timeout(Duration::from_secs(1), &mut writer).await.is_err()
    {
        writer.abort();
    }
}

impl Connection {
    fn fail(&self, what: impl Into<String>, error: impl Into<String>) {
        let _ = self.direct.send(ServerMsg::Failed {
            what: what.into(),
            error: error.into(),
        });
    }

    /// The repository this editor works on, if it is still the one mounted.
    fn attached_session(&self) -> Option<Arc<Session>> {
        let held = self.attached.as_ref()?;
        let mounted = self.app.session(&held.key)?;
        // It may have been closed, and another session mounted for the same
        // repository; this editor works on the one it attached to.
        (Arc::ptr_eq(&mounted, held)).then(|| mounted)
    }

    /// Follows `session`: what concerns its repository reaches this editor,
    /// and nobody else's does.
    fn attach(&mut self, session: &Arc<Session>) {
        // A refreshed identity on the same mount must not lose its streams.
        if self
            .attached
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, session))
        {
            return;
        }
        self.detach();
        session.editors.fetch_add(1, Ordering::SeqCst);
        self.attached = Some(Arc::clone(session));
        // What this repository has built reaches this editor as it arrives —
        // and only what this repository built.
        let _ = self.direct.send(ServerMsg::Artifacts {
            items: self.app.artifacts.list_for(&session.key),
        });
        let receiver = session.out.subscribe();
        let _ = self.direct.send(session.shells.snapshot());
        let direct = self.direct.clone();
        self.session_feed = Some(tokio::spawn(feed(receiver, direct)));
    }

    /// Stops following the repository this editor was attached to (which
    /// stays mounted for whoever else works on it).
    fn detach(&mut self) {
        // Cancel the output followers and invalidate every old input/resize/
        // close handle. The PTYs stay with their original repository.
        self.showing = None;
        if let Some(feed) = self.session_feed.take() {
            feed.abort();
        }
        if let Some(session) = self.attached.take() {
            session.editors.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// The mounted repository, if this editor is the one working on it.
    fn session(&self, what: &str) -> Option<Arc<Session>> {
        let session = self.attached_session();
        if session.is_none() {
            self.fail(what, "no repository is open in the helper");
        }
        session
    }

    /// Deletes a stored build — but only one of the repository this editor
    /// has open; another repository's builds are not this editor's to
    /// delete (they are not even listed for them).
    async fn delete_artifact(&mut self, id: String) {
        let Some(session) = self.session("deleting a build") else {
            return;
        };
        let theirs = self
            .app
            .artifacts
            .find(&id)
            .is_some_and(|(artifact, _)| artifact.repo == session.key);
        if !theirs {
            self.fail("deleting the build", "no such build");
        } else if let Err(error) = self.app.artifacts.delete(&id) {
            self.fail("deleting the build", error);
        } else {
            let _ = session.out.send(ServerMsg::Artifacts {
                items: self.app.artifacts.list_for(&session.key),
            });
        }
    }

    /// Publishes a stored build to a GitHub release of the repository it
    /// was built from — again, only if that is the repository this editor
    /// has open.
    async fn publish_artifact(&mut self, id: String) {
        let Some(session) = self.session("publishing a build") else {
            return;
        };
        let Some((artifact, path)) = self.app.artifacts.find(&id) else {
            self.fail("publishing the build", "no such build");
            return;
        };
        if artifact.repo != session.key {
            self.fail("publishing the build", "no such build");
            return;
        }
        // Another browser may have opened a different repository since
        // this one. Only use the credentials of this mount.
        let Some(token) = session.workspace.token().map(str::to_owned) else {
            self.fail(
                "publishing the build",
                "the editor has not given a GitHub token",
            );
            return;
        };
        let (app, direct, session) = (Arc::clone(&self.app), self.direct.clone(), session);
        tokio::spawn(async move {
            match artifacts::publish(session.workspace.api_base(), &token, &artifact, &path).await {
                Ok(url) => {
                    app.artifacts.set_published(&artifact.id, &url);
                    let _ = session.out.send(ServerMsg::ArtifactPublished {
                        id: artifact.id.clone(),
                        url,
                    });
                    let _ = session.out.send(ServerMsg::Artifacts {
                        items: app.artifacts.list_for(&session.key),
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

    /// The shell behind this editor's terminal `id`.
    fn shell(&self, id: u32) -> Option<&Terminal> {
        let view = self.showing.as_ref()?;
        if view.id != id || !view.term.available() {
            return None;
        }
        view.term.terminal.get()
    }

    /// Switch only this editor's view. Other editors keep their selections.
    async fn open_terminal(&mut self, id: u32, target: TermTarget, cols: u16, rows: u16) {
        if self.showing.as_ref().is_some_and(|view| view.id == id) {
            return;
        }
        self.showing = None;
        let Some(session) = self.session("opening a terminal") else {
            let _ = self.direct.send(ServerMsg::TermExit { id, code: None });
            return;
        };
        let _opening = session.shells.opening.lock().await;
        if self.attached_session().is_none() {
            let _ = self.direct.send(ServerMsg::TermExit { id, code: None });
            return;
        }
        let (term, starting) = match session.shells.select(target) {
            Ok(selected) => selected,
            Err(error) => {
                self.fail("joining a terminal", error);
                let _ = self.direct.send(session.shells.snapshot());
                let _ = self.direct.send(ServerMsg::TermExit { id, code: None });
                return;
            }
        };
        if starting {
            if let Err(error) = self.start_shell(&session, &term, cols, rows).await {
                log::error!("shell {}: {error}", term.number);
                self.fail("opening a terminal", error);
                term.end();
                let _ = self.direct.send(ServerMsg::TermExit { id, code: None });
                return;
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
        self.showing = Some(Showing::follow(id, term, self.term_out.clone()));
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
        let target_dir = if workspace.builds_stay_in_folder() {
            // A plain working directory builds in place, where the
            // repository's ignore rules already cover it.
            workspace.folder().join("target")
        } else {
            let dir = app
                .cache_dir
                .join("targets")
                .join(workspace.owner())
                .join(workspace.repo());
            let _ = std::fs::create_dir_all(&dir);
            dir
        };
        let _ = std::fs::create_dir_all(app.artifacts.staging_dir());
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(app.bin_dir.clone()).chain(std::env::split_paths(&inherited)),
        )
        .unwrap_or(inherited)
        .to_string_lossy()
        .into_owned();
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
                format!("{}/{}", workspace.owner(), workspace.repo()),
            ),
        ]);
        let banner = format!(
            "\x1b[2m{}/{} on {} · {} · git here ignores ~/.gitconfig\r\n\
             cargo builds into {}\r\n\
             keep a built file with: ferro store <file>\x1b[0m\r\n",
            workspace.owner(),
            workspace.repo(),
            workspace.branch(),
            workspace.banner_line(),
            target_dir.display()
        );
        term.output.push(banner.as_bytes());
        self.warn_if_unreadable(session, term).await;

        // Off the async threads: starting the shell in the folder waits for
        // the folder, which those threads serve.
        let (number, folder, output) = (
            term.number,
            workspace.folder().to_path_buf(),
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
            Err(error) => Err(error),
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
            let folder = session.workspace.folder().to_path_buf();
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
                .session(&session.key)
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
        let notice = access::refusal(
            self.app.started_from.as_deref(),
            &session.workspace.folder(),
        )
        .terminal;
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
            ClientMsg::Search {
                id,
                query,
                case_sensitive,
                whole_word,
            } => {
                let Some(session) = self.session("searching the folder") else {
                    return;
                };
                let (owner, repo) = (
                    session.workspace.owner().to_string(),
                    session.workspace.repo().to_string(),
                );
                log::info!(
                    "searching {owner}/{repo}'s folder for {query:?} \
                     (case {}, whole word {})",
                    if case_sensitive {
                        "sensitive"
                    } else {
                        "insensitive"
                    },
                    if whole_word { "yes" } else { "no" }
                );
                session.search.store(id, Ordering::Relaxed);
                tokio::spawn(async move {
                    run_search(session, id, query, case_sensitive, whole_word).await;
                });
            }
            ClientMsg::SearchCancel {} => {
                if let Some(session) = self.session("stopping a search") {
                    session.search.store(0, Ordering::Relaxed);
                }
            }
            ClientMsg::Preview {
                owner,
                repo,
                git_url,
            } => {
                if !safe_name(&owner) || !safe_name(&repo) {
                    self.fail("opening the repository", "Invalid repository name");
                    return;
                }
                let standard =
                    crate::backend::workspace_dir(&self.app.data_dir, &git_url, &owner, &repo);
                let folder = if cfg!(target_os = "macos")
                    && !self.app.standard_folders
                    && std::env::var_os("FERROCODE_STANDARD_FOLDERS").is_none()
                {
                    format!(
                        "{} (on demand) or {} (full checkout)",
                        self.app.mount_root.join(&owner).join(&repo).display(),
                        standard.display()
                    )
                } else {
                    standard.display().to_string()
                };
                let _ = self.direct.send(ServerMsg::Destination { git_url, folder });
            }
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
                force,
            } => {
                log::info!(
                    "an editor asked for {owner}/{repo} on {branch} at {} ({} files, {} uncommitted change(s), {}{})",
                    short(&head_sha),
                    tree.len(),
                    changes.len(),
                    match &github_token {
                        Some(token) => format!("with a token of {} characters", token.len()),
                        None => "without a token".to_string(),
                    },
                    if force { ", switching whatever branch is mounted" } else { "" }
                );
                let (reply_to, reply_repo) = (owner.clone(), repo.clone());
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
                let app = Arc::clone(&self.app);
                let switching = app.switching.lock().await;
                if standard::check_client().is_err() {
                    return;
                }
                if self.attached_session().is_some_and(|s| {
                    s.workspace.owner() == request.owner
                        && s.workspace.repo() == request.repo
                        && s.workspace.token() != request.github_token.as_deref()
                }) {
                    // This editor can replace its own credentials. Detach
                    // before checking for other editors using the old ones.
                    self.detach();
                    let _ = self.direct.send(ServerMsg::Closed {
                        reason: "GitHub credentials changed".into(),
                    });
                }
                match open_session(&app, request, force).await {
                    Ok(OpenOutcome::Session(session)) => {
                        if standard::check_client().is_err() {
                            return;
                        }
                        self.attach(&session);
                        drop(switching);
                        let workspace = &session.workspace;
                        let head = workspace.head();
                        let _ = self.direct.send(ServerMsg::Opened {
                            folder: workspace.folder().display().to_string(),
                            branch: workspace.branch().to_string(),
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
                    Ok(OpenOutcome::BranchInUse { branch, folder }) => {
                        // The folder is this repository on another branch;
                        // whoever is looking at it is asked before it moves.
                        log::info!(
                            "{reply_to}/{reply_repo} is mounted on {branch} in {folder}; \
                             asking the editor whether to switch it"
                        );
                        self.detach();
                        let _ = self.direct.send(ServerMsg::BranchInUse {
                            owner: reply_to,
                            repo: reply_repo,
                            branch,
                            folder,
                        });
                    }
                    Err(error) => {
                        log::error!("could not open the repository: {error}");
                        self.detach();
                        self.fail("opening the repository", error);
                    }
                }
            }
            ClientMsg::Close { force } => {
                let app = Arc::clone(&self.app);
                let _switching = app.switching.lock().await;
                if let Some(session) = self.attached_session() {
                    // Closing this page must not unmount another browser's folder.
                    if session.editors.load(Ordering::SeqCst) > 1 {
                        self.detach();
                        let _ = self.direct.send(ServerMsg::Closed {
                            reason: "detached from a shared folder".into(),
                        });
                        return;
                    }
                    // A command running in the folder's shell is only ended
                    // when whoever is looking says to.
                    if !force {
                        if let Some(command) = session_command(&session) {
                            let (owner, repo) = (
                                session.workspace.owner().to_string(),
                                session.workspace.repo().to_string(),
                            );
                            log::info!(
                                "\"{command}\" is running in {owner}/{repo}'s shell; \
                                 asking the editor whether to end it"
                            );
                            let _ = self.direct.send(ServerMsg::FolderBusy {
                                owner,
                                repo,
                                command,
                            });
                            return;
                        }
                    }
                    let key = session.key.clone();
                    close_session(&self.app, &key, "closed from the editor", false).await;
                }
            }
            ClientMsg::Edit { path, content } => {
                let Some(session) = self.session("saving a change to the folder") else {
                    return;
                };
                let bytes = content.as_ref().map(String::as_bytes);
                match session.workspace.edit(&path, bytes).await {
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
                match session.workspace.revert(&path).await {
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
            ClientMsg::TermOpen {
                id,
                target,
                cols,
                rows,
            } => self.open_terminal(id, target, cols, rows).await,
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
            ClientMsg::TermClose { id, force } => {
                // A command running in the shell is only ended when whoever
                // is looking says to; the editor asks and closes again.
                if !force {
                    let busy = self.shell(id).and_then(|shell| {
                        shell.running_command().or_else(|| {
                            cfg!(windows).then(|| "an unverified foreground task".into())
                        })
                    });
                    if let Some(command) = busy {
                        log::info!(
                            "\"{command}\" is running in terminal {id}; \
                             asking the editor whether to end it"
                        );
                        let _ = self.direct.send(ServerMsg::TermBusy { id, command });
                        return;
                    }
                }
                if let Some(showing) = self.showing.take_if(|s| s.id == id) {
                    // Deliver TermExit even to the requester. Until then the
                    // page keeps its view, including on a cancelled busy prompt.
                    showing.term.end();
                    showing.finish();
                }
            }
            ClientMsg::ArtifactsList => {
                // Each editor is told about the builds of the repository it
                // has open — and about nothing else. With no repository
                // open (the ask at pairing time) there is nothing yet.
                let items = self
                    .attached_session()
                    .map(|session| self.app.artifacts.list_for(&session.key))
                    .unwrap_or_default();
                let _ = self.direct.send(ServerMsg::Artifacts { items });
            }
            ClientMsg::ArtifactDelete { id } => self.delete_artifact(id).await,
            ClientMsg::ArtifactPublish { id } => self.publish_artifact(id).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_live_list_is_shared_but_only_within_a_mount() {
        let (out, mut first) = broadcast::channel(16);
        let mut second = out.subscribe();
        let shells = Shells::new(out);
        let other = Shells::new(broadcast::channel(16).0);
        let (a, started) = shells.select(TermTarget::First).unwrap();
        assert!(started);
        let (joined, started) = shells.select(TermTarget::First).unwrap();
        assert!(!started && Arc::ptr_eq(&a, &joined));
        let (b, started) = shells.select(TermTarget::New).unwrap();
        assert!(started && b.number != a.number);
        assert!(other.select(TermTarget::Join(a.number)).is_err());
        assert_eq!(other.snapshot(), ServerMsg::Terminals { shells: vec![] });
        for rx in [&mut first, &mut second] {
            assert_eq!(
                rx.try_recv().unwrap(),
                ServerMsg::Terminals {
                    shells: vec![a.number]
                }
            );
            assert_eq!(
                rx.try_recv().unwrap(),
                ServerMsg::Terminals {
                    shells: vec![a.number, b.number]
                }
            );
        }
        // An unselected shell exits naturally, without a front-end follower.
        b.output.end(Some(0));
        assert!(shells.select(TermTarget::Join(b.number)).is_err());
        for rx in [&mut first, &mut second] {
            let update = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                update,
                ServerMsg::Terminals {
                    shells: vec![a.number]
                }
            );
        }
        shells.end_all();
        assert!(a.output.has_ended());
    }

    #[tokio::test]
    async fn switching_streams_keeps_the_other_browser_attached_and_kill_reaches_both() {
        let (tx, mut page) = mpsc::channel(8);
        let (tx2, mut other) = mpsc::channel(8);
        let first = Shells::new(broadcast::channel(16).0);
        let second = Shells::new(broadcast::channel(16).0);
        let (a, _) = first.select(TermTarget::First).unwrap();
        let (b, _) = second.select(TermTarget::First).unwrap();
        let output = |id, bytes: &[u8]| ServerMsg::TermOutput {
            id,
            data: base64(bytes),
        };
        async fn read(rx: &mut mpsc::Receiver<ServerMsg>) -> ServerMsg {
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap()
        }

        let original = Showing::follow(1, a.clone(), tx.clone());
        let joined = Showing::follow(1, a.clone(), tx2);
        a.output.push(b"original");
        let attached = |id, shell| ServerMsg::TermAttached { id, shell };
        assert_eq!(read(&mut page).await, attached(1, a.number));
        assert_eq!(read(&mut other).await, attached(1, a.number));
        assert_eq!(read(&mut page).await, output(1, b"original"));
        assert_eq!(read(&mut other).await, output(1, b"original"));

        drop(original);
        let switched = Showing::follow(2, b.clone(), tx.clone());
        a.output.push(b" still here");
        b.output.push(b"new folder");
        assert_eq!(read(&mut page).await, attached(2, b.number));
        assert_eq!(read(&mut other).await, output(1, b" still here"));
        assert_eq!(read(&mut page).await, output(2, b"new folder"));

        drop(switched);
        let returned = Showing::follow(3, a.clone(), tx);
        assert_eq!(read(&mut page).await, attached(3, a.number));
        assert_eq!(read(&mut page).await, output(3, b"original still here"));
        returned.term.end();
        returned.finish();
        assert_eq!(
            read(&mut page).await,
            ServerMsg::TermExit { id: 3, code: None }
        );
        assert_eq!(
            read(&mut other).await,
            ServerMsg::TermExit { id: 1, code: None }
        );
        assert!(joined.term.output.has_ended());
        assert!(!b.output.has_ended());
        second.end_all();
    }

    #[tokio::test]
    async fn real_shells_keep_their_cwd_and_variables_across_view_switches() {
        use std::path::Path;
        fn start(shells: &Arc<Shells>, dir: &Path) -> Arc<SharedTerm> {
            std::fs::create_dir_all(dir).unwrap();
            let (term, _) = shells.select(TermTarget::New).unwrap();
            let shell = Terminal::spawn(
                term.number,
                dir,
                &[],
                &[],
                100,
                30,
                Arc::clone(&term.output),
            )
            .unwrap();
            assert!(term.terminal.set(shell).is_ok());
            term
        }
        async fn expect(reader: &mut Follower, marker: &str) {
            let mut screen = String::new();
            let received = tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    let step = reader.next().await;
                    screen.push_str(&String::from_utf8_lossy(&step.bytes));
                    if screen.contains(marker) {
                        return true;
                    }
                    if step.ended.is_some() {
                        return false;
                    }
                }
            })
            .await;
            assert!(
                matches!(received, Ok(true)),
                "missing {marker} in {screen:?}"
            );
        }
        let root = std::env::temp_dir().join(format!(
            "ferrocode-shells-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let orbity = Shells::new(broadcast::channel(16).0);
        let split = Shells::new(broadcast::channel(16).0);
        let a = start(&orbity, &root.join("orbity"));
        let b = start(&orbity, &root.join("orbity"));
        let (set, probe, again) = if cfg!(unix) {
            (
                "WHERE=first; echo result-$WHERE-${PWD##*/}\n",
                "echo result-${WHERE:-fresh}-${PWD##*/}\n",
                "echo again-$WHERE-${PWD##*/}\n",
            )
        } else if ferrocode_native::shell::Shell::pick()
            .unwrap()
            .name()
            .eq_ignore_ascii_case("cmd.exe")
        {
            (
                "set FERRO_TEST=first\rfor %i in (.) do @echo result-%FERRO_TEST%-%~nxi\r",
                "if not defined FERRO_TEST set FERRO_TEST=fresh\rfor %i in (.) do @echo result-%FERRO_TEST%-%~nxi\r",
                "for %i in (.) do @echo again-%FERRO_TEST%-%~nxi\r",
            )
        } else {
            (
                "$env:FERRO_TEST='first'; echo ('result-'+$env:FERRO_TEST+'-'+(Split-Path -Leaf $PWD))\r",
                "if (!$env:FERRO_TEST) {$env:FERRO_TEST='fresh'}; echo ('result-'+$env:FERRO_TEST+'-'+(Split-Path -Leaf $PWD))\r",
                "echo ('again-'+$env:FERRO_TEST+'-'+(Split-Path -Leaf $PWD))\r",
            )
        };
        let mut viewer = a.output.follow();
        a.terminal.get().unwrap().input(set.as_bytes());
        expect(&mut viewer, "result-first-orbity").await;
        drop(viewer);
        let mut b_reader = b.output.follow();
        b.terminal.get().unwrap().input(probe.as_bytes());
        expect(&mut b_reader, "result-fresh-orbity").await;
        let c = start(&split, &root.join("splitproxy"));
        let mut split_reader = c.output.follow();
        c.terminal.get().unwrap().input(probe.as_bytes());
        expect(&mut split_reader, "result-fresh-splitproxy").await;
        let (rejoined, fresh) = orbity.select(TermTarget::Join(a.number)).unwrap();
        assert!(!fresh);
        let mut second_browser = rejoined.output.follow();
        expect(&mut second_browser, "result-first-orbity").await;
        b.end();
        rejoined.terminal.get().unwrap().input(again.as_bytes());
        expect(&mut second_browser, "again-first-orbity").await;
        assert!(!c.output.has_ended());
        for output in orbity.end_all().into_iter().chain(split.end_all()) {
            tokio::time::timeout(Duration::from_secs(8), output.wait_for_end())
                .await
                .unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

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
    fn production_origins_cannot_be_wildcards() {
        assert!(parse_page("https://*.example.com").is_err());
    }
}
