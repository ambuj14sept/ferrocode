//! Folder → editor: tells the editor about files that commands changed.
//!
//! Only what the editor can hold is sent: text files up to
//! `MAX_SYNCED_BYTES` that git does not ignore. Build output, binaries and
//! large files stay in the folder only.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferrocode_core::git::blob_sha;
use ferrocode_core::protocol::{FileChange, ServerMsg, MAX_SYNCED_BYTES};
use tokio::sync::{broadcast, mpsc};

use crate::backend::Touched;
use crate::backend::{FileState, RepoBackend};

/// How long to keep collecting changes before telling the editor, so a
/// command that writes a file in many small steps produces one update.
const SETTLE: Duration = Duration::from_millis(200);

pub struct Syncer {
    workspace: Arc<dyn RepoBackend>,
    out: broadcast::Sender<ServerMsg>,
    /// Folders known to be ignored by git; anything below them is skipped
    /// without asking git again.
    ignored_dirs: Mutex<HashSet<String>>,
    /// What the editor was last known to have for each path: the content's
    /// id, or `None` for "deleted".
    known: Mutex<HashMap<String, Option<String>>>,
}

/// Files the system or editors scatter around that are never the user's work.
fn is_noise(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path == ".git" || path.starts_with(".git/") || name == ".DS_Store" || name.starts_with("._")
}

fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(move |(at, _)| &path[..at])
}

/// What bringing the editor and the folder in line did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// Editor changes written into the folder.
    pub to_folder: usize,
    /// Folder changes sent to the editor.
    pub to_editor: usize,
    /// Files both sides had changed differently; the editor's version was
    /// kept and the folder's saved under `conflicts/`.
    pub conflicts: usize,
}

impl Syncer {
    /// Starts from the record the last session left, if there is one.
    pub fn new(workspace: Arc<dyn RepoBackend>, out: broadcast::Sender<ServerMsg>) -> Arc<Self> {
        let known = std::fs::read(workspace.state_dir().join("synced.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Arc::new(Syncer {
            workspace,
            out,
            ignored_dirs: Mutex::new(HashSet::new()),
            known: Mutex::new(known),
        })
    }

    /// Remembers what the editor has, for the next session.
    pub fn save(&self) {
        let path = self.workspace.state_dir().join("synced.json");
        let result = serde_json::to_vec(&*self.known.lock().unwrap())
            .map_err(|e| e.to_string())
            .and_then(|json| std::fs::write(&path, json).map_err(|e| e.to_string()));
        if let Err(error) = result {
            log::warn!("could not save {}: {error}", path.display());
        }
    }

    /// Brings the folder and an editor that just connected in line.
    ///
    /// `changes` is everything the editor has changed and not committed.
    /// For each file:
    /// - only one side changed it since they last agreed: that side wins;
    /// - both did, differently: the editor's version wins and the folder's
    ///   is saved under `conflicts/` in the state directory.
    pub async fn reconcile(&self, changes: &[FileChange]) -> Reconciled {
        let mut result = Reconciled::default();
        let folder: HashMap<String, bool> = self
            .workspace
            .local_changes()
            .await
            .into_iter()
            .map(|change| (change.path, change.deleted))
            .collect();
        let in_editor: HashSet<&str> = changes.iter().map(|change| change.path.as_str()).collect();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        for change in changes {
            let path = change.path.as_str();
            let content = change.content.as_ref().map(String::as_bytes);
            let editor_id = content.map(blob_sha);
            let editor_wins = match folder.get(path) {
                // The folder has no change of its own here.
                None => true,
                Some(deleted) => {
                    let local = if *deleted {
                        None
                    } else {
                        self.workspace.read_local(path)
                    };
                    let folder_id = local.as_deref().map(blob_sha);
                    let last = self.known.lock().unwrap().get(path).cloned();
                    if folder_id == editor_id {
                        self.note_editor(path, content);
                        continue;
                    } else if last.as_ref() == Some(&editor_id) {
                        // The editor has what it had; the folder moved on.
                        false
                    } else {
                        if last.as_ref() != Some(&folder_id) {
                            if let Some(bytes) = &local {
                                result.conflicts += 1;
                                let backup = self
                                    .workspace
                                    .state_dir()
                                    .join("conflicts")
                                    .join(stamp.to_string())
                                    .join(path);
                                let saved = backup
                                    .parent()
                                    .map_or(Ok(()), std::fs::create_dir_all)
                                    .and_then(|()| std::fs::write(&backup, bytes));
                                match saved {
                                    Ok(()) => log::warn!(
                                        "{path} was changed both in the editor and in the folder; keeping the \
                                         editor's version, the folder's is saved at {}",
                                        backup.display()
                                    ),
                                    Err(error) => {
                                        log::error!(
                                            "{path} was changed both in the editor and in the folder and the \
                                             folder's version could not be saved ({error}); leaving the folder's in place"
                                        );
                                        continue;
                                    }
                                }
                            }
                        }
                        true
                    }
                }
            };
            if editor_wins {
                match self.workspace.edit(path, content).await {
                    Ok(changed) => {
                        self.note_editor(path, content);
                        result.to_folder += usize::from(changed);
                    }
                    Err(error) => log::warn!("could not bring {path} into the folder: {error}"),
                }
            }
        }

        // What the folder has changed: tell the editor, unless it already
        // has exactly that.
        let mut to_push = BTreeSet::new();
        {
            let mut known = self.known.lock().unwrap();
            for path in folder.keys() {
                if !in_editor.contains(path.as_str()) {
                    // Whatever the editor had before, it no longer does.
                    known.remove(path);
                }
                to_push.insert(path.clone());
            }
            known.retain(|path, _| in_editor.contains(path.as_str()) || folder.contains_key(path));
        }
        result.to_editor = self.push(to_push).await;
        self.save();
        result
    }

    /// Records what the editor itself just set a file to, so the same
    /// content is not sent back to it.
    pub fn note_editor(&self, path: &str, content: Option<&[u8]>) {
        self.known
            .lock()
            .unwrap()
            .insert(path.to_string(), content.map(blob_sha));
    }

    /// Forgets what the editor has for `path` (it discarded its change).
    pub fn forget(&self, path: &str) {
        self.known.lock().unwrap().remove(path);
    }

    /// Collects changes reported by the folder and passes them on in batches.
    pub async fn run(self: Arc<Self>, mut events: mpsc::UnboundedReceiver<Touched>) {
        let mut rescan = tokio::time::interval(std::time::Duration::from_secs(20));
        rescan.tick().await;
        loop {
            let first = tokio::select! {
                event=events.recv()=> match event {Some(Touched(path))=>path,None=>break},
                _=rescan.tick(), if self.workspace.builds_stay_in_folder()=>String::new(),
            };
            let mut batch = BTreeSet::from([first]);
            let deadline = tokio::time::sleep(SETTLE);
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    _ = &mut deadline => break,
                    more = events.recv() => match more {
                        Some(Touched(path)) => { batch.insert(path); }
                        None => break,
                    },
                }
            }
            // Recover missed events, including files reverted since our last view.
            if batch.remove("") {
                batch.extend(
                    self.workspace
                        .local_changes()
                        .await
                        .into_iter()
                        .map(|change| change.path),
                );
                batch.extend(self.known.lock().unwrap().keys().cloned());
            }
            if batch.is_empty() {
                continue;
            }
            log::debug!(
                "{} path(s) changed in the folder: {}",
                batch.len(),
                batch.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
            );
            self.push(batch).await;
        }
        log::debug!("the folder stopped reporting changes");
    }

    /// Looks at what each path is now and tells the editor where that
    /// differs from what it has. Returns how many updates were sent.
    pub async fn push(&self, paths: BTreeSet<String>) -> usize {
        if paths.iter().any(|path| path.ends_with(".gitignore")) {
            // The rules themselves changed.
            self.ignored_dirs.lock().unwrap().clear();
        }
        let candidates: Vec<String> = {
            let ignored_dirs = self.ignored_dirs.lock().unwrap();
            paths
                .into_iter()
                .filter(|path| {
                    !is_noise(path) && !ancestors(path).any(|dir| ignored_dirs.contains(dir))
                })
                .collect()
        };
        if candidates.is_empty() {
            return 0;
        }

        // Ask git which of these it ignores; asking about their folders too
        // teaches us whole ignored folders (`target`, `node_modules`).
        let mut query: BTreeSet<String> = candidates.iter().cloned().collect();
        for path in &candidates {
            query.extend(ancestors(path).map(str::to_string));
        }
        let query: Vec<String> = query.into_iter().collect();
        let asked = std::time::Instant::now();
        let answer = self.workspace.ignored(&query).await;
        log::debug!(
            "asked git which of {} path(s) it ignores ({:.0}ms)",
            query.len(),
            asked.elapsed().as_secs_f64() * 1000.0
        );
        let ignored = match answer {
            Ok(ignored) => ignored,
            Err(error) => {
                log::warn!("could not ask git what is ignored: {error}");
                HashSet::new()
            }
        };
        {
            let mut ignored_dirs = self.ignored_dirs.lock().unwrap();
            for path in &candidates {
                ignored_dirs.extend(
                    ancestors(path)
                        .filter(|dir| ignored.contains(*dir))
                        .map(str::to_string),
                );
            }
        }

        let mut sent = 0;
        for path in candidates {
            if ignored.contains(&path) || ancestors(&path).any(|dir| ignored.contains(dir)) {
                log::debug!(
                    "{path} changed in the folder; git ignores it, so the editor is not told"
                );
                continue;
            }
            let content: Option<String> = match self.workspace.file_state(&path) {
                FileState::Deleted => None,
                // Still the commit's version, a folder or a symlink.
                FileState::Unchanged => continue,
                FileState::Changed { size } if size > MAX_SYNCED_BYTES => {
                    log::info!(
                        "{path} changed in the folder; at {size} bytes it is too large for the editor"
                    );
                    continue;
                }
                FileState::Changed { .. } => {
                    match self.workspace.read_local(&path).map(String::from_utf8) {
                        Some(Ok(text)) => Some(text),
                        Some(Err(_)) => {
                            log::info!(
                            "{path} changed in the folder; it is not text, so the editor is not told"
                        );
                            continue;
                        }
                        None => continue,
                    }
                }
            };
            let id = content.as_ref().map(|text| blob_sha(text.as_bytes()));
            {
                let mut known = self.known.lock().unwrap();
                if known.get(&path) == Some(&id) {
                    continue; // the editor already has exactly this
                }
                known.insert(path.clone(), id);
            }
            log::info!(
                "{path} was {} in the folder; telling the editor",
                match &content {
                    Some(text) => format!("changed ({} bytes)", text.len()),
                    None => "removed".to_string(),
                }
            );
            let _ = self.out.send(ServerMsg::Changed { path, content });
            sent += 1;
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_and_ancestors() {
        assert!(is_noise(".git"));
        assert!(is_noise("src/.DS_Store"));
        assert!(is_noise("docs/._guide.md"));
        assert!(!is_noise("src/main.rs"));
        assert!(!is_noise(".gitignore"));
        assert_eq!(ancestors("a/b/c.txt").collect::<Vec<_>>(), ["a", "a/b"]);
        assert_eq!(ancestors("top.txt").count(), 0);
    }
}
