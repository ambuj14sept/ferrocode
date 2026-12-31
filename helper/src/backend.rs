//! What a session needs from the files of the repository it has open.
//!
//! Two implementations sit behind this: the macOS on-demand folder
//! ([`crate::workspace::Workspace`], files download as they are read) and
//! the standard Git working directory ([`crate::standard::Standard`]) that
//! every platform can use. Terminals, the editor's edits and the change
//! watcher all work the same whichever side of this they are on.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::github::TreeItem;
use crate::gitstore::HeadState;

/// The name of the pointer file that tells git where the repository data is.
pub const GIT_POINTER: &str = ".git";

/// Limits on what is downloaded alongside a file that was asked for.
#[derive(Debug, Clone, Copy)]
pub struct ReadAhead {
    /// Largest total size of one download. Zero downloads exactly the file
    /// that was opened and nothing else.
    pub max_bytes: u64,
    pub max_files: u32,
    /// Files larger than this are only downloaded when opened themselves.
    pub max_file_bytes: u64,
}

/// A file that differs from the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalChange {
    pub path: String,
    pub deleted: bool,
}

/// What a session is asked to open, whichever backend takes it.
#[derive(Clone)]
pub struct OpenParams {
    pub owner: String,
    pub repo: String,
    /// Where git fetches from and pushes to.
    pub git_url: String,
    /// GitHub's REST address, used only when `items` is not given.
    pub api_base: String,
    pub token: Option<String>,
    /// `None` opens the repository's default branch.
    pub branch: Option<String>,
    /// The commit to show. `None` shows the newest one on the branch.
    pub head_sha: Option<String>,
    /// The commit's files with their sizes, if the caller already has them.
    pub items: Option<Vec<TreeItem>>,
    pub cache_dir: PathBuf,
    /// The on-demand backend mounts here; the standard backend keeps its
    /// own folder under `data_dir`.
    pub folder: PathBuf,
    pub read_ahead: ReadAhead,
    pub attr_cache_secs: u32,
    /// Download ahead of time what was read in the last session.
    pub prefetch: bool,
    /// Name and e-mail for commits made in the folder.
    pub identity: Option<(String, String)>,
    /// Per-user application data, where the standard working directory
    /// keeps its folders.
    pub data_dir: PathBuf,
}

/// A path changed through the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touched(pub String);

/// What the folder holds for a path, against the commit the session has
/// open.
pub enum FileState {
    /// The commit's own version — or a folder or a symlink, which the
    /// editor is never sent.
    Unchanged,
    /// Changed here, and this many bytes long.
    Changed { size: u64 },
    /// Removed here.
    Deleted,
}

/// Search the live repository view, even before the OS refreshes an NFS directory.
#[derive(Clone, Copy)]
pub enum SearchRoot<'a> {
    Folder(&'a Path),
    #[cfg(unix)]
    Mounted(&'a crate::fs::RepoFs),
}

/// The files of the repository a session has open.
#[async_trait]
pub trait RepoBackend: Send + Sync + 'static {
    /// Where the repository's files are, for terminals and search.
    fn folder(&self) -> &Path;
    fn search_root(&self) -> SearchRoot<'_> {
        SearchRoot::Folder(self.folder())
    }
    /// Where this backend keeps its bookkeeping: what the editor was last
    /// sent, and conflict backups.
    fn state_dir(&self) -> &Path;
    fn owner(&self) -> &str;
    fn repo(&self) -> &str;
    fn branch(&self) -> &str;
    /// Where git fetches from and pushes to.
    fn git_url(&self) -> &str;
    /// GitHub's REST address.
    fn api_base(&self) -> &str;
    /// The GitHub token, if the editor gave one. Kept in memory only.
    fn token(&self) -> Option<&str>;
    /// Where git's HEAD was when last looked at.
    fn head(&self) -> HeadState;
    /// One line for the terminal's banner: how this folder came to be.
    fn banner_line(&self) -> &'static str;
    /// Whether build output belongs in the folder. The on-demand folder is
    /// a mount, so builds are kept outside it; a plain working directory
    /// keeps them where the repository's ignore rules already cover them.
    fn builds_stay_in_folder(&self) -> bool;

    /// Applies the editor's change to a file (`None` removes it). Returns
    /// whether anything changed on disk.
    async fn edit(&self, path: &str, content: Option<&[u8]>) -> Result<bool, String>;
    /// Puts a file back as the commit has it: the editor discarded its
    /// change to it.
    async fn revert(&self, path: &str) -> Result<(), String>;
    /// The files that differ from the commit here.
    async fn local_changes(&self) -> Vec<LocalChange>;
    /// What the folder holds for one path, against the commit.
    fn file_state(&self, path: &str) -> FileState;
    /// The content of a changed file, if it can be read.
    fn read_local(&self, path: &str) -> Option<Vec<u8>>;
    /// Which of `paths` (repository paths) git ignores here.
    async fn ignored(&self, paths: &[String]) -> Result<HashSet<String>, String>;
    /// Whether anything in the folder differs from the commit.
    async fn is_dirty(&self) -> bool;
    /// Teaches this repository's git to ask the helper for the GitHub
    /// token, so pushes from the terminal work.
    async fn set_credential_helper(&self, exe: &Path) -> Result<(), String>;
    /// Who commits made in the folder are attributed to.
    async fn set_identity(&self, name: &str, email: &str) -> Result<(), String>;

    /// Moves the folder to `sha` at the editor's request (it pulled or
    /// committed). Files changed here keep their contents.
    async fn move_to(&self, sha: &str, items: Option<Vec<TreeItem>>) -> Result<(), String>;
    /// Notices when a git command run in the folder moved HEAD, switched
    /// branch, or pushed or fetched, and returns the new state when it
    /// did.
    async fn poll_git(&self) -> Option<HeadState>;
    /// Stops serving the folder, remembering what the next session needs.
    /// `already_unmounted` says the folder was taken away from outside the
    /// helper already (the macOS mount going away); backends without a
    /// mount ignore it.
    async fn close(&self, already_unmounted: bool);
}

/// What opening a backend hands back besides the backend.
pub struct Feeds {
    /// Every path changed through the folder.
    pub changes: mpsc::UnboundedReceiver<Touched>,
    /// `false` when the folder is unmounted from outside the helper. A
    /// backend with nothing to unmount keeps this quiet forever.
    pub mount_signals: mpsc::Receiver<bool>,
}

impl Feeds {
    /// Resolves when the folder is unmounted from outside the helper.
    pub async fn unmounted_outside(signals: &mut mpsc::Receiver<bool>) {
        loop {
            match signals.recv().await {
                Some(true) => log::debug!("the system attached to the folder server"),
                Some(false) | None => return,
            }
        }
    }
}

/// A channel pair where the receiving end stays quiet: for backends with
/// nothing outside the helper that could take the folder away.
pub fn quiet_mount_signals() -> (mpsc::Sender<bool>, mpsc::Receiver<bool>) {
    mpsc::channel(1)
}

/// Where a standard working directory lives, from an `OpenParams`-style
/// base: under the per-user application data, away from the caches and
/// mount points, keyed by the remote's host (with port), owner and
/// repository — so two different remotes never share a folder.
pub fn workspace_dir(data_dir: &Path, git_url: &str, owner: &str, repo: &str) -> PathBuf {
    data_dir
        .join("workspaces")
        // The port's `:` is written with an underscore: a `:` in the path
        // stops some tools from working inside the folder (cargo among
        // them).
        .join(host_of(git_url).replace('_', "%5F").replace(':', "_"))
        .join(owner)
        .join(repo)
}

/// The `host[:port]` a git URL talks to, or `other` when it has no host
/// to name (local test remotes, for example).
pub fn host_of(git_url: &str) -> String {
    let Ok(url) = reqwest::Url::parse(git_url) else {
        return "other".into();
    };
    let Some(host) = url.host_str().filter(|s| !matches!(*s, "." | "..")) else {
        return "other".into();
    };
    // URL parsing normalizes case, IPv6 and default ports. Non-default
    // ports must remain distinct, including on case-insensitive disks.
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_paths_use_canonical_hosts_and_keep_ports_distinct() {
        let path = |url| workspace_dir(Path::new("data"), url, "demo", "orbity");
        assert_eq!(
            path("https://GIT.example:443/demo"),
            path("https://git.example/demo")
        );
        assert_ne!(
            path("https://git.example:8443/demo"),
            path("https://git.example/demo")
        );
        assert_ne!(
            path("https://git.example:8443/demo"),
            path("https://git.example_8443/demo")
        );
        assert_ne!(
            path("http://[::1]:8080/demo"),
            path("http://[::1]:8081/demo")
        );
        assert!(!path("https://../demo")
            .components()
            .any(|part| part == std::path::Component::ParentDir));
    }
}
