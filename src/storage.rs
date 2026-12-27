//! Everything the app keeps in the browser.
//!
//! IndexedDB (database `ferrocode`) holds three stores:
//! * `meta`    – the stored workspaces (`workspace:<owner/repo@branch>`),
//!   their UI sessions (`session:<id>`), and the recent-repository list
//! * `blobs`   – file contents fetched from GitHub, keyed by blob SHA
//!   (content-addressed, so an entry can never go stale)
//! * `working` – uncommitted changes, keyed by `<workspace id>\n<path>`
//!
//! The access token lives in `localStorage`.
//!
//! Every stored workspace is keyed by its id, so several repositories can
//! be kept at once — one per browser tab — and uncommitted edits survive
//! closing a tab.

use std::cell::RefCell;
use std::rc::Rc;

use ferrocode_core::changes::{WorkingFile, WorkingSet};
use rexie::{ObjectStore, Rexie, TransactionMode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use wasm_bindgen::JsValue;

use crate::logging::now_ms;
use crate::state::{Session, Workspace};

const DB_NAME: &str = "ferrocode";
const DB_VERSION: u32 = 1;
const META: &str = "meta";
const BLOBS: &str = "blobs";
const WORKING: &str = "working";

const WORKSPACE_KEY: &str = "workspace";
const SESSION_KEY: &str = "session";
const RECENTS_KEY: &str = "recents";
/// How many repositories the welcome screen keeps track of.
const RECENTS_KEPT: usize = 20;
const TOKEN_KEY: &str = "ferrocode.token";
const API_BASE_KEY: &str = "ferrocode.api_base";

/// A repository kept in the recent list, with when it was last opened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    /// A workspace id: `owner/repo@branch`.
    pub id: String,
    pub opened_ms: u64,
}

/// The stored form of a file fetched from GitHub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CachedBlob {
    Text(String),
    /// Not valid UTF-8 text; only the size is remembered.
    Binary(u64),
}

thread_local! {
    static DB: RefCell<Option<Rc<Rexie>>> = const { RefCell::new(None) };
}

fn describe(error: impl std::fmt::Display) -> String {
    format!("browser storage error: {error}")
}

async fn db() -> Result<Rc<Rexie>, String> {
    if let Some(open) = DB.with(|cell| cell.borrow().clone()) {
        return Ok(open);
    }
    let started = now_ms();
    let opened = Rexie::builder(DB_NAME)
        .version(DB_VERSION)
        .add_object_store(ObjectStore::new(META))
        .add_object_store(ObjectStore::new(BLOBS))
        .add_object_store(ObjectStore::new(WORKING))
        .build()
        .await
        .map_err(describe)?;
    log::debug!(
        "opened IndexedDB \"{DB_NAME}\" v{DB_VERSION} in {:.0}ms",
        now_ms() - started
    );
    let opened = Rc::new(opened);
    DB.with(|cell| *cell.borrow_mut() = Some(opened.clone()));
    Ok(opened)
}

async fn put<T: Serialize>(store: &str, key: &str, value: &T) -> Result<usize, String> {
    let json = serde_json::to_string(value).map_err(describe)?;
    let size = json.len();
    let db = db().await?;
    let tx = db
        .transaction(&[store], TransactionMode::ReadWrite)
        .map_err(describe)?;
    tx.store(store)
        .map_err(describe)?
        .put(&JsValue::from_str(&json), Some(&JsValue::from_str(key)))
        .await
        .map_err(describe)?;
    tx.done().await.map_err(describe)?;
    Ok(size)
}

async fn get<T: DeserializeOwned>(store: &str, key: &str) -> Result<Option<T>, String> {
    let db = db().await?;
    let tx = db
        .transaction(&[store], TransactionMode::ReadOnly)
        .map_err(describe)?;
    let value = tx
        .store(store)
        .map_err(describe)?
        .get(JsValue::from_str(key))
        .await
        .map_err(describe)?;
    match value.and_then(|value| value.as_string()) {
        Some(json) => serde_json::from_str(&json).map(Some).map_err(describe),
        None => Ok(None),
    }
}

async fn delete(store: &str, key: &str) -> Result<(), String> {
    let db = db().await?;
    let tx = db
        .transaction(&[store], TransactionMode::ReadWrite)
        .map_err(describe)?;
    tx.store(store)
        .map_err(describe)?
        .delete(JsValue::from_str(key))
        .await
        .map_err(describe)?;
    tx.done().await.map_err(describe)?;
    Ok(())
}

// ---- workspaces and sessions ----------------------------------------------

/// Every stored workspace is kept under its id, so several repositories
/// (one per browser tab) can be stored at once.
fn workspace_key(id: &str) -> String {
    format!("{WORKSPACE_KEY}:{id}")
}

fn session_key(id: &str) -> String {
    format!("{SESSION_KEY}:{id}")
}

pub async fn save_workspace(workspace: &Workspace) -> Result<(), String> {
    let size = put(META, &workspace_key(&workspace.id()), workspace).await?;
    log::debug!(
        "saved workspace {} ({} files, {size} bytes)",
        workspace.id(),
        workspace.base.len()
    );
    Ok(())
}

pub async fn load_workspace(id: &str) -> Result<Option<Workspace>, String> {
    get(META, &workspace_key(id)).await
}

/// A workspace stored for `owner/repo`, whatever branch: the newest
/// matching entry in the recent list. For routes that name a repository
/// but leave the branch to GitHub's default.
pub async fn load_branchless_workspace(owner: &str, repo: &str) -> Result<Option<Workspace>, String> {
    let prefix = format!("{owner}/{repo}@");
    let recent = recents()
        .await?
        .into_iter()
        .find(|recent| recent.id.starts_with(&prefix));
    match recent {
        Some(recent) => load_workspace(&recent.id).await,
        None => Ok(None),
    }
}

/// Removes a stored workspace, its session, its uncommitted changes and its
/// entry in the recent list.
pub async fn forget_workspace(id: &str) -> Result<(), String> {
    delete(META, &workspace_key(id)).await?;
    delete(META, &session_key(id)).await?;
    let removed = clear_all_working(id).await?;
    let list: Vec<Recent> = recents()
        .await?
        .into_iter()
        .filter(|recent| recent.id != id)
        .collect();
    put(META, RECENTS_KEY, &list).await?;
    log::info!(
        "forgot {id} (removed {removed} stored change(s)); its files are gone from this browser"
    );
    Ok(())
}

/// A commit switched branches: the stored session and the recent-repository
/// entry move from `old_id` to `new_id`. The caller has already stored the
/// workspace under its new id; the old copy is removed.
pub async fn rename_workspace(old_id: &str, new_id: &str) -> Result<(), String> {
    if let Some(session) = get::<Session>(META, &session_key(old_id)).await? {
        put(META, &session_key(new_id), &session).await?;
        delete(META, &session_key(old_id)).await?;
    }
    delete(META, &workspace_key(old_id)).await?;
    let mut list = recents().await?;
    if let Some(recent) = list.iter_mut().find(|recent| recent.id == old_id) {
        recent.id = new_id.to_string();
    }
    put(META, RECENTS_KEY, &list).await?;
    log::debug!("the stored workspace moved from {old_id} to {new_id}");
    Ok(())
}

/// The repositories this browser has opened, newest first.
pub async fn recents() -> Result<Vec<Recent>, String> {
    Ok(get::<Vec<Recent>>(META, RECENTS_KEY)
        .await?
        .unwrap_or_default())
}

/// Marks `id` as opened now, adding it to (or moving it up in) the recent
/// list.
pub async fn touch_recent(id: &str) -> Result<(), String> {
    let mut list: Vec<Recent> = recents()
        .await?
        .into_iter()
        .filter(|recent| recent.id != id)
        .chain(std::iter::once(Recent {
            id: id.to_string(),
            opened_ms: now_ms() as u64,
        }))
        .collect();
    list.sort_by_key(|recent| std::cmp::Reverse(recent.opened_ms));
    list.truncate(RECENTS_KEPT);
    put(META, RECENTS_KEY, &list).await?;
    log::trace!("{id} is now the most recently opened repository");
    Ok(())
}

/// A recent repository as the welcome screen shows it: when it was last
/// opened, and how many uncommitted changes are still stored here.
#[derive(Debug, Clone, PartialEq)]
pub struct RecentEntry {
    /// A workspace id: `owner/repo@branch`.
    pub id: String,
    pub opened_ms: u64,
    /// Uncommitted changes stored in this browser.
    pub changes: usize,
}

/// The recent list, each entry with its uncommitted-change count — one scan
/// of the stored changes, so the welcome screen fills in one go.
pub async fn recent_entries() -> Result<Vec<RecentEntry>, String> {
    let list = recents().await?;
    let db = db().await?;
    let tx = db
        .transaction(&[WORKING], TransactionMode::ReadOnly)
        .map_err(describe)?;
    let entries = tx
        .store(WORKING)
        .map_err(describe)?
        .scan(None, None, None, None)
        .await
        .map_err(describe)?;
    // Stored changes are keyed "workspace id\npath", and a path cannot
    // contain a newline, so the id is everything before the first one.
    let mut counts = std::collections::HashMap::new();
    for (key, _) in entries {
        let Some(key) = key.as_string() else { continue };
        let id = key.split('\n').next().unwrap_or_default();
        *counts.entry(id.to_string()).or_default() += 1;
    }
    Ok(list
        .into_iter()
        .map(|recent| RecentEntry {
            changes: counts.get(&recent.id).copied().unwrap_or(0),
            id: recent.id,
            opened_ms: recent.opened_ms,
        })
        .collect())
}

/// Moves the single workspace the app stored before addresses named
/// repositories into the per-repository layout. Runs at most once.
pub async fn migrate_stored_workspace() -> Result<(), String> {
    let Some(old) = get::<Workspace>(META, WORKSPACE_KEY).await? else {
        return Ok(());
    };
    let id = old.id();
    put(META, &workspace_key(&id), &old).await?;
    if let Some(session) = get::<Session>(META, SESSION_KEY).await? {
        put(META, &session_key(&id), &session).await?;
    }
    delete(META, WORKSPACE_KEY).await?;
    delete(META, SESSION_KEY).await?;
    touch_recent(&id).await?;
    log::info!("moved the stored workspace to the per-repository layout: {id}");
    Ok(())
}

pub async fn save_session(workspace_id: &str, session: &Session) -> Result<(), String> {
    put(META, &session_key(workspace_id), session).await?;
    log::trace!(
        "saved the session for {workspace_id} ({} tabs, {} expanded folders)",
        session.tabs.len(),
        session.expanded.len()
    );
    Ok(())
}

pub async fn load_session(workspace_id: &str) -> Result<Option<Session>, String> {
    get(META, &session_key(workspace_id)).await
}

// ---- blob cache ------------------------------------------------------------

pub async fn get_blob(sha: &str) -> Result<Option<CachedBlob>, String> {
    get(BLOBS, sha).await
}

pub async fn put_blob(sha: &str, blob: &CachedBlob) -> Result<(), String> {
    let size = put(BLOBS, sha, blob).await?;
    log::trace!("cached blob {sha} ({size} bytes)");
    Ok(())
}

// ---- uncommitted changes ---------------------------------------------------

fn working_key(workspace_id: &str, path: &str) -> String {
    format!("{workspace_id}\n{path}")
}

pub async fn put_working(workspace_id: &str, path: &str, file: &WorkingFile) -> Result<(), String> {
    let size = put(WORKING, &working_key(workspace_id, path), file).await?;
    log::debug!("stored local change to {path} ({size} bytes)");
    Ok(())
}

pub async fn delete_working(workspace_id: &str, path: &str) -> Result<(), String> {
    delete(WORKING, &working_key(workspace_id, path)).await?;
    log::debug!("removed stored local change to {path}");
    Ok(())
}

/// All uncommitted changes stored for one workspace.
pub async fn load_working(workspace_id: &str) -> Result<WorkingSet, String> {
    let started = now_ms();
    let db = db().await?;
    let tx = db
        .transaction(&[WORKING], TransactionMode::ReadOnly)
        .map_err(describe)?;
    let entries = tx
        .store(WORKING)
        .map_err(describe)?
        .scan(None, None, None, None)
        .await
        .map_err(describe)?;

    let prefix = format!("{workspace_id}\n");
    let mut working = WorkingSet::new();
    for (key, value) in entries {
        let (Some(key), Some(json)) = (key.as_string(), value.as_string()) else {
            continue;
        };
        let Some(path) = key.strip_prefix(&prefix) else {
            continue;
        };
        match serde_json::from_str::<WorkingFile>(&json) {
            Ok(file) => {
                working.insert(path.to_string(), file);
            }
            Err(error) => log::warn!("ignoring unreadable stored change for {path}: {error}"),
        }
    }
    log::debug!(
        "loaded {} stored local change(s) for {workspace_id} in {:.0}ms",
        working.len(),
        now_ms() - started
    );
    Ok(working)
}

/// Removes every stored change of one workspace (after a commit).
pub async fn clear_working(workspace_id: &str, paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let db = db().await?;
    let tx = db
        .transaction(&[WORKING], TransactionMode::ReadWrite)
        .map_err(describe)?;
    let store = tx.store(WORKING).map_err(describe)?;
    for path in paths {
        store
            .delete(JsValue::from_str(&working_key(workspace_id, path)))
            .await
            .map_err(describe)?;
    }
    tx.done().await.map_err(describe)?;
    log::debug!(
        "removed {} stored local change(s) for {workspace_id}",
        paths.len()
    );
    Ok(())
}

/// Removes every stored change of one workspace, whatever the paths.
/// Returns how many were removed.
/// Clears every stored uncommitted change of one workspace, returning how
/// many were removed.
async fn clear_all_working(workspace_id: &str) -> Result<usize, String> {
    let db = db().await?;
    let tx = db
        .transaction(&[WORKING], TransactionMode::ReadWrite)
        .map_err(describe)?;
    let store = tx.store(WORKING).map_err(describe)?;
    let entries = store
        .scan(None, None, None, None)
        .await
        .map_err(describe)?;
    let prefix = format!("{workspace_id}\n");
    let mut removed = 0;
    for (key, _) in entries {
        let Some(key) = key.as_string() else {
            continue;
        };
        if key.starts_with(&prefix) {
            store
                .delete(JsValue::from_str(&key))
                .await
                .map_err(describe)?;
            removed += 1;
        }
    }
    tx.done().await.map_err(describe)?;
    Ok(removed)
}

// ---- token and settings (localStorage) --------------------------------------

fn local_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

/// The GitHub token, if one is saved in this browser.
pub fn token() -> Option<String> {
    local_storage()?
        .get_item(TOKEN_KEY)
        .ok()
        .flatten()
        .filter(|token| !token.is_empty())
}

pub fn set_token(token: &str) {
    let Some(storage) = local_storage() else {
        log::error!("localStorage is unavailable; the token cannot be saved");
        return;
    };
    let token = token.trim();
    if token.is_empty() {
        let _ = storage.remove_item(TOKEN_KEY);
        log::info!("removed the saved GitHub token");
    } else if storage.set_item(TOKEN_KEY, token).is_ok() {
        // Deliberately logs the length only.
        log::info!(
            "saved a GitHub token ({} characters) in this browser",
            token.len()
        );
    } else {
        log::error!("the browser refused to save the token");
    }
}

pub fn api_base() -> Option<String> {
    local_storage()?.get_item(API_BASE_KEY).ok().flatten()
}

pub fn set_api_base(api_base: &str) {
    if let Some(storage) = local_storage() {
        let _ = storage.set_item(API_BASE_KEY, api_base);
    }
}

/// Fire-and-forget wrapper for storage writes made from synchronous code:
/// failures are logged, not propagated.
pub fn spawn<F>(what: &'static str, future: F)
where
    F: std::future::Future<Output = Result<(), String>> + 'static,
{
    leptos::task::spawn_local(async move {
        if let Err(error) = future.await {
            log::error!("{what} failed: {error}");
        }
    });
}
