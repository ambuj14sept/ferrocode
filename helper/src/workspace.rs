//! One repository opened as a folder: its store, the folder and the mount,
//! and the two ways the folder moves to another commit.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::backend::{FileState, LocalChange, OpenParams};
use crate::fetcher::Fetcher;
use crate::fs::{FsConfig, RepoFs};
use crate::github::{self, TreeItem};
use crate::gitstore::{GitStore, HeadState};
use crate::mount::{self, Mounted};

/// One repository opened as a folder: its store, the folder and the mount,
/// and the two ways the folder moves to another commit. What a session is
/// asked to open is [`crate::backend::OpenParams`], shared with the
/// standard backend.

/// A file not read for this many sessions is no longer downloaded ahead of
/// time when the repository is opened.
const REMEMBER_READS_FOR: u32 = 5;
/// How many commits' file lists are kept per repository.
const KEPT_FILE_LISTS: usize = 6;

/// The files read during earlier sessions, in first-read order.
#[derive(Default, Clone, Serialize, Deserialize)]
struct ReadRecord {
    paths: Vec<String>,
    /// How many sessions there have been.
    #[serde(default)]
    session: u32,
    /// The session each path was last read in.
    #[serde(default)]
    last_read: HashMap<String, u32>,
}

impl ReadRecord {
    /// The record after a session in which `read_now` were read, keeping
    /// only `still_there` of the earlier paths. Returns it with the number
    /// of paths dropped for not having been read in a long time.
    fn after_session(&self, still_there: Vec<String>, read_now: &[String]) -> (ReadRecord, usize) {
        let session = self.session + 1;
        let mut last_read: HashMap<String, u32> = HashMap::new();
        let mut paths = Vec::new();
        let mut aged_out = 0;
        let now: std::collections::HashSet<&String> = read_now.iter().collect();
        for path in still_there {
            // Records written before sessions were counted have no entry.
            let last = if now.contains(&path) {
                session
            } else {
                self.last_read.get(&path).copied().unwrap_or(self.session)
            };
            if session - last >= REMEMBER_READS_FOR {
                aged_out += 1;
                continue;
            }
            last_read.insert(path.clone(), last);
            paths.push(path);
        }
        for path in read_now {
            if !last_read.contains_key(path) {
                last_read.insert(path.clone(), session);
                paths.push(path.clone());
            }
        }
        (
            ReadRecord {
                paths,
                session,
                last_read,
            },
            aged_out,
        )
    }
}

/// Every path of `commit`, with sizes: from this device if the commit has
/// been listed before (a commit never changes), otherwise from GitHub.
async fn file_list(
    lists_dir: &Path,
    api_base: &str,
    owner: &str,
    repo: &str,
    commit: &str,
    token: Option<&str>,
) -> Result<Vec<TreeItem>, String> {
    let cached = lists_dir.join(format!("{commit}.json"));
    if let Some(items) = std::fs::read(&cached)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<TreeItem>>(&bytes).ok())
    {
        log::debug!(
            "the file list of {} is already on this device",
            short(commit)
        );
        return Ok(items);
    }
    let tree = github::list_tree(api_base, owner, repo, commit, token).await?;
    if tree.truncated {
        log::warn!(
            "GitHub cut the file list short (very large repository); some files will be missing"
        );
        return Ok(tree.tree);
    }
    let saved = std::fs::create_dir_all(lists_dir)
        .map_err(|e| e.to_string())
        .and_then(|()| serde_json::to_vec(&tree.tree).map_err(|e| e.to_string()))
        .and_then(|json| std::fs::write(&cached, json).map_err(|e| e.to_string()));
    match saved {
        Ok(()) => {
            // Keep the newest few; older commits are unlikely to be opened again.
            let mut lists: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(lists_dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
                .collect();
            lists.sort();
            for (_, old) in lists.iter().rev().skip(KEPT_FILE_LISTS) {
                let _ = std::fs::remove_file(old);
            }
        }
        Err(error) => log::debug!("could not keep the file list for next time: {error}"),
    }
    Ok(tree.tree)
}

pub struct Workspace {
    pub owner: String,
    pub repo: String,
    pub branch: String,
    pub fs: RepoFs,
    pub store: Arc<GitStore>,
    pub fetcher: Arc<Fetcher>,
    pub folder: PathBuf,
    /// Where this branch's changed files and bookkeeping are kept.
    pub state_dir: PathBuf,
    /// Where git fetches from and pushes to.
    pub git_url: String,
    pub api_base: String,
    token: Option<String>,
    record_path: PathBuf,
    earlier_reads: ReadRecord,
    /// Where file lists of commits are kept.
    lists_dir: PathBuf,
    /// Sizes of file contents by id, learned from file lists.
    sizes: Mutex<HashMap<String, u64>>,
    last_refs: Mutex<String>,
    last_head: Mutex<HeadState>,
    mounted: Mutex<Option<Mounted>>,
}

/// What `Workspace::open` hands back besides the workspace.
pub use crate::backend::Feeds;

pub fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

impl Workspace {
    /// Opens the repository and mounts it.
    pub async fn open(params: OpenParams) -> Result<(Workspace, Feeds), String> {
        let started = Instant::now();
        let (folder, owner_ids) = mount::prepare_folder(&params.folder).await?;
        let store_dir = params
            .cache_dir
            .join("repos")
            .join(&params.owner)
            .join(format!("{}.git", params.repo));
        let record_path = params
            .cache_dir
            .join("read-records")
            .join(&params.owner)
            .join(format!("{}.json", params.repo));

        // 1. The commit and its folder listings.
        let step = Instant::now();
        let store =
            Arc::new(GitStore::open(&store_dir, &params.git_url, params.token.as_deref()).await?);
        let branch = match &params.branch {
            Some(branch) => branch.clone(),
            None => store.default_branch().await?,
        };
        let (head_sha, commit_time) = match &params.head_sha {
            Some(sha) => (sha.clone(), store.fetch_commit(sha).await?),
            None => {
                let head = store.fetch_head(&branch).await?;
                (head.sha, head.time)
            }
        };
        log::info!(
            "[1/5] {}/{} is at {} on {branch} (fetched in {:.0}ms, no file contents)",
            params.owner,
            params.repo,
            short(&head_sha),
            step.elapsed().as_secs_f64() * 1000.0
        );

        // 2. Every path, with its size.
        let step = Instant::now();
        let lists_dir = params
            .cache_dir
            .join("file-lists")
            .join(&params.owner)
            .join(&params.repo);
        let items = match params.items {
            Some(items) => items,
            None => {
                file_list(
                    &lists_dir,
                    &params.api_base,
                    &params.owner,
                    &params.repo,
                    &head_sha,
                    params.token.as_deref(),
                )
                .await?
            }
        };
        let fetcher = Fetcher::new(Arc::clone(&store), store.local_blobs().await?);
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let state_dir = params
            .cache_dir
            .join("work")
            .join(&params.owner)
            .join(&params.repo)
            .join(branch.replace('/', "~"));
        let fs = RepoFs::new(FsConfig {
            items: &items,
            fetcher: Arc::clone(&fetcher),
            read_ahead: params.read_ahead,
            owner: owner_ids,
            commit_time,
            handle_secret: u64::from_le_bytes(mount::random_bytes::<8>()?),
            state_dir: state_dir.clone(),
            events: Some(events_tx),
            git_dir: Some(store.dir().to_path_buf()),
        })?;
        let (file_count, total_bytes) = fs.commit_size();
        let (have_files, have_bytes) = fs.downloaded();
        log::info!(
            "[2/5] {file_count} files, {} in total (listed in {:.0}ms); {have_files} of them ({}) are already on this device",
            megabytes(total_bytes),
            step.elapsed().as_secs_f64() * 1000.0,
            megabytes(have_bytes)
        );

        // 3. Git's view of the folder.
        let step = Instant::now();
        match store.unpushed(&branch, &head_sha).await {
            0 => {}
            count => log::warn!(
                "{count} commit(s) made in the folder on {branch} were never pushed. The branch is being put back \
                 to {}; the files keep their contents, so that work now shows as uncommitted changes",
                short(&head_sha)
            ),
        }
        store.set_head(&branch, &head_sha).await?;
        if let Some((name, email)) = &params.identity {
            store.set_identity(name, email).await?;
        }
        store.write_index(&fs.index_entries())?;
        log::info!(
            "[3/5] git is set up in the folder on {branch} ({:.0}ms; your own git settings are not used)",
            step.elapsed().as_secs_f64() * 1000.0
        );

        // 4. Get a head start on what was read last time.
        let earlier_reads: ReadRecord = std::fs::read(&record_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if !params.prefetch {
            log::info!("[4/5] prefetch is off");
        } else if earlier_reads.paths.is_empty() {
            log::info!("[4/5] no record of an earlier session; nothing to prefetch");
        } else {
            let count = fetcher.start_batch(
                fs.shas_for(&earlier_reads.paths),
                format!(
                    "prefetch of the {} files read in recent sessions",
                    earlier_reads.paths.len()
                ),
            );
            log::info!(
                "[4/5] {} files were read in recent sessions; downloading the {count} that are missing or changed",
                earlier_reads.paths.len()
            );
        }

        // 5. Serve and mount.
        let step = Instant::now();
        let (mounted, mount_signals) =
            mount::serve_and_mount(fs.clone(), &folder, params.attr_cache_secs).await?;
        log::info!(
            "[5/5] mounted at {} in {:.0}ms (local port {})",
            folder.display(),
            step.elapsed().as_secs_f64() * 1000.0,
            mounted.port
        );
        log::info!("ready in {:.1}s", started.elapsed().as_secs_f64());

        let sizes = items
            .iter()
            .filter_map(|item| Some((item.sha.clone(), item.size?)))
            .collect();
        let workspace = Workspace {
            last_refs: Mutex::new(store.refs_fingerprint()),
            last_head: Mutex::new(HeadState {
                sha: head_sha.clone(),
                branch: Some(branch.clone()),
                upstream: Some(head_sha),
            }),
            owner: params.owner,
            repo: params.repo,
            branch,
            fs,
            store,
            fetcher,
            folder,
            state_dir,
            git_url: params.git_url,
            api_base: params.api_base,
            token: params.token,
            record_path,
            earlier_reads,
            lists_dir,
            sizes: Mutex::new(sizes),
            mounted: Mutex::new(Some(mounted)),
        };
        Ok((
            workspace,
            Feeds {
                changes: events_rx,
                mount_signals,
            },
        ))
    }

    /// Where git's HEAD was when last looked at.
    pub fn head(&self) -> HeadState {
        self.last_head.lock().unwrap().clone()
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// Moves the folder to `sha` at the editor's request (it pulled or
    /// committed). Untouched files switch to the new commit without being
    /// downloaded; files changed here keep their local contents.
    pub async fn move_to(&self, sha: &str, items: Option<Vec<TreeItem>>) -> Result<(), String> {
        let started = Instant::now();
        self.store.fetch_commit(sha).await?;
        let items = match items {
            Some(items) => items,
            None => {
                file_list(
                    &self.lists_dir,
                    &self.api_base,
                    &self.owner,
                    &self.repo,
                    sha,
                    self.token.as_deref(),
                )
                .await?
            }
        };
        self.sizes.lock().unwrap().extend(
            items
                .iter()
                .filter_map(|item| Some((item.sha.clone(), item.size?))),
        );
        self.fs.rebase(&items);
        self.store.set_head(&self.branch, sha).await?;
        self.store.write_index(&self.fs.index_entries())?;
        *self.last_refs.lock().unwrap() = self.store.refs_fingerprint();
        *self.last_head.lock().unwrap() = HeadState {
            sha: sha.to_string(),
            branch: Some(self.branch.clone()),
            upstream: Some(sha.to_string()),
        };
        log::info!(
            "{} is now at {} in the folder ({:.0}ms)",
            self.branch,
            short(sha),
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(())
    }

    /// Notices when a git command run in the folder moved HEAD, switched
    /// branch, or pushed or fetched. Returns the new state when it changed.
    pub async fn poll_git(&self) -> Option<HeadState> {
        let fingerprint = self.store.refs_fingerprint();
        if *self.last_refs.lock().unwrap() == fingerprint {
            return None;
        }
        *self.last_refs.lock().unwrap() = fingerprint;
        let state = match self.store.head_state().await {
            Ok(state) => state,
            Err(error) => {
                log::warn!("could not read git's state: {error}");
                return None;
            }
        };
        let previous = self.head();
        if state == previous {
            return None;
        }
        // Changes are always measured against a commit GitHub has, so that
        // they mean the same here and in the editor: the branch's last
        // pushed or fetched commit, not commits that exist only here.
        if let Some(upstream) = state
            .upstream
            .as_ref()
            .filter(|sha| previous.upstream.as_ref() != Some(*sha))
        {
            // Git already updated the files itself; only the yardstick moves.
            match self.store.local_blobs().await {
                Ok(present) => self.fetcher.mark_present(present),
                Err(error) => log::warn!("could not list what the store holds: {error}"),
            }
            match self.items_of(upstream).await {
                Ok(items) => self.fs.set_base(&items),
                Err(error) => log::warn!("could not list commit {}: {error}", short(upstream)),
            }
        }
        log::info!(
            "git in the folder: {} is at {} (GitHub: {})",
            state.branch.as_deref().unwrap_or("detached HEAD"),
            short(&state.sha),
            match &state.upstream {
                Some(upstream) if *upstream == state.sha => "same".to_string(),
                Some(upstream) => format!("at {}", short(upstream)),
                None => "branch unknown".to_string(),
            }
        );
        *self.last_head.lock().unwrap() = state.clone();
        Some(state)
    }

    /// The files of a commit that is in the store, with sizes where known.
    async fn items_of(&self, commit: &str) -> Result<Vec<TreeItem>, String> {
        let files = self.store.list_files(commit).await?;
        let unknown: Vec<String> = {
            let sizes = self.sizes.lock().unwrap();
            files
                .iter()
                .filter(|file| file.kind == "blob" && !sizes.contains_key(&file.sha))
                .map(|file| file.sha.clone())
                .collect()
        };
        let found = self.store.local_sizes(&unknown).await?;
        let mut sizes = self.sizes.lock().unwrap();
        sizes.extend(found);
        Ok(files
            .into_iter()
            .map(|file| TreeItem {
                size: sizes.get(&file.sha).copied(),
                path: file.path,
                mode: file.mode,
                kind: file.kind,
                sha: file.sha,
            })
            .collect())
    }

    /// Unmounts, remembers what was read for next time, and logs a summary.
    pub async fn close(&self, already_unmounted: bool) {
        let Some(mounted) = self.mounted.lock().unwrap().take() else {
            return; // already closed
        };
        let (fs, store, fetcher, folder, record_path) = (
            &self.fs,
            &self.store,
            &self.fetcher,
            &self.folder,
            &self.record_path,
        );
        if already_unmounted {
            mounted.stop();
        } else {
            match mounted.unmount().await {
                Ok(()) => log::info!("unmounted {}", folder.display()),
                Err(error) => log::error!("could not unmount {}: {error}", folder.display()),
            }
        }

        let read_now = fs.read_paths();
        let still_there = fs.existing(self.earlier_reads.paths.clone());
        let (record, aged_out) = self.earlier_reads.after_session(still_there, &read_now);
        match save_record(record_path, &record) {
            Ok(()) => log::debug!(
                "saved the read record to {} ({} path(s); {aged_out} dropped, not read in the last {REMEMBER_READS_FOR} sessions)",
                record_path.display(),
                record.paths.len()
            ),
            Err(error) => log::warn!("{error}"),
        }

        let stats = &fetcher.stats;
        let (file_count, total_bytes) = fs.commit_size();
        let (have_files, have_bytes) = fs.downloaded();
        let percent = |part: u64, whole: u64| {
            if whole == 0 {
                0.0
            } else {
                part as f64 * 100.0 / whole as f64
            }
        };
        log::info!("session summary");
        log::info!(
            "  files read:        {} of {file_count} ({:.0}%)",
            read_now.len(),
            percent(read_now.len() as u64, u64::from(file_count))
        );
        log::info!(
            "  first opens:       {} already downloaded, {} waited for a download",
            stats.hits.load(Ordering::Relaxed),
            stats.misses.load(Ordering::Relaxed)
        );
        log::info!(
            "  downloads:         {} file(s) in {} request(s), {:.1}s spent waiting on GitHub",
            stats.blobs.load(Ordering::Relaxed),
            stats.requests.load(Ordering::Relaxed),
            stats.fetch_ms.load(Ordering::Relaxed) as f64 / 1000.0
        );
        log::info!(
            "  changed here:      {} file(s) differ from the commit",
            fs.local_changes().len()
        );
        log::info!(
            "  on this device:    {have_files} of {file_count} files, {} of {} ({:.0}%); the store uses {} on disk",
            megabytes(have_bytes),
            megabytes(total_bytes),
            percent(have_bytes, total_bytes),
            megabytes(store.disk_bytes().await)
        );
    }
}

/// The on-demand folder behind the session's view of the repository's
/// files.
#[async_trait::async_trait]
impl crate::backend::RepoBackend for Workspace {
    fn folder(&self) -> &Path {
        &self.folder
    }

    fn search_root(&self) -> crate::backend::SearchRoot<'_> {
        crate::backend::SearchRoot::Mounted(&self.fs)
    }

    fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn owner(&self) -> &str {
        &self.owner
    }

    fn repo(&self) -> &str {
        &self.repo
    }

    fn branch(&self) -> &str {
        &self.branch
    }

    fn git_url(&self) -> &str {
        &self.git_url
    }

    fn api_base(&self) -> &str {
        &self.api_base
    }

    fn token(&self) -> Option<&str> {
        Workspace::token(self)
    }

    fn head(&self) -> HeadState {
        Workspace::head(self)
    }

    fn banner_line(&self) -> &'static str {
        "files download as they are read"
    }

    fn builds_stay_in_folder(&self) -> bool {
        false
    }

    async fn edit(&self, path: &str, content: Option<&[u8]>) -> Result<bool, String> {
        self.fs.apply_edit(path, content)
    }

    async fn revert(&self, path: &str) -> Result<(), String> {
        self.fs.revert(path)
    }

    async fn local_changes(&self) -> Vec<LocalChange> {
        self.fs.local_changes()
    }

    fn file_state(&self, path: &str) -> FileState {
        if !self.fs.exists(path) {
            FileState::Deleted
        } else {
            match self.fs.local_size(path) {
                Some(size) => FileState::Changed { size },
                // Still the commit's version, or a folder or a symlink.
                None => FileState::Unchanged,
            }
        }
    }

    fn read_local(&self, path: &str) -> Option<Vec<u8>> {
        self.fs.read_local(path)
    }

    async fn ignored(&self, paths: &[String]) -> Result<HashSet<String>, String> {
        self.store.ignored(&self.folder, paths).await
    }

    async fn is_dirty(&self) -> bool {
        self.store.is_dirty(&self.folder).await
    }

    async fn set_credential_helper(&self, exe: &Path) -> Result<(), String> {
        self.store.set_credential_helper(exe).await
    }

    async fn set_identity(&self, name: &str, email: &str) -> Result<(), String> {
        self.store.set_identity(name, email).await
    }

    async fn move_to(&self, sha: &str, items: Option<Vec<TreeItem>>) -> Result<(), String> {
        Workspace::move_to(self, sha, items).await
    }

    async fn poll_git(&self) -> Option<HeadState> {
        Workspace::poll_git(self).await
    }

    async fn close(&self, already_unmounted: bool) {
        Workspace::close(self, already_unmounted).await
    }
}

fn save_record(path: &Path, record: &ReadRecord) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    let json = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| format!("could not write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|path| path.to_string()).collect()
    }

    #[test]
    fn files_not_read_for_a_while_are_forgotten() {
        let mut record = ReadRecord::default();
        // Session 1 reads three files.
        (record, _) = record.after_session(Vec::new(), &paths(&["a", "b", "c"]));
        assert_eq!(record.paths, ["a", "b", "c"]);
        // The following sessions only ever read "a"; "c" disappears from
        // the repository along the way.
        let mut dropped = Vec::new();
        for _ in 0..REMEMBER_READS_FOR {
            let still_there: Vec<String> = record
                .paths
                .iter()
                .filter(|path| *path != "c")
                .cloned()
                .collect();
            let (next, aged_out) = record.after_session(still_there, &paths(&["a"]));
            dropped.push(aged_out);
            record = next;
        }
        assert_eq!(
            record.paths,
            ["a"],
            "b was not read for {REMEMBER_READS_FOR} sessions"
        );
        assert_eq!(dropped.iter().sum::<usize>(), 1);
        assert_eq!(record.session, REMEMBER_READS_FOR + 1);

        // A record from before sessions were counted is taken as read last session.
        let old: ReadRecord = serde_json::from_str(r#"{"paths":["x","y"]}"#).unwrap();
        let (next, aged_out) = old.after_session(paths(&["x", "y"]), &paths(&["z", "x"]));
        assert_eq!((next.paths, aged_out), (paths(&["x", "y", "z"]), 0));
    }
}
