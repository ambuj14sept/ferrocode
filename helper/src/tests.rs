//! End-to-end tests of the folder against a local git repository standing in
//! for GitHub. They need `git` but no network and no mounting: the folder is
//! exercised through the same calls the system makes once it is mounted.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use nfsserve::nfs::{fileid3, ftype3, nfs_fh3, nfsstat3, sattr3, set_mode3, set_size3};
use nfsserve::vfs::NFSFileSystem;

use crate::fetcher::Fetcher;
use crate::fs::{FsConfig, LocalChange, ReadAhead, RepoFs, Touched};
use crate::github::TreeItem;
use crate::gitstore::GitStore;

const MAIN_RS: &str = "fn main() {\n    println!(\"hello\");\n}\n";
const BIG_BYTES: usize = 2 * 1024 * 1024;

struct Fixture {
    root: PathBuf,
    origin: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A small repository with nested folders, a symlink, an executable and one
/// file too large for read-ahead.
fn fixture() -> Fixture {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = std::env::temp_dir().join(format!(
        "ferrocode-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let origin = root.join("origin");
    for dir in ["src/util", "docs", "assets"] {
        std::fs::create_dir_all(origin.join(dir)).unwrap();
    }
    let write = |path: &str, content: &[u8]| std::fs::write(origin.join(path), content).unwrap();
    write("Cargo.toml", b"[package]\nname = \"demo\"\n");
    write("src/main.rs", MAIN_RS.as_bytes());
    write("src/util/mod.rs", b"pub fn helper() {}\n");
    write("docs/guide.md", b"# Guide\n");
    write("assets/big.bin", &vec![7u8; BIG_BYTES]);
    write("run.sh", b"#!/bin/sh\necho hi\n");
    std::os::unix::fs::symlink("src/main.rs", origin.join("link")).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            origin.join("run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    git(&origin, &["init", "--quiet", "--initial-branch=main"]);
    // What GitHub allows: downloads without file contents, and requests for
    // individual objects by id.
    git(&origin, &["config", "uploadpack.allowFilter", "true"]);
    git(
        &origin,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    // Accept pushes to the branch that is checked out here.
    git(&origin, &["config", "receive.denyCurrentBranch", "ignore"]);
    git(&origin, &["add", "-A"]);
    git(&origin, &["commit", "--quiet", "-m", "first"]);
    Fixture { root, origin }
}

/// The file list, in the shape GitHub's API returns it.
fn listing(origin: &Path) -> Vec<TreeItem> {
    git(origin, &["ls-tree", "-r", "-l", "HEAD"])
        .lines()
        .map(|line| {
            let (meta, path) = line.split_once('\t').unwrap();
            let mut parts = meta.split_whitespace();
            TreeItem {
                mode: parts.next().unwrap().to_string(),
                kind: parts.next().unwrap().to_string(),
                sha: parts.next().unwrap().to_string(),
                size: parts.next().unwrap().parse().ok(),
                path: path.to_string(),
            }
        })
        .collect()
}

const SECRET: u64 = 0x1234_5678_9abc_def0;

async fn open(fixture: &Fixture, read_ahead_mb: u64) -> (RepoFs, Arc<Fetcher>) {
    open_with(fixture, read_ahead_mb, None, None).await
}

async fn open_with(
    fixture: &Fixture,
    read_ahead_mb: u64,
    events: Option<tokio::sync::mpsc::UnboundedSender<Touched>>,
    git_dir: Option<PathBuf>,
) -> (RepoFs, Arc<Fetcher>) {
    let url = format!("file://{}", fixture.origin.display());
    let store = Arc::new(
        GitStore::open(&fixture.root.join("store.git"), &url, None)
            .await
            .unwrap(),
    );
    let branch = store.default_branch().await.unwrap();
    assert_eq!(branch, "main");
    let head = store.fetch_head(&branch).await.unwrap();
    let fetcher = Fetcher::new(Arc::clone(&store), store.local_blobs().await.unwrap());
    let fs = RepoFs::new(FsConfig {
        items: &listing(&fixture.origin),
        fetcher: Arc::clone(&fetcher),
        read_ahead: ReadAhead {
            max_bytes: read_ahead_mb * 1024 * 1024,
            max_files: 5000,
            max_file_bytes: 1024 * 1024,
        },
        owner: (501, 20),
        commit_time: head.time,
        handle_secret: SECRET,
        state_dir: fixture.root.join("state"),
        events,
        git_dir,
    })
    .unwrap();
    (fs, fetcher)
}

async fn id(fs: &RepoFs, path: &str) -> fileid3 {
    fs.path_to_id(path.as_bytes())
        .await
        .unwrap_or_else(|e| panic!("{path}: {e:?}"))
}

async fn read_all(fs: &RepoFs, path: &str) -> Vec<u8> {
    let (bytes, eof) = fs.read(id(fs, path).await, 0, u32::MAX).await.unwrap();
    assert!(eof);
    bytes
}

fn requests(fetcher: &Fetcher) -> u64 {
    fetcher.stats.requests.load(Ordering::Relaxed)
}

#[tokio::test(flavor = "multi_thread")]
async fn listing_and_sizes_need_no_downloads() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 16).await;

    assert_eq!(fs.commit_size().0, 7);
    assert_eq!(
        fs.downloaded(),
        (0, 0),
        "a fresh store holds no file contents"
    );

    let root = fs.readdir(fs.root_dir(), 0, 100).await.unwrap();
    let mut names: Vec<String> = root
        .entries
        .iter()
        .map(|entry| String::from_utf8(entry.name.to_vec()).unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["Cargo.toml", "assets", "docs", "link", "run.sh", "src"]
    );
    assert!(root.end);

    let main = fs.getattr(id(&fs, "src/main.rs").await).await.unwrap();
    assert_eq!(main.size, MAIN_RS.len() as u64);
    assert!(matches!(main.ftype, ftype3::NF3REG));
    assert_eq!(main.mode, 0o644);
    assert_eq!((main.uid, main.gid), (501, 20));
    let script = fs.getattr(id(&fs, "run.sh").await).await.unwrap();
    assert_eq!(script.mode, 0o755);
    let dir = fs.getattr(id(&fs, "src/util").await).await.unwrap();
    assert!(matches!(dir.ftype, ftype3::NF3DIR));
    assert!(matches!(
        fs.lookup(fs.root_dir(), &b"nope.txt"[..].into()).await,
        Err(nfsstat3::NFS3ERR_NOENT)
    ));

    assert_eq!(
        requests(&fetcher),
        0,
        "listing and stat must not download anything"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_listing_can_be_read_in_pages() {
    let fixture = fixture();
    let (fs, _) = open(&fixture, 16).await;
    let mut seen = Vec::new();
    let mut after = 0;
    loop {
        let page = fs.readdir(fs.root_dir(), after, 2).await.unwrap();
        assert!(page.entries.len() <= 2);
        for entry in &page.entries {
            after = entry.fileid;
            seen.push(entry.fileid);
        }
        if page.end {
            break;
        }
    }
    assert_eq!(seen.len(), 6);
    let mut unique = seen.clone();
    unique.dedup();
    assert_eq!(unique, seen, "no entry is listed twice");
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_one_file_downloads_its_surroundings_in_one_request() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 16).await;

    // This first read is also the regression test for a lock that used to
    // be taken twice here, which hung the folder.
    assert_eq!(
        read_all(&fs, "Cargo.toml").await,
        b"[package]\nname = \"demo\"\n"
    );
    assert_eq!(requests(&fetcher), 1);

    assert_eq!(read_all(&fs, "src/main.rs").await, MAIN_RS.as_bytes());
    assert_eq!(
        read_all(&fs, "src/util/mod.rs").await,
        b"pub fn helper() {}\n"
    );
    assert_eq!(read_all(&fs, "docs/guide.md").await, b"# Guide\n");
    assert_eq!(
        requests(&fetcher),
        1,
        "the rest arrived with the first download"
    );

    // The large file was left out of read-ahead and comes only when opened.
    assert_eq!(fs.downloaded().0, 6);
    let big = read_all(&fs, "assets/big.bin").await;
    assert_eq!(big.len(), BIG_BYTES);
    assert!(big.iter().all(|byte| *byte == 7));
    assert_eq!(requests(&fetcher), 2);
    assert_eq!(fs.downloaded().0, 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn strict_mode_downloads_exactly_what_is_read() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 0).await;

    read_all(&fs, "src/main.rs").await;
    read_all(&fs, "docs/guide.md").await;
    read_all(&fs, "src/main.rs").await;

    assert_eq!(requests(&fetcher), 2);
    assert_eq!(fetcher.stats.blobs.load(Ordering::Relaxed), 2);
    // `link` has different contents from src/main.rs (it holds the path).
    assert_eq!(fs.downloaded().0, 2);
    assert_eq!(fs.read_paths(), ["src/main.rs", "docs/guide.md"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_readers_share_one_download() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 0).await;
    let readers: Vec<_> = (0..12)
        .map(|_| {
            let fs = fs.clone();
            tokio::spawn(async move { read_all(&fs, "src/main.rs").await })
        })
        .collect();
    for reader in readers {
        assert_eq!(reader.await.unwrap(), MAIN_RS.as_bytes());
    }
    assert_eq!(requests(&fetcher), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_honour_offset_and_length() {
    let fixture = fixture();
    let (fs, _) = open(&fixture, 16).await;
    let main = id(&fs, "src/main.rs").await;

    let (bytes, eof) = fs.read(main, 3, 4).await.unwrap();
    assert_eq!(bytes, b"main");
    assert!(!eof);
    let (bytes, eof) = fs.read(main, MAIN_RS.len() as u64 - 2, 100).await.unwrap();
    assert_eq!(bytes, b"}\n");
    assert!(eof);
    let (bytes, eof) = fs.read(main, 10_000, 10).await.unwrap();
    assert!(bytes.is_empty());
    assert!(eof);
}

#[tokio::test(flavor = "multi_thread")]
async fn symlinks_resolve() {
    let fixture = fixture();
    let (fs, _) = open(&fixture, 16).await;

    let link = id(&fs, "link").await;
    assert!(matches!(
        fs.getattr(link).await.unwrap().ftype,
        ftype3::NF3LNK
    ));
    assert_eq!(fs.readlink(link).await.unwrap().to_vec(), b"src/main.rs");

    assert!(matches!(
        fs.read(fs.root_dir(), 0, 10).await,
        Err(nfsstat3::NFS3ERR_ISDIR)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn handles_are_tied_to_this_run() {
    let fixture = fixture();
    let (fs, _) = open(&fixture, 16).await;
    let main = id(&fs, "src/main.rs").await;

    let handle = fs.id_to_fh(main);
    assert_eq!(fs.fh_to_id(&handle).unwrap(), main);

    let mut forged = handle.data.clone();
    forged[0] ^= 1;
    assert!(matches!(
        fs.fh_to_id(&nfs_fh3 { data: forged }),
        Err(nfsstat3::NFS3ERR_STALE)
    ));
    assert!(matches!(
        fs.fh_to_id(&nfs_fh3 {
            data: vec![1, 2, 3]
        }),
        Err(nfsstat3::NFS3ERR_BADHANDLE)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_session_reuses_downloads_and_prefetches_from_the_record() {
    let fixture = fixture();
    let record = {
        let (fs, _) = open(&fixture, 0).await;
        read_all(&fs, "src/main.rs").await;
        read_all(&fs, "Cargo.toml").await;
        fs.read_paths()
    };

    // Second session over the same store: what was read is still there.
    let (fs, fetcher) = open(&fixture, 0).await;
    assert_eq!(fs.downloaded().0, 2);
    read_all(&fs, "src/main.rs").await;
    assert_eq!(requests(&fetcher), 0);

    // A record naming a file that is gone and one not yet downloaded.
    let mut paths = record;
    paths.push("removed/long-ago.rs".to_string());
    paths.push("docs/guide.md".to_string());
    assert_eq!(
        fs.existing(paths.clone()),
        ["src/main.rs", "Cargo.toml", "docs/guide.md"]
    );
    let wanted = fs.shas_for(&paths);
    assert_eq!(wanted.len(), 3);
    assert_eq!(
        fetcher.start_batch(wanted.clone(), "test".into()),
        1,
        "only the missing file"
    );
    assert_eq!(
        fetcher.start_batch(wanted, "test".into()),
        0,
        "nothing left to start"
    );
    read_all(&fs, "docs/guide.md").await;
    assert_eq!(requests(&fetcher), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_download_is_reported_and_can_be_retried() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 0).await;
    let main = id(&fs, "src/main.rs").await;

    // GitHub goes away.
    let hidden = fixture.root.join("origin-hidden");
    std::fs::rename(&fixture.origin, &hidden).unwrap();
    assert!(matches!(
        fs.read(main, 0, 100).await,
        Err(nfsstat3::NFS3ERR_IO)
    ));
    assert_eq!(fs.downloaded().0, 0);

    // And comes back: the same read now succeeds.
    std::fs::rename(&hidden, &fixture.origin).unwrap();
    let (bytes, _) = fs.read(main, 0, u32::MAX).await.unwrap();
    assert_eq!(bytes, MAIN_RS.as_bytes());
    assert_eq!(requests(&fetcher), 2);
}

// ---- writing ---------------------------------------------------------------------

fn changed(path: &str) -> LocalChange {
    LocalChange {
        path: path.to_string(),
        deleted: false,
    }
}

fn removed(path: &str) -> LocalChange {
    LocalChange {
        path: path.to_string(),
        deleted: true,
    }
}

fn name(text: &str) -> nfsserve::nfs::filename3 {
    text.as_bytes().into()
}

#[tokio::test(flavor = "multi_thread")]
async fn writing_gives_one_file_a_local_copy_and_leaves_the_rest_on_demand() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 0).await;
    let main = id(&fs, "src/main.rs").await;

    let attr = fs
        .write(main, MAIN_RS.len() as u64, b"// more\n")
        .await
        .unwrap();
    assert_eq!(attr.size, MAIN_RS.len() as u64 + 8);
    assert_eq!(
        read_all(&fs, "src/main.rs").await,
        format!("{MAIN_RS}// more\n").as_bytes()
    );
    assert_eq!(
        requests(&fetcher),
        1,
        "the old contents were fetched once, to append to"
    );
    assert_eq!(fs.local_changes(), [changed("src/main.rs")]);
    assert_eq!(
        fs.read_local("src/main.rs").unwrap().len(),
        MAIN_RS.len() + 8
    );
    assert_eq!(
        fs.read_local("Cargo.toml"),
        None,
        "untouched files have no local copy"
    );
    assert_eq!(fs.downloaded().0, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn overwriting_a_file_downloads_nothing() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 16).await;
    let main = id(&fs, "src/main.rs").await;

    // What `echo new > file` does: truncate, then write.
    let truncate = sattr3 {
        size: set_size3::size(0),
        ..Default::default()
    };
    assert_eq!(fs.setattr(main, truncate).await.unwrap().size, 0);
    fs.write(main, 0, b"fn main() {}\n").await.unwrap();

    assert_eq!(read_all(&fs, "src/main.rs").await, b"fn main() {}\n");
    assert_eq!(requests(&fetcher), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_folders_can_be_created_removed_and_renamed() {
    let fixture = fixture();
    let (fs, _) = open(&fixture, 16).await;
    let root = fs.root_dir();

    // New folder with a new file in it.
    let (notes_dir, _) = fs.mkdir(root, &name("notes")).await.unwrap();
    let (todo, _) = fs
        .create(notes_dir, &name("todo.md"), sattr3::default())
        .await
        .unwrap();
    fs.write(todo, 0, b"- ship it\n").await.unwrap();
    assert_eq!(read_all(&fs, "notes/todo.md").await, b"- ship it\n");
    assert!(matches!(
        fs.create_exclusive(notes_dir, &name("todo.md")).await,
        Err(nfsstat3::NFS3ERR_EXIST)
    ));
    assert!(matches!(
        fs.mkdir(root, &name("notes")).await,
        Err(nfsstat3::NFS3ERR_EXIST)
    ));

    // Remove a file of the commit.
    fs.remove(root, &name("run.sh")).await.unwrap();
    assert!(matches!(
        fs.lookup(root, &name("run.sh")).await,
        Err(nfsstat3::NFS3ERR_NOENT)
    ));

    // Rename a file of the commit: gone from the old path, readable at the new.
    let docs = id(&fs, "docs").await;
    fs.rename(docs, &name("guide.md"), notes_dir, &name("manual.md"))
        .await
        .unwrap();
    assert!(matches!(
        fs.lookup(docs, &name("guide.md")).await,
        Err(nfsstat3::NFS3ERR_NOENT)
    ));
    assert_eq!(read_all(&fs, "notes/manual.md").await, b"# Guide\n");

    // A folder with things in it cannot be removed; an empty one can.
    assert!(matches!(
        fs.remove(root, &name("notes")).await,
        Err(nfsstat3::NFS3ERR_NOTEMPTY)
    ));
    fs.remove(root, &name("docs")).await.unwrap();

    // Names that would escape the folder are refused.
    for bad in ["..", ".", "a/b", ""] {
        assert!(
            fs.create(root, &name(bad), sattr3::default())
                .await
                .is_err(),
            "{bad:?}"
        );
    }

    assert_eq!(
        fs.local_changes(),
        [
            removed("docs/guide.md"),
            changed("notes/manual.md"),
            changed("notes/todo.md"),
            removed("run.sh"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn saving_by_rename_replaces_the_file_in_place() {
    let fixture = fixture();
    let (fs, _) = open(&fixture, 16).await;
    let root = fs.root_dir();

    // What many editors do: write a temporary file, then rename it over.
    let (temp, _) = fs
        .create(root, &name("Cargo.toml.tmp"), sattr3::default())
        .await
        .unwrap();
    fs.write(temp, 0, b"[package]\nname = \"renamed\"\n")
        .await
        .unwrap();
    fs.rename(root, &name("Cargo.toml.tmp"), root, &name("Cargo.toml"))
        .await
        .unwrap();

    assert_eq!(
        read_all(&fs, "Cargo.toml").await,
        b"[package]\nname = \"renamed\"\n"
    );
    assert_eq!(fs.local_changes(), [changed("Cargo.toml")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_survive_a_restart() {
    let fixture = fixture();
    {
        let (fs, _) = open(&fixture, 16).await;
        let root = fs.root_dir();
        let (new_file, _) = fs
            .create(root, &name("NEW.md"), sattr3::default())
            .await
            .unwrap();
        fs.write(new_file, 0, b"new\n").await.unwrap();
        fs.write(id(&fs, "src/main.rs").await, 0, b"// x")
            .await
            .unwrap();
        fs.remove(root, &name("run.sh")).await.unwrap();
        let script = sattr3 {
            mode: set_mode3::mode(0o755),
            ..Default::default()
        };
        let (tool, _) = fs.create(root, &name("tool"), script).await.unwrap();
        assert_eq!(fs.getattr(tool).await.unwrap().mode, 0o755);
    }
    let (fs, _) = open(&fixture, 16).await;
    assert_eq!(read_all(&fs, "NEW.md").await, b"new\n");
    assert!(read_all(&fs, "src/main.rs").await.starts_with(b"// xain()"));
    assert!(!fs.exists("run.sh"));
    assert_eq!(fs.getattr(id(&fs, "tool").await).await.unwrap().mode, 0o755);
    assert_eq!(
        fs.local_changes(),
        [
            changed("NEW.md"),
            removed("run.sh"),
            changed("src/main.rs"),
            changed("tool")
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_through_the_folder_are_announced_and_editor_changes_are_not() {
    let fixture = fixture();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (fs, _) = open_with(&fixture, 16, Some(tx), None).await;
    let root = fs.root_dir();

    let (file, _) = fs
        .create(root, &name("a.txt"), sattr3::default())
        .await
        .unwrap();
    fs.write(file, 0, b"hi").await.unwrap();
    fs.rename(root, &name("a.txt"), root, &name("b.txt"))
        .await
        .unwrap();
    fs.remove(root, &name("b.txt")).await.unwrap();
    assert!(fs.apply_edit("from-editor.txt", Some(b"typed")).unwrap());

    let mut seen = Vec::new();
    while let Ok(Touched(path)) = rx.try_recv() {
        seen.push(path);
    }
    assert_eq!(seen, ["a.txt", "a.txt", "a.txt", "b.txt", "b.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn editor_changes_apply_once_and_undo_back_to_the_commit() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 0).await;

    assert!(fs
        .apply_edit("src/main.rs", Some(b"fn main() { /* edited */ }\n"))
        .unwrap());
    assert!(
        !fs.apply_edit("src/main.rs", Some(b"fn main() { /* edited */ }\n"))
            .unwrap(),
        "same again"
    );
    assert_eq!(
        read_all(&fs, "src/main.rs").await,
        b"fn main() { /* edited */ }\n"
    );
    assert!(fs.apply_edit("deep/new/file.txt", Some(b"x")).unwrap());
    assert!(fs.apply_edit("run.sh", None).unwrap());
    assert!(!fs.apply_edit("run.sh", None).unwrap(), "already gone");
    assert_eq!(
        fs.local_changes(),
        [
            changed("deep/new/file.txt"),
            removed("run.sh"),
            changed("src/main.rs")
        ]
    );
    assert_eq!(
        requests(&fetcher),
        0,
        "none of this needed the old contents"
    );

    // Typing the original text back leaves no change and no local copy.
    assert!(fs
        .apply_edit("src/main.rs", Some(MAIN_RS.as_bytes()))
        .unwrap());
    assert_eq!(fs.read_local("src/main.rs"), None);
    // Discarding the other two.
    fs.revert("run.sh").unwrap();
    fs.revert("deep/new/file.txt").unwrap();
    assert_eq!(fs.local_changes(), []);
    assert!(fs.exists("run.sh"));
    assert!(!fs.exists("deep/new/file.txt"));
    assert_eq!(read_all(&fs, "src/main.rs").await, MAIN_RS.as_bytes());

    for bad in ["../outside", "/etc/passwd", "a//b", ".git", ""] {
        assert!(fs.apply_edit(bad, Some(b"x")).is_err(), "{bad:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_to_a_new_commit_keeps_local_changes() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 0).await;
    let root = fs.root_dir();

    // Local work: one edit, one removal.
    fs.apply_edit("src/main.rs", Some(b"// mine\n")).unwrap();
    fs.remove(root, &name("link")).await.unwrap();

    // Meanwhile, upstream: a file changed, one removed, one added, and the
    // locally edited file changed too.
    let origin = &fixture.origin;
    std::fs::write(origin.join("docs/guide.md"), b"# Guide, second edition\n").unwrap();
    std::fs::remove_file(origin.join("run.sh")).unwrap();
    std::fs::create_dir_all(origin.join("extra")).unwrap();
    std::fs::write(origin.join("extra/added.txt"), b"added upstream\n").unwrap();
    std::fs::write(origin.join("src/main.rs"), b"// theirs\n").unwrap();
    git(origin, &["add", "-A"]);
    git(origin, &["commit", "--quiet", "-m", "second"]);

    let before = requests(&fetcher);
    fs.rebase(&listing(origin));
    assert_eq!(
        requests(&fetcher),
        before,
        "moving to the new commit downloads nothing"
    );

    let guide = fs.getattr(id(&fs, "docs/guide.md").await).await.unwrap();
    assert_eq!(guide.size, 24);
    assert_eq!(
        read_all(&fs, "docs/guide.md").await,
        b"# Guide, second edition\n"
    );
    assert_eq!(read_all(&fs, "extra/added.txt").await, b"added upstream\n");
    assert!(!fs.exists("run.sh"), "removed upstream");
    assert_eq!(
        read_all(&fs, "src/main.rs").await,
        b"// mine\n",
        "my version wins in the folder"
    );
    assert!(!fs.exists("link"), "still removed here");
    assert_eq!(
        fs.local_changes(),
        [removed("link"), changed("src/main.rs")]
    );
}

/// What happens when the editor commits a file it edited and the branch
/// then moves again: the file must follow, not stay at the old version.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_was_committed_follows_later_commits() {
    let fixture = fixture();
    let (fs, fetcher) = open(&fixture, 0).await;
    let origin = &fixture.origin;

    // The editor's change, then the same content committed (by the editor,
    // through GitHub: the store here has never seen these contents).
    fs.apply_edit("src/main.rs", Some(b"// second\n")).unwrap();
    std::fs::write(origin.join("src/main.rs"), b"// second\n").unwrap();
    git(origin, &["commit", "--quiet", "-am", "second"]);
    fs.rebase(&listing(origin));
    assert_eq!(
        fs.local_changes(),
        [changed("src/main.rs")],
        "identical, but not yet looked at"
    );

    // Someone else changes the same file.
    std::fs::write(origin.join("src/main.rs"), b"// third\n").unwrap();
    git(origin, &["commit", "--quiet", "-am", "third"]);
    let before = requests(&fetcher);
    fs.rebase(&listing(origin));
    assert_eq!(
        fs.local_changes(),
        [],
        "the committed change is no longer a local change"
    );
    assert_eq!(requests(&fetcher), before);
    assert_eq!(read_all(&fs, "src/main.rs").await, b"// third\n");

    // A file that really differs stays put, and identical files are
    // recognised when the folder is opened again too.
    fs.apply_edit("docs/guide.md", Some(b"# Mine\n")).unwrap();
    fs.apply_edit("Cargo.toml", Some(b"[package]\nname = \"renamed\"\n"))
        .unwrap();
    std::fs::write(
        origin.join("Cargo.toml"),
        b"[package]\nname = \"renamed\"\n",
    )
    .unwrap();
    git(origin, &["commit", "--quiet", "-am", "fourth"]);
    drop(fs);
    let (fs, _) = open(&fixture, 0).await;
    assert_eq!(fs.local_changes(), [changed("docs/guide.md")]);
    assert_eq!(
        read_all(&fs, "Cargo.toml").await,
        b"[package]\nname = \"renamed\"\n"
    );
}

#[tokio::test]
async fn mounted_search_sees_immediate_edits_and_deletions_without_a_mount_cache() {
    let fixture = fixture();
    let (fs, _) = open(&fixture, 0).await;
    fs.apply_edit("notes.txt", Some(b"instant-search")).unwrap();
    fs.apply_edit("src/main.rs", Some(b"instant-search"))
        .unwrap();
    fs.apply_edit("removed.txt", Some(b"instant-search"))
        .unwrap();
    fs.apply_edit("removed.txt", None).unwrap();
    let mut found = Vec::new();
    crate::server::search_folder(
        crate::backend::SearchRoot::Mounted(&fs),
        "instant-search",
        false,
        false,
        &mut |path, _| {
            found.push(path);
            true
        },
    )
    .await;
    assert_eq!(found, ["notes.txt", "src/main.rs"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_index_marks_untouched_files_so_git_need_not_read_them() {
    let fixture = fixture();
    let (fs, _) = open(&fixture, 16).await;
    fs.apply_edit("src/main.rs", Some(b"// changed\n")).unwrap();
    fs.remove(fs.root_dir(), &name("run.sh")).await.unwrap();

    let entries = fs.index_entries();
    let entry = |path: &str| entries.iter().find(|e| e.path == path).unwrap();
    assert_eq!(entries.len(), 7);
    assert!(
        entries.windows(2).all(|pair| pair[0].path < pair[1].path),
        "sorted by path"
    );

    let cargo = entry("Cargo.toml");
    assert_eq!(cargo.mode, 0o100644);
    let (size, stamp, file_id) = cargo.untouched.unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    assert!(u64::from(stamp) < now.as_secs(), "avoid a racy Git index");
    assert_eq!(size, 24);
    assert_eq!(file_id, id(&fs, "Cargo.toml").await);
    assert_eq!(entry("link").mode, 0o120000);
    assert!(entry("link").untouched.is_some());
    assert_eq!(entry("run.sh").mode, 0o100755);
    assert!(entry("run.sh").untouched.is_none(), "removed here");
    assert!(entry("src/main.rs").untouched.is_none(), "changed here");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_git_pointer_file_is_shown_and_protected() {
    let fixture = fixture();
    let git_dir = fixture.root.join("store.git");
    let (fs, _) = open_with(&fixture, 16, None, Some(git_dir.clone())).await;
    let root = fs.root_dir();

    assert_eq!(
        read_all(&fs, ".git").await,
        format!("gitdir: {}\n", git_dir.display()).as_bytes()
    );
    assert!(matches!(
        fs.remove(root, &name(".git")).await,
        Err(nfsstat3::NFS3ERR_ACCES)
    ));
    assert!(matches!(
        fs.rename(root, &name(".git"), root, &name("x")).await,
        Err(nfsstat3::NFS3ERR_ACCES)
    ));
    assert!(matches!(
        fs.write(id(&fs, ".git").await, 0, b"x").await,
        Err(nfsstat3::NFS3ERR_ACCES)
    ));
    assert_eq!(fs.local_changes(), []);
}

// ---- the folder really mounted, with git run in it --------------------------------
//
// These mount through the system, which needs no special rights on macOS.

#[cfg(target_os = "macos")]
mod mounted {
    use super::*;
    use crate::gitstore::{HeadState, INHERITED, ISOLATION};
    use crate::backend::OpenParams;
    use crate::workspace::Workspace;

    /// Unmounts if a failed assertion skipped the orderly close.
    pub(super) struct Unmount(PathBuf);

    impl Drop for Unmount {
        fn drop(&mut self) {
            if crate::mount::is_mount_point(&self.0) {
                let _ = Command::new("/sbin/umount").arg(&self.0).output();
            }
        }
    }

    async fn open_mounted(
        fixture: &Fixture,
    ) -> (
        Workspace,
        tokio::sync::mpsc::UnboundedReceiver<Touched>,
        Unmount,
    ) {
        let (workspace, feeds, guard) = open_mounted_with_feeds(fixture).await;
        // Keep the mount signals alive for the test's duration.
        std::mem::forget(feeds.mount_signals);
        (workspace, feeds.changes, guard)
    }

    pub(super) async fn open_mounted_with_feeds(
        fixture: &Fixture,
    ) -> (Workspace, crate::workspace::Feeds, Unmount) {
        let head = git(&fixture.origin, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (workspace, feeds) = Workspace::open(OpenParams {
            owner: "demo".into(),
            repo: "site".into(),
            git_url: format!("file://{}", fixture.origin.display()),
            api_base: "http://127.0.0.1:1".into(), // never used: the file list is given
            token: None,
            branch: Some("main".into()),
            head_sha: Some(head),
            items: Some(listing(&fixture.origin)),
            cache_dir: fixture.root.join("cache"),
            data_dir: fixture.root.join("data"),
            folder: fixture.root.join("mnt"),
            read_ahead: ReadAhead {
                max_bytes: 0,
                max_files: 5000,
                max_file_bytes: 1024 * 1024,
            },
            attr_cache_secs: 0,
            prefetch: false,
            identity: Some(("Folder User".into(), "folder@example.com".into())),
        })
        .await
        .unwrap();
        let guard = Unmount(workspace.folder.clone());
        (workspace, feeds, guard)
    }

    /// Runs git the way the terminal will: in the folder, cut off from the
    /// user's own git settings.
    fn user_git(folder: &Path, args: &[&str]) -> (bool, String) {
        let mut command = Command::new("git");
        command.current_dir(folder).args(args);
        for name in INHERITED {
            command.env_remove(name);
        }
        for (name, value) in ISOLATION {
            command.env(name, value);
        }
        let output = command.output().expect("git runs");
        (
            output.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
    }

    fn ok_git(folder: &Path, args: &[&str]) -> String {
        let (ok, out) = user_git(folder, args);
        assert!(ok, "git {args:?} failed: {out}");
        out
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn git_status_is_clean_and_downloads_nothing() {
        let fixture = fixture();
        let (workspace, _changes, _guard) = open_mounted(&fixture).await;
        let folder = workspace.folder.clone();

        assert_eq!(ok_git(&folder, &["status", "--porcelain"]), "");
        assert_eq!(
            ok_git(&folder, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
            "main"
        );
        assert!(ok_git(&folder, &["log", "--oneline", "-1"]).contains("first"));
        assert_eq!(
            ok_git(&folder, &["config", "user.name"]).trim(),
            "Folder User"
        );
        // The user's own ~/.gitconfig is not consulted.
        assert_eq!(ok_git(&folder, &["config", "--global", "--list"]), "");
        assert_eq!(
            requests(&workspace.fetcher),
            0,
            "status must not read file contents"
        );
        assert_eq!(workspace.fs.downloaded().0, 0);

        workspace.close(false).await;
        assert!(!crate::mount::is_mount_point(&folder));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn changes_made_in_the_folder_show_in_git_and_are_announced() {
        let fixture = fixture();
        let (workspace, mut changes, _guard) = open_mounted(&fixture).await;
        let folder = workspace.folder.clone();

        // The kinds of things a shell command does.
        let mut main = std::fs::read(folder.join("src/main.rs")).unwrap();
        assert_eq!(main, MAIN_RS.as_bytes());
        main.extend_from_slice(b"// appended\n");
        std::fs::write(folder.join("src/main.rs"), &main).unwrap();
        std::fs::create_dir(folder.join("notes")).unwrap();
        std::fs::write(folder.join("notes/new.txt"), b"brand new\n").unwrap();
        std::fs::remove_file(folder.join("run.sh")).unwrap();
        std::fs::rename(folder.join("docs/guide.md"), folder.join("docs/manual.md")).unwrap();

        let status = ok_git(&folder, &["status", "--porcelain", "--untracked-files=all"]);
        let mut lines: Vec<&str> = status.lines().collect();
        lines.sort();
        assert_eq!(
            lines,
            [
                " D docs/guide.md",
                " D run.sh",
                " M src/main.rs",
                "?? docs/manual.md",
                "?? notes/new.txt"
            ]
        );
        assert!(ok_git(&folder, &["diff", "--", "src/main.rs"]).contains("+// appended"));

        assert_eq!(
            workspace.fs.local_changes(),
            [
                removed("docs/guide.md"),
                changed("docs/manual.md"),
                changed("notes/new.txt"),
                removed("run.sh"),
                changed("src/main.rs"),
            ]
        );
        let mut announced = std::collections::BTreeSet::new();
        while let Ok(Touched(path)) = changes.try_recv() {
            announced.insert(path);
        }
        for path in [
            "src/main.rs",
            "notes/new.txt",
            "run.sh",
            "docs/guide.md",
            "docs/manual.md",
        ] {
            assert!(
                announced.contains(path),
                "{path} was not announced: {announced:?}"
            );
        }
        // Only the two files whose old contents were needed were downloaded.
        assert_eq!(workspace.fs.downloaded().0, 2);

        workspace.close(false).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn commit_and_push_from_the_folder() {
        let fixture = fixture();
        let (workspace, _changes, _guard) = open_mounted(&fixture).await;
        let folder = workspace.folder.clone();
        let first = workspace.head().sha;
        assert!(
            workspace.poll_git().await.is_none(),
            "nothing has happened yet"
        );

        std::fs::write(folder.join("src/main.rs"), b"fn main() { /* v2 */ }\n").unwrap();
        std::fs::write(folder.join("added.txt"), b"added\n").unwrap();
        ok_git(&folder, &["add", "-A"]);
        ok_git(
            &folder,
            &["commit", "--quiet", "-m", "second, from the folder"],
        );

        let after_commit = workspace.poll_git().await.expect("the commit is noticed");
        assert_ne!(after_commit.sha, first);
        assert_eq!(after_commit.branch.as_deref(), Some("main"));
        assert_eq!(
            after_commit.upstream.as_deref(),
            Some(first.as_str()),
            "not pushed yet"
        );
        assert_eq!(ok_git(&folder, &["status", "--porcelain"]), "");

        ok_git(&folder, &["push", "--quiet", "origin", "main"]);
        let after_push = workspace.poll_git().await.expect("the push is noticed");
        assert_eq!(
            after_push,
            HeadState {
                sha: after_commit.sha.clone(),
                branch: Some("main".into()),
                upstream: Some(after_commit.sha.clone()),
            }
        );
        assert!(workspace.poll_git().await.is_none());

        // The commit is in the origin repository, by the folder's identity.
        let log = git(
            &fixture.origin,
            &["log", "-1", "--format=%H %an <%ae> %s", "main"],
        );
        assert_eq!(
            log.trim(),
            format!(
                "{} Folder User <folder@example.com> second, from the folder",
                after_commit.sha
            )
        );
        assert_eq!(
            git(&fixture.origin, &["show", "main:src/main.rs"]),
            "fn main() { /* v2 */ }\n"
        );
        assert_eq!(git(&fixture.origin, &["show", "main:added.txt"]), "added\n");

        workspace.close(false).await;
    }

    /// What happens when an editor connects: its uncommitted changes and the
    /// folder's are brought in line, file by file.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_editor_and_the_folder_are_brought_in_line() {
        use crate::sync::{Reconciled, Syncer};
        use ferrocode_core::protocol::{FileChange, ServerMsg};

        let fixture = fixture();
        let (workspace, _changes, _guard) = open_mounted(&fixture).await;
        let workspace: Arc<dyn crate::backend::RepoBackend> = Arc::new(workspace);
        let folder = workspace.folder().to_path_buf();
        let (out, mut to_editor) = tokio::sync::broadcast::channel(64);
        let change = |path: &str, content: Option<&str>| FileChange {
            path: path.into(),
            content: content.map(str::to_string),
        };
        let mut sent = move || {
            let mut sent = Vec::new();
            while let Ok(message) = to_editor.try_recv() {
                if let ServerMsg::Changed { path, content } = message {
                    sent.push((path, content));
                }
            }
            sent.sort();
            sent
        };

        // First connection. The editor changed two files and removed one;
        // the folder, meanwhile, changed one of the same files differently,
        // one of its own, and produced a binary and an ignored file.
        std::fs::write(folder.join(".gitignore"), b"/out/\n").unwrap();
        std::fs::write(folder.join("docs/guide.md"), b"# Guide, from the folder\n").unwrap();
        std::fs::write(folder.join("Cargo.toml"), b"[package]\nname = \"folder\"\n").unwrap();
        std::fs::write(folder.join("blob.bin"), [0xff, 0xfe, 0x00]).unwrap();
        std::fs::create_dir(folder.join("out")).unwrap();
        std::fs::write(folder.join("out/built.txt"), b"ignored\n").unwrap();
        let syncer = Syncer::new(Arc::clone(&workspace), out.clone());
        let done = syncer
            .reconcile(&[
                change("src/main.rs", Some("// from the editor\n")),
                change("docs/guide.md", Some("# Guide, from the editor\n")),
                change("run.sh", None),
            ])
            .await;
        assert_eq!(
            done,
            Reconciled {
                to_folder: 3,
                to_editor: 2,
                conflicts: 1
            }
        );
        assert_eq!(
            std::fs::read(folder.join("src/main.rs")).unwrap(),
            b"// from the editor\n"
        );
        assert!(
            !folder.join("run.sh").exists(),
            "removed in the editor, so removed here"
        );
        // Changed on both sides and never agreed: the editor's version
        // wins, and the folder's is kept aside rather than lost.
        assert_eq!(
            std::fs::read(folder.join("docs/guide.md")).unwrap(),
            b"# Guide, from the editor\n"
        );
        let kept = std::fs::read_dir(workspace.state_dir().join("conflicts"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("docs/guide.md");
        assert_eq!(std::fs::read(kept).unwrap(), b"# Guide, from the folder\n");
        // Only what the editor can hold and does not have is sent to it.
        assert_eq!(
            sent(),
            [
                (".gitignore".to_string(), Some("/out/\n".to_string())),
                (
                    "Cargo.toml".to_string(),
                    Some("[package]\nname = \"folder\"\n".to_string())
                ),
            ]
        );
        drop(syncer);

        // Second connection, after both sides went their own way for a
        // while. The record of what they last agreed on decides who wins.
        let now_in_editor = [
            // Untouched by the editor since; a command changed it.
            change("src/main.rs", Some("// from the editor\n")),
            // Changed again in the editor; untouched in the folder.
            change("docs/guide.md", Some("# Guide, second edition\n")),
            change("run.sh", None),
            change(".gitignore", Some("/out/\n")),
            change("Cargo.toml", Some("[package]\nname = \"folder\"\n")),
        ];
        std::fs::write(folder.join("src/main.rs"), b"// reformatted by a command\n").unwrap();
        let syncer = Syncer::new(Arc::clone(&workspace), out.clone());
        let done = syncer.reconcile(&now_in_editor).await;
        assert_eq!(
            done,
            Reconciled {
                to_folder: 1,
                to_editor: 1,
                conflicts: 0
            }
        );
        assert_eq!(
            std::fs::read(folder.join("docs/guide.md")).unwrap(),
            b"# Guide, second edition\n"
        );
        assert_eq!(
            std::fs::read(folder.join("src/main.rs")).unwrap(),
            b"// reformatted by a command\n"
        );
        assert_eq!(
            sent(),
            [(
                "src/main.rs".to_string(),
                Some("// reformatted by a command\n".to_string())
            )]
        );

        // Connecting again with nothing new on either side does nothing.
        let mut settled = now_in_editor.to_vec();
        settled[0] = change("src/main.rs", Some("// reformatted by a command\n"));
        settled[1] = change("docs/guide.md", Some("# Guide, second edition\n"));
        let done = Syncer::new(Arc::clone(&workspace), out.clone())
            .reconcile(&settled)
            .await;
        assert_eq!(done, Reconciled::default());
        assert_eq!(sent(), []);

        workspace.close(false).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_editor_can_move_the_folder_to_a_new_commit() {
        let fixture = fixture();
        let (workspace, _changes, _guard) = open_mounted(&fixture).await;
        let folder = workspace.folder.clone();

        // A local edit, made by the editor.
        workspace
            .fs
            .apply_edit("Cargo.toml", Some(b"[package]\nname = \"mine\"\n"))
            .unwrap();

        // Someone else pushes: one file changed, one added.
        let origin = &fixture.origin;
        std::fs::write(origin.join("docs/guide.md"), b"# Guide, second edition\n").unwrap();
        std::fs::write(origin.join("CHANGES.md"), b"- second\n").unwrap();
        git(origin, &["add", "-A"]);
        git(origin, &["commit", "--quiet", "-m", "second"]);
        let second = git(origin, &["rev-parse", "HEAD"]).trim().to_string();

        let before = requests(&workspace.fetcher);
        workspace
            .move_to(&second, Some(listing(origin)))
            .await
            .unwrap();
        assert!(
            workspace.poll_git().await.is_none(),
            "the editor's own move is not reported back"
        );

        assert_eq!(ok_git(&folder, &["rev-parse", "HEAD"]).trim(), second);
        assert_eq!(
            ok_git(&folder, &["status", "--porcelain"]),
            " M Cargo.toml\n"
        );
        assert_eq!(
            requests(&workspace.fetcher),
            before,
            "neither the move nor status downloaded anything"
        );

        assert_eq!(
            std::fs::read(folder.join("docs/guide.md")).unwrap(),
            b"# Guide, second edition\n"
        );
        assert_eq!(
            std::fs::read(folder.join("CHANGES.md")).unwrap(),
            b"- second\n"
        );
        assert_eq!(
            std::fs::read(folder.join("Cargo.toml")).unwrap(),
            b"[package]\nname = \"mine\"\n"
        );

        workspace.close(false).await;
    }
}

/// The helper searches a folder for a query: text files in nested folders
/// are searched in path order, `.git` and binary files are not, and the
/// case and whole-word options reach the matcher.
#[tokio::test]
async fn a_folder_is_searched_for_text() {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = std::env::temp_dir().join(format!(
        "ferrocode-search-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(root.join("src/deep")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(
        root.join("src/deep/main.rs"),
        "fn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    std::fs::write(root.join("notes.txt"), "Hello there.\n").unwrap();
    std::fs::write(root.join(".git/config"), "hello in git\n").unwrap();
    std::fs::write(root.join("blob.bin"), [0x00, b'h', b'e', b'l', b'l', b'o', 0x00]).unwrap();

    let source = crate::backend::SearchRoot::Folder(&root);
    let mut found = Vec::new();
    let (files, truncated) =
        crate::server::search_folder(source, "hello", false, false, &mut |path, matches| {
            found.push((path, matches));
            true
        })
        .await;
    // Three files were read; the binary one had nothing searchable.
    assert_eq!(files, 3);
    assert!(!truncated);
    assert_eq!(
        found
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        ["notes.txt", "src/deep/main.rs"],
        "path order, .git and binaries skipped"
    );
    // Case-insensitive by default: both files matched.
    assert_eq!(found[0].1.len(), 1);
    assert_eq!(found[0].1[0].line, 1);
    assert_eq!(found[1].1.len(), 1);
    assert_eq!(found[1].1[0].line, 2);

    // Case-sensitive: only the lowercase one.
    found.clear();
    crate::server::search_folder(source, "Hello", true, false, &mut |path, matches| {
        found.push((path, matches));
        true
    })
    .await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, "notes.txt");

    // Whole word: "hello" in `println!("hello")` still counts.
    found.clear();
    crate::server::search_folder(source, "hello", false, true, &mut |path, matches| {
        found.push((path, matches));
        true
    })
    .await;
    assert_eq!(found.len(), 2);

    // Stopping from the callback ends the walk early.
    let mut seen = 0;
    let (files, _) = crate::server::search_folder(source, "e", false, false, &mut |_, _| {
        seen += 1;
        seen < 1
    })
    .await;
    assert_eq!(seen, 1);
    assert!(files >= 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// The artifact store lists the builds of one repository — what the editors
/// of that repository are shown — without touching the others.
#[test]
fn the_artifact_store_lists_builds_by_repository() {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root = std::env::temp_dir().join(format!(
        "ferrocode-artifacts-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let store = crate::artifacts::ArtifactStore::open(&root).unwrap();
    std::fs::create_dir_all(store.staging_dir()).unwrap();
    let build = |name: &str, repo: &str| {
        let staged = store.staging_dir().join(name);
        std::fs::write(&staged, format!("#!/bin/sh\necho {name}\n")).unwrap();
        store
            .register(
                &staged,
                name,
                crate::artifacts::Origin {
                    repo: repo.into(),
                    branch: "main".into(),
                    commit: "0123456789abcdef".into(),
                    modified: false,
                },
            )
            .unwrap()
    };
    build("one", "demo/site");
    build("two", "someone/other");
    build("three", "demo/site");

    let mut site: Vec<String> = store
        .list_for("demo/site")
        .iter()
        .map(|artifact| artifact.name.clone())
        .collect();
    site.sort_unstable();
    assert_eq!(site, ["one", "three"], "only that repository's builds");
    assert_eq!(store.list_for("someone/other").len(), 1);
    assert_eq!(store.list_for("demo/none").len(), 0, "an unknown repository has none");
    assert_eq!(store.list().len(), 3, "the whole store still lists everything");
    let _ = std::fs::remove_dir_all(&root);
}

/// The standard backend, against plain local remotes: none of these need
/// a mount, so they run on any machine.
mod standard {
    use super::*;
    use crate::backend::{FileState, RepoBackend};
    use crate::standard;
    use crate::backend::OpenParams;

    fn params(fixture: &Fixture) -> OpenParams {
        let head = git(&fixture.origin, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        OpenParams {
            owner: "demo".into(),
            repo: "site".into(),
            git_url: format!("file://{}", fixture.origin.display()),
            api_base: "http://127.0.0.1:1".into(), // never used: git does the talking
            token: None,
            branch: Some("main".into()),
            head_sha: Some(head),
            items: None,
            cache_dir: fixture.root.join("cache"),
            data_dir: fixture.root.join("data"),
            folder: fixture.root.join("mnt"), // the NFS path; standard ignores it
            read_ahead: ReadAhead {
                max_bytes: 0,
                max_files: 5000,
                max_file_bytes: 1024 * 1024,
            },
            attr_cache_secs: 0,
            prefetch: false,
            identity: None,
        }
    }

    async fn open(
        fixture: &Fixture,
    ) -> (Arc<dyn RepoBackend>, crate::backend::Feeds) {
        let exe = std::env::current_exe().unwrap();
        standard::open(params(fixture), &exe, Path::new("/unused.sock"))
            .await
            .unwrap()
    }


    #[tokio::test(flavor = "multi_thread")]
    async fn audit_standard_reopen_preserves_unpushed_head() {
        let fixture = fixture();
        let args = params(&fixture);
        let folder =
            crate::backend::workspace_dir(&args.data_dir, &args.git_url, &args.owner, &args.repo);
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        git(
            &fixture.root,
            &["clone", "--quiet", &args.git_url, folder.to_str().unwrap()],
        );
        git(&folder, &["config","user.name","Fixture"]);
        git(&folder, &["config","user.email","fixture@example.com"]);
        let original = git(&folder, &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(folder.join("my-local-work.txt"), "keep this local commit").unwrap();
        git(&folder, &["add", "my-local-work.txt"]);
        git(&folder, &["commit", "--quiet", "-m", "an unpushed commit"]);
        let before = git(&folder, &["rev-parse", "HEAD"]).trim().to_string();
        assert_ne!(before, original);
        let exe = std::env::current_exe().unwrap();
        match standard::open(args, &exe, Path::new("/unused.sock")).await {
            Ok((ws, _)) => {
                eprintln!("opened");
                ws.close(false).await;
            }
            Err(err) => eprintln!("open returned: {err}"),
        }
        let after = git(&folder, &["rev-parse", "HEAD"]).trim().to_string();
        eprintln!(
            "origin {original} before {before} after {after} local file present = {}",
            folder.join("my-local-work.txt").exists()
        );
        assert!(folder.join("my-local-work.txt").exists());
        assert_eq!(before, after, "reopening changed the unpushed branch tip");
    }

    #[tokio::test]
    async fn protects_alternate_branches_and_staged_files() {
        let fixture = fixture();
        let (ws, _) = open(&fixture).await;
        let folder = ws.folder();
        let base = ws.head().sha;
        git(folder, &["checkout", "-b", "topic"]);
        std::fs::write(folder.join("private"), "local").unwrap();
        git(folder, &["add", "private"]);
        git(folder, &["commit", "-m", "local"]);
        let tip = git(folder, &["rev-parse", "HEAD"]);
        git(folder, &["checkout", "main"]);
        assert!(standard::align(folder, "topic", &base, ws.git_url(), true).await.is_err());
        assert_eq!(git(folder, &["rev-parse", "topic"]),tip);
        assert_eq!(git(folder, &["branch", "--show-current"]).trim(),"main");
        std::fs::write(folder.join("staged"), "work").unwrap();
        git(folder, &["add", "staged"]);
        assert!(standard::align(folder, "main", tip.trim(), ws.git_url(), true).await.is_err());
        assert_eq!(git(folder, &["diff", "--cached","--name-only"]).trim(),"staged");
        assert_eq!(git(folder, &["rev-parse", "HEAD"]).trim(),base);
        ws.close(false).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_standard_folder_holds_every_file_and_follows_edits() {
        let fixture = fixture();
        let (workspace, _feeds) = open(&fixture).await;
        let folder = workspace.folder().to_path_buf();

        // Every file is there from the start.
        assert!(folder.join("src/main.rs").exists());
        assert!(folder.join("docs/guide.md").exists());
        assert_eq!(workspace.head().branch.as_deref(), Some("main"));

        // The editor's edit lands on disk.
        assert!(
            workspace
                .edit("docs/guide.md", Some(b"# Changed\n"))
                .await
                .unwrap()
        );
        assert_eq!(
            std::fs::read(folder.join("docs/guide.md")).unwrap(),
            b"# Changed\n"
        );
        let mut changed: Vec<String> = workspace
            .local_changes()
            .await
            .into_iter()
            .map(|change| change.path)
            .collect();
        changed.sort();
        assert_eq!(changed, ["docs/guide.md".to_string()]);

        // A command's change shows too.
        std::fs::write(folder.join("src/main.rs"), b"fn main() {}\n").unwrap();
        let mut changed: Vec<String> = workspace
            .local_changes()
            .await
            .into_iter()
            .map(|change| change.path)
            .collect();
        changed.sort();
        assert_eq!(
            changed,
            ["docs/guide.md".to_string(), "src/main.rs".to_string()]
        );

        // What each file is now.
        assert!(matches!(
            workspace.file_state("src/main.rs"),
            FileState::Changed { .. }
        ));
        assert!(matches!(
            workspace.file_state("Cargo.toml"),
            FileState::Unchanged
        ));
        assert_eq!(
            workspace.read_local("Cargo.toml").unwrap(),
            b"[package]\nname = \"demo\"\n"
        );

        // Deleting, then reverting both ways.
        std::fs::remove_file(folder.join("Cargo.toml")).unwrap();
        assert!(matches!(
            workspace.file_state("Cargo.toml"),
            FileState::Deleted
        ));
        workspace.revert("docs/guide.md").await.unwrap();
        assert_eq!(
            std::fs::read(folder.join("docs/guide.md")).unwrap(),
            b"# Guide\n"
        );
        workspace.revert("Cargo.toml").await.unwrap();
        assert_eq!(
            std::fs::read(folder.join("Cargo.toml")).unwrap(),
            b"[package]\nname = \"demo\"\n"
        );

        assert!(workspace.is_dirty().await);
        workspace.close(false).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_standard_folder_follows_commits_and_remote_moves() {
        let fixture = fixture();
        let (workspace, _feeds) = open(&fixture).await;
        let folder = workspace.folder().to_path_buf();
        let first = workspace.head().sha.clone();

        // A command commits.
        std::fs::write(folder.join("docs/guide.md"), b"# From a command\n").unwrap();
        git(&folder, &["add", "-A"]);
        git(&folder, &["commit", "--quiet", "-m", "from the folder"]);
        assert!(!workspace.is_dirty().await);
        let after_commit = workspace.poll_git().await.expect("the commit is noticed");
        assert_ne!(after_commit.sha, first);

        // A push lands: git moves the remote-tracking ref to what was
        // pushed. That state change is made directly here, so the test
        // runs no push at all — git's transport is not what is under test.
        git(
            &folder,
            &["update-ref", "refs/remotes/origin/main", &after_commit.sha],
        );
        let after_push = workspace.poll_git().await.expect("the upstream moves");
        assert_eq!(after_push.upstream.as_deref(), Some(after_commit.sha.as_str()));

        // The editor moves to a newer commit; local work stays.
        std::fs::write(folder.join("run.sh"), b"#!/bin/sh\necho edited\n").unwrap();
        std::fs::write(fixture.origin.join("CHANGES.md"), b"- second\n").unwrap();
        git(&fixture.origin, &["add", "-A"]);
        git(&fixture.origin, &["commit", "--quiet", "-m", "second"]);
        let second = git(&fixture.origin, &["rev-parse", "HEAD"]).trim().to_string();
        // A divergent remote must not erase the previous local commit.
        assert!(workspace.move_to(&second, None).await.is_err());
        assert_eq!(git(&folder, &["rev-parse","HEAD"]).trim(),after_commit.sha);
        git(&fixture.origin, &["fetch", folder.to_str().unwrap(), "main"]);
        git(&fixture.origin, &["merge", "--no-edit", "FETCH_HEAD"]);
        let second = git(&fixture.origin, &["rev-parse","HEAD"]).trim().to_string();
        workspace.move_to(&second, None).await.unwrap();
        assert_eq!(workspace.head().sha, second);
        assert!(folder.join("CHANGES.md").exists());
        assert_eq!(
            std::fs::read(folder.join("run.sh")).unwrap(),
            b"#!/bin/sh\necho edited\n"
        );
        workspace.close(false).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reopening_a_standard_folder_keeps_local_work() {
        let fixture = fixture();
        {
            let (workspace, _feeds) = open(&fixture).await;
            workspace
                .edit("docs/guide.md", Some(b"# Kept\n"))
                .await
                .unwrap();
            workspace.close(false).await;
        }
        let (workspace, _feeds) = open(&fixture).await;
        assert_eq!(
            std::fs::read(workspace.folder().join("docs/guide.md")).unwrap(),
            b"# Kept\n"
        );
        let changed: Vec<String> = workspace
            .local_changes()
            .await
            .into_iter()
            .map(|change| change.path)
            .collect();
        assert_eq!(changed, ["docs/guide.md".to_string()]);
        workspace.close(false).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_standard_folder_is_never_made_where_something_else_lives() {
        let fixture = fixture();
        let mine = params(&fixture);
        let folder =
            crate::backend::workspace_dir(&mine.data_dir, &mine.git_url, "demo", "site");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("keep.txt"), b"mine").unwrap();

        let exe = std::env::current_exe().unwrap();
        let error = match standard::open(mine, &exe, Path::new("/x")).await {
            Ok(_) => panic!("opening where something else lives should fail"),
            Err(error) => error,
        };
        assert!(
            error.contains("not a ferrocode working directory"),
            "{error}"
        );
        assert_eq!(std::fs::read(folder.join("keep.txt")).unwrap(), b"mine");

        // And a folder of ours is not handed to a different remote.
        std::fs::remove_dir_all(&folder).unwrap();
        let first = standard::open(params(&fixture), &exe, Path::new("/x"))
            .await
            .unwrap();
        first.0.close(false).await;
        let mut other = params(&fixture);
        other.git_url = format!("file://{}", fixture.root.join("elsewhere").display());
        let error = match standard::open(other, &exe, Path::new("/x")).await {
            Ok(_) => panic!("a different remote should be refused"),
            Err(error) => error,
        };
        assert!(error.contains("different repository"), "{error}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_setup_leaves_nothing_behind() {
        let fixture = fixture();
        let before = git(&fixture.origin, &["rev-parse", "HEAD"]);
        let mut nowhere = params(&fixture);
        nowhere.git_url = "file:///nowhere-at-all".into();
        let exe = std::env::current_exe().unwrap();
        let error = match standard::open(nowhere.clone(), &exe, Path::new("/x")).await {
            Ok(_) => panic!("a remote that is not there should fail"),
            Err(error) => error,
        };
        assert!(!error.is_empty());
        // The origin is untouched, and the half-made folder is gone.
        assert_eq!(git(&fixture.origin, &["rev-parse", "HEAD"]), before);
        let folder =
            crate::backend::workspace_dir(&nowhere.data_dir, &nowhere.git_url, "demo", "site");
        assert!(!folder.exists(), "{} is left behind", folder.display());
    }
}
