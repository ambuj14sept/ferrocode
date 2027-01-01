//! The standard backend: a plain Git working directory, one per
//! repository, in per-user application data.
//!
//! Every file is there from the start — git fetched them — so the
//! programs in a terminal work on the folder as on any clone. Nothing is
//! mounted, no extra driver is needed, and it works the same on macOS,
//! Linux and Windows.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use notify::Watcher;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::backend::LocalChange;
use crate::backend::OpenParams;
use crate::backend::{self, Feeds, FileState, RepoBackend, Touched};
use crate::github::TreeItem;
use crate::gitstore::{self, HeadState};

// Only the owning Open request can cancel its checkout. Background watchers,
// existing terminals and other browsers are outside this task-local scope.
tokio::task_local! {
    pub(crate) static OPEN_CLIENT: tokio::sync::watch::Receiver<()>;
}

pub(crate) fn check_client() -> Result<(), String> {
    if OPEN_CLIENT
        .try_with(|rx| rx.has_changed().is_err())
        .unwrap_or(false)
    {
        Err("Project setup cancelled".into())
    } else {
        Ok(())
    }
}

/// How long a look at what differs from the commit stays good for: the
/// change batches settle faster than this, so one look serves a batch.
const STATUS_FRESH_FOR: Duration = Duration::from_millis(250);

pub struct Standard {
    owner: String,
    repo: String,
    branch: String,
    folder: PathBuf,
    /// Beside the working tree, never inside it: bookkeeping must not
    /// show up as changes in the repository.
    state_dir: PathBuf,
    git_url: String,
    api_base: String,
    token: Option<String>,
    last_head: Mutex<HeadState>,
    /// HEAD, branch and upstream together, as git last said.
    last_refs: Mutex<String>,
    /// Kept alive so `mount_signals` stays quiet forever: nothing outside
    /// the helper can take this folder away.
    _mount_quiet: mpsc::Sender<bool>,
    /// Watching the folder; dropped when the backend closes.
    watcher: Mutex<Option<Box<dyn Watcher + Send>>>,
    /// A short-lived picture of which paths differ from the commit: the
    /// paths, and whether they are gone.
    status: Mutex<(Instant, HashMap<String, bool>)>,
}

// Keep sync records and conflict backups out of the namespace of GitHub
// projects. A sibling named "orbity.state" can itself be a repository.
fn metadata_dir(folder: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let git_dir = folder.join(".git");
    let state = git_dir.join("ferrocode");
    for path in state.ancestors().take_while(|p| *p != data_dir) {
        check_directory(path)?;
    }
    // Continue using an earlier ledger in place, without writing to another
    // checkout or migrating any data. Never use it for a new checkout.
    if git_dir.exists() && !state.exists() {
        let legacy = folder.with_file_name(format!(
            "{}.state",
            folder.file_name().unwrap().to_string_lossy()
        ));
        if legacy.is_dir() && !legacy.join(".git").exists() && legacy.join("synced.json").is_file()
        {
            check_directory(&legacy)?;
            return Ok(legacy);
        }
    }
    Ok(state)
}

fn check_directory(path: &Path) -> Result<(), String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("Could not check {}: {e}", path.display())),
    };
    #[cfg(windows)]
    let link = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0;
    #[cfg(not(windows))]
    let link = meta.is_symlink();
    if link || !meta.is_dir() {
        return Err(format!(
            "Expected a local directory without links or junctions at {}",
            path.display()
        ));
    }
    Ok(())
}

/// Opens the repository as a working directory at
/// `<data_dir>/workspaces/<host>/<owner>/<repo>` — creating it if need be
/// — and moves it to the commit the editor has, keeping any local work.
/// `exe` and `ipc_socket` teach git in the folder to ask the helper for
/// the GitHub token, so pushes from the terminal work.
pub async fn open(
    params: OpenParams,
    exe: &Path,
    ipc_socket: &Path,
) -> Result<(Arc<dyn RepoBackend>, Feeds), String> {
    let folder = backend::workspace_dir(
        &params.data_dir,
        &params.git_url,
        &params.owner,
        &params.repo,
    );
    if folder.strip_prefix(&params.data_dir).is_err() {
        return Err("Invalid project location".into());
    }
    let state_dir = metadata_dir(&folder, &params.data_dir)?;

    // Git must be there: without it no working directory can be made.
    let mut probe = Command::new("git");
    gitstore::isolate(probe.as_std_mut());
    log::debug!("checkout step: git --version");
    let found = probe
        .arg("--version")
        .output()
        .await
        .map(|output| output.status.success())
        .unwrap_or(false);
    if !found {
        return Err(
            "git is not installed, and a working directory cannot be made without it".into(),
        );
    }

    // Whose folder is this? Ours, or nobody's.
    check_client()?;
    let mut created = false;
    if folder.join(".git").exists() {
        let remote = git(
            &folder,
            &["config", "--get", "remote.origin.url"],
            None,
            &params.git_url,
        )
        .await?;
        if remote.trim() != params.git_url {
            return Err(format!(
                "{} already holds a different repository ({}); it is not touched",
                folder.display(),
                remote.trim()
            ));
        }
    } else if folder.exists() {
        return Err(format!(
            "{} exists and is not a ferrocode working directory; it is not touched",
            folder.display()
        ));
    } else {
        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("could not create {}: {e}", folder.display()))?;
        git(&folder, &["init", "--quiet"], None, &params.git_url).await?;
        created = true;
    }

    match complete(params, exe, ipc_socket, &folder, &state_dir).await {
        Ok((backend, feeds)) => Ok((backend, feeds)),
        Err(error) => {
            if created {
                // Nothing of value was there before; take the half-made
                // folder away again.
                let _ = std::fs::remove_dir_all(&folder);
            }
            Err(error)
        }
    }
}

/// Brings a freshly found-or-made working directory to the editor's
/// commit and wraps it in a backend.
async fn complete(
    params: OpenParams,
    exe: &Path,
    ipc_socket: &Path,
    folder: &Path,
    state_dir: &Path,
) -> Result<(Arc<dyn RepoBackend>, Feeds), String> {
    let started = Instant::now();
    let token = params.token.as_deref();
    // Idempotent settings, as the on-demand store has them.
    let quoted_exe = exe.to_string_lossy().replace('\'', "'\\''");
    let _ = ipc_socket; // the terminals carry this to git; here auth is direct
    for (key, value) in [
        ("remote.origin.url", params.git_url.as_str()),
        ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
        // The helper decides when to tidy up, not a background git.
        ("gc.auto", "0"),
        ("core.autocrlf", "false"),
        ("maintenance.auto", "false"),
        ("fetch.recurseSubmodules", "false"),
        // Pushes from the terminal ask the helper for the GitHub token.
        ("credential.helper", &format!("!'{quoted_exe}' credential")),
    ] {
        git(&folder, &["config", key, value], None, &params.git_url).await?;
    }
    if let Some((name, email)) = &params.identity {
        git(
            &folder,
            &["config", "user.name", name],
            None,
            &params.git_url,
        )
        .await?;
        git(
            &folder,
            &["config", "user.email", email],
            None,
            &params.git_url,
        )
        .await?;
    }

    // The branch, and the commit to stand on.
    let branch = match &params.branch {
        Some(branch) => branch.clone(),
        None => {
            let listed = git(
                &folder,
                &["ls-remote", "--symref", "origin", "HEAD"],
                token,
                &params.git_url,
            )
            .await?;
            listed
                .lines()
                .find_map(|line| line.strip_prefix("ref: refs/heads/"))
                .and_then(|rest| rest.split_whitespace().next())
                .map(str::to_string)
                .ok_or_else(|| "could not tell which branch is the default".to_string())?
        }
    };
    git(
        folder,
        &["check-ref-format", "--branch", &branch],
        None,
        &params.git_url,
    )
    .await?;
    if branch.starts_with('-') || params.head_sha.as_ref().is_some_and(|v| !valid_commit(v)) {
        return Err("Invalid branch or commit".into());
    }
    git(
        &folder,
        &["fetch", "--quiet", "origin", &branch],
        token,
        &params.git_url,
    )
    .await?;
    let sha = match &params.head_sha {
        Some(sha) => {
            // The commit the editor has; reachable from the branch, it is
            // already here, and otherwise it is fetched by name.
            let there = git(
                &folder,
                &["cat-file", "-e", &format!("{sha}^{{commit}}")],
                None,
                &params.git_url,
            )
            .await;
            if there.is_err() {
                git(
                    &folder,
                    &["fetch", "--quiet", "origin", sha],
                    token,
                    &params.git_url,
                )
                .await?;
            }
            sha.clone()
        }
        None => git(
            &folder,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("origin/{branch}"),
            ],
            None,
            &params.git_url,
        )
        .await?
        .trim()
        .to_string(),
    };
    align(folder, &branch, &sha, &params.git_url, true).await?;
    // The branch follows its remote, so git in the terminal can say how
    // far ahead or behind it is.
    let upstream_ref = format!("origin/{branch}");
    let _ = git(
        &folder,
        &["branch", "--set-upstream-to", &upstream_ref, &branch],
        None,
        &params.git_url,
    )
    .await;

    std::fs::create_dir_all(&state_dir)
        .map_err(|e| format!("could not create {}: {e}", state_dir.display()))?;

    // Watch the folder: what commands change there is told to the editor.
    // The path is made absolute for real first — macOS reports events with
    // the `/private` prefix that `/var` and `/tmp` stand for, and a path
    // not spelled the same way never matches what the events say.
    let (changes_tx, changes) = mpsc::unbounded_channel();
    let (_mount_quiet, mount_signals) = backend::quiet_mount_signals();
    let watch_root = folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf());
    // PollWatcher reports paths using the spelling passed to watch(). Use
    // the same canonical root for registration and stripping the prefix.
    let watched = watch_root.clone();
    let callback = move |event: Result<notify::Event, notify::Error>| {
        let event = match event {
            Ok(event) if !event.need_rescan() => event,
            _ => {
                let _ = changes_tx.send(Touched(String::new()));
                return;
            }
        };
        for path in event.paths {
            let Some(relative) = path
                .strip_prefix(&watch_root)
                .ok()
                .map(|rest| rest.to_string_lossy().replace('\\', "/"))
            else {
                continue;
            };
            if relative.is_empty() || relative == ".git" || relative.starts_with(".git/") {
                continue;
            }
            let _ = changes_tx.send(Touched(relative));
        }
    };
    let watcher: Box<dyn Watcher + Send> = match notify::recommended_watcher(callback.clone())
        .and_then(|mut w| {
            w.watch(&watched, notify::RecursiveMode::Recursive)?;
            Ok(w)
        }) {
        Ok(w) => Box::new(w),
        Err(error) => {
            log::warn!("Native watcher unavailable ({error}), using polling");
            let config = notify::Config::default()
                .with_poll_interval(Duration::from_secs(2))
                .with_follow_symlinks(false);
            let mut w = notify::PollWatcher::new(callback, config).map_err(|e| e.to_string())?;
            w.watch(&watched, notify::RecursiveMode::Recursive)
                .map_err(|e| e.to_string())?;
            Box::new(w)
        }
    };

    let state = current_state(folder, &branch, &params.git_url).await;
    let standard = Arc::new(Standard {
        owner: params.owner,
        repo: params.repo,
        branch,
        folder: folder.to_path_buf(),
        state_dir: state_dir.to_path_buf(),
        git_url: params.git_url,
        api_base: params.api_base,
        token: params.token,
        last_head: Mutex::new(state.clone()),
        last_refs: Mutex::new(fingerprint(&state)),
        _mount_quiet,
        watcher: Mutex::new(Some(watcher)),
        status: Mutex::new((
            Instant::now()
                .checked_sub(Duration::from_secs(60))
                .unwrap_or_else(Instant::now),
            HashMap::new(),
        )),
    });
    log::info!(
        "ready in {:.1}s: {} (a Git working directory with every file)",
        started.elapsed().as_secs_f64(),
        standard.folder.display()
    );
    Ok((
        standard,
        Feeds {
            changes,
            mount_signals,
        },
    ))
}

fn valid_commit(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Check the actual tree, including directory names, before changing HEAD.
/// Git preserves executable bits in its index on Windows. Windows cannot
/// represent a symlink as a regular editable file without changing its type.
fn validate_names(tree: &str, fold: bool, windows: bool) -> Result<(), String> {
    let mut seen = HashMap::new();
    for record in tree.split('\0').filter(|s| !s.is_empty()) {
        let (mode, path) = record.split_once('\t').ok_or("Malformed Git tree")?;
        if path.contains('\u{fffd}') || (windows && mode.starts_with("120000 ")) {
            return Err(format!("Unsupported path or link in standard mode: {path}"));
        }
        let mut parent = String::new();
        for part in path.split('/') {
            let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
            let reserved = matches!(stem.as_str(), "NUL" | "CON" | "PRN" | "AUX")
                || (stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && matches!(stem.as_bytes()[3], b'1'..=b'9'));
            if part.is_empty()
                || part.eq_ignore_ascii_case(".git")
                || part.ends_with(['.', ' '])
                || part.contains(['\\', ':'])
                || (windows && (reserved || part.contains(['<', '>', '"', '|', '?', '*'])))
            {
                return Err(format!("Unsupported local filename: {path}"));
            }
            if fold {
                let key = format!("{parent}/{}", part.to_lowercase());
                if seen
                    .insert(key.clone(), part)
                    .is_some_and(|previous| previous != part)
                {
                    return Err(format!("Case collision in project: {path}"));
                }
                parent = key;
            }
        }
    }
    Ok(())
}

/// Only move an existing branch by fast-forward. A clean index says nothing
/// about unpublished commits. Check the destination before switching branches.
pub(crate) async fn align(
    folder: &Path,
    branch: &str,
    sha: &str,
    url: &str,
    switching: bool,
) -> Result<(), String> {
    if !valid_commit(sha) {
        return Err("Invalid commit".into());
    }
    let target = format!("refs/heads/{branch}");
    let tree = git(folder, &["ls-tree", "-rz", "--full-tree", sha], None, url).await?;
    let ignore_case = git(
        folder,
        &["config", "--bool", "--get", "core.ignorecase"],
        None,
        url,
    )
    .await
    .is_ok_and(|s| s.trim() == "true");
    validate_names(&tree, ignore_case || cfg!(windows), cfg!(windows))?;
    let current = git(folder, &["symbolic-ref", "--quiet", "HEAD"], None, url)
        .await
        .map_err(|_| "Detached HEAD. Switch to a branch in the local folder first.")?;
    let changing = current.trim() != target;
    if changing && !switching {
        return Err("The local branch changed. Reopen the project.".into());
    }
    let branches = git(
        folder,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads/",
        ],
        None,
        url,
    )
    .await?;
    let tip = branches
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(name, _)| *name == target)
        .map(|(_, hash)| hash);
    if tip == Some(sha) && !changing {
        return Ok(());
    }
    if let Some(old) = tip {
        git(folder, &["merge-base", "--is-ancestor", old, sha], None, url).await
            .map_err(|_| format!("Local {branch} has newer or divergent commits. Push or reconcile them in {} first.",folder.display()))?;
    }
    if changing
        && !git(
            folder,
            &["--no-optional-locks", "status", "--porcelain", "--untracked-files=normal"],
            None,
            url,
        )
        .await?
        .is_empty()
    {
        return Err(format!(
            "Save local changes in {} before switching branches.",
            folder.display()
        ));
    }
    git(folder, &["diff", "--cached", "--quiet"], None, url)
        .await
        .map_err(|_| {
            format!(
                "Staged changes in {} must be committed or unstaged before moving HEAD.",
                folder.display()
            )
        })?;
    check_client()?;
    if tip.is_none() {
        git(
            folder,
            &[
                "checkout",
                "--quiet",
                "--no-overwrite-ignore",
                "-b",
                branch,
                sha,
            ],
            None,
            url,
        )
        .await?;
    } else {
        if changing {
            git(
                folder,
                &["checkout", "--quiet", "--no-overwrite-ignore", branch, "--"],
                None,
                url,
            )
            .await?;
        }
        if tip != Some(sha) {
            git(
                folder,
                &[
                    "merge",
                    "--ff-only",
                    "--no-overwrite-ignore",
                    "--no-edit",
                    sha,
                ],
                None,
                url,
            )
            .await?;
        }
    }
    if git(folder, &["rev-parse", "HEAD"], None, url).await?.trim() != sha {
        return Err("Local HEAD changed during setup. Reopen the repository.".into());
    }
    Ok(())
}

/// Runs git in the folder. `token`, when given, reaches the remote
/// through the environment — in neither the command line nor any file.
async fn git(
    folder: &Path,
    args: &[&str],
    token: Option<&str>,
    git_url: &str,
) -> Result<String, String> {
    let mut command = Command::new("git");
    gitstore::isolate(command.as_std_mut());
    command.arg("-C").arg(folder).args(args);
    if let Some(token) = token {
        if let Some((scheme, host)) = gitstore::http_origin(git_url) {
            command
                .env("GIT_CONFIG_COUNT", "1")
                .env(
                    "GIT_CONFIG_KEY_0",
                    format!("http.{scheme}://{host}/.extraHeader"),
                )
                .env(
                    "GIT_CONFIG_VALUE_0",
                    format!(
                        "Authorization: Basic {}",
                        gitstore::base64(format!("x-access-token:{token}").as_bytes())
                    ),
                );
        }
    }
    // Log only the operation. Arguments and environment can contain private data.
    if OPEN_CLIENT.try_with(|_| ()).is_ok() {
        log::debug!("checkout step: git {}", args.first().unwrap_or(&"unknown"));
    }
    // Cancel network waits without interrupting a checkout that is already
    // changing files. A fast-forward or switch in progress must finish.
    let output = if matches!(args.first(), Some(&"fetch" | &"ls-remote")) {
        let mut client = OPEN_CLIENT.try_with(Clone::clone).ok();
        command.kill_on_drop(true);
        tokio::select! {
            biased;
            _=async {
                if let Some(rx)=client.as_mut() {let _=rx.changed().await;}
                else {std::future::pending::<()>().await;}
            }=>return Err("Project setup cancelled".into()),
            result=command.output()=>result,
        }
    } else {
        command.output().await
    }
    .map_err(|e| format!("could not run git: {e}"))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if message.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            message
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A repository path the folder can hold: no absolute path, no climb out
/// of the folder, no drive or backslash trickery, and never anything of
/// git's own.
fn safe_path<'a>(root: &Path, path: &'a str) -> Result<&'a str, String> {
    let wrong = path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\0')
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || part.contains(':'))
        || path == ".git"
        || path.starts_with(".git/");
    if wrong {
        return Err(format!("\"{path}\" is not a file of this repository"));
    }
    let mut full = root.to_owned();
    for part in path.split('/') {
        if part.eq_ignore_ascii_case(".git") || part.ends_with([' ', '.']) {
            return Err("Unsupported local filename".into());
        }
        full.push(part);
        match std::fs::symlink_metadata(&full) {
            Ok(meta) => {
                #[cfg(windows)]
                let link = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0;
                #[cfg(not(windows))]
                let link = meta.is_symlink();
                if link {
                    return Err("Cannot edit through a link or junction".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(path)
}

/// What git says about HEAD right now.
async fn current_state(folder: &Path, branch: &str, git_url: &str) -> HeadState {
    let sha = git(folder, &["rev-parse", "HEAD"], None, git_url)
        .await
        .map(|sha| sha.trim().to_string())
        .unwrap_or_default();
    let active = git(
        folder,
        &["symbolic-ref", "--short", "-q", "HEAD"],
        None,
        git_url,
    )
    .await
    .ok()
    .map(|s| s.trim().to_owned());
    let branch = active.as_deref().unwrap_or(branch);
    let upstream = git(
        folder,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/origin/{branch}"),
        ],
        None,
        git_url,
    )
    .await
    .map(|sha| sha.trim().to_string())
    .ok()
    .filter(|sha| !sha.is_empty());
    HeadState {
        sha,
        branch: active,
        upstream,
    }
}

fn fingerprint(state: &HeadState) -> String {
    format!(
        "{}|{}|{}",
        state.sha,
        state.branch.as_deref().unwrap_or(""),
        state.upstream.as_deref().unwrap_or("")
    )
}

/// Reads git's status of the folder: which paths differ from the commit
/// or are new, and whether they are gone. (Renaming is reported as a
/// removal and an addition, which is what it is on disk.)
fn status_of(folder: &Path) -> HashMap<String, bool> {
    let mut command = std::process::Command::new("git");
    gitstore::isolate(&mut command);
    // This watcher can run while the user is staging or committing.
    // Keep Git from opportunistically refreshing and locking their index.
    let output = command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(folder)
        .args([
            "-c",
            "status.renames=false",
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
        ])
        .output();
    let Ok(output) = output else {
        return HashMap::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut map = HashMap::new();
    for entry in text.split('\0') {
        if entry.len() < 4 {
            continue;
        }
        let (marks, path) = entry.split_at(3);
        let deleted = marks.contains('D');
        map.insert(path.to_string(), deleted);
    }
    map
}

#[async_trait]
impl RepoBackend for Standard {
    fn folder(&self) -> &Path {
        &self.folder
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
        self.token.as_deref()
    }

    fn head(&self) -> HeadState {
        self.last_head.lock().unwrap().clone()
    }

    fn banner_line(&self) -> &'static str {
        "a Git working directory with every file"
    }

    fn builds_stay_in_folder(&self) -> bool {
        true
    }

    async fn edit(&self, path: &str, content: Option<&[u8]>) -> Result<bool, String> {
        let safe = safe_path(&self.folder, path)?;
        let full = self.folder.join(safe);
        let changed = match content {
            Some(bytes) => {
                if let Some(dir) = full.parent() {
                    std::fs::create_dir_all(dir)
                        .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
                }
                let had = std::fs::read(&full).ok();
                if had.as_deref() == Some(bytes) {
                    false
                } else {
                    let mut file = std::fs::File::create(&full)
                        .map_err(|e| format!("could not write {}: {e}", full.display()))?;
                    file.write_all(bytes)
                        .map_err(|e| format!("could not write {}: {e}", full.display()))?;
                    true
                }
            }
            None => match std::fs::remove_file(&full) {
                Ok(()) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(format!("could not remove {}: {error}", full.display())),
            },
        };
        if changed {
            let mut status = self.status.lock().unwrap();
            match content {
                Some(_) => {
                    status.1.insert(safe.to_string(), false);
                }
                None => {
                    status.1.remove(safe);
                }
            }
        }
        Ok(changed)
    }

    async fn revert(&self, path: &str) -> Result<(), String> {
        let safe = safe_path(&self.folder, path)?;
        // In the commit: back to its version. Not in it: away entirely.
        let tracked = git(
            &self.folder,
            &["cat-file", "-e", &format!("HEAD:{safe}")],
            None,
            &self.git_url,
        )
        .await
        .is_ok();
        if tracked {
            git(&self.folder, &["checkout", "--", safe], None, &self.git_url)
                .await
                .map(|_| ())?;
        } else {
            let full = self.folder.join(safe);
            match std::fs::remove_file(&full) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("could not remove {}: {error}", full.display())),
            }
        }
        self.status.lock().unwrap().1.clear();
        Ok(())
    }

    async fn local_changes(&self) -> Vec<LocalChange> {
        let map = status_of(&self.folder);
        self.status.lock().unwrap().1 = map.clone();
        map.into_iter()
            .map(|(path, deleted)| LocalChange { path, deleted })
            .collect()
    }

    fn file_state(&self, path: &str) -> FileState {
        let Ok(safe) = safe_path(&self.folder, path) else {
            return FileState::Unchanged;
        };
        let full = self.folder.join(safe);
        if full.is_dir() {
            // A folder: the editor is never sent those.
            return FileState::Unchanged;
        }
        if !full.exists() {
            return FileState::Deleted;
        }
        let differs = {
            let mut status = self.status.lock().unwrap();
            if status.0.elapsed() > STATUS_FRESH_FOR {
                status.0 = Instant::now();
                status.1 = status_of(&self.folder);
            }
            status.1.contains_key(safe)
        };
        if differs {
            FileState::Changed {
                size: full.metadata().map_or(0, |meta| meta.len()),
            }
        } else {
            FileState::Unchanged
        }
    }

    fn read_local(&self, path: &str) -> Option<Vec<u8>> {
        let safe = safe_path(&self.folder, path).ok()?;
        std::fs::read(self.folder.join(safe)).ok()
    }

    async fn ignored(&self, paths: &[String]) -> Result<HashSet<String>, String> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let mut command = Command::new("git");
        gitstore::isolate(command.as_std_mut());
        command
            .arg("-C")
            .arg(&self.folder)
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|e| format!("could not run git: {e}"))?;
        if let Some(stdin) = child.stdin.as_mut() {
            let mut joined = String::new();
            for path in paths {
                joined.push_str(path);
                joined.push('\0');
            }
            let _ = stdin.write_all(joined.as_bytes()).await;
        }
        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("could not run git: {e}"))?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect())
    }

    async fn is_dirty(&self) -> bool {
        git(
            &self.folder,
            &["--no-optional-locks", "status", "--porcelain", "--untracked-files=no"],
            None,
            &self.git_url,
        )
        .await
        .map(|status| !status.trim().is_empty())
        .unwrap_or(true)
    }

    async fn set_credential_helper(&self, exe: &Path) -> Result<(), String> {
        let quoted = exe.to_string_lossy().replace('\'', "'\\''");
        git(
            &self.folder,
            &[
                "config",
                "credential.helper",
                &format!("!'{quoted}' credential"),
            ],
            None,
            &self.git_url,
        )
        .await
        .map(|_| ())
    }

    async fn set_identity(&self, name: &str, email: &str) -> Result<(), String> {
        git(
            &self.folder,
            &["config", "user.name", name],
            None,
            &self.git_url,
        )
        .await?;
        git(
            &self.folder,
            &["config", "user.email", email],
            None,
            &self.git_url,
        )
        .await?;
        Ok(())
    }

    async fn move_to(&self, sha: &str, _items: Option<Vec<TreeItem>>) -> Result<(), String> {
        if !valid_commit(sha) {
            return Err("Invalid commit".into());
        }
        // The editor pulled or committed: bring the commit in and stand on
        // it. Files the two commits differ on are brought into the folder,
        // local changes to untouched files are kept — and if both touched
        // the same file, git refuses rather than silently overwriting
        // either side.
        git(
            &self.folder,
            &["fetch", "--quiet", "origin", sha],
            self.token.as_deref(),
            &self.git_url,
        )
        .await?;
        align(&self.folder, &self.branch, sha, &self.git_url, false).await?;
        let state = current_state(&self.folder, &self.branch, &self.git_url).await;
        *self.last_refs.lock().unwrap() = fingerprint(&state);
        *self.last_head.lock().unwrap() = state.clone();
        self.status.lock().unwrap().1.clear();
        log::info!(
            "{} is now at {} in the working directory",
            self.branch,
            &state.sha[..state.sha.len().min(7)]
        );
        Ok(())
    }

    async fn poll_git(&self) -> Option<HeadState> {
        let state = current_state(&self.folder, &self.branch, &self.git_url).await;
        let mark = fingerprint(&state);
        let mut last = self.last_refs.lock().unwrap();
        if *last == mark {
            return None;
        }
        *last = mark;
        *self.last_head.lock().unwrap() = state.clone();
        // Git may have moved files around; the picture is out of date.
        self.status.lock().unwrap().1.clear();
        Some(state)
    }

    async fn close(&self, _already_unmounted: bool) {
        // Dropping the watcher ends the change feed; everything else is
        // already on disk.
        *self.watcher.lock().unwrap() = None;
        log::info!("stopped watching {}", self.folder.display());
    }
}

#[cfg(test)]
mod portability {
    use super::*;
    #[tokio::test]
    async fn cancellation_is_scoped_and_does_not_move_an_existing_folder() {
        let (tx, rx) = tokio::sync::watch::channel(());
        drop(tx);
        let result = OPEN_CLIENT
            .scope(rx, async {
                git(Path::new("."), &["fetch", "--help"], None, "").await
            })
            .await;
        assert_eq!(result.unwrap_err(), "Project setup cancelled");
        assert!(check_client().is_ok());
    }
    #[tokio::test]
    async fn watcher_reports_new_files_without_refreshing_the_git_index() {
        let root = std::env::temp_dir().join(ferrocode_native::random::hex::<16>().unwrap());
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"], None, "").await.unwrap();
        let tracked = root.join("tracked");
        std::fs::write(&tracked, b"tracked").unwrap();
        git(&root, &["add", "tracked"], None, "").await.unwrap();
        let index = root.join(".git/index");
        let before = std::fs::read(&index).unwrap();
        // Same content but stale stat data, which a normal status can rewrite.
        std::fs::File::options()
            .write(true)
            .open(&tracked)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
            .unwrap();
        std::fs::write(root.join("new.txt"), b"new").unwrap();
        let changes = status_of(&root);
        assert_eq!(changes.get("new.txt"), Some(&false));
        assert_eq!(std::fs::read(index).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checks_case_and_unsupported_windows_names() {
        let tree = "100644 blob x\tSrc/a\0";
        let collision = format!("{tree}100644 blob y\tsrc/b\0");
        assert!(validate_names(&collision, true, false).is_err());
        assert!(validate_names(&collision, false, false).is_ok());
        for path in ["aux.txt", "repo/COM1", "a?b", "a."] {
            assert!(validate_names(&format!("100644 blob x\t{path}\0"), true, true).is_err());
        }
        assert!(validate_names("100755 blob x\tbuild.sh\0", true, true).is_ok());
    }

    #[test]
    fn sync_records_never_overwrite_a_sibling_repository() {
        let root = std::env::temp_dir().join(ferrocode_native::random::hex::<16>().unwrap());
        let folder = root.join("orbity");
        let sibling = root.join("orbity.state");
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("synced.json"), b"{}").unwrap();
        assert_eq!(metadata_dir(&folder, &root).unwrap(), sibling);
        std::fs::create_dir(sibling.join(".git")).unwrap();
        assert_eq!(
            metadata_dir(&folder, &root).unwrap(),
            folder.join(".git/ferrocode")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn file_operations_cannot_follow_nested_symlinks() {
        let root = std::env::temp_dir().join(ferrocode_native::random::hex::<16>().unwrap());
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(std::env::temp_dir(), root.join("escape")).unwrap();
        assert!(safe_path(&root, "escape/file").is_err());
        std::os::unix::fs::symlink(std::env::temp_dir(), root.join(".git")).unwrap();
        assert!(metadata_dir(&root, root.parent().unwrap()).is_err());
        assert!(safe_path(&root, "nested/.GiT/config").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
