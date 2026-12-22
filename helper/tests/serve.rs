//! End-to-end test of `ferrocoded serve`: the real program is started and
//! driven over its WebSocket the way the editor drives it, against a local
//! git repository standing in for GitHub. Needs `git`; mounts a folder, so
//! it only runs on macOS, where that needs no special rights.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ferrocode_core::protocol::{Artifact, ClientMsg, FileChange, Identity, ServerMsg, TreeFile};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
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
fn tree(origin: &Path) -> Vec<TreeFile> {
    git(origin, &["ls-tree", "-r", "-l", "HEAD"])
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
    secret: String,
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
        let _ = Command::new("/sbin/umount")
            .arg(self.root.join("mnt/site"))
            .output();
        if std::thread::panicking() {
            if let Ok(log) = std::fs::read_to_string(self.root.join("helper.log")) {
                eprintln!("---- helper log ----\n{log}");
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn start() -> Helper {
    let root = std::env::temp_dir().join(format!("ferrocode-serve-test-{}", std::process::id()));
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
    let child = Command::new(env!("CARGO_BIN_EXE_ferrocoded"))
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--log-level",
            "debug",
            "--read-ahead-mb",
            "0",
        ])
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .arg("--mount-root")
        .arg(root.join("mnt"))
        // A plain shell, whatever the person running the tests uses.
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .expect("the helper starts");
    let mut helper = Helper {
        child,
        root,
        port,
        secret: String::new(),
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let secret =
            std::fs::read_to_string(helper.root.join("cache/pairing-secret")).unwrap_or_default();
        if secret.len() == 32
            && tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
        {
            helper.secret = secret;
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
        let url = format!("ws://127.0.0.1:{}/ws?token={}", helper.port, helper.secret);
        let mut request = url.into_client_request().unwrap();
        request
            .headers_mut()
            .insert("Origin", "http://localhost:8080".parse().unwrap());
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
                matches!(message, ServerMsg::Welcome { protocol: 1, .. }).then_some(())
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
            if let ServerMsg::Failed {
                what: failed,
                error,
            } = &message
            {
                panic!("the helper reported a failure while {failed}: {error}");
            }
            if let Some(found) = wanted(&message, &self.screen) {
                return found;
            }
            if !matches!(
                message,
                ServerMsg::TermOutput { .. } | ServerMsg::Log { .. }
            ) {
                self.inbox.push(message);
            }
        }
    }

    /// Opens the repository the way the editor does and returns the folder
    /// and the commit the helper says it shows.
    async fn open(
        &mut self,
        origin: &Path,
        head: &str,
        changes: Vec<FileChange>,
    ) -> (String, String) {
        self.send(ClientMsg::Open {
            owner: "demo".into(),
            repo: "site".into(),
            branch: "main".into(),
            head_sha: head.to_string(),
            git_url: format!("file://{}", origin.display()),
            api_base: "http://127.0.0.1:1".into(),
            github_token: None,
            identity: Some(Identity {
                name: "Editor User".into(),
                email: "editor@example.com".into(),
            }),
            tree: tree(origin),
            changes,
        })
        .await;
        self.wait_for("the folder", |message, _| match message {
            ServerMsg::Opened {
                folder, head_sha, ..
            } => Some((folder.clone(), head_sha.clone())),
            _ => None,
        })
        .await
    }

    /// Shows the folder's terminal as this editor's terminal `id`.
    async fn open_terminal(&mut self, id: u32) {
        self.term = id;
        self.send(ClientMsg::TermOpen {
            id,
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
    let folder = helper.root.join("mnt/site");
    let url = format!("ws://127.0.0.1:{}/ws", helper.port);

    // ---- who may connect ----------------------------------------------------------
    let refused = tokio_tungstenite::connect_async(format!("{url}?token=wrong")).await;
    assert!(refused.is_err(), "a wrong secret must be refused");
    let mut request = format!("{url}?token={}", helper.secret)
        .into_client_request()
        .unwrap();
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
        out.contains("mnt/site"),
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
            tree: tree(&origin),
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
    let builds: Vec<Artifact> = {
        editor.send(ClientMsg::ArtifactsList).await;
        editor
            .wait_for("the list of builds", |message, _| match message {
                ServerMsg::Artifacts { items } if !items.is_empty() => Some(items.clone()),
                _ => None,
            })
            .await
    };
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
        client.get(&base).send().await.unwrap().status(),
        401,
        "downloads need the secret"
    );
    let download = client
        .get(format!("{base}?token={}", helper.secret))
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
    editor
        .wait_for("the build to go", |message, _| {
            matches!(message, ServerMsg::Artifacts { items } if items.is_empty()).then_some(())
        })
        .await;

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
    editor.send(ClientMsg::TermClose { id: 1 }).await;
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
    editor.send(ClientMsg::Close).await;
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
