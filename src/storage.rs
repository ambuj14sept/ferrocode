//! Everything the app keeps in the browser.
//!
//! IndexedDB (database `ferrocode`) holds three stores:
//! * `meta`    – the open workspace and the UI session (tabs, expanded folders)
//! * `blobs`   – file contents fetched from GitHub, keyed by blob SHA
//!   (content-addressed, so an entry can never go stale)
//! * `working` – uncommitted changes, keyed by `<workspace id>\n<path>`
//!
//! The access token lives in `localStorage`.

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
const TOKEN_KEY: &str = "ferrocode.token";
const API_BASE_KEY: &str = "ferrocode.api_base";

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

// ---- workspace and session -------------------------------------------------

pub async fn save_workspace(workspace: &Workspace) -> Result<(), String> {
    let size = put(META, WORKSPACE_KEY, workspace).await?;
    log::debug!(
        "saved workspace {} ({} files, {size} bytes)",
        workspace.id(),
        workspace.base.len()
    );
    Ok(())
}

pub async fn load_workspace() -> Result<Option<Workspace>, String> {
    get(META, WORKSPACE_KEY).await
}

pub async fn clear_workspace() -> Result<(), String> {
    delete(META, WORKSPACE_KEY).await?;
    delete(META, SESSION_KEY).await?;
    log::debug!("removed the stored workspace and session");
    Ok(())
}

pub async fn save_session(session: &Session) -> Result<(), String> {
    put(META, SESSION_KEY, session).await?;
    log::trace!(
        "saved session ({} tabs, {} expanded folders)",
        session.tabs.len(),
        session.expanded.len()
    );
    Ok(())
}

pub async fn load_session() -> Result<Option<Session>, String> {
    get(META, SESSION_KEY).await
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
