//! The repository presented as a folder that can be read and written.
//!
//! There are two layers. The *base* is the commit: names, sizes and
//! permissions come from its file list, so listing folders and checking
//! files costs nothing, and a file's contents are downloaded the first time
//! something reads it. The *upper* layer is a real directory on this machine
//! that holds every file that was changed or created; it survives restarts.
//! A file moves from the base to the upper layer the first time it is
//! written to.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nfsserve::nfs::{
    fattr3, fileid3, filename3, ftype3, nfs_fh3, nfspath3, nfsstat3, nfstime3, sattr3, set_mode3,
    set_mtime, set_size3, specdata3,
};
use nfsserve::vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};
use tokio::sync::mpsc;

use crate::fetcher::Fetcher;
use crate::github::TreeItem;
pub use crate::backend::{GIT_POINTER, LocalChange, ReadAhead};
pub use crate::gitstore::IndexEntry;

const ROOT: fileid3 = 1;

/// Limits on what is downloaded alongside a file that was asked for:
/// [`crate::backend::ReadAhead`], shared with the standard backend.

/// Where a file's bytes are.
#[derive(Clone)]
enum Content {
    /// Unchanged from the commit: in the store, under this id.
    Base { sha: String, size: u64 },
    /// Changed or created here: the real file at the same path in the upper
    /// directory.
    Upper,
    /// Supplied by the helper itself.
    Fixed(Arc<Vec<u8>>),
}

enum Kind {
    Dir { children: BTreeMap<String, fileid3> },
    File { content: Content, executable: bool },
    Symlink { content: Content },
}

struct Node {
    parent: fileid3,
    name: String,
    kind: Kind,
    /// For everything except files in the upper layer, whose time is the
    /// real file's.
    mtime: nfstime3,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BaseKind {
    File {
        executable: bool,
    },
    Symlink,
    /// Another repository pinned at a commit; shown as an empty folder.
    Submodule,
}

#[derive(Clone, Debug)]
struct BaseEntry {
    sha: String,
    size: u64,
    kind: BaseKind,
}

struct Tree {
    nodes: HashMap<fileid3, Node>,
    next_id: fileid3,
    /// What was removed lately. The system goes on asking about a file for
    /// a moment after it is gone; this tells that apart from a question
    /// about something the folder never had.
    gone: VecDeque<(fileid3, String, Instant)>,
    /// The commit's files. What "changed" is measured against.
    base: BTreeMap<String, BaseEntry>,
    /// Files of the commit that were removed here.
    deleted: BTreeSet<String>,
}

#[derive(Default)]
struct Trace {
    seen: HashSet<String>,
    /// Paths in the order they were first read.
    order: Vec<String>,
}

/// A path whose contents or existence changed through the folder.
pub use crate::backend::Touched;

/// A file that differs from the commit: [`crate::backend::LocalChange`].
/// One line of git's index: [`crate::gitstore::IndexEntry`], kept beside
/// the store that writes and reads it.

pub struct FsConfig<'a> {
    pub items: &'a [TreeItem],
    pub fetcher: Arc<Fetcher>,
    pub read_ahead: ReadAhead,
    /// User and group that own everything in the folder.
    pub owner: (u32, u32),
    /// Timestamp given to the commit's files.
    pub commit_time: u32,
    /// Makes file handles unguessable.
    pub handle_secret: u64,
    /// Holds the upper layer (`upper/`) and the list of removed files.
    pub state_dir: PathBuf,
    /// Receives every path changed through the folder.
    pub events: Option<mpsc::UnboundedSender<Touched>>,
    /// If set, the folder contains a `.git` file pointing here.
    pub git_dir: Option<PathBuf>,
}

pub struct Inner {
    tree: RwLock<Tree>,
    fetcher: Arc<Fetcher>,
    read_ahead: ReadAhead,
    uid: u32,
    gid: u32,
    handle_secret: u64,
    upper_root: PathBuf,
    deleted_file: PathBuf,
    events: Option<mpsc::UnboundedSender<Touched>>,
    trace: Mutex<Trace>,
}

/// The folder. Cheap to clone: the server holds one copy and the helper
/// keeps others to apply edits and report on what happened.
#[derive(Clone)]
pub struct RepoFs(Arc<Inner>);

impl std::ops::Deref for RepoFs {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}

fn now() -> nfstime3 {
    to_nfstime(SystemTime::now())
}

fn to_nfstime(time: SystemTime) -> nfstime3 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    nfstime3 {
        seconds: since.as_secs() as u32,
        nseconds: since.subsec_nanos(),
    }
}

fn from_nfstime(time: nfstime3) -> SystemTime {
    UNIX_EPOCH + std::time::Duration::new(u64::from(time.seconds), time.nseconds)
}

/// A single path component that is safe to use under the upper directory.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}

/// A relative path made only of valid components.
pub fn valid_path(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(valid_name)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn base_entries(items: &[TreeItem]) -> BTreeMap<String, BaseEntry> {
    items
        .iter()
        .filter_map(|item| {
            let kind = match (item.kind.as_str(), item.mode.as_str()) {
                ("commit", _) => BaseKind::Submodule,
                ("blob", "120000") => BaseKind::Symlink,
                ("blob", mode) => BaseKind::File {
                    executable: mode == "100755",
                },
                _ => return None, // folders are implied by the files in them
            };
            valid_path(&item.path).then(|| {
                (
                    item.path.clone(),
                    BaseEntry {
                        sha: item.sha.clone(),
                        size: item.size.unwrap_or(0),
                        kind,
                    },
                )
            })
        })
        .collect()
}

/// How many removed files are remembered for the log.
const REMEMBER_GONE: usize = 8192;

impl Tree {
    fn node(&self, id: fileid3) -> Result<&Node, nfsstat3> {
        self.nodes.get(&id).ok_or_else(|| self.not_here(id))
    }

    /// The answer for an id that has no file, with a line in the log saying
    /// which of the two ordinary reasons applies, or that neither does.
    fn not_here(&self, id: fileid3) -> nfsstat3 {
        match self.gone.iter().rev().find(|(gone, _, _)| *gone == id) {
            Some((_, path, when)) => log::debug!(
                "the system asked about /{path}, removed {:.1}s ago; told it the file is gone",
                when.elapsed().as_secs_f64()
            ),
            None if id >= self.next_id => log::warn!(
                "the system asked about a file this folder never had (number {id}); told it the file is gone"
            ),
            None => log::debug!("the system asked about a file removed a while ago (number {id}); told it the file is gone"),
        }
        nfsstat3::NFS3ERR_STALE
    }

    fn remember_gone(&mut self, id: fileid3, path: String) {
        if self.gone.len() == REMEMBER_GONE {
            self.gone.pop_front();
        }
        self.gone.push_back((id, path, Instant::now()));
    }

    fn children(&self, id: fileid3) -> Result<&BTreeMap<String, fileid3>, nfsstat3> {
        match &self.node(id)?.kind {
            Kind::Dir { children } => Ok(children),
            _ => Err(nfsstat3::NFS3ERR_NOTDIR),
        }
    }

    fn children_mut(&mut self, id: fileid3) -> Result<&mut BTreeMap<String, fileid3>, nfsstat3> {
        if !self.nodes.contains_key(&id) {
            return Err(self.not_here(id));
        }
        match &mut self.nodes.get_mut(&id).ok_or(nfsstat3::NFS3ERR_STALE)?.kind {
            Kind::Dir { children } => Ok(children),
            _ => Err(nfsstat3::NFS3ERR_NOTDIR),
        }
    }

    fn path_of(&self, id: fileid3) -> String {
        let mut parts = Vec::new();
        let mut at = id;
        while at != ROOT {
            let Some(node) = self.nodes.get(&at) else {
                break;
            };
            parts.push(node.name.as_str());
            at = node.parent;
        }
        parts.reverse();
        parts.join("/")
    }

    fn resolve(&self, path: &str) -> Option<fileid3> {
        let mut at = ROOT;
        for part in path.split('/').filter(|part| !part.is_empty()) {
            at = *self.children(at).ok()?.get(part)?;
        }
        Some(at)
    }

    fn insert(&mut self, parent: fileid3, name: &str, kind: Kind, mtime: nfstime3) -> fileid3 {
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(
            id,
            Node {
                parent,
                name: name.to_string(),
                kind,
                mtime,
            },
        );
        if let Ok(children) = self.children_mut(parent) {
            children.insert(name.to_string(), id);
        }
        id
    }

    fn stamp(&mut self, id: fileid3) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.mtime = now();
        }
    }

    /// The folder at `path`, creating it and any missing folders above it.
    /// `None` if something that is not a folder is in the way.
    fn ensure_dir(&mut self, path: &str, mtime: nfstime3) -> Option<fileid3> {
        let mut at = ROOT;
        for part in path.split('/').filter(|part| !part.is_empty()) {
            at = match self.children(at).ok()?.get(part) {
                Some(found) => *found,
                None => self.insert(
                    at,
                    part,
                    Kind::Dir {
                        children: BTreeMap::new(),
                    },
                    mtime,
                ),
            };
        }
        matches!(self.nodes.get(&at)?.kind, Kind::Dir { .. }).then_some(at)
    }

    /// Detaches `id` from its folder and forgets it and everything below it.
    fn detach(&mut self, id: fileid3) {
        let path = self.path_of(id);
        let Some(node) = self.nodes.remove(&id) else {
            return;
        };
        if let Ok(children) = self.children_mut(node.parent) {
            children.remove(&node.name);
        }
        self.stamp(node.parent);
        if let Kind::Dir { children } = node.kind {
            let mut pending: Vec<(fileid3, String)> = children
                .into_iter()
                .map(|(name, child)| (child, join(&path, &name)))
                .collect();
            while let Some((next, below)) = pending.pop() {
                if let Some(Node {
                    kind: Kind::Dir { children },
                    ..
                }) = self.nodes.remove(&next)
                {
                    pending.extend(
                        children
                            .into_iter()
                            .map(|(name, child)| (child, join(&below, &name))),
                    );
                }
                self.remember_gone(next, below);
            }
        }
        self.remember_gone(id, path);
    }

    /// Ids of every file and symlink at or below `id`, with their paths.
    fn files_below(&self, id: fileid3) -> Vec<(fileid3, String)> {
        let mut out = Vec::new();
        let mut pending = vec![(id, self.path_of(id))];
        while let Some((at, path)) = pending.pop() {
            match self.nodes.get(&at).map(|node| &node.kind) {
                Some(Kind::Dir { children }) => {
                    pending.extend(
                        children
                            .iter()
                            .map(|(name, child)| (*child, join(&path, name))),
                    );
                }
                Some(_) => out.push((at, path)),
                None => {}
            }
        }
        out
    }

    fn add_base_node(&mut self, path: &str, entry: &BaseEntry, mtime: nfstime3) {
        let (parent_path, name) = path.rsplit_once('/').unwrap_or(("", path));
        if entry.kind == BaseKind::Submodule {
            self.ensure_dir(path, mtime);
            return;
        }
        let Some(parent) = self.ensure_dir(parent_path, mtime) else {
            return;
        };
        if self
            .children(parent)
            .is_ok_and(|children| children.contains_key(name))
        {
            return;
        }
        let content = Content::Base {
            sha: entry.sha.clone(),
            size: entry.size,
        };
        let kind = match entry.kind {
            BaseKind::File { executable } => Kind::File {
                content,
                executable,
            },
            _ => Kind::Symlink { content },
        };
        self.insert(parent, name, kind, mtime);
    }

    fn is_upper(&self, id: fileid3) -> bool {
        matches!(
            self.nodes.get(&id).map(|node| &node.kind),
            Some(
                Kind::File {
                    content: Content::Upper,
                    ..
                } | Kind::Symlink {
                    content: Content::Upper
                }
            )
        )
    }
}

impl RepoFs {
    /// Read through the same filesystem as the mount, bypassing the kernel's
    /// cached directory entries. Snapshot names only, never lock across fetches.
    pub async fn visit_files(
        &self,
        max_bytes: u32,
        visit: &mut (dyn FnMut(String, Vec<u8>) -> bool + Send),
    ) {
        let mut files = self.tree.read().unwrap().files_below(ROOT);
        files.sort_unstable_by(|a, b| a.1.cmp(&b.1));
        for (id, path) in files {
            if path.split('/').any(|part| part == GIT_POINTER) {
                continue;
            }
            let Ok(attr) = self.attr_of(id) else { continue };
            if !matches!(attr.ftype, ftype3::NF3REG) || attr.size > u64::from(max_bytes) {
                continue;
            }
            if let Ok((bytes, true)) = self.read(id, 0, max_bytes).await {
                if !visit(path, bytes) {
                    break;
                }
            }
        }
    }

    pub fn new(config: FsConfig) -> Result<Self, String> {
        let commit_time = nfstime3 {
            // Git re-reads every entry as a potential same-second change
            // if a freshly created commit is as new as the index itself.
            seconds: config.commit_time.min(now().seconds.saturating_sub(2)),
            nseconds: 0,
        };
        let upper_root = config.state_dir.join("upper");
        std::fs::create_dir_all(&upper_root)
            .map_err(|e| format!("could not create {}: {e}", upper_root.display()))?;
        let deleted_file = config.state_dir.join("deleted.json");

        let mut tree = Tree {
            nodes: HashMap::from([(
                ROOT,
                Node {
                    parent: 0,
                    name: String::new(),
                    kind: Kind::Dir {
                        children: BTreeMap::new(),
                    },
                    mtime: commit_time,
                },
            )]),
            next_id: ROOT + 1,
            gone: VecDeque::new(),
            base: base_entries(config.items),
            deleted: std::fs::read(&deleted_file)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
        };
        let base = tree.base.clone();
        tree.deleted.retain(|path| base.contains_key(path));
        for (path, entry) in &base {
            if !tree.deleted.contains(path) {
                tree.add_base_node(path, entry, commit_time);
            }
        }
        if let Some(git_dir) = &config.git_dir {
            let pointer = format!("gitdir: {}\n", git_dir.display()).into_bytes();
            tree.insert(
                ROOT,
                GIT_POINTER,
                Kind::File {
                    content: Content::Fixed(Arc::new(pointer)),
                    executable: false,
                },
                commit_time,
            );
        }

        let restored = adopt_upper(&mut tree, &upper_root, "");
        if restored > 0 {
            log::info!(
                "{restored} changed or new file(s) from an earlier session are back in the folder"
            );
        }
        let fs = RepoFs(Arc::new(Inner {
            tree: RwLock::new(tree),
            fetcher: config.fetcher,
            read_ahead: config.read_ahead,
            uid: config.owner.0,
            gid: config.owner.1,
            handle_secret: config.handle_secret,
            upper_root,
            deleted_file,
            events: config.events,
            trace: Mutex::new(Trace::default()),
        }));
        {
            let mut tree = fs.tree.write().unwrap();
            fs.settle(&mut tree);
        }
        Ok(fs)
    }
}

/// Puts what is in the upper directory from an earlier session back into
/// the tree. Returns how many files that was.
fn adopt_upper(tree: &mut Tree, real: &Path, path: &str) -> usize {
    let Ok(entries) = std::fs::read_dir(real) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !valid_name(&name) || (path.is_empty() && name == GIT_POINTER) {
            continue;
        }
        let child_path = join(path, &name);
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if tree.ensure_dir(&child_path, now()).is_some() {
                count += adopt_upper(tree, &entry.path(), &child_path);
            }
            continue;
        }
        let kind = if file_type.is_symlink() {
            Kind::Symlink {
                content: Content::Upper,
            }
        } else {
            Kind::File {
                content: Content::Upper,
                executable: entry
                    .metadata()
                    .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0),
            }
        };
        if let Some(existing) = tree.resolve(&child_path) {
            tree.detach(existing);
        }
        if let Some(parent) = tree.ensure_dir(path, now()) {
            tree.insert(parent, &name, kind, now());
            tree.deleted.remove(&child_path);
            count += 1;
        }
    }
    count
}

/// What `apply_edit` found at the path it was asked to write.
enum Found {
    Nothing,
    Dir,
    /// The commit's version, with exactly the contents being written.
    SameAsWritten,
    LocalCopy {
        executable: bool,
    },
    Other,
}

impl Inner {
    fn upper(&self, path: &str) -> PathBuf {
        self.upper_root.join(path)
    }

    fn touched(&self, path: String) {
        if let Some(events) = &self.events {
            let _ = events.send(Touched(path));
        }
    }

    fn save_deleted(&self, tree: &Tree) {
        let result = serde_json::to_vec(&tree.deleted)
            .map_err(|e| e.to_string())
            .and_then(|json| std::fs::write(&self.deleted_file, json).map_err(|e| e.to_string()));
        if let Err(error) = result {
            log::warn!(
                "could not record removed files in {}: {error}",
                self.deleted_file.display()
            );
        }
    }

    fn attr(&self, tree: &Tree, id: fileid3, node: &Node) -> fattr3 {
        let real = || self.upper(&tree.path_of(id));
        let (ftype, mode, nlink, size, mtime) = match &node.kind {
            Kind::Dir { children } => (
                ftype3::NF3DIR,
                0o755,
                2,
                children.len() as u64 * 32,
                node.mtime,
            ),
            Kind::File {
                content,
                executable,
            } => {
                let mode = if *executable { 0o755 } else { 0o644 };
                match content {
                    Content::Base { size, .. } => (ftype3::NF3REG, mode, 1, *size, node.mtime),
                    Content::Fixed(bytes) => {
                        (ftype3::NF3REG, 0o444, 1, bytes.len() as u64, node.mtime)
                    }
                    Content::Upper => match std::fs::metadata(real()) {
                        Ok(meta) => (
                            ftype3::NF3REG,
                            mode,
                            1,
                            meta.len(),
                            meta.modified().map(to_nfstime).unwrap_or(node.mtime),
                        ),
                        Err(error) => {
                            log::warn!(
                                "{}: its local copy is unreadable: {error}",
                                tree.path_of(id)
                            );
                            (ftype3::NF3REG, mode, 1, 0, node.mtime)
                        }
                    },
                }
            }
            Kind::Symlink { content } => {
                let size = match content {
                    Content::Base { size, .. } => *size,
                    Content::Fixed(bytes) => bytes.len() as u64,
                    Content::Upper => std::fs::read_link(real())
                        .map(|target| target.as_os_str().len() as u64)
                        .unwrap_or(0),
                };
                (ftype3::NF3LNK, 0o777, 1, size, node.mtime)
            }
        };
        fattr3 {
            ftype,
            mode,
            nlink,
            uid: self.uid,
            gid: self.gid,
            size,
            used: size,
            rdev: specdata3::default(),
            fsid: 0xFE44_0C0D,
            fileid: id,
            atime: mtime,
            mtime,
            ctime: mtime,
        }
    }

    fn attr_of(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        let tree = self.tree.read().unwrap();
        Ok(self.attr(&tree, id, tree.node(id)?))
    }

    /// Ids of the contents to download together with the file `id`: the
    /// widest folder around it that fits the read-ahead limits, or failing
    /// that the smallest files next to it.
    fn read_ahead_for(&self, id: fileid3) -> Vec<String> {
        let limits = self.read_ahead;
        if limits.max_bytes == 0 {
            return Vec::new();
        }
        let tree = self.tree.read().unwrap();
        let eligible = |node: &Node| match &node.kind {
            Kind::File {
                content: Content::Base { sha, size },
                ..
            }
            | Kind::Symlink {
                content: Content::Base { sha, size },
            } if *size <= limits.max_file_bytes => Some((*size, sha.clone())),
            _ => None,
        };
        // Everything below `dir` that read-ahead may fetch, or None as soon
        // as it would exceed the limits.
        let subtree = |dir: fileid3| -> Option<Vec<(u64, String)>> {
            let mut out = Vec::new();
            let mut bytes = 0u64;
            let mut pending = vec![dir];
            while let Some(at) = pending.pop() {
                let node = tree.nodes.get(&at)?;
                if let Kind::Dir { children } = &node.kind {
                    pending.extend(children.values().copied());
                } else if let Some((size, sha)) = eligible(node) {
                    bytes += size;
                    out.push((size, sha));
                    if bytes > limits.max_bytes || out.len() as u32 > limits.max_files {
                        return None;
                    }
                }
            }
            Some(out)
        };
        let Some(parent) = tree.nodes.get(&id).map(|node| node.parent) else {
            return Vec::new();
        };
        let mut chosen = match subtree(parent) {
            Some(first) => {
                let mut best = first;
                let mut scope = parent;
                while scope != ROOT {
                    let above = tree.nodes[&scope].parent;
                    match subtree(above) {
                        Some(wider) => {
                            best = wider;
                            scope = above;
                        }
                        None => break,
                    }
                }
                best
            }
            None => {
                // Too much below this folder: take its own files, smallest first.
                let mut own: Vec<(u64, String)> = tree
                    .children(parent)
                    .map(|children| {
                        children
                            .values()
                            .filter_map(|child| eligible(tree.nodes.get(child)?))
                            .collect()
                    })
                    .unwrap_or_default();
                own.sort_by_key(|(size, _)| *size);
                let (mut bytes, mut files) = (0u64, 0u32);
                own.retain(|(size, _)| {
                    bytes += size;
                    files += 1;
                    bytes <= limits.max_bytes && files <= limits.max_files
                });
                own
            }
        };
        drop(tree);
        chosen.retain(|(_, sha)| !self.fetcher.is_present(sha));
        chosen.into_iter().map(|(_, sha)| sha).collect()
    }

    /// Downloads (if needed) and returns the commit's contents for `id`.
    async fn base_bytes(
        &self,
        id: fileid3,
        path: &str,
        sha: &str,
    ) -> Result<Arc<Vec<u8>>, nfsstat3> {
        let first_read = {
            let mut trace = self.trace.lock().unwrap();
            let first = trace.seen.insert(path.to_string());
            if first {
                trace.order.push(path.to_string());
            }
            first
        };
        let waited = self
            .fetcher
            .ensure(sha, path, || self.read_ahead_for(id))
            .await
            .map_err(|error| {
                log::error!("{path}: {error}");
                nfsstat3::NFS3ERR_IO
            })?;
        if first_read {
            let stats = &self.fetcher.stats;
            if waited {
                stats.misses.fetch_add(1, Ordering::Relaxed);
                log::debug!("open {path} (waited for a download)");
            } else {
                stats.hits.fetch_add(1, Ordering::Relaxed);
                log::debug!("open {path} (already downloaded)");
            }
        }
        self.fetcher.content(sha).await.map_err(|error| {
            log::error!("{path}: {error}");
            nfsstat3::NFS3ERR_IO
        })
    }

    fn io_error(&self, what: &str, path: &str, error: std::io::Error) -> nfsstat3 {
        log::error!("{what} {path}: {error}");
        match error.kind() {
            std::io::ErrorKind::NotFound => nfsstat3::NFS3ERR_NOENT,
            std::io::ErrorKind::PermissionDenied => nfsstat3::NFS3ERR_ACCES,
            std::io::ErrorKind::StorageFull => nfsstat3::NFS3ERR_NOSPC,
            _ => nfsstat3::NFS3ERR_IO,
        }
    }

    /// Writes `bytes` as the upper-layer file for `path`.
    fn write_upper(&self, path: &str, bytes: &[u8], executable: bool) -> std::io::Result<()> {
        let real = self.upper(path);
        if let Some(parent) = real.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // A symlink may be in the way from an earlier life of this path.
        if real.symlink_metadata().is_ok_and(|meta| !meta.is_file()) {
            let _ = std::fs::remove_file(&real);
        }
        std::fs::write(&real, bytes)?;
        std::fs::set_permissions(
            &real,
            std::fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
        )
    }

    /// Makes sure the file `id` lives in the upper layer, so it can be
    /// written to. With `keep_contents` false the copy starts empty and
    /// nothing is downloaded.
    async fn materialize(&self, id: fileid3, keep_contents: bool) -> Result<(), nfsstat3> {
        loop {
            let (path, sha) = {
                let tree = self.tree.read().unwrap();
                match &tree.node(id)?.kind {
                    Kind::File {
                        content: Content::Upper,
                        ..
                    } => return Ok(()),
                    Kind::File {
                        content: Content::Base { sha, .. },
                        ..
                    } => (tree.path_of(id), sha.clone()),
                    Kind::File {
                        content: Content::Fixed(_),
                        ..
                    } => return Err(nfsstat3::NFS3ERR_ACCES),
                    Kind::Dir { .. } => return Err(nfsstat3::NFS3ERR_ISDIR),
                    Kind::Symlink { .. } => return Err(nfsstat3::NFS3ERR_INVAL),
                }
            };
            let bytes = if keep_contents {
                self.base_bytes(id, &path, &sha).await?
            } else {
                Arc::new(Vec::new())
            };
            let mut tree = self.tree.write().unwrap();
            // The file may have been renamed, replaced or removed meanwhile.
            let path_now = tree.path_of(id);
            let Some(Node {
                kind:
                    Kind::File {
                        content,
                        executable,
                    },
                ..
            }) = tree.nodes.get_mut(&id)
            else {
                return Err(nfsstat3::NFS3ERR_STALE);
            };
            match content {
                Content::Base { sha: sha_now, .. } if *sha_now == sha && path_now == path => {
                    self.write_upper(&path, &bytes, *executable)
                        .map_err(|e| self.io_error("could not make a local copy of", &path, e))?;
                    *content = Content::Upper;
                    log::debug!("{path} now has a local copy ({} bytes)", bytes.len());
                    return Ok(());
                }
                Content::Upper => return Ok(()),
                _ => continue,
            }
        }
    }

    /// Removes the node `id` (a file, symlink or empty folder) as the user.
    fn remove_node(&self, tree: &mut Tree, id: fileid3) -> Result<String, nfsstat3> {
        let path = tree.path_of(id);
        match &tree.node(id)?.kind {
            Kind::Dir { children } if !children.is_empty() => {
                return Err(nfsstat3::NFS3ERR_NOTEMPTY)
            }
            Kind::Dir { .. } => {
                let _ = std::fs::remove_dir(self.upper(&path));
            }
            Kind::File {
                content: Content::Fixed(_),
                ..
            } => return Err(nfsstat3::NFS3ERR_ACCES),
            Kind::File { content, .. } | Kind::Symlink { content } => {
                if matches!(content, Content::Upper) {
                    let _ = std::fs::remove_file(self.upper(&path));
                }
            }
        }
        tree.detach(id);
        if tree.base.contains_key(&path) && tree.deleted.insert(path.clone()) {
            self.save_deleted(tree);
        }
        Ok(path)
    }

    fn name(filename: &filename3) -> Result<&str, nfsstat3> {
        std::str::from_utf8(filename)
            .ok()
            .filter(|name| valid_name(name))
            .ok_or(nfsstat3::NFS3ERR_INVAL)
    }

    /// Creates an empty upper-layer file `name` in `dirid`.
    fn create_file(
        &self,
        dirid: fileid3,
        name: &str,
        executable: bool,
    ) -> Result<fileid3, nfsstat3> {
        let mut tree = self.tree.write().unwrap();
        tree.children(dirid)?;
        let path = join(&tree.path_of(dirid), name);
        self.write_upper(&path, &[], executable)
            .map_err(|e| self.io_error("could not create", &path, e))?;
        let id = tree.insert(
            dirid,
            name,
            Kind::File {
                content: Content::Upper,
                executable,
            },
            now(),
        );
        tree.stamp(dirid);
        if tree.deleted.remove(&path) {
            self.save_deleted(&tree);
        }
        drop(tree);
        self.touched(path);
        Ok(id)
    }

    // ---- reporting ---------------------------------------------------------------

    /// Paths read so far, in first-read order.
    pub fn read_paths(&self) -> Vec<String> {
        self.trace.lock().unwrap().order.clone()
    }

    /// Content ids for the given paths, skipping paths that are not files of
    /// the commit.
    pub fn shas_for(&self, paths: &[String]) -> Vec<String> {
        let tree = self.tree.read().unwrap();
        paths
            .iter()
            .filter_map(|path| tree.base.get(path))
            .filter(|entry| entry.kind != BaseKind::Submodule)
            .map(|entry| entry.sha.clone())
            .collect()
    }

    /// `paths` without the ones that are not files of the commit.
    pub fn existing(&self, paths: Vec<String>) -> Vec<String> {
        let tree = self.tree.read().unwrap();
        paths
            .into_iter()
            .filter(|path| {
                tree.base
                    .get(path)
                    .is_some_and(|entry| entry.kind != BaseKind::Submodule)
            })
            .collect()
    }

    /// Number of files in the commit, and their total size.
    pub fn commit_size(&self) -> (u32, u64) {
        let tree = self.tree.read().unwrap();
        tree.base
            .values()
            .filter(|entry| entry.kind != BaseKind::Submodule)
            .fold((0, 0), |(files, bytes), entry| {
                (files + 1, bytes + entry.size)
            })
    }

    /// How many of the commit's files have their contents downloaded, and
    /// their total size.
    pub fn downloaded(&self) -> (u32, u64) {
        let tree = self.tree.read().unwrap();
        tree.base
            .values()
            .filter(|entry| {
                entry.kind != BaseKind::Submodule && self.fetcher.is_present(&entry.sha)
            })
            .fold((0, 0), |(files, bytes), entry| {
                (files + 1, bytes + entry.size)
            })
    }

    /// Every file that differs from the commit: those with a local copy and
    /// those removed. (A local copy may turn out identical to the commit;
    /// the caller compares if it matters.)
    pub fn local_changes(&self) -> Vec<LocalChange> {
        let tree = self.tree.read().unwrap();
        let mut out: Vec<LocalChange> = tree
            .files_below(ROOT)
            .into_iter()
            .filter(|(id, _)| tree.is_upper(*id))
            .map(|(_, path)| LocalChange {
                path,
                deleted: false,
            })
            .collect();
        out.extend(tree.deleted.iter().map(|path| LocalChange {
            path: path.clone(),
            deleted: true,
        }));
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    /// True if something (a file, symlink or folder) is at `path`.
    pub fn exists(&self, path: &str) -> bool {
        self.tree.read().unwrap().resolve(path).is_some()
    }

    /// The bytes of a regular file that has a local copy. `None` if the path
    /// is absent, is not a regular file, or still shows the commit's version.
    pub fn read_local(&self, path: &str) -> Option<Vec<u8>> {
        let tree = self.tree.read().unwrap();
        let id = tree.resolve(path)?;
        match &tree.nodes.get(&id)?.kind {
            Kind::File {
                content: Content::Upper,
                ..
            } => std::fs::read(self.upper(path)).ok(),
            _ => None,
        }
    }

    /// Size of the local copy of the regular file at `path`, if it has one.
    pub fn local_size(&self, path: &str) -> Option<u64> {
        let tree = self.tree.read().unwrap();
        let id = tree.resolve(path)?;
        match &tree.nodes.get(&id)?.kind {
            Kind::File {
                content: Content::Upper,
                ..
            } => std::fs::metadata(self.upper(path))
                .ok()
                .map(|meta| meta.len()),
            _ => None,
        }
    }

    /// One entry per file of the commit, for writing git's index.
    pub fn index_entries(&self) -> Vec<IndexEntry> {
        let tree = self.tree.read().unwrap();
        tree.base
            .iter()
            .map(|(path, entry)| {
                let mode = match entry.kind {
                    BaseKind::File { executable: false } => 0o100644,
                    BaseKind::File { executable: true } => 0o100755,
                    BaseKind::Symlink => 0o120000,
                    BaseKind::Submodule => 0o160000,
                };
                let untouched = tree.resolve(path).and_then(|id| {
                    let node = tree.nodes.get(&id)?;
                    match (&node.kind, entry.kind) {
                        (
                            Kind::File {
                                content: Content::Base { sha, size },
                                executable,
                            },
                            BaseKind::File {
                                executable: base_executable,
                            },
                        ) if *sha == entry.sha && *executable == base_executable => {
                            Some((*size, node.mtime.seconds, id))
                        }
                        (
                            Kind::Symlink {
                                content: Content::Base { sha, size },
                            },
                            BaseKind::Symlink,
                        ) if *sha == entry.sha => Some((*size, node.mtime.seconds, id)),
                        _ => None,
                    }
                });
                IndexEntry {
                    path: path.clone(),
                    sha: entry.sha.clone(),
                    mode,
                    untouched,
                }
            })
            .collect()
    }

    // ---- changes made by the editor, not through the folder -------------------------

    /// Sets the contents of `path` (creating it and its folders), or removes
    /// it when `content` is `None`. Does not report the change back to the
    /// listener. Returns whether anything changed.
    pub fn apply_edit(&self, path: &str, content: Option<&[u8]>) -> Result<bool, String> {
        if !valid_path(path) || path == GIT_POINTER {
            return Err(format!("\"{path}\" is not a usable path"));
        }
        let mut tree = self.tree.write().unwrap();
        let existing = tree.resolve(path);
        let Some(bytes) = content else {
            return match existing {
                None => Ok(false),
                Some(id) if matches!(tree.nodes[&id].kind, Kind::Dir { .. }) => {
                    Err(format!("{path} is a folder"))
                }
                Some(id) => self
                    .remove_node(&mut tree, id)
                    .map(|_| true)
                    .map_err(|status| format!("could not remove {path}: {status:?}")),
            };
        };

        let sha = ferrocode_core::git::blob_sha(bytes);
        let base = tree.base.get(path).cloned();
        let same_as_commit = base
            .as_ref()
            .is_some_and(|entry| entry.sha == sha && matches!(entry.kind, BaseKind::File { .. }));
        let found = match existing.map(|id| &tree.nodes[&id].kind) {
            None => Found::Nothing,
            Some(Kind::Dir { .. }) => Found::Dir,
            Some(Kind::File {
                content: Content::Base { sha: current, .. },
                ..
            }) if *current == sha => Found::SameAsWritten,
            Some(Kind::File {
                content: Content::Upper,
                executable,
            }) => Found::LocalCopy {
                executable: *executable,
            },
            Some(_) => Found::Other,
        };
        match found {
            Found::Dir => return Err(format!("{path} is a folder")),
            Found::SameAsWritten => return Ok(false),
            Found::LocalCopy { .. } if same_as_commit => {
                // Back to the commit's version: drop the local copy.
                let _ = std::fs::remove_file(self.upper(path));
                tree.detach(existing.expect("found something"));
                tree.add_base_node(path, &base.expect("same as the commit"), now());
                return Ok(true);
            }
            Found::LocalCopy { executable } => {
                if std::fs::read(self.upper(path)).is_ok_and(|current| current == bytes) {
                    return Ok(false);
                }
                self.write_upper(path, bytes, executable)
                    .map_err(|e| format!("could not write {path}: {e}"))?;
                return Ok(true);
            }
            // A commit-version file with other contents, or a symlink:
            // replace it.
            Found::Other => tree.detach(existing.expect("found something")),
            Found::Nothing => {}
        }
        if same_as_commit {
            tree.add_base_node(path, &base.expect("same as the commit"), now());
            if tree.deleted.remove(path) {
                self.save_deleted(&tree);
            }
            return Ok(true);
        }
        let (parent_path, name) = path.rsplit_once('/').unwrap_or(("", path));
        let parent = tree
            .ensure_dir(parent_path, now())
            .ok_or_else(|| format!("a file is in the way of {parent_path}"))?;
        let executable = matches!(
            base.map(|entry| entry.kind),
            Some(BaseKind::File { executable: true })
        );
        self.write_upper(path, bytes, executable)
            .map_err(|e| format!("could not write {path}: {e}"))?;
        tree.insert(
            parent,
            name,
            Kind::File {
                content: Content::Upper,
                executable,
            },
            now(),
        );
        tree.stamp(parent);
        if tree.deleted.remove(path) {
            self.save_deleted(&tree);
        }
        Ok(true)
    }

    /// Puts `path` back to the commit's version: a changed file loses its
    /// local copy, a removed file returns, a file the commit does not have
    /// is removed.
    pub fn revert(&self, path: &str) -> Result<(), String> {
        if !valid_path(path) || path == GIT_POINTER {
            return Err(format!("\"{path}\" is not a usable path"));
        }
        let mut tree = self.tree.write().unwrap();
        if let Some(id) = tree.resolve(path) {
            if matches!(tree.nodes[&id].kind, Kind::Dir { .. }) {
                return Err(format!("{path} is a folder"));
            }
            if tree.is_upper(id) {
                let _ = std::fs::remove_file(self.upper(path));
            }
            tree.detach(id);
        }
        let deleted_changed = tree.deleted.remove(path);
        if let Some(entry) = tree.base.get(path).cloned() {
            tree.add_base_node(path, &entry, now());
        }
        if deleted_changed {
            self.save_deleted(&tree);
        }
        Ok(())
    }

    /// Local copies that turned out identical to the commit's version stop
    /// being local copies, so that they follow the commit again when it
    /// moves. Their contents go into the store (no download is needed to
    /// read them later); the file keeps its identity and its time. Returns
    /// how many there were.
    fn settle(&self, tree: &mut Tree) -> usize {
        let candidates: Vec<(fileid3, String, BaseEntry)> = tree
            .files_below(ROOT)
            .into_iter()
            .filter_map(|(id, path)| {
                let executable = match &tree.nodes.get(&id)?.kind {
                    Kind::File {
                        content: Content::Upper,
                        executable,
                    } => *executable,
                    _ => return None,
                };
                let entry = tree.base.get(&path)?;
                (entry.kind == BaseKind::File { executable }).then(|| (id, path, entry.clone()))
            })
            .collect();
        let mut settled = 0;
        for (id, path, entry) in candidates {
            let local = self.upper(&path);
            if std::fs::metadata(&local).map(|meta| meta.len()).ok() != Some(entry.size) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&local) else {
                continue;
            };
            if ferrocode_core::git::blob_sha(&bytes) != entry.sha {
                continue;
            }
            if let Err(error) = self.fetcher.keep(&entry.sha, &bytes) {
                log::debug!("{path} stays a local copy: {error}");
                continue;
            }
            if let Some(Kind::File { content, .. }) =
                tree.nodes.get_mut(&id).map(|node| &mut node.kind)
            {
                *content = Content::Base {
                    sha: entry.sha,
                    size: entry.size,
                };
                let _ = std::fs::remove_file(&local);
                settled += 1;
            }
        }
        if settled > 0 {
            log::debug!("{settled} local file(s) are identical to the commit and no longer count as changed");
        }
        settled
    }

    /// Moves the folder to a new commit. Files that still show the old
    /// commit's version switch to the new one (nothing is downloaded); files
    /// with local copies and files removed here are left as they are.
    pub fn rebase(&self, items: &[TreeItem]) {
        let new_base = base_entries(items);
        // Slightly in the past: git distrusts a file whose time is not older
        // than its index and would read (so download) it to be sure.
        let stamp = to_nfstime(SystemTime::now() - std::time::Duration::from_secs(2));
        let mut tree = self.tree.write().unwrap();
        self.settle(&mut tree);
        let mut emptied: Vec<fileid3> = Vec::new();
        let (mut updated, mut removed, mut added) = (0, 0, 0);

        for (id, path) in tree.files_below(ROOT) {
            let Some(node) = tree.nodes.get(&id) else {
                continue;
            };
            let parent = node.parent;
            let (sha, kind) = match &node.kind {
                Kind::File {
                    content: Content::Base { sha, .. },
                    executable,
                } => (
                    sha.clone(),
                    BaseKind::File {
                        executable: *executable,
                    },
                ),
                Kind::Symlink {
                    content: Content::Base { sha, .. },
                } => (sha.clone(), BaseKind::Symlink),
                _ => continue,
            };
            match new_base.get(&path) {
                Some(entry) if entry.sha == sha && entry.kind == kind => {}
                Some(entry) if entry.kind != BaseKind::Submodule => {
                    tree.detach(id);
                    tree.add_base_node(&path, entry, stamp);
                    updated += 1;
                }
                _ => {
                    tree.detach(id);
                    emptied.push(parent);
                    removed += 1;
                }
            }
        }
        // Folders left empty by files that are gone from the commit.
        while let Some(dir) = emptied.pop() {
            if dir == ROOT {
                continue;
            }
            let Some(node) = tree.nodes.get(&dir) else {
                continue;
            };
            if matches!(&node.kind, Kind::Dir { children } if children.is_empty()) {
                let parent = node.parent;
                let _ = std::fs::remove_dir(self.upper(&tree.path_of(dir)));
                tree.detach(dir);
                emptied.push(parent);
            }
        }
        for (path, entry) in &new_base {
            if tree.resolve(path).is_none() && !tree.deleted.contains(path) {
                tree.add_base_node(path, entry, stamp);
                added += 1;
            }
        }
        let before = tree.deleted.len();
        tree.deleted.retain(|path| new_base.contains_key(path));
        if tree.deleted.len() != before {
            self.save_deleted(&tree);
        }
        tree.base = new_base;
        log::info!("the folder moved to a new commit: {updated} file(s) changed, {added} added, {removed} removed");
    }

    /// Records a new commit as the one changes are measured against, without
    /// touching what the folder shows. For when git itself already updated
    /// the files (a push, pull or checkout run in the folder).
    pub fn set_base(&self, items: &[TreeItem]) {
        let new_base = base_entries(items);
        let mut tree = self.tree.write().unwrap();
        tree.deleted.retain(|path| new_base.contains_key(path));
        // A file the new commit has and the folder lacks counts as removed.
        let missing: Vec<String> = new_base
            .iter()
            .filter(|(path, entry)| {
                entry.kind != BaseKind::Submodule && tree.resolve(path).is_none()
            })
            .map(|(path, _)| path.clone())
            .collect();
        tree.deleted.extend(missing);
        tree.base = new_base;
        self.save_deleted(&tree);
        self.settle(&mut tree);
    }
}

#[async_trait]
impl NFSFileSystem for RepoFs {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::ReadWrite
    }

    fn root_dir(&self) -> fileid3 {
        ROOT
    }

    fn id_to_fh(&self, id: fileid3) -> nfs_fh3 {
        let mut data = Vec::with_capacity(16);
        data.extend_from_slice(&self.handle_secret.to_le_bytes());
        data.extend_from_slice(&id.to_le_bytes());
        nfs_fh3 { data }
    }

    fn fh_to_id(&self, handle: &nfs_fh3) -> Result<fileid3, nfsstat3> {
        if handle.data.len() != 16 {
            return Err(nfsstat3::NFS3ERR_BADHANDLE);
        }
        let secret = u64::from_le_bytes(handle.data[0..8].try_into().unwrap());
        if secret != self.handle_secret {
            // Also what a handle from an earlier run of the helper looks like.
            return Err(nfsstat3::NFS3ERR_STALE);
        }
        Ok(u64::from_le_bytes(handle.data[8..16].try_into().unwrap()))
    }

    async fn lookup(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        let tree = self.tree.read().unwrap();
        let children = tree.children(dirid)?;
        let name = std::str::from_utf8(filename).map_err(|_| nfsstat3::NFS3ERR_NOENT)?;
        let found = match name {
            "." => Some(dirid),
            ".." => Some(if dirid == ROOT {
                ROOT
            } else {
                tree.node(dirid)?.parent
            }),
            name => children.get(name).copied(),
        };
        log::trace!(
            "lookup {}/{name} → {}",
            tree.path_of(dirid),
            if found.is_some() { "found" } else { "absent" }
        );
        found.ok_or(nfsstat3::NFS3ERR_NOENT)
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        let tree = self.tree.read().unwrap();
        let node = tree.node(id)?;
        log::trace!("stat /{}", tree.path_of(id));
        Ok(self.attr(&tree, id, node))
    }

    async fn read(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        let slice = |content: &[u8]| {
            let start = (offset as usize).min(content.len());
            let end = start.saturating_add(count as usize).min(content.len());
            (content[start..end].to_vec(), end == content.len())
        };
        let (path, sha) = {
            let tree = self.tree.read().unwrap();
            let path = tree.path_of(id);
            log::trace!("read /{path} at {offset}, {count} bytes");
            match &tree.node(id)?.kind {
                Kind::Dir { .. } => return Err(nfsstat3::NFS3ERR_ISDIR),
                Kind::Symlink { .. } => return Err(nfsstat3::NFS3ERR_INVAL),
                Kind::File {
                    content: Content::Fixed(bytes),
                    ..
                } => return Ok(slice(bytes)),
                Kind::File {
                    content: Content::Upper,
                    ..
                } => {
                    // Read under the lock, so the file cannot be renamed or
                    // removed half-way.
                    let file = std::fs::File::open(self.upper(&path))
                        .map_err(|e| self.io_error("could not open the local copy of", &path, e))?;
                    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                    let want = u64::from(count).min(size.saturating_sub(offset)) as usize;
                    let mut buffer = vec![0u8; want];
                    file.read_exact_at(&mut buffer, offset)
                        .map_err(|e| self.io_error("could not read the local copy of", &path, e))?;
                    return Ok((buffer, offset + want as u64 >= size));
                }
                Kind::File {
                    content: Content::Base { sha, .. },
                    ..
                } => (path, sha.clone()),
            }
        };
        let content = self.base_bytes(id, &path, &sha).await?;
        Ok(slice(&content))
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        let tree = self.tree.read().unwrap();
        log::trace!("list /{} after {start_after}", tree.path_of(dirid));
        // Listed in id order, so "everything after id N" is well defined
        // even while the folder changes.
        let mut ids: Vec<fileid3> = tree.children(dirid)?.values().copied().collect();
        ids.sort_unstable();
        let from = ids.partition_point(|child| *child <= start_after);
        let entries: Vec<DirEntry> = ids[from..]
            .iter()
            .take(max_entries)
            .filter_map(|child| {
                let node = tree.nodes.get(child)?;
                Some(DirEntry {
                    fileid: *child,
                    name: node.name.as_bytes().into(),
                    attr: self.attr(&tree, *child, node),
                })
            })
            .collect();
        Ok(ReadDirResult {
            end: from + entries.len() >= ids.len(),
            entries,
        })
    }

    async fn readlink(&self, id: fileid3) -> Result<nfspath3, nfsstat3> {
        let (path, sha) = {
            let tree = self.tree.read().unwrap();
            let path = tree.path_of(id);
            match &tree.node(id)?.kind {
                Kind::Symlink {
                    content: Content::Base { sha, .. },
                } => (path, sha.clone()),
                Kind::Symlink {
                    content: Content::Upper,
                } => {
                    let target = std::fs::read_link(self.upper(&path))
                        .map_err(|e| self.io_error("could not read the link", &path, e))?;
                    return Ok(target.as_os_str().as_encoded_bytes().into());
                }
                Kind::Symlink {
                    content: Content::Fixed(bytes),
                } => return Ok(bytes.as_slice().into()),
                _ => return Err(nfsstat3::NFS3ERR_INVAL),
            }
        };
        let content = self.base_bytes(id, &path, &sha).await?;
        Ok(content.as_slice().into())
    }

    async fn setattr(&self, id: fileid3, setattr: sattr3) -> Result<fattr3, nfsstat3> {
        let new_size = match setattr.size {
            set_size3::size(size) => Some(size),
            set_size3::Void => None,
        };
        let new_executable = match setattr.mode {
            set_mode3::mode(mode) => Some(mode & 0o111 != 0),
            set_mode3::Void => None,
        };
        let new_mtime = match setattr.mtime {
            set_mtime::SET_TO_CLIENT_TIME(time) => Some(time),
            set_mtime::SET_TO_SERVER_TIME => Some(now()),
            set_mtime::DONT_CHANGE => None,
        };

        // A regular file that is resized or changes mode needs a local copy.
        let (is_file, mode_changes) = {
            let tree = self.tree.read().unwrap();
            match (&tree.node(id)?.kind, new_executable) {
                (Kind::File { executable, .. }, Some(wanted)) => (true, *executable != wanted),
                (Kind::File { .. }, None) => (true, false),
                _ => (false, false),
            }
        };
        if !is_file && new_size.is_some() {
            return Err(nfsstat3::NFS3ERR_INVAL);
        }
        let needs_copy = is_file && (new_size.is_some() || mode_changes);
        let mut tree = loop {
            if let Some(size) = new_size {
                // Truncating to nothing needs none of the old contents.
                self.materialize(id, size > 0).await?;
            } else if needs_copy {
                self.materialize(id, true).await?;
            }
            let tree = self.tree.write().unwrap();
            // The local copy can have been folded back into the commit
            // between the two steps; then make one again.
            if !needs_copy || tree.is_upper(id) {
                break tree;
            }
        };
        let path = tree.path_of(id);
        let real = self.upper(&path);
        let node = tree.nodes.get_mut(&id).ok_or(nfsstat3::NFS3ERR_STALE)?;
        let mut changed = false;
        match &mut node.kind {
            Kind::File {
                content: Content::Upper,
                executable,
            } => {
                if let Some(size) = new_size {
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&real)
                        .and_then(|file| file.set_len(size))
                        .map_err(|e| self.io_error("could not resize", &path, e))?;
                    changed = true;
                }
                if let Some(wanted) = new_executable.filter(|wanted| wanted != executable) {
                    *executable = wanted;
                    let mode = if wanted { 0o755 } else { 0o644 };
                    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(mode))
                        .map_err(|e| self.io_error("could not change the mode of", &path, e))?;
                    changed = true;
                }
                if let Some(time) = new_mtime {
                    std::fs::File::options()
                        .write(true)
                        .open(&real)
                        .and_then(|file| file.set_modified(from_nfstime(time)))
                        .map_err(|e| self.io_error("could not set the time of", &path, e))?;
                }
            }
            Kind::File {
                content: Content::Fixed(_),
                ..
            } => {}
            _ => {
                if let Some(time) = new_mtime {
                    node.mtime = time;
                }
            }
        }
        let attr = self.attr(&tree, id, tree.node(id)?);
        drop(tree);
        if changed {
            self.touched(path);
        }
        Ok(attr)
    }

    async fn write(&self, id: fileid3, offset: u64, data: &[u8]) -> Result<fattr3, nfsstat3> {
        let tree = loop {
            self.materialize(id, true).await?;
            let tree = self.tree.read().unwrap();
            // The local copy can have been folded back into the commit
            // between the two steps; then make one again.
            if tree.is_upper(id) {
                break tree;
            }
        };
        let path = tree.path_of(id);
        log::trace!("write /{path} at {offset}, {} bytes", data.len());
        // Written under the lock, so the file cannot be renamed half-way.
        std::fs::OpenOptions::new()
            .write(true)
            .open(self.upper(&path))
            .and_then(|file| file.write_all_at(data, offset))
            .map_err(|e| self.io_error("could not write", &path, e))?;
        let attr = self.attr(&tree, id, tree.node(id)?);
        drop(tree);
        self.touched(path);
        Ok(attr)
    }

    async fn create(
        &self,
        dirid: fileid3,
        filename: &filename3,
        attr: sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let name = Inner::name(filename)?;
        let existing = {
            let tree = self.tree.read().unwrap();
            tree.children(dirid)?.get(name).copied()
        };
        match existing {
            // Creating over an existing file keeps it and applies the
            // attributes that came with the request (usually "size 0").
            Some(id) => Ok((id, self.setattr(id, attr).await?)),
            None => {
                let executable = matches!(attr.mode, set_mode3::mode(mode) if mode & 0o111 != 0);
                let id = self.create_file(dirid, name, executable)?;
                Ok((id, self.attr_of(id)?))
            }
        }
    }

    async fn create_exclusive(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> Result<fileid3, nfsstat3> {
        let name = Inner::name(filename)?;
        {
            let tree = self.tree.read().unwrap();
            if tree.children(dirid)?.contains_key(name) {
                return Err(nfsstat3::NFS3ERR_EXIST);
            }
        }
        self.create_file(dirid, name, false)
    }

    async fn mkdir(
        &self,
        dirid: fileid3,
        dirname: &filename3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let name = Inner::name(dirname)?;
        let mut tree = self.tree.write().unwrap();
        if tree.children(dirid)?.contains_key(name) {
            return Err(nfsstat3::NFS3ERR_EXIST);
        }
        let path = join(&tree.path_of(dirid), name);
        std::fs::create_dir_all(self.upper(&path))
            .map_err(|e| self.io_error("could not create", &path, e))?;
        let id = tree.insert(
            dirid,
            name,
            Kind::Dir {
                children: BTreeMap::new(),
            },
            now(),
        );
        tree.stamp(dirid);
        let attr = self.attr(&tree, id, tree.node(id)?);
        Ok((id, attr))
    }

    async fn remove(&self, dirid: fileid3, filename: &filename3) -> Result<(), nfsstat3> {
        let name = Inner::name(filename)?;
        let mut tree = self.tree.write().unwrap();
        let id = *tree
            .children(dirid)?
            .get(name)
            .ok_or(nfsstat3::NFS3ERR_NOENT)?;
        let path = self.remove_node(&mut tree, id)?;
        drop(tree);
        self.touched(path);
        Ok(())
    }

    async fn rename(
        &self,
        from_dirid: fileid3,
        from_filename: &filename3,
        to_dirid: fileid3,
        to_filename: &filename3,
    ) -> Result<(), nfsstat3> {
        let from_name = Inner::name(from_filename)?;
        let to_name = Inner::name(to_filename)?;

        // Files still showing the commit's version get local copies first:
        // once moved, the commit no longer says what is at their new path.
        loop {
            let pending: Vec<fileid3> = {
                let tree = self.tree.read().unwrap();
                let id = *tree
                    .children(from_dirid)?
                    .get(from_name)
                    .ok_or(nfsstat3::NFS3ERR_NOENT)?;
                tree.files_below(id)
                    .into_iter()
                    .filter(|(file, _)| {
                        matches!(
                            tree.nodes.get(file).map(|node| &node.kind),
                            Some(Kind::File {
                                content: Content::Base { .. },
                                ..
                            })
                        )
                    })
                    .map(|(file, _)| file)
                    .collect()
            };
            if pending.is_empty() {
                break;
            }
            for file in pending {
                match self.materialize(file, true).await {
                    Ok(()) | Err(nfsstat3::NFS3ERR_STALE) => {}
                    Err(status) => return Err(status),
                }
            }
        }

        let mut tree = self.tree.write().unwrap();
        let id = *tree
            .children(from_dirid)?
            .get(from_name)
            .ok_or(nfsstat3::NFS3ERR_NOENT)?;
        if matches!(
            tree.node(id)?.kind,
            Kind::File {
                content: Content::Fixed(_),
                ..
            }
        ) {
            return Err(nfsstat3::NFS3ERR_ACCES);
        }
        tree.children(to_dirid)?;
        // A folder cannot be moved into itself.
        let mut above = to_dirid;
        while above != ROOT {
            if above == id {
                return Err(nfsstat3::NFS3ERR_INVAL);
            }
            above = tree.node(above)?.parent;
        }
        let old_files = tree.files_below(id);
        let old_path = tree.path_of(id);
        let mut touched: Vec<String> = old_files.iter().map(|(_, path)| path.clone()).collect();

        if let Some(target) = tree.children(to_dirid)?.get(to_name).copied() {
            if target == id {
                return Ok(());
            }
            touched.push(self.remove_node(&mut tree, target)?);
        }

        let new_path = join(&tree.path_of(to_dirid), to_name);
        let real_old = self.upper(&old_path);
        if real_old.symlink_metadata().is_ok() {
            let real_new = self.upper(&new_path);
            if let Some(parent) = real_new.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| self.io_error("could not create", &new_path, e))?;
            }
            std::fs::rename(&real_old, &real_new)
                .map_err(|e| self.io_error("could not move", &old_path, e))?;
        }

        tree.children_mut(from_dirid)?.remove(from_name);
        tree.children_mut(to_dirid)?.insert(to_name.to_string(), id);
        tree.stamp(from_dirid);
        tree.stamp(to_dirid);
        let node = tree.nodes.get_mut(&id).ok_or(nfsstat3::NFS3ERR_STALE)?;
        node.parent = to_dirid;
        node.name = to_name.to_string();

        for (_, path) in &old_files {
            if tree.base.contains_key(path) {
                tree.deleted.insert(path.clone());
            }
        }
        for (_, path) in tree.files_below(id) {
            tree.deleted.remove(&path);
            touched.push(path);
        }
        self.save_deleted(&tree);
        drop(tree);
        for path in touched {
            self.touched(path);
        }
        Ok(())
    }

    async fn symlink(
        &self,
        dirid: fileid3,
        linkname: &filename3,
        symlink: &nfspath3,
        _attr: &sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let name = Inner::name(linkname)?;
        let target = std::str::from_utf8(symlink).map_err(|_| nfsstat3::NFS3ERR_INVAL)?;
        let mut tree = self.tree.write().unwrap();
        if tree.children(dirid)?.contains_key(name) {
            return Err(nfsstat3::NFS3ERR_EXIST);
        }
        let path = join(&tree.path_of(dirid), name);
        let real = self.upper(&path);
        if let Some(parent) = real.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| self.io_error("could not create", &path, e))?;
        }
        let _ = std::fs::remove_file(&real);
        std::os::unix::fs::symlink(target, &real)
            .map_err(|e| self.io_error("could not create the link", &path, e))?;
        let id = tree.insert(
            dirid,
            name,
            Kind::Symlink {
                content: Content::Upper,
            },
            now(),
        );
        tree.stamp(dirid);
        if tree.deleted.remove(&path) {
            self.save_deleted(&tree);
        }
        let attr = self.attr(&tree, id, tree.node(id)?);
        drop(tree);
        self.touched(path);
        Ok((id, attr))
    }
}
