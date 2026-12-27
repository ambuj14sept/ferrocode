//! What the app does: opening repositories and files, tracking edits,
//! pulling, and committing. UI components call these and render the state
//! they leave behind.

use std::collections::BTreeMap;

use ferrocode_core::changes::{self, BaseTree, ChangeKind, PlanError, TreeEntry, WorkingFile};
use ferrocode_core::{git, repo_ref, tree};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::editor;
use crate::github::{Client, GhError, NewTreeEntry, DEFAULT_API_BASE};
use crate::logging::now_ms;
use crate::route;
use crate::state::{AppState, PushedCommit, Session, ToastKind, Workspace};
use crate::storage::{self, CachedBlob};
use crate::tabs;

/// Files larger than this are not loaded into the editor.
const MAX_EDITABLE_BYTES: u64 = 2 * 1024 * 1024;

fn client_for(ws: &Workspace) -> Client {
    Client::new(&ws.api_base, &ws.owner, &ws.repo, storage::token())
}

thread_local! {
    /// Bumped whenever a workspace activation starts, so one that has been
    /// overtaken (the user navigating on while it loads) stops before it
    /// overwrites the newer one's state.
    static ACTIVATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Runs `work` with the status bar showing `label`, clearing it afterwards
/// whether the work succeeded or not.
async fn with_busy<T>(
    state: AppState,
    label: &str,
    work: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    state.busy.set(Some(label.to_string()));
    let result = work.await;
    state.busy.set(None);
    result
}

// ---- opening a repository ----------------------------------------------------

pub struct ConnectInput {
    pub repo: String,
    pub branch: String,
    pub token: String,
    pub api_base: String,
}

/// Reads the file list of a commit.
async fn snapshot(client: &Client, head_sha: &str) -> Result<(String, BaseTree, bool), GhError> {
    let commit = client.commit(head_sha).await?;
    let listing = client.tree(&commit.tree.sha).await?;

    let total = listing.tree.len();
    let mut skipped = 0usize;
    let mut base = BaseTree::new();
    for item in listing.tree {
        match item.kind.as_str() {
            "blob" => {
                base.insert(
                    item.path,
                    TreeEntry {
                        mode: item.mode,
                        sha: item.sha,
                        size: item.size,
                    },
                );
            }
            // Directories are implied by the file paths.
            "tree" => {}
            other => {
                skipped += 1;
                log::debug!(
                    "skipping {} ({other}; submodules are not editable)",
                    item.path
                );
            }
        }
    }
    log::info!(
        "commit {} has {} files ({total} tree entries, {skipped} skipped)",
        git::short(head_sha),
        base.len()
    );
    if listing.truncated {
        log::warn!(
            "GitHub truncated the file list: this repository is too large to list in one \
             request, so some files are missing from the explorer"
        );
    }
    Ok((commit.tree.sha, base, listing.truncated))
}

pub async fn open_repository(state: AppState, input: ConnectInput) -> Result<(), String> {
    let started = now_ms();
    let parsed = repo_ref::parse(&input.repo)?;
    let api_base = match input.api_base.trim().trim_end_matches('/') {
        "" => DEFAULT_API_BASE.to_string(),
        other => other.to_string(),
    };
    if !api_base.starts_with("https://") && !api_base.starts_with("http://") {
        return Err(format!(
            "The API address must start with https:// (got \"{api_base}\")."
        ));
    }
    let requested_branch = match input.branch.trim() {
        "" => parsed.branch.clone(),
        typed => Some(typed.to_string()),
    };
    log::info!(
        "opening {}/{} (branch: {}) through {api_base}",
        parsed.owner,
        parsed.repo,
        requested_branch.as_deref().unwrap_or("default")
    );

    storage::set_token(&input.token);
    storage::set_api_base(&api_base);
    state.has_token.set(storage::token().is_some());
    let client = Client::new(&api_base, &parsed.owner, &parsed.repo, storage::token());

    let workspace = with_busy(state, "Opening repository…", async {
        if client.token.is_some() {
            let user = client.user().await.map_err(|e| e.to_string())?;
            log::info!("token belongs to {}", user.login);
            state.identity.set(Some(user.identity()));
            state.user.set(Some(user.login));
        } else {
            state.user.set(None);
            state.identity.set(None);
            log::warn!(
                "no token: read-only access to public repositories, limited to 60 requests per hour"
            );
        }

        let info = client.repo().await.map_err(|e| e.to_string())?;
        let can_push = info.permissions.as_ref().map(|p| p.push);
        log::info!(
            "{} is {}; default branch {}; push access: {}",
            info.full_name,
            if info.private { "private" } else { "public" },
            info.default_branch,
            match can_push {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown (no token)",
            }
        );

        let branch = requested_branch.unwrap_or_else(|| info.default_branch.clone());
        let head_sha = client
            .branch_head(&branch)
            .await
            .map_err(|e| match e.status() {
                Some(404) => format!("Branch \"{branch}\" was not found in {}.", info.full_name),
                Some(409) => format!(
                    "{} is empty. Create a first commit on GitHub, then open it here.",
                    info.full_name
                ),
                _ => e.to_string(),
            })?;
        log::info!("branch {branch} is at {}", git::short(&head_sha));

        let (tree_sha, base, truncated) = snapshot(&client, &head_sha)
            .await
            .map_err(|e| e.to_string())?;

        Ok(Workspace {
            api_base: client.api_base.clone(),
            owner: parsed.owner.clone(),
            repo: parsed.repo.clone(),
            branch,
            default_branch: info.default_branch,
            html_url: info.html_url,
            private: info.private,
            can_push,
            head_sha,
            tree_sha,
            base,
            truncated,
        })
    })
    .await?;

    let id = workspace.id();
    activate_workspace(state, workspace, Session::default()).await;
    // From here on the address names the repository, so reload, duplicate,
    // bookmark and Back all stay on it.
    if state.workspace.with_untracked(|ws| ws.as_ref().map(Workspace::id)) == Some(id.clone()) {
        if let Some(opened) = route::Route::from_id(&id) {
            route::push(&opened);
        }
    }
    log::info!("opened {id} in {:.0}ms", now_ms() - started);
    Ok(())
}

/// Makes `workspace` the open one and loads its stored local changes.
async fn activate_workspace(state: AppState, workspace: Workspace, session: Session) {
    let ticket = ACTIVATION.with(|counter| {
        counter.set(counter.get() + 1);
        counter.get()
    });
    let still_current = || ACTIVATION.with(|counter| counter.get() == ticket);
    let id = workspace.id();

    // Park the tabs of the workspace being left, if any, so it reopens
    // where it was.
    if let Some(old) = state.workspace.get_untracked() {
        if old.id() != id {
            let (old_id, old_session) = (
                old.id(),
                Session {
                    tabs: state.tabs.get_untracked(),
                    active: state.active.get_untracked(),
                    expanded: state.expanded.get_untracked(),
                },
            );
            storage::spawn("saving the session", async move {
                storage::save_session(&old_id, &old_session).await
            });
        }
    }
    if state.editor_ready.get_untracked() {
        editor::close_all();
    }

    let mut working = match storage::load_working(&id).await {
        Ok(working) => working,
        Err(error) => {
            log::error!("could not load stored local changes: {error}");
            Default::default()
        }
    };
    if !still_current() {
        log::debug!("another workspace became current while {id} was loading; leaving it to that one");
        return;
    }
    // Changes the repository has since caught up with are no longer changes.
    let stale = changes::prune(&workspace.base, &mut working);
    if !stale.is_empty() {
        log::info!(
            "{} stored change(s) already match the repository and were dropped: {}",
            stale.len(),
            stale.join(", ")
        );
        storage::spawn("removing stale stored changes", {
            let id = id.clone();
            async move { storage::clear_working(&id, &stale).await }
        });
    }
    if !working.is_empty() {
        log::info!(
            "restored {} uncommitted change(s) from this browser",
            working.len()
        );
    }

    // Tabs for files that no longer exist would only show errors.
    let exists = |path: &String| workspace.base.contains_key(path) || working.contains_key(path);
    let tabs: Vec<String> = session.tabs.into_iter().filter(|p| exists(p)).collect();
    let active = session.active.filter(|path| tabs.contains(path));

    if let Err(error) = storage::save_workspace(&workspace).await {
        log::error!("could not save the workspace: {error}");
    }
    let recent_id = id.clone();
    storage::spawn("remembering the repository", async move {
        storage::touch_recent(&recent_id).await
    });

    state.working.set(working);
    state.workspace.set(Some(workspace));
    state.expanded.set(session.expanded);
    state.tabs.set(tabs);
    state.active.set(None);
    state.diff_mode.set(false);
    state.placeholder.set(None);
    state.language.set(String::new());
    state.remote_ahead.set(false);
    state.last_commit.set(None);
    state.connect_open.set(false);

    // One tab edits a repository: claim it across this browser's tabs. A
    // second tab opening the same repository+branch is asked whether to
    // use it here, and whichever loses becomes read-only.
    let claim_id = id.clone();
    spawn_local(tabs::claim(state, claim_id, true));

    if let Some(path) = active {
        open_file(state, path, false).await;
    }
}

/// Starts this tab on the repository its address names: the copy stored in
/// this browser, or fetched from GitHub for a link opened in a fresh one.
/// Without one, the welcome screen shows the recent repositories.
pub async fn restore_session(state: AppState) {
    state.has_token.set(storage::token().is_some());
    if let Err(error) = storage::migrate_stored_workspace().await {
        log::error!("could not move the stored workspace to the new layout: {error}");
    }
    let Some(route) = route::current() else {
        log::info!("the address names no repository; showing the welcome screen");
        state.restored.set(true);
        return;
    };
    log::info!("the address names {}", route.id());
    if let Err(error) = open_route(state, route).await {
        log::error!("could not open the repository the address names: {error}");
        state.notify(
            ToastKind::Error,
            format!("Could not open the repository in the address: {error}"),
        );
    }
    state.restored.set(true);
}

/// Opens the repository a route names: from browser storage when this
/// browser has it (fast, and its uncommitted edits are already here),
/// otherwise from GitHub.
pub async fn open_route(state: AppState, route: route::Route) -> Result<(), String> {
    let stored = if route.branch.is_some() {
        storage::load_workspace(&route.id()).await
    } else {
        storage::load_branchless_workspace(&route.owner, &route.repo).await
    };
    if let Ok(Some(workspace)) = stored {
        let id = workspace.id();
        let session = match storage::load_session(&id).await {
            Ok(session) => session.unwrap_or_default(),
            Err(error) => {
                log::warn!("could not read the stored session: {error}");
                Session::default()
            }
        };
        log::info!(
            "restoring {id} at {} from browser storage ({} files, {} tab(s))",
            git::short(&workspace.head_sha),
            workspace.base.len(),
            session.tabs.len()
        );
        activate_workspace(state, workspace, session).await;
        check_upstream(state).await;
        return Ok(());
    }
    // Not stored here: a bookmarked link, or a browser that never opened it.
    // GitHub has the repository; the stored token (if any) comes along.
    log::info!(
        "{} is not stored in this browser; opening it from GitHub",
        route.id()
    );
    open_repository(
        state,
        ConnectInput {
            repo: format!("{}/{}", route.owner, route.repo),
            branch: route.branch.clone().unwrap_or_default(),
            token: storage::token().unwrap_or_default(),
            api_base: storage::api_base().unwrap_or_default(),
        },
    )
    .await
}

/// Checks that the saved token still works and whether the branch has moved
/// on GitHub since the workspace was stored.
async fn check_upstream(state: AppState) {
    let Some(workspace) = state.workspace.get_untracked() else {
        return;
    };
    let client = client_for(&workspace);
    let (branch, known_head) = (workspace.branch.clone(), workspace.head_sha.clone());
    if client.token.is_some() {
        match client.user().await {
            Ok(user) => {
                state.identity.set(Some(user.identity()));
                state.user.set(Some(user.login));
            }
            Err(error) => log::warn!("could not verify the saved token: {error}"),
        }
    }
    match client.branch_head(&branch).await {
        Ok(head) if head == known_head => {
            log::info!(
                "{branch} is still at {}; workspace is up to date",
                git::short(&head)
            );
        }
        Ok(head) => {
            log::warn!(
                "{branch} moved on GitHub: {} → {}. Sync to pull the new commits.",
                git::short(&known_head),
                git::short(&head)
            );
            state.remote_ahead.set(true);
        }
        Err(error) => log::warn!("could not check {branch} for new commits: {error}"),
    }
}

pub async fn close_workspace(state: AppState) {
    let Some(id) = state
        .workspace
        .with_untracked(|ws| ws.as_ref().map(Workspace::id))
    else {
        return;
    };
    log::info!("closing {id}; it stays in this browser's recent repositories");
    if state.editor_ready.get_untracked() {
        editor::flush();
        editor::close_all();
    }
    // The tabs as they are, so the repository reopens where it was left.
    let session = Session {
        tabs: state.tabs.get_untracked(),
        active: state.active.get_untracked(),
        expanded: state.expanded.get_untracked(),
    };
    storage::spawn("saving the session", async move {
        storage::save_session(&id, &session).await
    });
    state.tabs.set(Vec::new());
    state.active.set(None);
    state.placeholder.set(None);
    state.language.set(String::new());
    state.workspace.set(None);
    state.working.set(Default::default());
    state.expanded.set(Default::default());
    state.remote_ahead.set(false);
    state.last_commit.set(None);
    state.locked_out.set(false);
    state.takeover_open.set(None);
    state.quick_open.set(false);
    tabs::release_held();
    // The stored workspace and its uncommitted edits stay (the welcome screen
    // lists them); only this tab's address drops the repository.
    route::push_none();
}

// ---- opening and showing files ------------------------------------------------

pub(crate) enum Loaded {
    Text(String),
    /// The file exists but cannot be shown as text; the string says why.
    Unavailable(String),
}

/// The repository's version of a file: from the browser cache if it has been
/// read before, otherwise from GitHub.
pub(crate) async fn load_base(state: AppState, path: &str) -> Result<Loaded, String> {
    let found = state.workspace.with_untracked(|ws| {
        let ws = ws.as_ref()?;
        Some((ws.base.get(path)?.clone(), client_for(ws)))
    });
    let Some((entry, client)) = found else {
        return Err(format!("{path} is not in the repository."));
    };

    if entry.size.is_some_and(|size| size > MAX_EDITABLE_BYTES) {
        let megabytes = entry.size.unwrap_or(0) as f64 / (1024.0 * 1024.0);
        log::warn!("{path} is {megabytes:.1} MB; not loading it into the editor");
        return Ok(Loaded::Unavailable(format!(
            "This file is {megabytes:.1} MB, which is too large to edit here."
        )));
    }

    let binary_message =
        |size: u64| format!("This is a binary file ({size} bytes) and cannot be edited as text.");

    match storage::get_blob(&entry.sha).await {
        Ok(Some(CachedBlob::Text(text))) => {
            log::debug!(
                "{path}: blob {} served from the browser cache",
                git::short(&entry.sha)
            );
            return Ok(Loaded::Text(text));
        }
        Ok(Some(CachedBlob::Binary(size))) => return Ok(Loaded::Unavailable(binary_message(size))),
        Ok(None) => {}
        Err(error) => log::warn!("blob cache lookup failed, fetching instead: {error}"),
    }

    let started = now_ms();
    let bytes = client.blob(&entry.sha).await.map_err(|e| e.to_string())?;
    let size = bytes.len() as u64;
    let blob = if bytes.contains(&0) {
        CachedBlob::Binary(size)
    } else {
        match String::from_utf8(bytes) {
            Ok(text) => CachedBlob::Text(text),
            Err(_) => CachedBlob::Binary(size),
        }
    };
    log::info!(
        "fetched {path} ({size} bytes, {}) in {:.0}ms",
        if matches!(blob, CachedBlob::Text(_)) {
            "text"
        } else {
            "binary"
        },
        now_ms() - started
    );
    if let CachedBlob::Text(text) = &blob {
        let actual = git::blob_sha(text.as_bytes());
        if actual != entry.sha {
            log::warn!(
                "{path}: content hashes to {} but the tree says {}",
                git::short(&actual),
                git::short(&entry.sha)
            );
        }
    }
    if let Err(error) = storage::put_blob(&entry.sha, &blob).await {
        log::warn!("could not cache {path}: {error}");
    }
    Ok(match blob {
        CachedBlob::Text(text) => Loaded::Text(text),
        CachedBlob::Binary(size) => Loaded::Unavailable(binary_message(size)),
    })
}

/// Opens `path` in a tab (adding one if needed) and shows it; with `diff`,
/// against the repository's version.
/// Opens a file and puts the cursor on one of its lines (a search result).
pub async fn open_file_at(state: AppState, path: String, line: u32) {
    open_file(state.clone(), path.clone(), false).await;
    editor::reveal_line(&path, line);
}

pub async fn open_file(state: AppState, path: String, diff: bool) {
    if state.workspace.with_untracked(Option::is_none) {
        return;
    }
    log::info!("open {path}{}", if diff { " (diff view)" } else { "" });
    state.tabs.update(|tabs| {
        if !tabs.contains(&path) {
            tabs.push(path.clone());
        }
    });
    state.active.set(Some(path.clone()));
    state.diff_mode.set(diff);
    state.placeholder.set(None);

    if !state.editor_ready.get_untracked() {
        log::debug!("the editor is still loading; {path} will appear when it is ready");
        return;
    }
    show(state, path).await;
}

/// Puts the active tab's file on screen. Loading is asynchronous, so every
/// step re-checks that the user has not moved on to another tab.
async fn show(state: AppState, path: String) {
    let is_current = || {
        state
            .active
            .with_untracked(|active| active.as_deref() == Some(&path))
    };
    let unavailable = |message: String| {
        if is_current() {
            state.placeholder.set(Some(message));
            state.language.set(String::new());
        }
    };

    let local = state
        .working
        .with_untracked(|working| working.get(&path).cloned());
    let deleted = matches!(local, Some(WorkingFile { content: None, .. }));
    let in_base = state
        .workspace
        .with_untracked(|ws| ws.as_ref().is_some_and(|ws| ws.base.contains_key(&path)));

    if !deleted && !editor::has_model(&path) {
        let content = match local {
            Some(WorkingFile {
                content: Some(text),
                ..
            }) => {
                log::debug!("{path}: showing the locally modified version");
                text
            }
            _ => match load_base(state, &path).await {
                Ok(Loaded::Text(text)) => text,
                Ok(Loaded::Unavailable(reason)) => return unavailable(reason),
                Err(error) => {
                    log::error!("could not open {path}: {error}");
                    return unavailable(error);
                }
            },
        };
        let still_open = state.tabs.with_untracked(|tabs| tabs.contains(&path));
        if !still_open {
            log::debug!("{path} was closed while it was loading");
            return;
        }
        if !editor::has_model(&path) {
            editor::create_model(&path, &content);
        }
    }
    if !is_current() {
        log::debug!("{path} finished loading after another tab was selected");
        return;
    }

    if deleted || state.diff_mode.get_untracked() {
        let original = if in_base {
            match load_base(state, &path).await {
                Ok(Loaded::Text(text)) => text,
                Ok(Loaded::Unavailable(reason)) => return unavailable(reason),
                Err(error) => {
                    log::error!("could not load the repository version of {path}: {error}");
                    return unavailable(error);
                }
            }
        } else {
            String::new()
        };
        if !is_current() {
            return;
        }
        let language = editor::show_diff(&path, &original, deleted);
        state.diff_mode.set(true);
        state.language.set(language);
        log::debug!("{path}: diff against the repository version shown");
    } else {
        let language = editor::show_file(&path);
        log::debug!("{path}: shown as {language}");
        state.language.set(language);
    }
}

/// Shows whatever tab is active. Called once the editor has finished loading.
pub async fn show_active(state: AppState) {
    if !state.editor_ready.get_untracked() {
        return;
    }
    if let Some(path) = state.active.get_untracked() {
        show(state, path).await;
    }
}

pub fn close_tab(state: AppState, path: &str) {
    if state.editor_ready.get_untracked() {
        // Make sure the last keystrokes are recorded before the model goes away.
        editor::flush();
        editor::close_file(path);
    }
    let mut neighbour = None;
    state.tabs.update(|tabs| {
        if let Some(index) = tabs.iter().position(|tab| tab == path) {
            tabs.remove(index);
            neighbour = tabs.get(index.min(tabs.len().saturating_sub(1))).cloned();
        }
    });
    log::debug!("closed tab {path}");

    let was_active = state
        .active
        .with_untracked(|active| active.as_deref() == Some(path));
    if was_active {
        match neighbour {
            Some(next) => spawn_local(open_file(state, next, false)),
            None => {
                state.active.set(None);
                state.placeholder.set(None);
                state.language.set(String::new());
            }
        }
    }
}

// ---- editing --------------------------------------------------------------------

/// Stores the working-set entry for `path`, or removes it if there is none.
fn persist_working(state: AppState, path: &str) {
    let Some(id) = state
        .workspace
        .with_untracked(|ws| ws.as_ref().map(Workspace::id))
    else {
        return;
    };
    let file = state
        .working
        .with_untracked(|working| working.get(path).cloned());
    let path = path.to_string();
    storage::spawn("storing a local change", async move {
        match file {
            Some(file) => storage::put_working(&id, &path, &file).await,
            None => storage::delete_working(&id, &path).await,
        }
    });
}

/// Called by the editor (debounced) whenever a file's text changes.
pub fn on_editor_change(state: AppState, path: String, content: String) {
    let bytes = content.len();
    let was_dirty = state
        .working
        .with_untracked(|working| working.contains_key(&path));
    crate::helper::notify_edit(state, &path, Some(&content));
    let outcome = state.workspace.with_untracked(|ws| {
        let ws = ws.as_ref()?;
        let mut outcome = None;
        state.working.update(|working| {
            outcome = Some(changes::record_edit(&ws.base, working, &path, content));
        });
        outcome
    });
    let Some(outcome) = outcome else {
        return;
    };
    match (outcome, was_dirty) {
        (changes::EditOutcome::Dirty, false) => log::info!("{path} is now modified"),
        (changes::EditOutcome::Clean, true) => {
            log::info!("{path} matches the repository again; no longer modified")
        }
        _ => {}
    }
    log::trace!("edit {path}: {bytes} bytes, {outcome:?}");
    if outcome == changes::EditOutcome::Dirty || was_dirty {
        persist_working(state, &path);
    }
}

pub fn toggle_dir(state: AppState, path: &str) {
    state.expanded.update(|expanded| {
        if !expanded.remove(path) {
            expanded.insert(path.to_string());
        }
    });
}

/// Creates an empty file at the path the user typed and opens it.
pub fn create_file(state: AppState, input: &str) -> Result<(), String> {
    if state.locked_out.get_untracked() {
        return Err("Another tab of this browser is editing this repository.".to_string());
    }
    let path = tree::validate_new_path(input)?;
    let live = state.workspace.with_untracked(|ws| {
        ws.as_ref().map(|ws| {
            state
                .working
                .with_untracked(|working| changes::live_paths(&ws.base, working))
        })
    });
    let Some(live) = live else {
        return Err("Open a repository first.".into());
    };

    if live.contains(&path) {
        return Err(format!("{path} already exists."));
    }
    let as_folder = format!("{path}/");
    if live.iter().any(|existing| existing.starts_with(&as_folder)) {
        return Err(format!("{path} is a folder."));
    }
    if let Some(file) = tree::ancestors(&path)
        .into_iter()
        .find(|dir| live.contains(dir))
    {
        return Err(format!(
            "{file} is a file, so nothing can be created inside it."
        ));
    }

    state.workspace.with_untracked(|ws| {
        if let Some(ws) = ws {
            state.working.update(|working| {
                changes::record_edit(&ws.base, working, &path, String::new());
            });
        }
    });
    persist_working(state, &path);
    crate::helper::notify_edit(state, &path, Some(""));
    state
        .expanded
        .update(|expanded| expanded.extend(tree::ancestors(&path)));
    log::info!("created {path}");
    spawn_local(open_file(state, path, false));
    Ok(())
}

pub fn delete_file(state: AppState, path: &str) {
    if state.locked_out.get_untracked() {
        state.notify(
            ToastKind::Error,
            "Another tab of this browser is editing this repository.".to_string(),
        );
        return;
    }
    close_tab_if_open(state, path);
    let removed = state.workspace.with_untracked(|ws| {
        let Some(ws) = ws else { return false };
        let mut removed = false;
        state.working.update(|working| {
            removed = changes::record_delete(&ws.base, working, path);
        });
        removed
    });
    if removed {
        persist_working(state, path);
        crate::helper::notify_edit(state, path, None);
        log::info!("deleted {path} (not committed yet)");
    }
}

// ---- changes made in the helper's folder ---------------------------------------------

/// A command in the terminal changed `path` in the folder (`None`: removed
/// it). Recorded like an edit made here, except that it is not sent back.
pub fn apply_folder_change(state: AppState, path: &str, content: Option<String>) {
    if state.workspace.with_untracked(Option::is_none) {
        return;
    }
    match content {
        Some(text) => {
            let bytes = text.len();
            let was_dirty = state
                .working
                .with_untracked(|working| working.contains_key(path));
            if state.editor_ready.get_untracked() && editor::has_model(path) {
                editor::set_content(path, &text);
            }
            let mut outcome = changes::EditOutcome::Clean;
            state.workspace.with_untracked(|ws| {
                if let Some(ws) = ws {
                    state.working.update(|working| {
                        outcome = changes::record_edit(&ws.base, working, path, text);
                    });
                }
            });
            if outcome == changes::EditOutcome::Dirty || was_dirty {
                persist_working(state, path);
            }
            log::info!(
                "{path} was changed in the terminal ({bytes} bytes; {})",
                match outcome {
                    changes::EditOutcome::Dirty => "differs from the repository",
                    changes::EditOutcome::Clean => "same as the repository",
                }
            );
        }
        None => {
            close_tab_if_open(state, path);
            let removed = state.workspace.with_untracked(|ws| {
                let Some(ws) = ws else { return false };
                let mut removed = false;
                state.working.update(|working| {
                    removed = changes::record_delete(&ws.base, working, path);
                });
                removed
            });
            if removed {
                persist_working(state, path);
                log::info!("{path} was removed in the terminal");
            }
        }
    }
}

/// The terminal pushed or pulled: GitHub's branch is at `sha`, and so is the
/// folder. Brings the editor there too.
pub async fn follow_folder(state: AppState, sha: String) {
    let Some(workspace) = state.workspace.get_untracked() else {
        return;
    };
    if workspace.head_sha == sha {
        return;
    }
    if state.busy.with_untracked(Option::is_some) {
        log::info!("busy; the new commits will be picked up by the next sync");
        state.remote_ahead.set(true);
        return;
    }
    if state.editor_ready.get_untracked() {
        editor::flush();
    }
    let client = client_for(&workspace);
    let branch = workspace.branch.clone();
    let result = with_busy(
        state,
        "Catching up with the terminal…",
        pull(state, &client, workspace, sha.clone()),
    )
    .await;
    match result {
        Ok(_) => state.notify(
            ToastKind::Success,
            format!(
                "{branch} is now at {} (moved from the terminal).",
                git::short(&sha)
            ),
        ),
        Err(error) => {
            log::error!("could not catch up with the terminal: {error}");
            state.remote_ahead.set(true);
        }
    }
}

fn close_tab_if_open(state: AppState, path: &str) {
    if state
        .tabs
        .with_untracked(|tabs| tabs.iter().any(|tab| tab == path))
    {
        close_tab(state, path);
    }
}

/// Throws away the local change to `path`, returning to the repository version.
pub fn discard_change(state: AppState, path: &str) {
    let in_base = state
        .workspace
        .with_untracked(|ws| ws.as_ref().is_some_and(|ws| ws.base.contains_key(path)));
    let was_active = state
        .active
        .with_untracked(|active| active.as_deref() == Some(path));
    let is_open = state
        .tabs
        .with_untracked(|tabs| tabs.iter().any(|tab| tab == path));

    // Drop the editor's copy first: it also cancels any change notification
    // still on its way, which would otherwise re-create the change.
    if state.editor_ready.get_untracked() {
        editor::close_file(path);
    }
    state.working.update(|working| {
        working.remove(path);
    });
    persist_working(state, path);
    crate::helper::notify_revert(state, path);
    log::info!("discarded the local change to {path}");

    if !in_base {
        // The file only existed locally.
        close_tab_if_open(state, path);
    } else if is_open && was_active {
        // Reload the repository version into the editor.
        spawn_local(open_file(state, path.to_string(), false));
    }
}

/// Resolves a conflict in favour of the local version.
pub fn keep_mine(state: AppState, path: &str) {
    state.workspace.with_untracked(|ws| {
        if let Some(ws) = ws {
            state
                .working
                .update(|working| changes::keep_mine(&ws.base, working, path));
        }
    });
    persist_working(state, path);
    log::info!("{path}: conflict resolved by keeping the local version");
}

// ---- pulling ------------------------------------------------------------------------

/// Moves the workspace to `head_sha`, keeping local changes on top.
async fn pull(
    state: AppState,
    client: &Client,
    old: Workspace,
    head_sha: String,
) -> Result<Workspace, String> {
    let started = now_ms();
    let (tree_sha, base, truncated) = snapshot(client, &head_sha)
        .await
        .map_err(|e| e.to_string())?;

    let changed: Vec<String> = old
        .base
        .iter()
        .filter(|(path, entry)| base.get(*path).is_some_and(|new| new.sha != entry.sha))
        .map(|(path, _)| path.clone())
        .collect();
    let removed: Vec<String> = old
        .base
        .keys()
        .filter(|path| !base.contains_key(*path))
        .cloned()
        .collect();
    let added = base
        .keys()
        .filter(|path| !old.base.contains_key(*path))
        .count();
    log::info!(
        "pulled {} → {}: {} changed, {added} added, {} removed",
        git::short(&old.head_sha),
        git::short(&head_sha),
        changed.len(),
        removed.len()
    );

    let id = old.id();
    let workspace = Workspace {
        head_sha,
        tree_sha,
        base,
        truncated,
        ..old
    };

    let mut stale = Vec::new();
    state
        .working
        .update(|working| stale = changes::prune(&workspace.base, working));
    if !stale.is_empty() {
        log::info!(
            "{} local change(s) are already in the repository and were dropped: {}",
            stale.len(),
            stale.join(", ")
        );
        if let Err(error) = storage::clear_working(&id, &stale).await {
            log::error!("could not remove stale stored changes: {error}");
        }
    }

    state.workspace.set(Some(workspace.clone()));
    state.remote_ahead.set(false);
    crate::helper::notify_head(state, &workspace);
    if let Err(error) = storage::save_workspace(&workspace).await {
        log::error!("could not save the workspace: {error}");
    }

    for change in state.changes.get_untracked() {
        if change.conflict {
            log::warn!(
                "conflict: {} changed on GitHub and locally. Review it in Source Control.",
                change.path
            );
        }
    }

    // Open files the user has not touched must show the new content.
    let dirty = |path: &String| state.working.with_untracked(|w| w.contains_key(path));
    let active = state.active.get_untracked();
    let mut reload_active = false;
    for path in changed.iter().filter(|path| !dirty(path)) {
        if editor::has_model(path) {
            log::debug!("{path} changed on GitHub; reloading it");
            editor::close_file(path);
            reload_active |= active.as_ref() == Some(path);
        }
    }
    for path in removed.iter().filter(|path| !dirty(path)) {
        if state.tabs.with_untracked(|tabs| tabs.contains(path)) {
            log::info!("{path} was deleted on GitHub; closing its tab");
            close_tab(state, path);
        }
    }
    if reload_active || state.diff_mode.get_untracked() {
        show_active(state).await;
    }

    log::debug!("pull finished in {:.0}ms", now_ms() - started);
    Ok(workspace)
}

/// Checks GitHub for new commits on the branch and pulls them in.
pub async fn sync(state: AppState) -> Result<(), String> {
    let Some(workspace) = state.workspace.get_untracked() else {
        return Err("Open a repository first.".into());
    };
    if state.editor_ready.get_untracked() {
        editor::flush();
    }
    let client = client_for(&workspace);
    log::info!("sync: checking {} for new commits", workspace.branch);

    with_busy(state, "Checking GitHub for new commits…", async {
        let head = client
            .branch_head(&workspace.branch)
            .await
            .map_err(|e| e.to_string())?;
        if head == workspace.head_sha {
            log::info!("sync: already up to date at {}", git::short(&head));
            state.remote_ahead.set(false);
            state.notify(ToastKind::Info, "Already up to date.");
            return Ok(());
        }
        let branch = workspace.branch.clone();
        let pulled = pull(state, &client, workspace, head).await?;
        let conflicts = state
            .changes
            .with_untracked(|changes| changes.iter().filter(|c| c.conflict).count());
        if conflicts > 0 {
            state.notify(
                ToastKind::Error,
                format!(
                    "Pulled {branch} to {}. {conflicts} of your changed files also changed on \
                     GitHub; resolve them in Source Control.",
                    git::short(&pulled.head_sha)
                ),
            );
        } else {
            state.notify(
                ToastKind::Success,
                format!("Pulled {branch} to {}.", git::short(&pulled.head_sha)),
            );
        }
        Ok(())
    })
    .await
}

// ---- committing ------------------------------------------------------------------------

fn validate_branch_name(name: &str) -> Result<(), String> {
    let bad = name.is_empty()
        || name.starts_with(['-', '/'])
        || name.ends_with(['/', '.'])
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.ends_with(".lock")
        || name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c));
    if bad {
        Err(format!("\"{name}\" is not a valid branch name."))
    } else {
        Ok(())
    }
}

/// Commits every pending change and pushes it: to the workspace's branch, or,
/// if `new_branch` is given, to a new branch created from it.
///
/// The commit is built entirely through GitHub's Git Data API:
/// 1. read the branch head (and pull first if it moved)
/// 2. upload each changed file as a blob
/// 3. create a tree with those blobs layered on the current tree
/// 4. create a commit pointing at that tree
/// 5. move the branch to the commit (never forced)
pub async fn commit_and_push(
    state: AppState,
    message: String,
    new_branch: Option<String>,
) -> Result<PushedCommit, String> {
    if state.locked_out.get_untracked() {
        return Err("Another tab of this browser is editing this repository; take over or reload to commit.".to_string());
    }
    let message = message.trim().to_string();
    if message.is_empty() {
        return Err("Enter a commit message.".into());
    }
    if let Some(name) = &new_branch {
        validate_branch_name(name)?;
    }
    let Some(workspace) = state.workspace.get_untracked() else {
        return Err("Open a repository first.".into());
    };
    let client = client_for(&workspace);
    if client.token.is_none() {
        return Err("Committing needs a GitHub token. Add one under \"Open repository\".".into());
    }
    if new_branch.is_none() && crate::helper::folder_unpushed(state) {
        return Err(
            "The terminal has commits that are not on GitHub yet. Run `git push` there first, \
             so this commit goes on top of them."
                .into(),
        );
    }
    if state.editor_ready.get_untracked() {
        editor::flush();
    }

    let started = now_ms();
    let target = new_branch
        .clone()
        .unwrap_or_else(|| workspace.branch.clone());
    log::info!(
        "commit: starting; {} pending change(s), target branch {target}",
        state.changes.with_untracked(Vec::len)
    );

    let result = with_busy(state, "Committing and pushing…", async {
        // 1. Where is the branch now?
        log::info!("commit [1/5] reading the head of {}", workspace.branch);
        let head = client
            .branch_head(&workspace.branch)
            .await
            .map_err(|e| e.to_string())?;
        let workspace = if head == workspace.head_sha {
            log::debug!("commit: branch is where this workspace expects it ({})", git::short(&head));
            workspace
        } else {
            log::warn!(
                "commit: {} moved on GitHub ({} → {}); pulling before committing",
                workspace.branch,
                git::short(&workspace.head_sha),
                git::short(&head)
            );
            pull(state, &client, workspace, head).await?
        };

        let working = state.working.get_untracked();
        let plan = changes::plan_commit(&workspace.base, &working).map_err(|error| match error {
            PlanError::NothingToCommit => "There are no changes to commit.".to_string(),
            PlanError::Conflicts(paths) => format!(
                "Not committed: {} also changed on GitHub. Resolve the conflict in Source \
                 Control (keep yours or discard), then commit again.",
                paths.join(", ")
            ),
        })?;

        // 2. Upload contents.
        let uploads = plan.iter().filter(|change| change.content.is_some()).count();
        log::info!(
            "commit [2/5] uploading {uploads} file(s); {} deletion(s)",
            plan.len() - uploads
        );
        let mut blob_shas = BTreeMap::new();
        let mut uploaded = 0;
        for change in &plan {
            let Some(content) = &change.content else {
                log::info!("commit:   D {}", change.path);
                continue;
            };
            uploaded += 1;
            let sha = client.create_blob(content).await.map_err(|e| e.to_string())?;
            log::info!(
                "commit:   {} {} ({} bytes) → blob {} [{uploaded}/{uploads}]",
                change.kind.letter(),
                change.path,
                content.len(),
                git::short(&sha)
            );
            if change.expected_sha.as_deref() != Some(sha.as_str()) {
                log::warn!(
                    "commit: GitHub stored {} as {} but it hashes locally to {}",
                    change.path,
                    git::short(&sha),
                    git::short(change.expected_sha.as_deref().unwrap_or("?"))
                );
            }
            blob_shas.insert(change.path.clone(), sha);
        }

        // 3. Tree.
        log::info!(
            "commit [3/5] creating a tree on top of {}",
            git::short(&workspace.tree_sha)
        );
        let entries: Vec<NewTreeEntry> = plan
            .iter()
            .map(|change| NewTreeEntry {
                path: change.path.clone(),
                mode: change.mode.clone(),
                kind: "blob",
                sha: blob_shas.get(&change.path).cloned(),
            })
            .collect();
        let tree_sha = client
            .create_tree(&workspace.tree_sha, &entries)
            .await
            .map_err(|e| e.to_string())?;

        // 4. Commit.
        log::info!(
            "commit [4/5] creating the commit (tree {}, parent {})",
            git::short(&tree_sha),
            git::short(&workspace.head_sha)
        );
        let commit = client
            .create_commit(&message, &tree_sha, &workspace.head_sha)
            .await
            .map_err(|e| e.to_string())?;

        // 5. Move the branch.
        match &new_branch {
            Some(name) => {
                log::info!("commit [5/5] creating branch {name} at {}", git::short(&commit.sha));
                client.create_ref(name, &commit.sha).await.map_err(|e| match e.status() {
                    Some(422) => format!("Branch \"{name}\" already exists (or the name is not allowed)."),
                    _ => e.to_string(),
                })?;
            }
            None => {
                log::info!(
                    "commit [5/5] moving {} to {}",
                    workspace.branch,
                    git::short(&commit.sha)
                );
                client
                    .update_ref(&workspace.branch, &commit.sha)
                    .await
                    .map_err(|e| match e.status() {
                        Some(422) => format!(
                            "GitHub refused to move {}: someone pushed while this commit was \
                             being built, or the branch is protected. Sync and commit again, or \
                             push to a new branch.",
                            workspace.branch
                        ),
                        _ => e.to_string(),
                    })?;
            }
        }

        // The push is done. Bring local state in line with it.
        let old_id = workspace.id();
        let mut pushed = workspace;
        changes::apply_commit(&mut pushed.base, &plan, &blob_shas);
        pushed.head_sha = commit.sha.clone();
        pushed.tree_sha = tree_sha;
        if let Some(name) = &new_branch {
            pushed.branch = name.clone();
        }
        let new_id = pushed.id();

        for change in &plan {
            if let (Some(content), Some(sha)) = (&change.content, blob_shas.get(&change.path)) {
                if let Err(error) =
                    storage::put_blob(sha, &CachedBlob::Text(content.clone())).await
                {
                    log::warn!("could not cache {}: {error}", change.path);
                }
            }
        }

        // Anything typed while the push was in flight is a new change on top
        // of what was just committed.
        let committed: Vec<String> = plan.iter().map(|change| change.path.clone()).collect();
        let mut still_dirty = Vec::new();
        state.working.update(|working| {
            for change in &plan {
                let unchanged_since = working
                    .get(&change.path)
                    .is_some_and(|file| file.content == change.content);
                if unchanged_since {
                    working.remove(&change.path);
                } else if let Some(file) = working.get_mut(&change.path) {
                    file.base_sha = blob_shas.get(&change.path).cloned();
                    still_dirty.push(change.path.clone());
                }
            }
        });
        if let Err(error) = storage::clear_working(&old_id, &committed).await {
            log::error!("could not clear the committed changes from storage: {error}");
        }
        let html_url = if commit.html_url.is_empty() {
            format!("{}/commit/{}", pushed.html_url, commit.sha)
        } else {
            commit.html_url.clone()
        };
        if let Err(error) = storage::save_workspace(&pushed).await {
            log::error!("could not save the workspace: {error}");
        }
        if new_id == old_id {
            crate::helper::notify_head(state, &pushed);
        }
        state.workspace.set(Some(pushed));
        if new_id != old_id {
            // On a new branch every remaining change is stored under its id.
            let remaining: Vec<String> = state.working.with_untracked(|w| w.keys().cloned().collect());
            for path in &remaining {
                persist_working(state, path);
            }
            if let Err(error) = storage::clear_working(&old_id, &remaining).await {
                log::error!("could not move stored changes to the new branch: {error}");
            }
            // The stored session and the recent-repository entry follow the
            // new branch, and the address names it from here on.
            if let Err(error) = storage::rename_workspace(&old_id, &new_id).await {
                log::error!("could not move the stored workspace to the new branch: {error}");
            }
            if let Some(opened) = route::Route::from_id(&new_id) {
                route::push(&opened);
            }
        } else {
            for path in &still_dirty {
                persist_working(state, path);
            }
        }
        if !still_dirty.is_empty() {
            log::info!(
                "{} file(s) were edited during the push and remain modified: {}",
                still_dirty.len(),
                still_dirty.join(", ")
            );
        }
        if state.diff_mode.get_untracked() {
            show_active(state).await;
        }

        let summary = plan.iter().fold([0usize; 3], |mut counts, change| {
            counts[match change.kind {
                ChangeKind::Added => 0,
                ChangeKind::Modified => 1,
                ChangeKind::Deleted => 2,
            }] += 1;
            counts
        });
        log::info!(
            "commit: pushed {} to {target} in {:.0}ms ({} added, {} modified, {} deleted): {html_url}",
            git::short(&commit.sha),
            now_ms() - started,
            summary[0],
            summary[1],
            summary[2]
        );
        Ok(PushedCommit {
            sha: commit.sha,
            url: html_url,
            branch: target.clone(),
        })
    })
    .await;

    match &result {
        Ok(pushed) => {
            state.last_commit.set(Some(pushed.clone()));
            state.notify_with_link(
                ToastKind::Success,
                format!("Pushed {} to {}.", git::short(&pushed.sha), pushed.branch),
                Some(("View on GitHub".to_string(), pushed.url.clone())),
            );
        }
        Err(error) => log::error!("commit: failed after {:.0}ms: {error}", now_ms() - started),
    }
    result
}
