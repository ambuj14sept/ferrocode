//! A private, contents-free git repository that file contents are downloaded
//! into on demand.
//!
//! The repository starts with one commit and its folder listings and no file
//! contents at all ("blobless"). Contents are then requested from GitHub by
//! object id, many per request, over git's own protocol, which is not
//! subject to the REST API's hourly request limit.
//!
//! Every git process started here is isolated from the user's own git
//! set-up: `~/.gitconfig`, the system-wide config, personal ignore and
//! attribute files and credential helpers are all switched off.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

/// One line of git's index: a file of the commit, and what the folder
/// reports for it if it is untouched (so git need not read it to know).
#[derive(Debug, Clone)]
pub struct IndexEntry {
    pub path: String,
    pub sha: String,
    /// Git's mode: 0o100644, 0o100755, 0o120000 or 0o160000.
    pub mode: u32,
    /// `(size, modified seconds, file id)` when the folder still shows the
    /// commit's version; `None` when it was changed, so git must look.
    pub untouched: Option<(u64, u32, u64)>,
}

pub struct GitStore {
    dir: PathBuf,
    /// For private repositories: the git setting that sends the token, and
    /// its value (`Authorization: Basic …`). The setting is named after the
    /// repository's own address, so git sends the token nowhere else.
    auth: Option<(String, String)>,
}

/// The scheme and `host[:port]` of an http(s) address; `None` for any other
/// kind of address.
pub fn http_origin(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    (!host.is_empty()).then_some((scheme, host))
}

/// Whether git, about to talk to `protocol://host`, may be given the token
/// that belongs to the repository at `repo_url`: only for that repository's
/// own host, and never over a less protected connection than its own.
pub fn token_is_for(repo_url: &str, protocol: &str, host: &str) -> bool {
    http_origin(repo_url).is_some_and(|(scheme, repo_host)| {
        scheme.eq_ignore_ascii_case(protocol) && repo_host.eq_ignore_ascii_case(host)
    })
}

fn is_loopback(host: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(name, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            name
        } else {
            host
        }
    });
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

/// The commit the folder shows.
#[derive(Debug, Clone)]
pub struct Head {
    pub sha: String,
    /// Commit time, seconds since 1970. Used as every file's timestamp.
    pub time: u32,
}

pub fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Environment variables that cut git off from the user's own set-up.
/// Used for the helper's own git processes and for the terminal, so the
/// `git` the user types there behaves the same on every machine.
pub const ISOLATION: [(&str, &str); 4] = [
    // No ~/.gitconfig and no $XDG_CONFIG_HOME/git/config.
    ("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" }),
    // No /etc/gitconfig (on macOS this is where the keychain credential
    // helper is switched on).
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_ATTR_NOSYSTEM", "1"),
    // Never stop to ask for a password; fail instead.
    ("GIT_TERMINAL_PROMPT", "0"),
];

/// Variables inherited from whoever started the helper that would redirect
/// or reconfigure git.
pub const INHERITED: [&str; 8] = [
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG",
];

/// Applies the isolation every git process of the helper runs under.
pub(crate) fn isolate(command: &mut std::process::Command) {
    // Background Git must not attach a console or steal keyboard focus
    // from the editor. User terminals still launch through the PTY.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    // The companion keeps stdin open for revoke and shutdown. Tokio's
    // output() inherits it by default. Git must never share this pipe.
    // Commands that need input set their own piped stdin after isolation.
    command.stdin(Stdio::null());
    for name in INHERITED {
        command.env_remove(name);
    }
    for (name, value) in ISOLATION {
        command.env(name, value);
    }
}

/// Where git's HEAD is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadState {
    pub sha: String,
    /// `None` when HEAD is not on a branch.
    pub branch: Option<String>,
    /// What this repository last saw the branch at on GitHub.
    pub upstream: Option<String>,
}

/// One file of a commit, as git lists it (no sizes).
#[derive(Debug, Clone)]
pub struct ListedFile {
    pub mode: String,
    pub kind: String,
    pub sha: String,
    pub path: String,
}

fn sha1(bytes: &[u8]) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    Sha1::digest(bytes).into()
}

fn hex_to_bytes(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Serialises git's index (format version 2) for the given entries, which
/// must be sorted by path.
///
/// Each untouched entry carries the size and time the folder reports for
/// that file, so git accepts it as unchanged without reading it. Entries
/// for changed files carry zeros, which makes git look at the file.
pub fn index_bytes(entries: &[IndexEntry]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(12 + entries.len() * 96);
    out.extend_from_slice(b"DIRC");
    out.extend_from_slice(&2u32.to_be_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for entry in entries {
        let sha = hex_to_bytes(&entry.sha)
            .ok_or_else(|| format!("{}: bad object id {}", entry.path, entry.sha))?;
        let (size, mtime, ino) = entry.untouched.unwrap_or((0, 0, 0));
        let fields: [u32; 10] = [
            mtime,      // ctime seconds
            0,          // ctime nanoseconds
            mtime,      // mtime seconds
            0,          // mtime nanoseconds
            0,          // device
            ino as u32, // inode
            entry.mode,
            0,           // uid
            0,           // gid
            size as u32, // size, truncated to 32 bits as git does
        ];
        for field in fields {
            out.extend_from_slice(&field.to_be_bytes());
        }
        out.extend_from_slice(&sha);
        let name = entry.path.as_bytes();
        out.extend_from_slice(&(name.len().min(0xFFF) as u16).to_be_bytes());
        out.extend_from_slice(name);
        // One to eight NULs, so the entry's length is a multiple of eight.
        let padding = 8 - (62 + name.len()) % 8;
        out.extend(std::iter::repeat_n(0u8, padding));
    }
    let checksum = sha1(&out);
    out.extend_from_slice(&checksum);
    Ok(out)
}

/// True for failures of the connection itself, which are worth retrying;
/// false for answers from GitHub such as "not found" or "not allowed".
fn is_transient(error: &str) -> bool {
    [
        "unable to access",
        "SSL",
        "HTTP2",
        "RPC failed",
        "early EOF",
        "timed out",
        "Could not resolve host",
        "unexpected disconnect",
        "The requested URL returned error: 5",
        "The requested URL returned error: 429",
    ]
    .iter()
    .any(|sign| error.contains(sign))
        && !error.contains("returned error: 40")
}

impl GitStore {
    /// Opens the store at `dir`, creating it for `url` if it does not exist.
    pub async fn open(dir: &Path, url: &str, token: Option<&str>) -> Result<Self, String> {
        let auth = match (token, http_origin(url)) {
            (Some(token), Some((scheme, host))) => {
                if scheme.eq_ignore_ascii_case("http") && !is_loopback(host) {
                    log::warn!(
                        "{scheme}://{host} is not an https address: the token is sent to it unprotected"
                    );
                }
                Some((
                    format!("http.{scheme}://{host}/.extraHeader"),
                    format!(
                        "Authorization: Basic {}",
                        base64(format!("x-access-token:{token}").as_bytes())
                    ),
                ))
            }
            // Not fetched over http(s): nothing to send a token to.
            _ => None,
        };
        let store = GitStore {
            dir: dir.to_path_buf(),
            auth,
        };
        if !dir.join("HEAD").exists() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
            store.run(&["init", "--bare", "--quiet", "."], None).await?;
            log::info!("created an empty store at {}", dir.display());
        }
        // Idempotent, and keeps an existing store pointed at the right place.
        for (key, value) in [
            ("remote.origin.url", url),
            // "origin" can supply any object this repository is missing.
            ("remote.origin.promisor", "true"),
            ("remote.origin.partialclonefilter", "blob:none"),
            ("extensions.partialClone", "origin"),
            // The helper decides when to tidy up, not a background git.
            ("gc.auto", "0"),
            ("maintenance.auto", "false"),
            // The folder points here with a `.git` file and is the work tree.
            ("core.bare", "false"),
            ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
            // Trust a file's size and whole-second time to tell whether it
            // changed. The folder guarantees both for untouched files, which
            // is what lets `git status` run without downloading anything.
            ("core.checkStat", "minimal"),
            ("core.trustctime", "false"),
            ("core.fileMode", "true"),
            ("core.symlinks", "true"),
            ("core.ignoreCase", "false"),
            ("core.untrackedCache", "false"),
            ("core.fsmonitor", "false"),
            ("fetch.recurseSubmodules", "false"),
        ] {
            store.run(&["config", key, value], None).await?;
        }
        Ok(store)
    }

    fn command(&self) -> Command {
        let mut command = Command::new("git");
        isolate(command.as_std_mut());
        command.current_dir(&self.dir).env("GIT_DIR", &self.dir);
        if let Some((setting, header)) = &self.auth {
            // Passed through the environment so the token is in neither the
            // command line nor any file.
            command
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", setting)
                .env("GIT_CONFIG_VALUE_0", header);
        }
        command
    }

    /// A git command that works on the mounted folder.
    ///
    /// The folder is served by this very process, so it must not be touched
    /// while starting the command: starting a process in a directory waits
    /// for that directory, which would wait for us. `-C` makes git go there
    /// by itself once it is running.
    fn in_folder(&self, work_tree: &Path) -> Command {
        let mut command = self.command();
        command
            .arg("-C")
            .arg(work_tree)
            .env("GIT_WORK_TREE", work_tree);
        command
    }

    /// Adds file contents to the store, without the network, and returns
    /// their id. Blocks while git runs (a few milliseconds).
    pub fn write_blob_blocking(&self, bytes: &[u8]) -> Result<String, String> {
        use std::io::Write;
        let mut command = std::process::Command::new("git");
        isolate(&mut command);
        let mut child = command
            .current_dir(&self.dir)
            .env("GIT_DIR", &self.dir)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start git hash-object: {e}"))?;
        child
            .stdin
            .take()
            .expect("stdin was piped")
            .write_all(bytes)
            .map_err(|e| e.to_string())?;
        let output = child.wait_with_output().map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err("git hash-object failed".to_string());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Runs git and returns its stdout. `stdin` is fed to it if given.
    async fn run(&self, args: &[&str], stdin: Option<String>) -> Result<String, String> {
        let started = Instant::now();
        let mut command = self.command();
        command
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|e| format!("could not start git (is it installed?): {e}"))?;
        if let Some(input) = stdin {
            let mut pipe = child.stdin.take().expect("stdin was piped");
            tokio::spawn(async move {
                let _ = pipe.write_all(input.as_bytes()).await;
                let _ = pipe.shutdown().await;
            });
        }
        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("git did not finish: {e}"))?;
        let shown = args.iter().take(4).copied().collect::<Vec<_>>().join(" ");
        log::debug!(
            "git {shown}{} → {} in {:.0}ms",
            if args.len() > 4 { " …" } else { "" },
            output
                .status
                .code()
                .map_or("killed".to_string(), |c| c.to_string()),
            started.elapsed().as_secs_f64() * 1000.0
        );
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("git {shown} failed: {}", stderr.trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The branch GitHub treats as the repository's default.
    pub async fn default_branch(&self) -> Result<String, String> {
        let out = self
            .run(&["ls-remote", "--symref", "origin", "HEAD"], None)
            .await?;
        out.lines()
            .find_map(|line| {
                line.strip_prefix("ref: refs/heads/")
                    .and_then(|rest| rest.split_whitespace().next())
            })
            .map(str::to_string)
            .ok_or_else(|| "GitHub did not say which branch is the default".to_string())
    }

    /// Downloads the newest commit of `branch` and its folder listings (no
    /// file contents).
    pub async fn fetch_head(&self, branch: &str) -> Result<Head, String> {
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        self.run(
            &[
                "fetch",
                "--quiet",
                "--depth=1",
                "--filter=blob:none",
                "--no-tags",
                "origin",
                &refspec,
            ],
            None,
        )
        .await?;
        let reference = format!("refs/remotes/origin/{branch}");
        let out = self
            .run(&["log", "-1", "--format=%H %ct", &reference, "--"], None)
            .await?;
        let mut parts = out.split_whitespace();
        let sha = parts.next().unwrap_or_default().to_string();
        let time = parts.next().and_then(|t| t.parse().ok()).unwrap_or(0);
        if sha.len() != 40 {
            return Err(format!("could not read the head of {branch}"));
        }
        Ok(Head { sha, time })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Downloads one specific commit and its folder listings (no file
    /// contents). Returns its commit time.
    pub async fn fetch_commit(&self, sha: &str) -> Result<u32, String> {
        if self
            .run(&["cat-file", "-e", &format!("{sha}^{{commit}}")], None)
            .await
            .is_err()
        {
            self.run(
                &[
                    "fetch",
                    "--quiet",
                    "--depth=1",
                    "--filter=blob:none",
                    "--no-tags",
                    "origin",
                    sha,
                ],
                None,
            )
            .await?;
        }
        let out = self
            .run(&["log", "-1", "--format=%ct", sha, "--"], None)
            .await?;
        out.trim()
            .parse()
            .map_err(|_| format!("could not read the time of commit {sha}"))
    }

    /// Puts HEAD on `branch` at `sha`, and records that GitHub has the
    /// branch at `sha` too. Does not touch the index or any file.
    pub async fn set_head(&self, branch: &str, sha: &str) -> Result<(), String> {
        let local = format!("refs/heads/{branch}");
        let remote = format!("refs/remotes/origin/{branch}");
        self.run(&["update-ref", &local, sha], None).await?;
        self.run(&["update-ref", &remote, sha], None).await?;
        self.run(&["symbolic-ref", "HEAD", &local], None).await?;
        self.run(
            &["config", &format!("branch.{branch}.remote"), "origin"],
            None,
        )
        .await?;
        self.run(&["config", &format!("branch.{branch}.merge"), &local], None)
            .await?;
        Ok(())
    }

    /// Name and e-mail recorded on commits made in the folder.
    pub async fn set_identity(&self, name: &str, email: &str) -> Result<(), String> {
        self.run(&["config", "user.name", name], None).await?;
        self.run(&["config", "user.email", email], None).await?;
        Ok(())
    }

    /// Replaces git's index with one describing `entries`.
    pub fn write_index(&self, entries: &[IndexEntry]) -> Result<(), String> {
        let bytes = index_bytes(entries)?;
        let temporary = self.dir.join("index.ferrocode");
        std::fs::write(&temporary, bytes)
            .and_then(|()| std::fs::rename(&temporary, self.dir.join("index")))
            .map_err(|e| format!("could not write git's index: {e}"))
    }

    pub async fn head_state(&self) -> Result<HeadState, String> {
        let sha = self
            .run(&["rev-parse", "HEAD"], None)
            .await?
            .trim()
            .to_string();
        let branch = self
            .run(&["symbolic-ref", "--quiet", "--short", "HEAD"], None)
            .await
            .ok()
            .map(|out| out.trim().to_string())
            .filter(|name| !name.is_empty());
        let upstream = match &branch {
            Some(branch) => self
                .run(
                    &[
                        "rev-parse",
                        "--quiet",
                        "--verify",
                        &format!("refs/remotes/origin/{branch}"),
                    ],
                    None,
                )
                .await
                .ok()
                .map(|out| out.trim().to_string())
                .filter(|sha| sha.len() == 40),
            None => None,
        };
        Ok(HeadState {
            sha,
            branch,
            upstream,
        })
    }

    /// Something that changes whenever HEAD, the current branch or what is
    /// known of GitHub's branches changes. Cheap enough to call every second.
    pub fn refs_fingerprint(&self) -> String {
        fn stamp(path: &Path) -> String {
            match std::fs::metadata(path) {
                Ok(meta) => format!(
                    "{}:{:?}",
                    meta.len(),
                    meta.modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                ),
                Err(_) => "-".to_string(),
            }
        }
        fn walk(dir: &Path, out: &mut String) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push_str(&format!("{}={};", path.display(), stamp(&path)));
                }
            }
        }
        let mut out = format!(
            "HEAD={};packed={};",
            std::fs::read_to_string(self.dir.join("HEAD"))
                .unwrap_or_default()
                .trim(),
            stamp(&self.dir.join("packed-refs"))
        );
        walk(&self.dir.join("refs/heads"), &mut out);
        walk(&self.dir.join("refs/remotes"), &mut out);
        out
    }

    /// Every file of `commit`.
    pub async fn list_files(&self, commit: &str) -> Result<Vec<ListedFile>, String> {
        let out = self.run(&["ls-tree", "-r", "-z", commit], None).await?;
        Ok(out
            .split('\0')
            .filter_map(|line| {
                let (meta, path) = line.split_once('\t')?;
                let mut parts = meta.split(' ');
                Some(ListedFile {
                    mode: parts.next()?.to_string(),
                    kind: parts.next()?.to_string(),
                    sha: parts.next()?.to_string(),
                    path: path.to_string(),
                })
            })
            .collect())
    }

    /// Sizes of the given objects, for those that are in the store.
    pub async fn local_sizes(&self, shas: &[String]) -> Result<HashMap<String, u64>, String> {
        if shas.is_empty() {
            return Ok(HashMap::new());
        }
        let mut input = shas.join("\n");
        input.push('\n');
        let mut command = self.command();
        command
            .args(["cat-file", "--batch-check"])
            .env("GIT_NO_LAZY_FETCH", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|e| format!("could not start git cat-file: {e}"))?;
        let mut pipe = child.stdin.take().expect("stdin was piped");
        tokio::spawn(async move {
            let _ = pipe.write_all(input.as_bytes()).await;
            let _ = pipe.shutdown().await;
        });
        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("git cat-file did not finish: {e}"))?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let (sha, kind, size) = (parts.next()?, parts.next()?, parts.next()?);
                (kind == "blob").then(|| Some((sha.to_string(), size.parse().ok()?)))?
            })
            .collect())
    }

    /// How many commits the local `branch` has that GitHub was never given,
    /// if the branch is about to be moved away from them to `new_head`.
    pub async fn unpushed(&self, branch: &str, new_head: &str) -> u32 {
        let local = format!("refs/heads/{branch}");
        let remote = format!("refs/remotes/origin/{branch}");
        let Ok(current) = self
            .run(&["rev-parse", "--verify", "--quiet", &local], None)
            .await
        else {
            return 0;
        };
        if current.trim() == new_head {
            return 0;
        }
        self.run(
            &["rev-list", "--count", &format!("{remote}..{local}"), "--"],
            None,
        )
        .await
        .ok()
        .and_then(|out| out.trim().parse().ok())
        .unwrap_or(0)
    }

    /// True if files git tracks differ from the commit in the folder at
    /// `work_tree`.
    pub async fn is_dirty(&self, work_tree: &Path) -> bool {
        let mut command = self.in_folder(work_tree);
        command
            .args(["--no-optional-locks", "status", "--porcelain", "--untracked-files=no"])
            .stdin(Stdio::null());
        match command.output().await {
            Ok(output) => !output.stdout.is_empty(),
            Err(_) => false,
        }
    }

    /// Makes git in the folder ask the running helper (`exe`) for the
    /// GitHub token when a server wants a password, instead of the system
    /// keychain or a prompt.
    pub async fn set_credential_helper(&self, exe: &Path) -> Result<(), String> {
        let quoted = exe.to_string_lossy().replace('\'', "'\\''");
        self.run(
            &[
                "config",
                "credential.helper",
                &format!("!'{quoted}' credential"),
            ],
            None,
        )
        .await
        .map(|_| ())
    }

    /// Which of `paths` (relative to the folder at `work_tree`) git ignores.
    pub async fn ignored(
        &self,
        work_tree: &Path,
        paths: &[String],
    ) -> Result<HashSet<String>, String> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let mut command = self.in_folder(work_tree);
        command
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|e| format!("could not start git check-ignore: {e}"))?;
        let mut input = paths.join("\0");
        input.push('\0');
        let mut pipe = child.stdin.take().expect("stdin was piped");
        tokio::spawn(async move {
            let _ = pipe.write_all(input.as_bytes()).await;
            let _ = pipe.shutdown().await;
        });
        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("git check-ignore did not finish: {e}"))?;
        // 0: some are ignored; 1: none are; anything else is a failure.
        match output.status.code() {
            Some(0) | Some(1) => Ok(String::from_utf8_lossy(&output.stdout)
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_string)
                .collect()),
            _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
        }
    }

    /// Ids of every file content already downloaded.
    pub async fn local_blobs(&self) -> Result<HashSet<String>, String> {
        let out = self
            .run(
                &[
                    "cat-file",
                    "--batch-all-objects",
                    "--unordered",
                    "--batch-check=%(objecttype) %(objectname)",
                ],
                None,
            )
            .await?;
        Ok(out
            .lines()
            .filter_map(|line| line.strip_prefix("blob "))
            .map(str::to_string)
            .collect())
    }

    /// Downloads the given file contents in a single request, retrying
    /// when the connection to GitHub fails.
    pub async fn fetch_blobs(&self, shas: &[String]) -> Result<(), String> {
        const PAUSES_MS: [u64; 2] = [400, 1500];
        let mut attempt = 0;
        loop {
            match self.fetch_blobs_once(shas).await {
                Ok(()) => return Ok(()),
                Err(error) if attempt < PAUSES_MS.len() && is_transient(&error) => {
                    log::warn!(
                        "download of {} file(s) failed (attempt {} of {}), retrying: {error}",
                        shas.len(),
                        attempt + 1,
                        PAUSES_MS.len() + 1
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(PAUSES_MS[attempt])).await;
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn fetch_blobs_once(&self, shas: &[String]) -> Result<(), String> {
        let mut wants = shas.join("\n");
        wants.push('\n');
        self.run(
            &[
                "-c",
                "fetch.negotiationAlgorithm=noop",
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--recurse-submodules=no",
                "--filter=blob:none",
                "--stdin",
                "origin",
            ],
            Some(wants),
        )
        .await
        .map(|_| ())
    }

    /// Bytes the store occupies on disk.
    pub async fn disk_bytes(&self) -> u64 {
        fn walk(dir: &Path) -> u64 {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return 0;
            };
            entries
                .flatten()
                .map(|entry| match entry.metadata() {
                    Ok(meta) if meta.is_dir() => walk(&entry.path()),
                    Ok(meta) => meta.len(),
                    Err(_) => 0,
                })
                .sum()
        }
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || walk(&dir))
            .await
            .unwrap_or(0)
    }

    pub fn reader(&self) -> BlobReader {
        BlobReader {
            process: Mutex::new(None),
            command: {
                let mut command = self.command();
                command
                    .args(["cat-file", "--batch"])
                    // A missing object must be reported, never quietly
                    // downloaded one at a time behind the helper's back.
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                Mutex::new(command)
            },
        }
    }
}

struct ReaderProcess {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// Reads downloaded file contents out of the store through one long-lived
/// `git cat-file --batch` process.
pub struct BlobReader {
    process: Mutex<Option<ReaderProcess>>,
    command: Mutex<Command>,
}

impl BlobReader {
    async fn start(&self) -> Result<ReaderProcess, String> {
        let mut child = self
            .command
            .lock()
            .await
            .spawn()
            .map_err(|e| format!("could not start git cat-file: {e}"))?;
        Ok(ReaderProcess {
            stdin: child.stdin.take().expect("stdin was piped"),
            stdout: BufReader::new(child.stdout.take().expect("stdout was piped")),
            _child: child,
        })
    }

    async fn read_once(process: &mut ReaderProcess, sha: &str) -> Result<Option<Vec<u8>>, String> {
        let io = |e: std::io::Error| format!("git cat-file stopped responding: {e}");
        process
            .stdin
            .write_all(format!("{sha}\n").as_bytes())
            .await
            .map_err(io)?;
        process.stdin.flush().await.map_err(io)?;
        let mut header = String::new();
        if process.stdout.read_line(&mut header).await.map_err(io)? == 0 {
            return Err("git cat-file exited".to_string());
        }
        let mut parts = header.split_whitespace();
        let (_, kind, size) = (parts.next(), parts.next(), parts.next());
        if kind == Some("missing") {
            return Ok(None);
        }
        let size: usize = size
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("unexpected answer from git cat-file: {}", header.trim()))?;
        let mut content = vec![0u8; size + 1]; // contents, then a newline
        process.stdout.read_exact(&mut content).await.map_err(io)?;
        content.truncate(size);
        Ok(Some(content))
    }

    /// The contents of an object that has already been downloaded.
    pub async fn read(&self, sha: &str) -> Result<Vec<u8>, String> {
        let mut guard = self.process.lock().await;
        // Two attempts: a process started before a download may need to be
        // restarted to see the new objects, and a dead one is replaced.
        for attempt in 0..2 {
            if guard.is_none() {
                *guard = Some(self.start().await?);
            }
            match Self::read_once(guard.as_mut().expect("just started"), sha).await {
                Ok(Some(content)) => return Ok(content),
                Ok(None) if attempt == 0 => {
                    log::debug!(
                        "{} not visible to the running cat-file; restarting it",
                        &sha[..7]
                    );
                    *guard = None;
                }
                Ok(None) => return Err(format!("object {sha} is not in the store")),
                Err(error) if attempt == 0 => {
                    log::warn!("{error}; restarting it");
                    *guard = None;
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("the loop returns on its second pass")
    }
}

#[cfg(test)]
mod tests {
    use super::{base64, http_origin, index_bytes, is_loopback, sha1, token_is_for, IndexEntry};

    #[tokio::test]
    async fn background_git_does_not_read_the_helpers_control_stream() {
        // Supply a readable stream in place of the desktop companion's pipe.
        // stripspace copies nonempty input, so any inherited bytes are visible.
        let control =
            std::fs::File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
        let mut command = super::Command::new("git");
        command.stdin(control);
        super::isolate(command.as_std_mut());
        let output = command.arg("stripspace").output().await.unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty(), "Git consumed helper input");
    }

    #[test]
    fn index_has_git_layout() {
        let entries = [
            IndexEntry {
                path: "a.txt".into(),
                sha: "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391".into(),
                mode: 0o100644,
                untouched: Some((7, 1_700_000_000, 42)),
            },
            IndexEntry {
                path: "dir/tool".into(),
                sha: "0123456789abcdef0123456789abcdef01234567".into(),
                mode: 0o100755,
                untouched: None,
            },
        ];
        let bytes = index_bytes(&entries).unwrap();
        assert_eq!(&bytes[..4], b"DIRC");
        assert_eq!(bytes[4..8], 2u32.to_be_bytes());
        assert_eq!(bytes[8..12], 2u32.to_be_bytes());
        // First entry: 62 fixed bytes + 5 of name, padded to 72.
        let first = &bytes[12..12 + 72];
        assert_eq!(
            first[8..12],
            1_700_000_000u32.to_be_bytes(),
            "mtime seconds"
        );
        assert_eq!(first[20..24], 42u32.to_be_bytes(), "inode");
        assert_eq!(first[24..28], 0o100644u32.to_be_bytes(), "mode");
        assert_eq!(first[36..40], 7u32.to_be_bytes(), "size");
        assert_eq!(first[40], 0xe6);
        assert_eq!(first[60..62], 5u16.to_be_bytes(), "name length");
        assert_eq!(&first[62..67], b"a.txt");
        assert!(first[67..].iter().all(|byte| *byte == 0));
        // Second entry: 62 + 8 of name, padded to 72; all stat fields zero.
        let second = &bytes[84..84 + 72];
        assert!(second[..24].iter().all(|byte| *byte == 0));
        assert_eq!(second[24..28], 0o100755u32.to_be_bytes());
        assert_eq!(&second[62..70], b"dir/tool");
        // Trailer: SHA-1 of everything before it.
        assert_eq!(bytes.len(), 12 + 72 + 72 + 20);
        assert_eq!(bytes[156..], sha1(&bytes[..156]));
        assert!(index_bytes(&[IndexEntry {
            path: "x".into(),
            sha: "zz".into(),
            mode: 0o100644,
            untouched: None
        }])
        .is_err());
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"x-access-token:abc"), "eC1hY2Nlc3MtdG9rZW46YWJj");
    }

    #[test]
    fn the_token_goes_only_to_the_repository_s_own_address() {
        let repo = "https://github.com/owner/repo.git";
        assert_eq!(http_origin(repo), Some(("https", "github.com")));
        assert!(token_is_for(repo, "https", "github.com"));
        assert!(token_is_for(repo, "https", "GitHub.com"));
        // Another host, including one that merely starts or ends the same.
        assert!(!token_is_for(repo, "https", "github.com.evil.example"));
        assert!(!token_is_for(repo, "https", "evil.example"));
        assert!(!token_is_for(repo, "https", "api.github.com"));
        assert!(!token_is_for(repo, "https", "github.com:8443"));
        assert!(!token_is_for(repo, "https", ""));
        // The same host over a connection anyone on the network can read.
        assert!(!token_is_for(repo, "http", "github.com"));

        // A port is part of the address, and a name in front of it is not.
        let local = "http://someone@127.0.0.1:8091/demo/site.git";
        assert_eq!(http_origin(local), Some(("http", "127.0.0.1:8091")));
        assert!(token_is_for(local, "http", "127.0.0.1:8091"));
        assert!(!token_is_for(local, "http", "127.0.0.1:9000"));
        assert!(!token_is_for(local, "http", "localhost:8091"));

        // Addresses that are not fetched over http(s) get no token at all.
        assert_eq!(http_origin("file:///tmp/repo.git"), None);
        assert!(!token_is_for("file:///tmp/repo.git", "file", ""));
        assert_eq!(http_origin("github.com/owner/repo"), None);
        assert_eq!(http_origin("https:///nowhere"), None);

        assert!(
            is_loopback("127.0.0.1:8091") && is_loopback("localhost") && is_loopback("[::1]:80")
        );
        assert!(!is_loopback("github.com") && !is_loopback("127.0.0.1.evil.example"));
    }
}
