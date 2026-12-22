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
use ferrocode_core::protocol::{ClientMsg, FileChange, ServerMsg, TreeFile, PROTOCOL_VERSION};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;

use crate::actions;
use crate::state::{AppState, FolderGit, HelperStatus, ToastKind, Workspace};

#[wasm_bindgen(module = "/js/helper_bridge.js")]
extern "C" {
    fn take_pairing() -> String;
    fn ws_connect(
        url: &str,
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

const PAIRING_KEY: &str = "ferrocode.helper";
/// Seconds to wait before each reconnection attempt; the last one repeats.
const RETRY_SECS: [u64; 5] = [2, 4, 8, 15, 30];

#[derive(Clone)]
struct Pairing {
    port: u16,
    secret: String,
}

#[derive(Default)]
struct Conn {
    pairing: Option<Pairing>,
    /// The helper has greeted us on the current connection.
    welcomed: bool,
    /// Failed attempts since the last successful connection.
    attempts: usize,
    retry_scheduled: bool,
    /// What the helper was last asked to mount on this connection, so the
    /// same request is not sent twice.
    asked_for: Option<String>,
    next_term: u32,
    term_starting: bool,
    /// The shell in the current terminal has ended.
    term_exited: bool,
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

fn local_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

/// Accepts `<port>:<secret>` or anything ending in `#helper=<port>:<secret>`
/// (the address the helper prints).
fn parse_pairing(input: &str) -> Result<Pairing, String> {
    let text = input.trim();
    let text = text.rsplit("#helper=").next().unwrap_or(text);
    let (port, secret) = text
        .split_once(':')
        .ok_or("Paste the address the helper printed (it ends in #helper=…).")?;
    let port: u16 = port
        .parse()
        .map_err(|_| format!("\"{port}\" is not a port number."))?;
    if secret.len() < 16 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("The pairing secret is incomplete; copy the whole address.".into());
    }
    Ok(Pairing {
        port,
        secret: secret.to_string(),
    })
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
                send(&ClientMsg::TermResize { id, cols, rows });
            }),
        });
    });

    let from_address = take_pairing();
    let pairing = if from_address.is_empty() {
        local_storage()
            .and_then(|storage| storage.get_item(PAIRING_KEY).ok().flatten())
            .and_then(|saved| parse_pairing(&saved).ok())
    } else {
        match parse_pairing(&from_address) {
            Ok(pairing) => {
                log::info!(
                    "paired with the helper on port {} (from the address)",
                    pairing.port
                );
                remember(&pairing);
                Some(pairing)
            }
            Err(error) => {
                log::warn!("the helper address in the page's URL was not usable: {error}");
                None
            }
        }
    };
    match pairing {
        Some(pairing) => {
            CONN.with(|conn| conn.borrow_mut().pairing = Some(pairing));
            connect(state);
        }
        None => log::info!(
            "no helper paired; the terminal needs `ferrocoded serve` running on this computer"
        ),
    }

    // Keep the helper on the repository that is open here.
    let opened = Memo::new(move |_| state.workspace.with(|ws| ws.as_ref().map(Workspace::id)));
    Effect::new(move |_| {
        let id = opened.get();
        if !CONN.with(|conn| conn.borrow().welcomed) {
            return;
        }
        match id {
            Some(_) => open_current(state),
            None => {
                if in_step(state) {
                    log::info!("asking the helper to unmount the folder");
                    send(&ClientMsg::Close);
                }
            }
        }
    });
    // Who commits made in the terminal are attributed to can become known
    // after the repository was opened.
    Effect::new(move |_| {
        if state.identity.with(Option::is_some) && in_step(state) {
            open_current(state);
        }
    });
}

fn remember(pairing: &Pairing) {
    if let Some(storage) = local_storage() {
        let _ = storage.set_item(PAIRING_KEY, &format!("{}:{}", pairing.port, pairing.secret));
    }
}

fn connect(state: AppState) {
    let Some(pairing) = CONN.with(|conn| conn.borrow().pairing.clone()) else {
        state.helper.set(HelperStatus::NotPaired);
        return;
    };
    state.helper.set(HelperStatus::Offline);
    log::debug!("connecting to the helper on 127.0.0.1:{}", pairing.port);
    // The secret travels in the address because a page cannot set headers on
    // a WebSocket. It only ever goes to this machine.
    let url = format!(
        "ws://127.0.0.1:{}/ws?token={}",
        pairing.port, pairing.secret
    );
    CALLBACKS.with(|callbacks| {
        if let Some(callbacks) = callbacks.borrow().as_ref() {
            ws_connect(
                &url,
                &callbacks.on_open,
                &callbacks.on_message,
                &callbacks.on_close,
            );
        }
    });
}

/// Pairs with the helper whose address (or `<port>:<secret>`) was pasted.
pub fn pair(state: AppState, input: &str) -> Result<(), String> {
    let pairing = parse_pairing(input)?;
    log::info!("paired with the helper on port {}", pairing.port);
    remember(&pairing);
    CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        conn.pairing = Some(pairing);
        conn.attempts = 0;
    });
    connect(state);
    Ok(())
}

/// Forgets the helper.
pub fn unpair(state: AppState) {
    if let Some(storage) = local_storage() {
        let _ = storage.remove_item(PAIRING_KEY);
    }
    CONN.with(|conn| {
        let mut conn = conn.borrow_mut();
        conn.pairing = None;
        conn.welcomed = false;
        conn.asked_for = None;
    });
    ws_close();
    drop_terminal(state, false);
    state.folder_git.set(None);
    state.helper.set(HelperStatus::NotPaired);
    log::info!("forgot the helper pairing");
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
        (conn.attempts, conn.pairing.is_some())
    });
    drop_terminal(state, false);
    state.folder_git.set(None);
    if !paired {
        state.helper.set(HelperStatus::NotPaired);
        return;
    }
    state.helper.set(HelperStatus::Offline);
    if was_open {
        log::warn!("the connection to the helper was lost ({reason}); reconnecting");
    } else if attempts == 1 {
        log::info!(
            "the helper is not reachable; start it with `ferrocoded serve`. Retrying in the background."
        );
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

/// Asks the helper to show the repository that is open here.
fn open_current(state: AppState) {
    let Some(workspace) = state.workspace.get_untracked() else {
        return;
    };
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
        conn.asked_for = Some(asking_for);
        repeated
    });
    if repeated && in_step(state) {
        return;
    }
    log::info!(
        "asking the helper for {} at {} ({} files, {} uncommitted change(s), {})",
        workspace.id(),
        git::short(&workspace.head_sha),
        workspace.base.len(),
        changes.len(),
        if token.is_some() {
            "with the GitHub token"
        } else {
            "no token"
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
    });
    if sent && !in_step(state) {
        state.helper.set(HelperStatus::Opening);
    }
}

/// Asks the helper again to mount the open repository, after it was
/// unmounted or could not be mounted.
pub fn remount(state: AppState) {
    CONN.with(|conn| conn.borrow_mut().asked_for = None);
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
    let message: ServerMsg = match serde_json::from_str(text) {
        Ok(message) => message,
        Err(error) => {
            log::warn!("the helper sent something unreadable: {error}");
            return;
        }
    };
    match message {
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
                unpair(state);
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
        ServerMsg::Closed { reason } => {
            log::info!("the helper unmounted the folder: {reason}");
            CONN.with(|conn| conn.borrow_mut().asked_for = None);
            drop_terminal(state, false);
            state.folder_git.set(None);
            state.helper.set(HelperStatus::Connected);
        }
        ServerMsg::Failed { what, error } => {
            log::error!("the helper failed while {what}: {error}");
            state.notify(ToastKind::Error, format!("Helper: {what} failed. {error}"));
            if state
                .helper
                .with_untracked(|status| *status == HelperStatus::Opening)
            {
                CONN.with(|conn| conn.borrow_mut().asked_for = None);
                state.helper.set(HelperStatus::Connected);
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
        ServerMsg::TermOutput { id, data } => term_write(id, &data),
        ServerMsg::TermExit { id, code } => {
            if state.term_id.get_untracked() == Some(id) {
                CONN.with(|conn| conn.borrow_mut().term_exited = true);
                let how = match code {
                    Some(code) => format!("exit code {code}"),
                    None => "no exit code".to_string(),
                };
                log::info!("the shell in the terminal ended ({how})");
                term_print(
                    id,
                    &format!("\r\n\x1b[2m[the shell ended: {how}. Press Enter for a new one.]\x1b[0m\r\n"),
                );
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
        ServerMsg::Pong => {}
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

/// Shows the folder's shell in `container`: the one that is running there
/// (it outlives a reload of this page) or a new one. Does nothing if one is
/// already shown or the folder is not mounted.
pub fn show_terminal(state: AppState, container: web_sys::HtmlElement) {
    let ready = |state: AppState| {
        state.term_id.with_untracked(Option::is_none)
            && state
                .helper
                .with_untracked(|status| matches!(status, HelperStatus::Attached { .. }))
    };
    if !ready(state)
        || CONN.with(|conn| std::mem::replace(&mut conn.borrow_mut().term_starting, true))
    {
        return;
    }
    spawn_local(async move {
        let loaded = term_load().await;
        CONN.with(|conn| conn.borrow_mut().term_starting = false);
        match loaded {
            Ok(version) => log::debug!(
                "xterm.js {} is loaded",
                version.as_string().unwrap_or_default()
            ),
            Err(error) => {
                log::error!("could not load the terminal (xterm.js): {error:?}");
                state.notify(
                    ToastKind::Error,
                    "The terminal could not be loaded (xterm.js comes from a CDN; check the network).",
                );
                return;
            }
        }
        if !ready(state) {
            return;
        }
        let id = CONN.with(|conn| {
            let mut conn = conn.borrow_mut();
            conn.next_term += 1;
            conn.term_exited = false;
            conn.next_term
        });
        let size = CALLBACKS.with(|callbacks| {
            callbacks.borrow().as_ref().map(|callbacks| {
                term_open(id, &container, &callbacks.on_data, &callbacks.on_resize)
            })
        });
        let Some(size) = size else { return };
        let dimension = |index: u32, fallback: u16| {
            size.get(index)
                .as_f64()
                .map(|n| n as u16)
                .filter(|n| *n > 0)
                .unwrap_or(fallback)
        };
        let (cols, rows) = (dimension(0, 80), dimension(1, 24));
        state.term_id.set(Some(id));
        log::info!("terminal {id}: showing the shell in the folder ({cols}×{rows})");
        send(&ClientMsg::TermOpen { id, cols, rows });
    });
}

fn on_terminal_input(state: AppState, id: u32, data: String) {
    if CONN.with(|conn| conn.borrow().term_exited) {
        if data.contains('\r') {
            restart_terminal(state);
        }
        return;
    }
    send(&ClientMsg::TermInput { id, data });
}

/// Removes the terminal from the page; with `tell_helper`, also ends its shell.
fn drop_terminal(state: AppState, tell_helper: bool) {
    if let Some(id) = state.term_id.get_untracked() {
        term_close(id);
        if tell_helper {
            send(&ClientMsg::TermClose { id });
        }
        state.term_id.set(None);
    }
}

/// Ends the shell and starts a fresh one (the panel notices there is none).
pub fn restart_terminal(state: AppState) {
    drop_terminal(state, true);
}

pub fn focus_terminal(state: AppState) {
    if let Some(id) = state.term_id.get_untracked() {
        term_focus(id);
    }
}

// ---- stored builds ---------------------------------------------------------------------

/// Where the browser can download a stored build from.
pub fn artifact_url(id: &str) -> Option<String> {
    CONN.with(|conn| {
        conn.borrow().pairing.as_ref().map(|pairing| {
            format!(
                "http://127.0.0.1:{}/artifacts/{id}?token={}",
                pairing.port, pairing.secret
            )
        })
    })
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
