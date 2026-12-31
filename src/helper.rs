//! The connection to the native helper (`ferrocoded serve`).
//!
//! The helper runs on the user's own machine and gives the editor what a
//! browser cannot: a real terminal, working in a folder that shows the open
//! repository. This module keeps the two in step:
//!
//! - when a repository is opened here, the helper is asked to mount it;
//! - every edit made here is written into the folder;
//! - every file a command changes in the folder is applied here;
//! - commits, pushes and pulls made on either side are followed by the other.
//!
//! The editor works without the helper; everything here is optional.

use std::cell::RefCell;
use std::time::Duration;

use ferrocode_core::git;
use ferrocode_core::protocol::{
    ClientMsg, FileChange, ServerMsg, TermTarget, TreeFile, PROTOCOL_VERSION,
};
use ferrocode_core::search::TextMatch;
use ferrocode_core::terminal_view::{CloseAction, TerminalView};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;

use crate::actions;
use crate::search::{FileMatches, MAX_MATCHES};
use crate::state::{AppState, FolderGit, HelperStatus, SearchStatus, ToastKind, Workspace};

#[wasm_bindgen(module = "/js/helper_bridge.js")]
extern "C" {
    fn saved_port() -> u16;
    fn forget_port(port: u16);
    fn launch_helper();
    fn submit_code(code: &str) -> bool;
    pub fn installers(element: &web_sys::HtmlElement, protocol: u32);
    #[wasm_bindgen(catch)]
    async fn download_build(id: &str, name: &str) -> Result<(), JsValue>;
    fn ws_connect(
        port: u16,
        protocol: u32,
        on_open: &Closure<dyn FnMut()>,
        on_message: &Closure<dyn FnMut(String)>,
        on_close: &Closure<dyn FnMut(bool, String)>,
    );
    fn ws_send(text: &str) -> bool;
    fn ws_close();
    #[wasm_bindgen(catch)]
    async fn term_load() -> Result<JsValue, JsValue>;
    fn term_open(
        id: u32,
        container: &web_sys::HtmlElement,
        on_data: &Closure<dyn FnMut(u32, String)>,
        on_resize: &Closure<dyn FnMut(u32, u16, u16)>,
    ) -> js_sys::Array;
    fn term_write(id: u32, base64: &str);
    fn term_print(id: u32, text: &str);
    fn term_focus(id: u32);
    fn term_close(id: u32);
    fn term_theme(json: &str) -> u32;
}

/// Shows the terminal on screen, and any opened later, in these colours
/// (the JSON of a `TerminalTheme`). Returns how many terminals changed.
pub fn set_terminal_theme(json: &str) -> u32 {
    term_theme(json)
}

const RETRY_SECS: [u64; 5] = [2, 4, 8, 15, 30];

#[derive(Default)]
struct Conn {
    port: Option<u16>,
    approved: std::collections::HashSet<String>,
    preview: Option<String>,
    /// The helper has greeted us on the current connection.
    welcomed: bool,
    /// Failed attempts since the last successful connection.
    attempts: usize,
    retry_scheduled: bool,
    /// What the helper was last asked to mount on this connection, so the
    /// same request is not sent twice.
    asked_for: Option<String>,
    /// Re-send the open with force: the folder is the same repository on
    /// another branch, and whoever is looking has said to switch it.
    force_next: bool,
    /// The open that was declined (BranchInUse answered no): not sent again
    /// until something about it changes.
    declined: Option<String>,
    /// One socket per workspace. A late event from the old folder must not
    /// affect the new view, even while its mount is still in flight.
    mount: Option<String>,
    next_term: u32,
}

/// Callbacks handed to JavaScript; they must stay alive as long as the page.
struct Callbacks {
    on_open: Closure<dyn FnMut()>,
    on_message: Closure<dyn FnMut(String)>,
    on_close: Closure<dyn FnMut(bool, String)>,
    on_data: Closure<dyn FnMut(u32, String)>,
    on_resize: Closure<dyn FnMut(u32, u16, u16)>,
}

thread_local! {
    static CONN: RefCell<Conn> = RefCell::new(Conn::default());
    static CALLBACKS: RefCell<Option<Callbacks>> = const { RefCell::new(None) };
}

fn send(message: &ClientMsg) -> bool {
    match serde_json::to_string(message) {
        Ok(json) => ws_send(&json),
        Err(error) => {
            log::error!("could not encode a message for the helper: {error}");
            false
        }
    }
}

/// True while the helper has (or is mounting) this editor's repository.
fn in_step(state: AppState) -> bool {
    state.helper.with_untracked(|status| {
        matches!(
            status,
            HelperStatus::Opening | HelperStatus::Attached { .. }
        )
    })
}

/// Asks the helper to search its local folder for the query, returning
/// true when it took the job (its results arrive as messages). False when
/// there is no helper with this repository mounted, in which case the
/// caller searches GitHub's copy itself.
pub fn search(state: AppState, id: u64) -> bool {
    // Only when the folder is truly there: a search sent while it is still
    // being mounted would never be answered.
    let mounted = state
        .helper
        .with_untracked(|status| matches!(status, HelperStatus::Attached { .. }));
    if !mounted {
        return false;
    }
    let query = state.search_query.get_untracked();
    let (case_sensitive, whole_word) = (
        state.search_case.get_untracked(),
        state.search_word.get_untracked(),
    );
    log::info!("the helper's copy of the repository is being searched");
    send(&ClientMsg::Search {
        id,
        query,
        case_sensitive,
        whole_word,
    })
}

/// Stops the search the helper is running, if there is one.
pub fn search_cancel() {
    send(&ClientMsg::SearchCancel {});
}

// ---- connecting ---------------------------------------------------------------

/// Called once when the app starts.
pub fn start(state: AppState) {
    CALLBACKS.with(|callbacks| {
        *callbacks.borrow_mut() = Some(Callbacks {
            on_open: Closure::new(move || {
                log::debug!("connected to the helper; waiting for its greeting");
            }),
            on_message: Closure::new(move |text: String| on_message(state, &text)),
            on_close: Closure::new(move |was_open: bool, reason: String| {
                on_close(state, was_open, &reason)
            }),
            on_data: Closure::new(move |id: u32, data: String| on_terminal_input(state, id, data)),
            on_resize: Closure::new(move |id: u32, cols: u16, rows: u16| {
                if state.terminal.get_untracked().id() == Some(id) && in_step(state) {
                    send(&ClientMsg::TermResize { id, cols, rows });
                }
            }),
        });
    });

    let port = saved_port();
    if port != 0 {
        CONN.with(|conn| conn.borrow_mut().port = Some(port));
        connect(state);
    }

    // Keep the helper on the repository that is open here.
    let opened = Memo::new(move |_| state.workspace.with(|ws| ws.as_ref().map(mount_key)));
    Effect::new(move |_| {
        let id = opened.get();
        if !CONN.with(|conn| conn.borrow().welcomed) {
            return;
        }
        match id {
            Some(_) => open_current(state),
            None => {
                if in_step(state) {
                    reset_view(state);
                    state.helper.set(HelperStatus::Connected);
                    log::info!("asking the helper to unmount the folder");
                    send(&ClientMsg::Close { force: false });
                }
            }
        }
    });
    // Who commits made in the terminal are attributed to can become known
    // after the repository was opened.
    Effect::new(move |_| {
        // Signing in from the open dialog can finish before the new
        // repository loads. Never apply that identity to the old mount.
        if !state.connect_open.get() && state.identity.with(Option::is_some) && in_step(state) {
            open_current(state);
        }
    });
}

fn reset_view(state: AppState) {
    change_view(state, TerminalView::Requested(TermTarget::First));
    state.shells.set(Vec::new());
    state.folder_git.set(None);
    state.artifacts.set(Vec::new());
}

fn connect(state: AppState) {
    ws_close();
    CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        conn.welcomed = false;
        conn.mount = None;
        conn.preview = None;
        conn.asked_for = None;
        conn.force_next = false;
        conn.declined = None;
    });
    reset_view(state);
    let Some(port) = CONN.with(|conn| conn.borrow().port) else {
        state.helper.set(HelperStatus::NotPaired);
        return;
    };
    state.helper.set(HelperStatus::Launching);
    CALLBACKS.with(|callbacks| {
        if let Some(callbacks) = callbacks.borrow().as_ref() {
            ws_connect(
                port,
                PROTOCOL_VERSION,
                &callbacks.on_open,
                &callbacks.on_message,
                &callbacks.on_close,
            );
        }
    });
}

pub fn initial_port() -> u16 {
    CONN.with(|conn| conn.borrow().port)
        .unwrap_or_else(|| match saved_port() {
            0 => 7717,
            port => port,
        })
}

pub fn start_setup(state: AppState, port: u16, launch: bool) {
    if launch {
        launch_helper();
    }
    CONN.with(|conn| conn.borrow_mut().port = Some(port.max(1)));
    reconnect(state);
}

pub fn pair(code: &str) -> Result<(), String> {
    submit_code(code.trim())
        .then_some(())
        .ok_or_else(|| "Enter the eight digits shown by Ferrocode Helper.".to_string())
}

pub fn unpair(state: AppState) {
    if let Some(port) = CONN.with(|conn| conn.borrow().port) {
        forget_port(port);
    }
    CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        conn.port = None;
        conn.approved.clear();
        conn.preview = None;
        conn.welcomed = false;
        conn.asked_for = None;
    });
    ws_close();
    reset_view(state);
    state.helper.set(HelperStatus::NotPaired);
    log::info!("forgot the helper pairing");
}

pub fn cancel_setup(state: AppState) {
    ws_close();
    CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        conn.welcomed = false;
        conn.asked_for = None;
        conn.preview = None;
        conn.approved.clear();
    });
    reset_view(state);
    state.helper.set(HelperStatus::SetupError(
        "Setup cancelled. A checkout already writing files may finish safely. Retry when ready."
            .into(),
    ));
}

/// Tries to reach the helper now instead of waiting for the next attempt.
pub fn reconnect(state: AppState) {
    CONN.with(|conn| conn.borrow_mut().attempts = 0);
    connect(state);
}

fn on_close(state: AppState, was_open: bool, reason: &str) {
    let (attempts, paired) = CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        conn.welcomed = false;
        conn.asked_for = None;
        conn.attempts += 1;
        (conn.attempts, conn.port.is_some())
    });
    reset_view(state);
    if !paired {
        state.helper.set(HelperStatus::NotPaired);
        return;
    }
    if reason != "offline" || attempts > RETRY_SECS.len() {
        let note=match reason {
            "version"=>"Incompatible helper. Update the editor and helper to matching versions.",
            "revoked"=>"This browser no longer has access. Choose Re-pair to request a new code.",
            "storage"=>"Could not save pairing. Allow browser storage and check the helper’s permissions.",
            "expired"|"invalid"=>"The code expired or was incorrect. Retry to get a new code.",
            "limited"=>"Too many approval requests. Wait one minute or remove unused paired browsers.",
            _=>"Cannot reach the helper. Open it manually, allow local network access and check that the versions match.",
        };
        state.helper.set(HelperStatus::SetupError(note.into()));
        return;
    }
    state.helper.set(HelperStatus::Offline);
    if was_open {
        log::warn!("the connection to the helper was lost ({reason}); reconnecting");
    } else if attempts == 1 {
        log::info!("the helper is not reachable. Retrying in the background.");
    } else {
        log::debug!("the helper is still not reachable (attempt {attempts})");
    }

    let already = CONN.with(|conn| std::mem::replace(&mut conn.borrow_mut().retry_scheduled, true));
    if already {
        return;
    }
    let delay = RETRY_SECS[(attempts - 1).min(RETRY_SECS.len() - 1)];
    set_timeout(
        move || {
            CONN.with(|conn| conn.borrow_mut().retry_scheduled = false);
            let offline = state
                .helper
                .with_untracked(|status| *status == HelperStatus::Offline);
            if offline {
                connect(state);
            }
        },
        Duration::from_secs(delay),
    );
}

// ---- keeping the folder on the editor's repository -------------------------------

fn git_url(workspace: &Workspace) -> String {
    let page = workspace.html_url.trim_end_matches('/');
    if page.is_empty() {
        format!(
            "https://github.com/{}/{}.git",
            workspace.owner, workspace.repo
        )
    } else {
        format!("{page}.git")
    }
}

fn tree_of(workspace: &Workspace) -> Vec<TreeFile> {
    workspace
        .base
        .iter()
        .map(|(path, entry)| TreeFile {
            path: path.clone(),
            mode: entry.mode.clone(),
            sha: entry.sha.clone(),
            size: entry.size,
        })
        .collect()
}

/// Keeps identical repository names from different hosts distinct.
fn mount_key(ws: &Workspace) -> String {
    format!("{} {}", ws.api_base, ws.id())
}

fn open_current(state: AppState) {
    let Some(workspace) = state.workspace.get_untracked() else {
        return;
    };
    let key = mount_key(&workspace);
    if CONN.with(|conn| conn.borrow().mount.as_ref().is_some_and(|old| old != &key)) {
        // Closing this socket detaches its followers, not the old shells.
        // The new socket's Welcome will open the latest workspace.
        connect(state);
        return;
    }
    CONN.with(|conn| conn.borrow_mut().mount = Some(key));
    let url = git_url(&workspace);
    if !CONN.with(|c| c.borrow().approved.contains(&url)) {
        let waiting =
            CONN.with(|c| c.borrow_mut().preview.replace(url.clone()) == Some(url.clone()));
        if !waiting {
            send(&ClientMsg::Preview {
                owner: workspace.owner.clone(),
                repo: workspace.repo.clone(),
                git_url: url,
            });
        }
        return;
    }
    let changes: Vec<FileChange> = state.working.with_untracked(|working| {
        working
            .iter()
            .map(|(path, file)| FileChange {
                path: path.clone(),
                content: file.content.clone(),
            })
            .collect()
    });
    let token = crate::storage::token();
    let identity = state.identity.get_untracked();
    // Several things can call for this at the same moment (the connection
    // coming up, the repository being restored, the account becoming known).
    let asking_for = format!(
        "{} {} token:{} as:{}",
        workspace.id(),
        workspace.api_base,
        token.is_some(),
        identity
            .as_ref()
            .map_or("", |identity| identity.email.as_str())
    );
    let repeated = CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        let repeated = conn.asked_for.as_deref() == Some(asking_for.as_str());
        conn.asked_for = Some(asking_for.clone());
        repeated
    });
    if repeated
        && (in_step(state)
            || CONN.with(|conn| conn.borrow().declined.as_deref() == Some(asking_for.as_str())))
    {
        return;
    }
    let force = CONN.with(|conn| std::mem::replace(&mut conn.borrow_mut().force_next, false));
    log::info!(
        "asking the helper for {} at {} ({} files, {} uncommitted change(s), {}){}",
        workspace.id(),
        git::short(&workspace.head_sha),
        workspace.base.len(),
        changes.len(),
        if token.is_some() {
            "with the GitHub token"
        } else {
            "no token"
        },
        if force {
            ", switching whatever branch is mounted"
        } else {
            ""
        }
    );
    let sent = send(&ClientMsg::Open {
        owner: workspace.owner.clone(),
        repo: workspace.repo.clone(),
        branch: workspace.branch.clone(),
        head_sha: workspace.head_sha.clone(),
        git_url: git_url(&workspace),
        api_base: workspace.api_base.clone(),
        github_token: token,
        identity,
        tree: tree_of(&workspace),
        changes,
        force,
    });
    if sent && !in_step(state) {
        state.helper.set(HelperStatus::Opening);
    }
}

/// Asks the helper again to mount the open repository, after it was
/// unmounted or could not be mounted.
pub fn remount(state: AppState) {
    CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        conn.preview = None;
        conn.asked_for = None;
        conn.declined = None;
    });
    open_current(state);
}

/// The editor changed `path` (`None`: deleted it).
pub fn notify_edit(state: AppState, path: &str, content: Option<&str>) {
    if in_step(state) {
        send(&ClientMsg::Edit {
            path: path.to_string(),
            content: content.map(str::to_string),
        });
    }
}

/// The editor discarded its change to `path`.
pub fn notify_revert(state: AppState, path: &str) {
    if in_step(state) {
        send(&ClientMsg::Revert {
            path: path.to_string(),
        });
    }
}

/// The editor moved to another commit of the same branch.
pub fn notify_head(state: AppState, workspace: &Workspace) {
    if in_step(state) {
        log::debug!(
            "telling the helper the branch is now at {}",
            git::short(&workspace.head_sha)
        );
        send(&ClientMsg::Head {
            sha: workspace.head_sha.clone(),
            tree: tree_of(workspace),
        });
    }
}

/// True if commits were made in the terminal that GitHub does not have yet.
pub fn folder_unpushed(state: AppState) -> bool {
    let branch = state
        .workspace
        .with_untracked(|ws| ws.as_ref().map(|ws| ws.branch.clone()));
    state.folder_git.with_untracked(|folder| {
        folder.as_ref().is_some_and(|folder| {
            folder.branch == branch && folder.upstream.as_deref() != Some(folder.sha.as_str())
        })
    })
}

// ---- messages from the helper ------------------------------------------------------

fn on_message(state: AppState, text: &str) {
    if let Some(request) = text.strip_prefix("approval:") {
        state.helper.set(HelperStatus::Pairing(request.into()));
        return;
    }
    let message: ServerMsg = match serde_json::from_str(text) {
        Ok(message) => message,
        Err(error) => {
            log::warn!("the helper sent something unreadable: {error}");
            return;
        }
    };
    match message {
        ServerMsg::Destination {
            git_url: url,
            folder,
        } => {
            if !state
                .workspace
                .with_untracked(|ws| ws.as_ref().is_some_and(|ws| git_url(ws) == url))
                || !CONN.with(|c| c.borrow().preview.as_deref() == Some(&url))
            {
                return;
            }
            let question=format!("Allow local access to {url}?\n\n{folder}\n\nGit may download the full project. Local files and browser edits will sync. Cancel to keep editing in the browser.");
            if web_sys::window()
                .and_then(|w| w.confirm_with_message(&question).ok())
                .unwrap_or(false)
            {
                CONN.with(|c| {
                    let mut c = c.borrow_mut();
                    c.approved.insert(url);
                    c.preview = None;
                });
                open_current(state);
            } else {
                state.helper.set(HelperStatus::ProjectError(
                    "Local access cancelled. Your browser edits are still here.".into(),
                ));
            }
        }
        ServerMsg::Welcome {
            protocol,
            version,
            platform,
        } => {
            if protocol != PROTOCOL_VERSION {
                log::error!(
                    "the helper speaks protocol {protocol} and this editor {PROTOCOL_VERSION}; \
                     rebuild whichever is older"
                );
                state.notify(
                    ToastKind::Error,
                    "The helper and the editor are different versions. Rebuild the older one.",
                );
                ws_close();
                state.helper.set(HelperStatus::SetupError(
                    "Update the helper to match this editor.".into(),
                ));
                return;
            }
            CONN.with(|conn| {
                let mut conn = conn.borrow_mut();
                conn.welcomed = true;
                conn.attempts = 0;
            });
            log::info!("the helper is connected (ferrocoded {version} on {platform})");
            state.helper.set(HelperStatus::Connected);
            send(&ClientMsg::ArtifactsList);
            open_current(state);
        }
        ServerMsg::Opened {
            folder,
            branch,
            head_sha,
        } => {
            log::info!(
                "the helper shows {branch} at {} in {folder}",
                git::short(&head_sha)
            );
            state.helper.set(HelperStatus::Attached { folder });
        }
        ServerMsg::BranchInUse {
            owner,
            repo,
            branch,
            folder,
        } => {
            // The folder is this repository on another branch. Whoever is
            // looking at it is asked before it is switched.
            let Some(wanted) = state.workspace.with_untracked(|ws| {
                ws.as_ref()
                    .filter(|ws| ws.owner == owner && ws.repo == repo)
                    .map(|ws| ws.branch.clone())
            }) else {
                return;
            };
            log::info!(
                "{owner}/{repo} is mounted on {branch} in {folder}; asking whether to switch it to {wanted}"
            );
            let message = format!(
                "{owner}/{repo} is already mounted on branch {branch} in\n{folder}.\n\
                 \n\
                 Switch the folder to {wanted}? This ends all its terminals in all browsers."
            );
            let switch = web_sys::window()
                .and_then(|window| window.confirm_with_message(&message).ok())
                .unwrap_or(false);
            if switch {
                CONN.with(|conn| conn.borrow_mut().force_next = true);
                remount(state);
            } else {
                let declined = CONN.with(|conn| conn.borrow().asked_for.clone());
                CONN.with(|conn| conn.borrow_mut().declined = declined);
                state.helper.set(HelperStatus::Connected);
            }
        }
        ServerMsg::Closed { reason } => {
            log::info!("detached from the helper folder: {reason}");
            CONN.with(|conn| conn.borrow_mut().asked_for = None);
            reset_view(state);
            state.helper.set(HelperStatus::Connected);
        }
        ServerMsg::Failed { what, error } => {
            log::error!("the helper failed while {what}: {error}");
            state.notify(ToastKind::Error, format!("Helper: {what} failed. {error}"));
            if what == "opening the repository" {
                reset_view(state);
                CONN.with(|conn| conn.borrow_mut().asked_for = None);
                state.helper.set(HelperStatus::ProjectError(error));
            }
        }
        ServerMsg::FolderBusy {
            owner,
            repo,
            command,
        } => {
            // This tab closed the repository, but a command is running in
            // its folder's shell. Whoever is looking is asked before it is
            // ended; declining leaves the folder for the idle unmount.
            log::info!(
                "\"{command}\" is running in {owner}/{repo}'s folder; asking whether to end it"
            );
            let message = format!(
                "\"{command}\" is still running in {owner}/{repo}'s folder.\n\
                 \n\
                 End all terminals in this folder and unmount it? Otherwise the folder stays \
                 mounted while it runs, and a while after."
            );
            let end = web_sys::window()
                .and_then(|window| window.confirm_with_message(&message).ok())
                .unwrap_or(false);
            if end {
                send(&ClientMsg::Close { force: true });
            } else {
                // Release this editor's attachment so the idle timeout
                // can start once the command finishes.
                connect(state);
            }
        }
        ServerMsg::Terminals { shells } => state.shells.set(shells),
        ServerMsg::TermAttached { id, shell } => {
            if state.terminal.get_untracked() == TerminalView::Connecting(id) {
                remember_selection(state, shell);
                state.terminal.set(TerminalView::Live { id, shell });
            }
        }
        ServerMsg::TermBusy { id, command } => {
            let view = state.terminal.get_untracked();
            if let TerminalView::Closing {
                id: expected,
                shell,
                ..
            } = view
            {
                if id != expected {
                    return;
                }
                let prompt = format!(
                    "\"{command}\" is running in Terminal {shell}.\n\nEnd this terminal for all connected browsers?"
                );
                let confirmed = web_sys::window()
                    .and_then(|w| w.confirm_with_message(&prompt).ok())
                    .unwrap_or(false);
                if !confirmed || !send(&ClientMsg::TermClose { id, force: true }) {
                    state.terminal.set(view.cancel_close());
                }
            }
        }
        ServerMsg::Changed { path, content } => actions::apply_folder_change(state, &path, content),
        ServerMsg::GitHead {
            sha,
            branch,
            upstream,
        } => on_git_head(
            state,
            FolderGit {
                sha,
                branch,
                upstream,
            },
        ),
        ServerMsg::TermOutput { id, data } => {
            if state.terminal.get_untracked().id() == Some(id) {
                term_write(id, &data);
            }
        }
        ServerMsg::TermExit { id, code } => {
            let view = state.terminal.get_untracked();
            if view.id() != Some(id) {
                return;
            }
            let next = view.ended(id, code.is_some());
            if let (TerminalView::Exited(_), Some(code)) = (next, code) {
                term_print(id, &format!("\r\n\x1b[2m[the shell ended: exit code {code}. Press Enter for a new one.]\x1b[0m\r\n"));
                state.terminal.set(next);
            } else {
                change_view(state, next);
            }
        }
        ServerMsg::Artifacts { items } => {
            log::debug!("the helper holds {} stored build(s)", items.len());
            state.artifacts.set(items);
        }
        ServerMsg::ArtifactPublished { id, url } => {
            let name = state.artifacts.with_untracked(|items| {
                items
                    .iter()
                    .find(|item| item.id == id)
                    .map(|item| item.name.clone())
                    .unwrap_or_else(|| "The build".to_string())
            });
            log::info!("{name} was published: {url}");
            state.notify_with_link(
                ToastKind::Success,
                format!("{name} was published to a GitHub release."),
                Some(("Open".to_string(), url)),
            );
        }
        ServerMsg::Log {
            level,
            target,
            message,
        } => {
            let level = match level.as_str() {
                "error" => log::Level::Error,
                "warn" => log::Level::Warn,
                "info" => log::Level::Info,
                _ => log::Level::Debug,
            };
            log::log!(target: "helper", level, "[{target}] {message}");
        }
        ServerMsg::SearchResults { id, path, matches } => {
            on_search_results(state, id, path, matches)
        }
        ServerMsg::SearchDone {
            id,
            files,
            truncated,
        } => on_search_done(state, id, files, truncated),
        ServerMsg::Pong => {}
    }
}

/// Matches from the helper's search — only the one this browser started,
/// and no more than the match limit.
fn on_search_results(state: AppState, id: u64, path: String, matches: Vec<TextMatch>) {
    if id == state.search_generation.get_untracked() {
        state.search_results.update(|results| {
            let found: usize = results.iter().map(|file| file.matches.len()).sum();
            if found < MAX_MATCHES {
                results.push(FileMatches { path, matches });
            }
        });
    }
}

/// The helper's search is over — if it is the one this browser started.
fn on_search_done(state: AppState, id: u64, files: usize, truncated: bool) {
    if id == state.search_generation.get_untracked() {
        log::debug!("the helper's search looked at {files} file(s)");
        let capped = state.search_results.with_untracked(|results| {
            results.iter().map(|file| file.matches.len()).sum::<usize>() >= MAX_MATCHES
        });
        state.search_status.set(SearchStatus::Done {
            truncated: truncated || capped,
        });
    }
}

fn on_git_head(state: AppState, folder: FolderGit) {
    if state
        .folder_git
        .with_untracked(|known| known.as_ref() == Some(&folder))
    {
        return;
    }
    state.folder_git.set(Some(folder.clone()));
    let Some((branch, head)) = state.workspace.with_untracked(|ws| {
        ws.as_ref()
            .map(|ws| (ws.branch.clone(), ws.head_sha.clone()))
    }) else {
        return;
    };
    match &folder.branch {
        Some(theirs) if *theirs == branch => {
            if folder.upstream.as_deref() != Some(folder.sha.as_str()) {
                log::info!(
                    "the folder has commits on {branch} that GitHub does not have yet (now at {}); \
                     `git push` in the terminal sends them",
                    git::short(&folder.sha)
                );
            } else if folder.sha != head {
                log::info!(
                    "{branch} was moved to {} from the terminal (a push or pull); catching up",
                    git::short(&folder.sha)
                );
                spawn_local(actions::follow_folder(state, folder.sha));
            }
        }
        Some(theirs) => log::warn!(
            "the terminal switched the folder to branch {theirs}; the editor stays on {branch}, \
             so files that differ between the two show as changes"
        ),
        None => {
            log::warn!("the terminal checked out a commit directly; the editor stays on {branch}")
        }
    }
}

// ---- the terminal ---------------------------------------------------------------------

/// Selection is local to the tab, while the list comes from the helper.
fn selection_key(state: AppState) -> Option<(web_sys::Storage, String)> {
    let key = state
        .workspace
        .with_untracked(|ws| ws.as_ref().map(mount_key))?;
    let storage = web_sys::window()?.session_storage().ok().flatten()?;
    Some((storage, format!("ferrocode.terminal.{key}")))
}

fn remember_selection(state: AppState, number: u64) {
    if let Some((storage, key)) = selection_key(state) {
        let _ = storage.set_item(&key, &number.to_string());
    }
}

fn previous_shell(state: AppState) -> Option<u64> {
    let (storage, key) = selection_key(state)?;
    let number = storage.get_item(&key).ok()??.parse().ok()?;
    state
        .shells
        .with_untracked(|list| list.contains(&number))
        .then_some(number)
}

/// Dispose only the local xterm. Killing the underlying PTY is explicit.
fn change_view(state: AppState, next: TerminalView) {
    let previous = state.terminal.get_untracked();
    state.terminal.set(next);
    if let Some(id) = previous.id() {
        term_close(id);
    }
}

pub fn select_terminal(state: AppState, target: TermTarget) {
    let view = state.terminal.get_untracked();
    if view.pending() || view.shell().map(TermTarget::Join) == Some(target) {
        return;
    }
    change_view(state, TerminalView::Requested(target));
}

pub fn show_terminal(state: AppState, container: web_sys::HtmlElement) {
    let TerminalView::Requested(mut target) = state.terminal.get_untracked() else {
        return;
    };
    if target == TermTarget::First {
        if let Some(previous) = previous_shell(state) {
            target = TermTarget::Join(previous);
        }
    }
    // Allocate before awaiting xterm.js. A repository change invalidates
    // this id, even if the next folder is already mounted when it loads.
    let id = CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        conn.next_term += 1;
        conn.next_term
    });
    state.terminal.set(TerminalView::Connecting(id));
    spawn_local(async move {
        let loaded = term_load().await;
        if state.terminal.get_untracked() != TerminalView::Connecting(id) {
            return;
        }
        if let Err(error) = loaded {
            log::error!("could not load the terminal (xterm.js): {error:?}");
            state.notify(
                ToastKind::Error,
                "The terminal could not be loaded. Check the network and try again.",
            );
            state.terminal.set(TerminalView::Empty);
            return;
        }
        let size = CALLBACKS.with(|callbacks| {
            callbacks.borrow().as_ref().map(|callbacks| {
                term_open(id, &container, &callbacks.on_data, &callbacks.on_resize)
            })
        });
        let Some(size) = size else {
            state.terminal.set(TerminalView::Empty);
            return;
        };
        let dimension = |index: u32, fallback: u16| {
            size.get(index)
                .as_f64()
                .map(|n| n as u16)
                .filter(|n| *n > 0)
                .unwrap_or(fallback)
        };
        let (cols, rows) = (dimension(0, 80), dimension(1, 24));
        if !send(&ClientMsg::TermOpen {
            id,
            target,
            cols,
            rows,
        }) {
            change_view(state, TerminalView::Empty);
        }
    });
}

fn on_terminal_input(state: AppState, id: u32, data: String) {
    let view = state.terminal.get_untracked();
    if view.id() != Some(id) || !in_step(state) {
        return;
    }
    match view {
        TerminalView::Exited(_) if data.contains('\r') => select_terminal(state, TermTarget::New),
        TerminalView::Live { .. } => {
            send(&ClientMsg::TermInput { id, data });
        }
        _ => {}
    }
}

pub fn close_terminal(state: AppState, action: CloseAction) {
    match state.terminal.get_untracked() {
        TerminalView::Live { id, shell } => {
            if send(&ClientMsg::TermClose { id, force: false }) {
                state
                    .terminal
                    .set(TerminalView::Closing { id, shell, action });
            }
        }
        TerminalView::Exited(_) => change_view(
            state,
            match action {
                CloseAction::Kill => TerminalView::Empty,
                CloseAction::Restart => TerminalView::Requested(TermTarget::New),
            },
        ),
        _ => {}
    }
}

pub fn focus_terminal(state: AppState) {
    if let Some(id) = state.terminal.get_untracked().id() {
        term_focus(id);
    }
}

// ---- stored builds ---------------------------------------------------------------------

pub fn download_artifact(state: AppState, id: String, name: String) {
    spawn_local(async move {
        if download_build(&id, &name).await.is_err() {
            state.notify(
                ToastKind::Error,
                "Download failed. Check the helper connection and retry.",
            );
        }
    });
}

pub fn publish_artifact(state: AppState, id: &str) {
    if crate::storage::token().is_none() {
        state.notify(
            ToastKind::Error,
            "Publishing needs a GitHub token. Add one under \"Open repository\".",
        );
        return;
    }
    log::info!("asking the helper to publish build {id} to a GitHub release");
    state.notify(ToastKind::Info, "Publishing to a GitHub release…");
    send(&ClientMsg::ArtifactPublish { id: id.to_string() });
}

pub fn delete_artifact(id: &str) {
    log::info!("asking the helper to delete build {id}");
    send(&ClientMsg::ArtifactDelete { id: id.to_string() });
}
