//! End-to-end test of `ferrocoded serve`: the real program is started and
//! driven over its WebSocket the way the editor drives it, against a local
//! git repository standing in for GitHub. Needs `git`; mounts a folder, so
//! it only runs on macOS, where that needs no special rights.
#![cfg(target_os = "macos")]

mod common;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ferrocode_core::protocol::{
    Artifact, ClientMsg, FileChange, Identity, ServerMsg, TermTarget, TreeFile, PROTOCOL_VERSION,
};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const MAIN_RS: &str = "fn main() {\n    println!(\"hello\");\n}\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Someone Else",
            "-c",
            "user.email=else@example.com",
        ])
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

/// The commit's files the way the editor sends them.
fn tree(origin: &Path, head: &str) -> Vec<TreeFile> {
    git(origin, &["ls-tree", "-r", "-l", head])
        .lines()
        .map(|line| {
            let (meta, path) = line.split_once('\t').unwrap();
            let fields: Vec<&str> = meta.split_whitespace().collect();
            TreeFile {
                path: path.to_string(),
                mode: fields[0].to_string(),
                sha: fields[2].to_string(),
                size: fields[3].parse().ok(),
            }
        })
        .collect()
}

struct Helper {
    child: Child,
    root: PathBuf,
    port: u16,
    approvals: common::Approvals,
}

impl Drop for Helper {
    fn drop(&mut self) {
        // SIGTERM, so it unmounts on the way out.
        let _ = Command::new("kill")
            .arg(self.child.id().to_string())
            .status();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        // The sessions unmount on SIGTERM; this is only the fallback for a
        // test that panicked first. Force, because a shell may still be
        // sitting in the folder. (Reading the mounted folders to find out
        // what is there could hang, so the paths are named, not walked.)
        for folder in ["mnt/demo/site", "mnt/someone/other", "mnt/demo/other"] {
            let _ = Command::new("/usr/sbin/diskutil")
                .args(["unmount", "force"])
                .arg(self.root.join(folder))
                .output();
        }
        if std::thread::panicking() {
            if let Ok(log) = std::fs::read_to_string(self.root.join("helper.log")) {
                eprintln!("---- helper log ----\n{log}");
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn start() -> Helper {
    start_with(&[]).await
}

/// Starts the helper with extra arguments (such as a short idle time).
async fn start_with(extra: &[&str]) -> Helper {
    // One directory per test: they run in parallel in one process.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let run = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "ferrocode-serve-test-{}-{run}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let origin = root.join("origin");
    std::fs::create_dir_all(origin.join("src")).unwrap();
    std::fs::write(origin.join("Cargo.toml"), b"[package]\nname = \"demo\"\n").unwrap();
    std::fs::write(origin.join("src/main.rs"), MAIN_RS).unwrap();
    std::fs::write(origin.join("README.md"), b"# Demo\n").unwrap();
    std::fs::write(origin.join(".gitignore"), b"/build/\n").unwrap();
    git(&origin, &["init", "--quiet", "--initial-branch=main"]);
    git(&origin, &["config", "uploadpack.allowFilter", "true"]);
    git(
        &origin,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    git(&origin, &["config", "receive.denyCurrentBranch", "ignore"]);
    git(&origin, &["add", "-A"]);
    git(&origin, &["commit", "--quiet", "-m", "first"]);

    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log = std::fs::File::create(root.join("helper.log")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrocoded"))
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--log-level",
            "debug",
            "--read-ahead-mb",
            "0",
        ])
        .arg("--data-dir").arg(root.join("data"))
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .arg("--mount-root")
        .arg(root.join("mnt"))
        .args(extra)
        // A plain shell, whatever the person running the tests uses.
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log)
        .spawn()
        .expect("the helper starts");
    let approvals=common::Approvals::new(child.stdout.take().unwrap());
    let helper=Helper{child,root,port,approvals};
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
        {
            return helper;
        }
        assert!(
            Instant::now() < deadline,
            "the helper did not start listening"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// One editor connected to the helper: what it was sent and what its
/// terminal shows.
struct Editor {
    socket: Socket,
    /// Everything its terminal was sent.
    screen: String,
    /// Its own number for the terminal it shows.
    term: u32,
    /// Messages that arrived while waiting for something else.
    inbox: Vec<ServerMsg>,
}

/// The end of `text`, about `bytes` long.
fn tail(text: &str, bytes: usize) -> &str {
    let mut at = text.len().saturating_sub(bytes);
    while !text.is_char_boundary(at) {
        at += 1;
    }
    &text[at..]
}

impl Editor {
    /// Connects the way the editor's page does and waits to be greeted.
    async fn connect(helper: &Helper) -> Editor {
        let ticket=helper.approvals.ticket(helper.port,"ws").await;
        let request=common::request(helper.port,&ticket);
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("the editor's page may connect");
        let mut editor = Editor {
            socket,
            screen: String::new(),
            term: 1,
            inbox: Vec::new(),
        };
        editor
            .wait_for("the welcome", |message, _| {
                matches!(
                    message,
                    ServerMsg::Welcome {
                        protocol: PROTOCOL_VERSION,
                        ..
                    }
                )
                .then_some(())
            })
            .await;
        editor
    }

    async fn send(&mut self, message: ClientMsg) {
        let json = serde_json::to_string(&message).unwrap();
        self.socket.send(Message::Text(json.into())).await.unwrap();
    }

    /// Finds the first message, already received or yet to come, that
    /// satisfies `wanted`. Terminal output is collected into the screen
    /// along the way; messages that do not match are kept for later waits.
    async fn wait_for<T>(
        &mut self,
        what: &str,
        mut wanted: impl FnMut(&ServerMsg, &str) -> Option<T>,
    ) -> T {
        let earlier = self
            .inbox
            .iter()
            .enumerate()
            .find_map(|(at, message)| Some((at, wanted(message, &self.screen)?)));
        if let Some((at, value)) = earlier {
            self.inbox.remove(at);
            return value;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let frame = tokio::time::timeout_at(deadline, self.socket.next())
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "timed out waiting for {what}; terminal so far:\n{}",
                        tail(&self.screen, 4000)
                    )
                })
                .expect("the connection stays open")
                .expect("a readable frame");
            let Message::Text(text) = frame else { continue };
            let message: ServerMsg = serde_json::from_str(&text).expect("a known message");
            if let ServerMsg::TermOutput { data, .. } = &message {
                self.screen
                    .push_str(&String::from_utf8_lossy(&unbase64(data)));
            }
            // A refusal can itself be the expected response. Fail immediately
            // on every error the current assertion did not explicitly match.
            if let Some(found) = wanted(&message, &self.screen) {
                return found;
            }
            if let ServerMsg::Failed { what: failed, error } = &message {
                panic!("the helper reported a failure while {failed}: {error}");
            }
            if !matches!(
                message,
                ServerMsg::TermOutput { .. } | ServerMsg::Log { .. }
            ) {
                self.inbox.push(message);
            }
        }
    }

    // Read exactly the next snapshot, including an empty one. The helper
    // sends one on attachment, on a change and in reply to ArtifactsList.
    async fn builds(&mut self, what: &str) -> Vec<Artifact> {
        self.wait_for(what, |message, _| match message {
            ServerMsg::Artifacts { items } => Some(items.clone()),
            _ => None,
        })
        .await
    }

    /// Opens the repository the way the editor does and returns the folder
    /// and the commit the helper says it shows.
    async fn open(
        &mut self,
        origin: &Path,
        head: &str,
        changes: Vec<FileChange>,
    ) -> (String, String) {
        self.open_repo("demo", "site", "main", origin, head, changes, false)
            .await
    }

    /// Opens any repository the way the editor does; `force` switches a
    /// folder that is already mounted on another branch of the same
    /// repository (what `BranchInUse` asks about).
    async fn open_repo(
        &mut self,
        owner: &str,
        repo: &str,
        branch: &str,
        origin: &Path,
        head: &str,
        changes: Vec<FileChange>,
        force: bool,
    ) -> (String, String) {
        self.send_open(owner, repo, branch, origin, head, changes, force)
            .await;
        let opened = self
            .wait_for("the folder", |message, _| match message {
                ServerMsg::Opened {
                    folder, head_sha, ..
                } => Some((folder.clone(), head_sha.clone())),
                _ => None,
            })
            .await;
        // An open always delivers the repository's initial Git state. Check
        // and consume it before asserting that other repositories stay quiet.
        let initial = self
            .wait_for("initial Git state", |message, _| match message {
                ServerMsg::GitHead { sha, .. } => Some(sha.clone()),
                _ => None,
            })
            .await;
        assert_eq!(initial, opened.1);
        opened
    }

    /// Sends an open without waiting for what comes of it.
    async fn send_open(
        &mut self,
        owner: &str,
        repo: &str,
        branch: &str,
        origin: &Path,
        head: &str,
        changes: Vec<FileChange>,
        force: bool,
    ) {
        self.send(ClientMsg::Open {
            owner: owner.into(),
            repo: repo.into(),
            branch: branch.into(),
            head_sha: head.to_string(),
            git_url: format!("file://{}", origin.display()),
            api_base: "http://127.0.0.1:1".into(),
            github_token: None,
            identity: Some(Identity {
                name: "Editor User".into(),
                email: "editor@example.com".into(),
            }),
            tree: tree(origin, head),
            changes,
            force,
        })
        .await;
    }

    /// Shows the folder's terminal as this editor's terminal `id`.
    async fn open_terminal(&mut self, id: u32) {
        self.show(id, TermTarget::First).await;
    }

    async fn show(&mut self, id: u32, target: TermTarget) {
        self.term = id;
        self.send(ClientMsg::TermOpen {
            id,
            target,
            cols: 200,
            rows: 50,
        })
        .await;
    }

    async fn type_in(&mut self, text: &str) {
        self.send(ClientMsg::TermInput {
            id: self.term,
            data: text.to_string(),
        })
        .await;
    }

    /// Types a command and waits until the shell reports it finished.
    async fn run(&mut self, command: &str) -> String {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let start = self.screen.len();
        // Split so the marker is not found in the echo of the typed command.
        self.type_in(&format!("{command}; echo \"done-{n}\"\":$?\"\n"))
            .await;
        let marker = format!("done-{n}:");
        self.wait_for(command, |_, screen| {
            screen[start..]
                .contains(&marker)
                .then(|| screen[start..].to_string())
        })
        .await
    }

    async fn shell_ended(&mut self, id: u32) {
        self.wait_for("the shell to end", |message, _| {
            matches!(message, ServerMsg::TermExit { id: ended, .. } if *ended == id).then_some(())
        })
        .await;
    }

    /// Everything besides logs, terminal output and pongs that arrives
    /// within `how_long` — for checking that an editor was sent nothing.
    async fn quiet_for(&mut self, how_long: Duration) -> Vec<ServerMsg> {
        let deadline = tokio::time::Instant::now() + how_long;
        let mut heard = Vec::new();
        loop {
            let Ok(frame) = tokio::time::timeout_at(deadline, self.socket.next()).await else {
                return heard;
            };
            let Some(Ok(Message::Text(text))) = frame else { continue };
            let Ok(message) = serde_json::from_str::<ServerMsg>(&text) else { continue };
            if matches!(
                message,
                ServerMsg::Log { .. } | ServerMsg::TermOutput { .. } | ServerMsg::Pong
            ) {
                continue;
            }
            heard.push(message);
        }
    }
}

fn unbase64(text: &str) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let mut out = Vec::new();
    for chunk in text.as_bytes().chunks(4) {
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        let n = chunk.iter().fold(0u32, |n, &c| {
            (n << 6) | u32::from(if c == b'=' { 0 } else { value(c) })
        });
        out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
    }
    out
}

#[tokio::test]
async fn the_editor_drives_a_folder_a_terminal_git_and_builds() {
    let helper = start().await;
    let origin = helper.root.join("origin");
    let folder = helper.root.join("mnt/demo/site");
    let url = format!("ws://127.0.0.1:{}/ws", helper.port);

    // ---- who may connect ----------------------------------------------------------
    let refused = tokio_tungstenite::connect_async(format!("{url}?token=wrong")).await;
    assert!(refused.is_err(), "a wrong secret must be refused");
    let ticket=helper.approvals.ticket(helper.port,"ws").await;
    let mut request=common::request(helper.port,&ticket);
    request
        .headers_mut()
        .insert("Origin", "https://evil.example".parse().unwrap());
    assert!(
        tokio_tungstenite::connect_async(request).await.is_err(),
        "another website must be refused even with the secret"
    );
    let mut editor = Editor::connect(&helper).await;

    // ---- open, with one change the editor already has ---------------------------------
    let first = git(&origin, &["rev-parse", "HEAD"]).trim().to_string();
    let edited_main = "fn main() {\n    println!(\"edited in the editor\");\n}\n";
    let opened = editor
        .open(
            &origin,
            &first,
            vec![FileChange {
                path: "src/main.rs".into(),
                content: Some(edited_main.into()),
            }],
        )
        .await;
    assert_eq!(
        PathBuf::from(&opened.0).canonicalize().unwrap(),
        folder.canonicalize().unwrap()
    );
    assert_eq!(opened.1, first);
    assert!(editor.builds("initial builds").await.is_empty());

    // ---- editor → folder ----------------------------------------------------------------
    editor
        .send(ClientMsg::Edit {
            path: "notes/todo.txt".into(),
            content: Some("from the editor\n".into()),
        })
        .await;
    editor.send(ClientMsg::Ping).await;
    editor
        .wait_for("pong", |message, _| {
            matches!(message, ServerMsg::Pong).then_some(())
        })
        .await;
    assert_eq!(
        std::fs::read_to_string(folder.join("src/main.rs")).unwrap(),
        edited_main
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("notes/todo.txt")).unwrap(),
        "from the editor\n"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("README.md")).unwrap(),
        "# Demo\n"
    );

    // ---- a terminal -----------------------------------------------------------------------
    editor.open_terminal(1).await;
    let out = editor.run("pwd").await;
    assert!(
        out.lines().any(|line| line.trim() == opened.0),
        "the shell starts in the folder: {out}"
    );
    let out = editor
        .run("git status --porcelain --untracked-files=all | sort")
        .await;
    assert!(out.contains(" M src/main.rs"), "{out}");
    assert!(out.contains("?? notes/todo.txt"), "{out}");
    assert!(!out.contains("README"), "{out}");
    // Git in the terminal sees none of the user's own settings.
    let out = editor
        .run("echo \"global=[$(git config --global --list)]\"")
        .await;
    assert!(out.contains("global=[]"), "{out}");
    let out = editor.run("git config user.name").await;
    assert!(out.contains("Editor User"), "{out}");

    // ---- folder → editor --------------------------------------------------------------------
    editor.run("printf 'made by a command\\n' > made.txt").await;
    let content = editor
        .wait_for("the new file", |message, _| match message {
            ServerMsg::Changed { path, content } if path == "made.txt" => Some(content.clone()),
            _ => None,
        })
        .await;
    assert_eq!(content.as_deref(), Some("made by a command\n"));
    // Ignored output and binary files stay in the folder only.
    editor
        .run("mkdir -p build && echo junk > build/out.o && printf '\\377\\376\\000' > blob.bin && rm README.md")
        .await;
    let removed = editor
        .wait_for("the removal", |message, _| match message {
            ServerMsg::Changed { path, content } => Some((path.clone(), content.clone())),
            _ => None,
        })
        .await;
    assert_eq!(
        removed,
        ("README.md".to_string(), None),
        "nothing else was announced first"
    );

    // ---- commit and push from the terminal ------------------------------------------------------
    let out = editor
        .run("git add -A && git commit --quiet -m 'from the terminal' && git push --quiet origin main")
        .await;
    assert!(out.contains(":0"), "commit and push succeed: {out}");
    let pushed = editor
        .wait_for("the push to be noticed", |message, _| match message {
            ServerMsg::GitHead {
                sha,
                branch,
                upstream,
            } if upstream.as_deref() == Some(sha.as_str()) && *sha != first => {
                Some((sha.clone(), branch.clone()))
            }
            _ => None,
        })
        .await;
    assert_eq!(pushed.1.as_deref(), Some("main"));
    assert_eq!(
        git(&origin, &["log", "-1", "--format=%H %an <%ae> %s", "main"]).trim(),
        format!(
            "{} Editor User <editor@example.com> from the terminal",
            pushed.0
        )
    );
    assert_eq!(git(&origin, &["show", "main:src/main.rs"]), edited_main);
    assert_eq!(
        git(&origin, &["show", "main:made.txt"]),
        "made by a command\n"
    );
    assert!(!git(&origin, &["ls-tree", "-r", "--name-only", "main"]).contains("build/"));

    // ---- someone else pushes; the editor pulls and tells the helper ---------------------------------
    git(&origin, &["reset", "--quiet", "--hard", "main"]);
    std::fs::write(origin.join("made.txt"), "changed by someone else\n").unwrap();
    git(&origin, &["commit", "--quiet", "-am", "third"]);
    let third = git(&origin, &["rev-parse", "HEAD"]).trim().to_string();
    editor
        .send(ClientMsg::Head {
            sha: third.clone(),
            tree: tree(&origin, &third),
        })
        .await;
    let out = editor
        .run("sleep 1.2; cat made.txt; git rev-parse HEAD; git status --porcelain")
        .await;
    assert!(out.contains("changed by someone else"), "{out}");
    assert!(out.contains(&third), "{out}");
    assert!(
        !out.contains(" M "),
        "the folder is clean at the new commit: {out}"
    );

    // ---- keep a build ------------------------------------------------------------------------------
    let out = editor
        .run("printf '#!/bin/sh\\necho built\\n' > \"$CARGO_TARGET_DIR/tool\" && ferro store \"$CARGO_TARGET_DIR/tool\"")
        .await;
    assert!(out.contains("stored tool (script, 21 bytes)"), "{out}");
    let stored = editor.builds("the stored build notification").await;
    editor.send(ClientMsg::ArtifactsList).await;
    let builds = editor.builds("the list of builds").await;
    assert_eq!(builds, stored);
    assert_eq!(builds.len(), 1);
    let build = &builds[0];
    assert_eq!(
        (
            build.name.as_str(),
            build.kind.as_str(),
            build.repo.as_str(),
            build.branch.as_str(),
            build.modified
        ),
        ("tool", "script", "demo/site", "main", false)
    );
    assert_eq!(build.commit, third);
    let base = format!("http://127.0.0.1:{}/artifacts/{}", helper.port, build.id);
    let client = reqwest::Client::new();
    assert_eq!(
        client.get(&base).header("origin",common::ORIGIN).send().await.unwrap().status(),
        401,
        "downloads need the secret"
    );
    let download = client
        .get(&base)
        .header("origin",common::ORIGIN)
        .bearer_auth(helper.approvals.ticket(helper.port,&format!("download/{}",build.id)).await)
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), 200);
    assert_eq!(download.text().await.unwrap(), "#!/bin/sh\necho built\n");
    editor
        .send(ClientMsg::ArtifactDelete {
            id: build.id.clone(),
        })
        .await;
    assert!(editor.builds("the build to go").await.is_empty());

    // ---- the page is reloaded: the shell is still there ----------------------------------------------
    editor.run("KEPT=still-here").await;
    drop(editor);
    let mut editor = Editor::connect(&helper).await;
    let reopened = editor.open(&origin, &third, Vec::new()).await;
    assert_eq!(reopened.1, third);
    // A page that has just loaded starts counting its terminals at 1 again.
    editor.open_terminal(1).await;
    editor
        .wait_for("what the terminal already said", |_, screen| {
            (screen.contains("ferro store <file>")
                && screen.contains("stored tool (script, 21 bytes)"))
            .then_some(())
        })
        .await;
    let out = editor.run("echo \"kept=[$KEPT]\"").await;
    assert!(
        out.contains("kept=[still-here]"),
        "it is the same shell: {out}"
    );

    // ---- a second page shows the same terminal ---------------------------------------------------------
    let mut other = Editor::connect(&helper).await;
    other.open(&origin, &third, Vec::new()).await;
    other.open_terminal(5).await;
    editor.run("echo \"shared-$((40 + 2))\"").await;
    other
        .wait_for("what the first page typed", |_, screen| {
            screen.contains("shared-42").then_some(())
        })
        .await;

    // ---- a new shell on request -------------------------------------------------------------------------
    editor
        .send(ClientMsg::TermClose {
            id: 1,
            force: false,
        })
        .await;
    other.shell_ended(5).await;
    editor.open_terminal(2).await;
    let out = editor.run("echo \"kept=[$KEPT]\"").await;
    assert!(out.contains("kept=[]"), "a fresh shell: {out}");
    // The other page asks again and joins the new one.
    other.open_terminal(6).await;
    let out = other.run("echo \"joined-$((1 + 1))\"").await;
    assert!(out.contains("joined-2"), "{out}");
    editor
        .wait_for("what the other page typed", |_, screen| {
            screen.contains("joined-2").then_some(())
        })
        .await;
    drop(other);

    // ---- a program that prints without end, and a page that is not reading -----------------------------
    const FLOOD: usize = 48_000_000;
    let flooded = helper.root.join("cache/targets/demo/site/flooded");
    let before = editor.screen.len();
    editor
        .type_in(&format!(
            "yes 'all work and no play makes jack a dull boy' | head -c {FLOOD}; touch \"$CARGO_TARGET_DIR/flooded\"; echo \"flood-\"\"over\"\n"
        ))
        .await;
    let deadline = Instant::now() + Duration::from_secs(120);
    while !flooded.exists() {
        assert!(
            Instant::now() < deadline,
            "the flood did not finish; is the shell stuck behind the page?"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Only now does the page look again. It is shown the recent output,
    // not all of it, and the shell is as usable as before.
    editor
        .wait_for("the end of the flood", |_, screen| {
            tail(screen, 400).contains("flood-over").then_some(())
        })
        .await;
    let shown = editor.screen.len() - before;
    eprintln!("flood: the page was sent {shown} of {FLOOD} bytes");
    assert!(
        shown < FLOOD / 3,
        "the page was sent {shown} of {FLOOD} bytes"
    );
    assert!(
        editor.screen[before..].contains("earlier output skipped"),
        "the gap is marked"
    );
    let out = editor.run("echo \"alive-$((2 + 3))\"").await;
    assert!(out.contains("alive-5"), "{out}");
    let resident: u64 = String::from_utf8_lossy(
        &Command::new("ps")
            .args(["-o", "rss=", "-p", &helper.child.id().to_string()])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .parse()
    .unwrap_or(0);
    eprintln!("flood: the helper holds {resident} KiB afterwards");
    assert!(
        resident * 1024 < FLOOD as u64,
        "the helper holds {resident} KiB after a flood of {FLOOD} bytes"
    );

    // ---- close ---------------------------------------------------------------------------------------
    editor.send(ClientMsg::Close { force: false }).await;
    editor
        .wait_for("the folder to close", |message, _| {
            matches!(message, ServerMsg::Closed { .. }).then_some(())
        })
        .await;
    editor.shell_ended(2).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_dir(&folder)
        .map(|mut dir| dir.next().is_some())
        .unwrap_or(false)
    {
        assert!(Instant::now() < deadline, "the folder was not unmounted");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn switching_from_orbity_to_splitproxy_detaches_streams_and_preserves_shells() {
    let helper = start().await;
    let orbity = helper.root.join("origin");
    let split = make_origin(&helper.root, "split-origin", "# Splitproxy\n");
    let rev = |path: &Path| git(path, &["rev-parse", "HEAD"]).trim().to_string();
    let mut a = Editor::connect(&helper).await;
    let mut b = Editor::connect(&helper).await;
    for page in [&mut a, &mut b] {
        page.open_repo(
            "demo",
            "orbity",
            "main",
            &orbity,
            &rev(&orbity),
            vec![],
            false,
        )
        .await;
    }
    a.open_terminal(1).await;
    let first = a
        .wait_for("Orbity shell", |m, _| match m {
            ServerMsg::TermAttached { id: 1, shell } => Some(*shell),
            _ => None,
        })
        .await;
    assert!(a.run("WHERE=orbity; pwd").await.contains("mnt/demo/orbity"));
    a.show(2, TermTarget::New).await;
    let second = b
        .wait_for("both terminals", |m, _| match m {
            ServerMsg::Terminals { shells } if shells.len() == 2 && shells[0] == first => {
                Some(shells[1])
            }
            _ => None,
        })
        .await;
    assert_ne!(first, second);
    assert!(a
        .run("echo \"var=[$WHERE]\"; WHERE=second")
        .await
        .contains("var=[]"));
    b.show(1, TermTarget::Join(first)).await;
    assert!(b
        .run("echo \"var=[$WHERE]\"")
        .await
        .contains("var=[orbity]"));
    a.open_repo(
        "demo",
        "splitproxy",
        "main",
        &split,
        &rev(&split),
        vec![],
        false,
    )
    .await;
    // Stale input and kill from the old view must do nothing.
    a.type_in("WHERE=wrong\n").await;
    a.send(ClientMsg::TermClose { id: 2, force: true }).await;
    a.open_terminal(3).await;
    let here = a.run("pwd; echo \"var=[$WHERE]\"").await;
    assert!(
        here.contains("mnt/demo/splitproxy") && here.contains("var=[]"),
        "{here}"
    );
    b.show(2, TermTarget::Join(second)).await;
    assert!(b
        .run("echo \"var=[$WHERE]\"")
        .await
        .contains("var=[second]"));
    a.open_repo(
        "demo",
        "orbity",
        "main",
        &orbity,
        &rev(&orbity),
        vec![],
        false,
    )
    .await;
    a.show(4, TermTarget::Join(second)).await;
    assert!(a
        .run("echo \"var=[$WHERE]\"")
        .await
        .contains("var=[second]"));
    a.send(ClientMsg::TermClose {
        id: 4,
        force: false,
    })
    .await;
    a.shell_ended(4).await;
    b.shell_ended(2).await;
    b.show(3, TermTarget::Join(first)).await;
    assert!(b
        .run("echo \"var=[$WHERE]\"")
        .await
        .contains("var=[orbity]"));
}

/// A second repository to mount alongside the first, standing in for
/// another one on GitHub.
fn make_origin(root: &Path, name: &str, readme: &str) -> PathBuf {
    let origin = root.join(name);
    std::fs::create_dir_all(&origin).unwrap();
    std::fs::write(origin.join("README.md"), readme).unwrap();
    git(&origin, &["init", "--quiet", "--initial-branch=main"]);
    git(&origin, &["config", "uploadpack.allowFilter", "true"]);
    git(&origin, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    git(&origin, &["config", "receive.denyCurrentBranch", "ignore"]);
    git(&origin, &["add", "-A"]);
    git(&origin, &["commit", "--quiet", "-m", "first"]);
    origin
}

#[tokio::test]
async fn several_repositories_are_mounted_at_once_each_with_its_own_folder_and_shell() {
    let helper = start().await;
    let site = helper.root.join("origin");
    let other = make_origin(&helper.root, "other-origin", "# The other one\n");

    // Two editors, as two browser tabs: each opens a different repository.
    let mut first = Editor::connect(&helper).await;
    let mut second = Editor::connect(&helper).await;
    let site_head = git(&site, &["rev-parse", "HEAD"]).trim().to_string();
    let other_head = git(&other, &["rev-parse", "HEAD"]).trim().to_string();

    let (folder, _) = first
        .open_repo("demo", "site", "main", &site, &site_head, vec![], false)
        .await;
    // (macOS's /var is a symlink to /private/var; the helper names the
    // folder by its real path.)
    let shown = |path: std::path::PathBuf| path.canonicalize().unwrap().display().to_string();
    assert_eq!(
        folder,
        shown(helper.root.join("mnt/demo/site")),
        "one folder per repository, under its owner's name"
    );
    let (other_folder, _) = second
        .open_repo("someone", "other", "main", &other, &other_head, vec![], false)
        .await;
    assert_eq!(
        other_folder,
        shown(helper.root.join("mnt/someone/other")),
        "the first repository stayed mounted"
    );

    // Each folder shows its own repository's files.
    assert!(std::fs::read_to_string(helper.root.join("mnt/demo/site/README.md"))
        .unwrap()
        .starts_with("# Demo"));
    assert!(std::fs::read_to_string(helper.root.join("mnt/someone/other/README.md"))
        .unwrap()
        .starts_with("# The other one"));

    // Each folder has its own shell, working in its own folder.
    first.open_terminal(1).await;
    second.open_terminal(1).await;
    let where_first = first.run("pwd").await;
    assert!(
        where_first.contains("mnt/demo/site"),
        "the first shell works in its own folder: {where_first:?}"
    );
    let where_second = second.run("pwd").await;
    assert!(
        where_second.contains("mnt/someone/other"),
        "the second shell works in its own folder: {where_second:?}"
    );

    // What happens in one repository does not reach the editor of another.
    first
        .send(ClientMsg::Edit {
            path: "README.md".into(),
            content: Some("# Demo, edited\n".into()),
        })
        .await;
    let overheard = second.quiet_for(Duration::from_millis(1000)).await;
    assert!(
        overheard.is_empty(),
        "the editor of the other repository was sent: {overheard:?}"
    );
}

#[tokio::test]
async fn another_branch_of_the_same_repository_asks_before_the_folder_is_switched() {
    let helper = start().await;
    let origin = helper.root.join("origin");
    // A second branch, one commit ahead, to move the folder to.
    let main_head = git(&origin, &["rev-parse", "HEAD"]).trim().to_string();
    git(&origin, &["branch", "feature"]);
    git(&origin, &["checkout", "--quiet", "feature"]);
    std::fs::write(origin.join("src/feature.rs"), b"pub fn here() {}\n").unwrap();
    git(&origin, &["add", "-A"]);
    git(&origin, &["commit", "--quiet", "-m", "feature work"]);
    let feature_head = git(&origin, &["rev-parse", "HEAD"]).trim().to_string();
    git(&origin, &["checkout", "--quiet", "main"]);
    assert_ne!(main_head, feature_head);

    let mut editor = Editor::connect(&helper).await;
    let (folder, _) = editor.open(&origin, &main_head, vec![]).await;

    // The same repository on another branch is not just switched: the
    // editor is told which branch the folder is on, and asked.
    editor
        .send_open("demo", "site", "feature", &origin, &feature_head, vec![], false)
        .await;
    let (mounted_branch, mounted_folder) = editor
        .wait_for("the branch in use", |message, _| match message {
            ServerMsg::BranchInUse { branch, folder, .. } => {
                Some((branch.clone(), folder.clone()))
            }
            _ => None,
        })
        .await;
    assert_eq!(mounted_branch, "main", "the folder is still on main");
    assert_eq!(mounted_folder, folder);
    assert!(
        !Path::new(&folder).join("src/feature.rs").exists(),
        "the folder was not switched yet"
    );

    // Sent again with force — the editor asked and whoever is looking said
    // yes — the folder moves to the branch.
    editor
        .send_open("demo", "site", "feature", &origin, &feature_head, vec![], true)
        .await;
    let (switched_folder, switched_head) = editor
        .wait_for("the switched folder", |message, _| match message {
            ServerMsg::Opened { folder, head_sha, .. } => {
                Some((folder.clone(), head_sha.clone()))
            }
            _ => None,
        })
        .await;
    assert_eq!(switched_folder, folder, "the same folder, another branch");
    assert_eq!(switched_head, feature_head);
    assert!(
        std::fs::read_to_string(Path::new(&folder).join("src/feature.rs"))
            .unwrap()
            .contains("here"),
        "the folder now shows the branch's files"
    );
}

/// True while the folder is still mounted (it is empty once it is not).
fn mounted(folder: &Path) -> bool {
    std::fs::read_dir(folder)
        .map(|mut dir| dir.next().is_some())
        .unwrap_or(false)
}

#[tokio::test]
async fn ending_a_shell_or_folder_with_a_command_running_in_it_asks_first() {
    let helper = start().await;
    let origin = helper.root.join("origin");
    let head = git(&origin, &["rev-parse", "HEAD"]).trim().to_string();
    let mut editor = Editor::connect(&helper).await;
    let (folder, _) = editor.open(&origin, &head, vec![]).await;
    editor.open_terminal(1).await;
    editor
        .wait_for("the shell", |_, screen| {
            screen.contains("ferro store").then_some(())
        })
        .await;

    // A command that runs a while, typed without waiting for it to finish.
    editor.type_in("sleep 30\n").await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Closing the terminal is refused, naming the command.
    editor
        .send(ClientMsg::TermClose {
            id: 1,
            force: false,
        })
        .await;
    let command = editor
        .wait_for("the busy terminal", |message, _| match message {
            ServerMsg::TermBusy { command, .. } => Some(command.clone()),
            _ => None,
        })
        .await;
    assert_eq!(command, "sleep", "the running command is named");

    // Sent again with force — whoever was looking said to — it ends.
    editor
        .send(ClientMsg::TermClose { id: 1, force: true })
        .await;
    editor.shell_ended(1).await;

    // The same when the whole repository is closed.
    editor.open_terminal(2).await;
    editor
        .wait_for("the new shell", |_, screen| {
            screen.contains("ferro store").then_some(())
        })
        .await;
    editor.type_in("sleep 30\n").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    editor.send(ClientMsg::Close { force: false }).await;
    let command = editor
        .wait_for("the busy folder", |message, _| match message {
            ServerMsg::FolderBusy { command, .. } => Some(command.clone()),
            _ => None,
        })
        .await;
    assert_eq!(command, "sleep");
    // Declined (the editor does not send force): the folder stays.
    let overheard = editor.quiet_for(Duration::from_millis(800)).await;
    assert!(
        overheard.is_empty(),
        "nothing else was sent while the folder stayed: {overheard:?}"
    );
    assert!(mounted(Path::new(&folder)), "the folder is still mounted");

    // Confirmed: the command ends with the folder.
    editor.send(ClientMsg::Close { force: true }).await;
    editor
        .wait_for("the folder to close", |message, _| {
            matches!(message, ServerMsg::Closed { .. }).then_some(())
        })
        .await;
    editor.shell_ended(2).await;
}

#[tokio::test]
async fn an_idle_folder_with_no_tab_and_no_command_unmounts_after_a_while() {
    // A short idle time, so the test need not wait minutes.
    let helper = start_with(&["--idle-unmount-secs", "2"]).await;
    let origin = helper.root.join("origin");
    let head = git(&origin, &["rev-parse", "HEAD"]).trim().to_string();
    let folder = helper.root.join("mnt/demo/site");

    // A shell with nothing running in it does not keep the folder once the
    // tab is gone.
    let mut editor = Editor::connect(&helper).await;
    editor.open(&origin, &head, vec![]).await;
    editor.open_terminal(1).await;
    editor
        .wait_for("the shell", |_, screen| {
            screen.contains("ferro store").then_some(())
        })
        .await;
    drop(editor); // the tab goes away
    let deadline = Instant::now() + Duration::from_secs(15);
    while mounted(&folder) {
        assert!(
            Instant::now() < deadline,
            "the idle folder was not unmounted"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // A command running in the shell does keep it.
    let mut editor = Editor::connect(&helper).await;
    editor.open(&origin, &head, vec![]).await;
    editor.open_terminal(1).await;
    editor
        .wait_for("the shell", |_, screen| {
            screen.contains("ferro store").then_some(())
        })
        .await;
    editor.type_in("sleep 8\n").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(editor); // the tab goes away, the command keeps running
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        mounted(&folder),
        "a folder with a command running in it stays mounted"
    );
}

/// The editor's search runs in the helper's folder: results stream back
/// file by file, and a last message says it is over.
#[tokio::test]
async fn the_editors_search_runs_in_the_folder_and_reports_what_it_found() {
    let helper = start().await;
    let origin = helper.root.join("origin");
    let head = git(&origin, &["rev-parse", "HEAD"]).trim().to_string();
    let mut editor = Editor::connect(&helper).await;
    editor.open(&origin, &head, vec![]).await;

    // A file only the folder has — as one made by a terminal command — so
    // the search is seen to read the folder, not the tree the editor sent.
    editor
        .send(ClientMsg::Edit {
            path: "notes.txt".into(),
            content: Some("hello from the folder\nHELLO again\n".into()),
        })
        .await;

    // Case-insensitive by default.
    editor
        .send(ClientMsg::Search {
            id: 1,
            query: "hello".into(),
            case_sensitive: false,
            whole_word: false,
        })
        .await;
    let (files, truncated) = editor
        .wait_for("the search to finish", |message, _| match message {
            ServerMsg::SearchDone {
                id, files, truncated,
            } if *id == 1 => Some((*files, *truncated)),
            _ => None,
        })
        .await;
    assert!(!truncated);
    assert_eq!(files, 5, "every file of the folder was looked at");
    let first = editor
        .wait_for("the first result", |message, _| match message {
            ServerMsg::SearchResults { id, path, matches } if *id == 1 => {
                Some((path.clone(), matches.clone()))
            }
            _ => None,
        })
        .await;
    assert_eq!(first.0, "notes.txt");
    assert_eq!(first.1.len(), 2);
    assert_eq!(first.1[0].line, 1);
    assert_eq!(first.1[1].line, 2);
    let second = editor
        .wait_for("the second result", |message, _| match message {
            ServerMsg::SearchResults { id, path, matches } if *id == 1 => {
                Some((path.clone(), matches.clone()))
            }
            _ => None,
        })
        .await;
    assert_eq!(second.0, "src/main.rs");
    assert_eq!(second.1.len(), 1);
    assert_eq!(second.1[0].line, 2);

    // Case-sensitive: only the upper-case one.
    editor
        .send(ClientMsg::Search {
            id: 2,
            query: "HELLO".into(),
            case_sensitive: true,
            whole_word: false,
        })
        .await;
    editor
        .wait_for("the second search to finish", |message, _| match message {
            ServerMsg::SearchDone { id, .. } if *id == 2 => Some(()),
            _ => None,
        })
        .await;
    let only = editor
        .wait_for("the case-sensitive result", |message, _| match message {
            ServerMsg::SearchResults { id, path, matches } if *id == 2 => {
                Some((path.clone(), matches.clone()))
            }
            _ => None,
        })
        .await;
    assert_eq!(only.0, "notes.txt");
    assert_eq!(only.1.len(), 1);
    assert_eq!(only.1[0].line, 2);
}

/// Builds reach only the editors of the repository they were built from:
/// another repository's editor neither hears about them, nor sees them
/// listed, nor may delete or publish them.
#[tokio::test]
async fn builds_reach_only_the_editors_of_the_repository_they_came_from() {
    let helper = start().await;
    let site = helper.root.join("origin");
    let other = make_origin(&helper.root, "other-origin", "# The other one\n");

    let mut first = Editor::connect(&helper).await;
    let mut second = Editor::connect(&helper).await;
    let site_head = git(&site, &["rev-parse", "HEAD"]).trim().to_string();
    let other_head = git(&other, &["rev-parse", "HEAD"]).trim().to_string();
    first
        .open_repo("demo", "site", "main", &site, &site_head, vec![], false)
        .await;
    second
        .open_repo("someone", "other", "main", &other, &other_head, vec![], false)
        .await;

    // Both snapshots arrived before Opened. Consume them before making
    // the build so neither can satisfy a later explicit list request.
    assert!(first.builds("initial site builds").await.is_empty());
    assert!(second.builds("initial other builds").await.is_empty());

    // A build made in the first repository's terminal.
    first.open_terminal(1).await;
    first
        .wait_for("the shell", |_, screen| {
            screen.contains("ferro store").then_some(())
        })
        .await;
    let out = first
        .run("printf '#!/bin/sh\\necho built\\n' > \"$CARGO_TARGET_DIR/tool\" && ferro store \"$CARGO_TARGET_DIR/tool\"")
        .await;
    assert!(out.contains("stored tool (script,"), "{out}");
    let stored = first.builds("the stored build notification").await;
    assert_eq!(stored.len(), 1);
    let id = stored[0].id.clone();

    // The other repository's editor hears nothing of it.
    let overheard = second.quiet_for(Duration::from_millis(800)).await;
    assert!(
        overheard.is_empty(),
        "the other repository's editor was sent: {overheard:?}"
    );

    // Its own list does not contain the build.
    second.send(ClientMsg::ArtifactsList).await;
    assert!(
        second.builds("its list of builds").await.is_empty(),
        "another repository's builds are not listed"
    );

    // It may not delete the build…
    second.send(ClientMsg::ArtifactDelete { id: id.clone() }).await;
    second
        .wait_for("the deletion to be refused", |message, _| match message {
            ServerMsg::Failed { what, error }
                if what == "deleting the build" && error == "no such build" => Some(()),
            _ => None,
        })
        .await;

    // …nor publish it.
    second.send(ClientMsg::ArtifactPublish { id }).await;
    second
        .wait_for("the publishing to be refused", |message, _| match message {
            ServerMsg::Failed { what, error }
                if what == "publishing the build" && error == "no such build" => Some(()),
            _ => None,
        })
        .await;

    // For the editor of the repository it came from, the build is still
    // there.
    first.send(ClientMsg::ArtifactsList).await;
    assert_eq!(
        first.builds("the first editor's list").await,
        stored,
        "the original build is still listed for its own repository"
    );
}
