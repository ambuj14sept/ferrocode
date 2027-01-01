//! Run the real HTTP upgrade, pairing, editor and download handlers without
//! needing a listening socket. The separate process tests also exercise IPC.
use super::*;
use serde_json::{json, Value};
use std::fs;
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::timeout;
use tokio_tungstenite::{client_async, tungstenite::client::IntoClientRequest, WebSocketStream};

#[path = "../../tests/common/wire.rs"]
mod wire;
use wire::{prove, read, send, ORIGIN};

type Socket = WebSocketStream<DuplexStream>;

struct Pipes(mpsc::Receiver<DuplexStream>);
impl axum::serve::Listener for Pipes {
    type Io = DuplexStream;
    type Addr = ();
    fn local_addr(&self) -> std::io::Result<()> {
        Ok(())
    }
    async fn accept(&mut self) -> (DuplexStream, ()) {
        match self.0.recv().await {
            Some(io) => (io, ()),
            None => std::future::pending().await,
        }
    }
}

struct Fixture {
    root: PathBuf,
    app: Arc<App>,
    pipe: mpsc::Sender<DuplexStream>,
    events: mpsc::UnboundedReceiver<Value>,
    task: JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
        for session in self.app.sessions.read().unwrap().values() {
            session.shells.end_all();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(ferrocode_native::random::hex::<12>().unwrap());
        let args = [
            "serve".into(),
            "--standard-folders".into(),
            "--data-dir".into(),
            root.join("private data").display().to_string(),
            "--cache-dir".into(),
            root.join("cache").display().to_string(),
            "--mount-root".into(),
            root.join("mounts").display().to_string(),
        ];
        let (crate::Command::Serve(opts), common) = crate::parse_args(&args).unwrap() else {
            unreachable!()
        };
        let mut app = prepare_app(opts, common).unwrap();
        let (tx, events) = mpsc::unbounded_channel();
        Arc::get_mut(&mut Arc::get_mut(&mut app).unwrap().access)
            .unwrap()
            .capture(move |value| {
                let _ = tx.send(value);
            });
        let router = routes(app.clone());
        let (pipe, rx) = mpsc::channel(4);
        let task = tokio::spawn(async move { axum::serve(Pipes(rx), router).await.unwrap() });
        Self {
            root,
            app,
            pipe,
            events,
            task,
        }
    }
    async fn stream(&self) -> DuplexStream {
        let (client, server) = duplex(65536);
        self.pipe.send(server).await.unwrap();
        client
    }
    async fn connect(&self, origin: &str, ticket: Option<&str>) -> Result<Socket, StatusCode> {
        let path = if ticket.is_some() { "ws" } else { "pair" };
        let mut req = format!("ws://127.0.0.1:{DEFAULT_PORT}/{path}")
            .into_client_request()
            .unwrap();
        req.headers_mut().insert("origin", origin.parse().unwrap());
        if let Some(ticket) = ticket {
            req.headers_mut().insert(
                "sec-websocket-protocol",
                format!("ferrocode.{ticket}").parse().unwrap(),
            );
        }
        match client_async(req, self.stream().await).await {
            Ok((socket, _)) => Ok(socket),
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(r.status()),
            Err(e) => panic!("upgrade: {e}"),
        }
    }
    async fn challenge(&self) -> (Socket, String) {
        let mut ws = self.connect(ORIGIN, None).await.unwrap();
        let hello = read(&mut ws).await;
        assert_eq!(hello["protocol"], PROTOCOL_VERSION);
        (ws, hello["nonce"].as_str().unwrap().into())
    }
    async fn pair(&mut self) -> (Value, String) {
        let (mut ws, nonce) = self.challenge().await;
        send(&mut ws, json!({"protocol":PROTOCOL_VERSION,"pair":true})).await;
        let request = read(&mut ws).await;
        assert!(request.get("code").is_none());
        loop {
            let prompt = timeout(Duration::from_secs(8), self.events.recv())
                .await
                .unwrap()
                .unwrap();
            if prompt["request"] == request["request"] && prompt["code"].is_string() {
                assert_eq!(prompt["origin"], ORIGIN);
                send(&mut ws, json!({"code":prompt["code"]})).await;
                break;
            }
        }
        let key = read(&mut ws).await;
        let ticket = prove(&mut ws, &nonce, &key, "ws").await;
        (key, ticket)
    }
    async fn ticket(&self, key: &Value, purpose: &str) -> String {
        let (mut ws, nonce) = self.challenge().await;
        prove(&mut ws, &nonce, key, purpose).await
    }
    async fn editor(&self, ticket: &str) -> Socket {
        let mut ws = self.connect(ORIGIN, Some(ticket)).await.unwrap();
        assert_eq!(read(&mut ws).await["protocol"], PROTOCOL_VERSION);
        ws
    }
    async fn download(&self, id: &str, ticket: &str) -> String {
        let mut io = self.stream().await;
        let req = format!("GET /artifacts/{id} HTTP/1.1\r\nHost: 127.0.0.1:{DEFAULT_PORT}\r\nOrigin: {ORIGIN}\r\nAuthorization: Bearer {ticket}\r\nConnection: close\r\n\r\n");
        io.write_all(req.as_bytes()).await.unwrap();
        let mut response = String::new();
        io.read_to_string(&mut response).await.unwrap();
        response
    }
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_approval_expires_and_cannot_be_reused() {
    let mut f = Fixture::new();
    let (mut ws, _) = f.challenge().await;
    send(&mut ws, json!({"protocol":PROTOCOL_VERSION, "pair":true})).await;
    let request = read(&mut ws).await;
    let prompt = timeout(Duration::from_secs(2), f.events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prompt["request"], request["request"]);
    tokio::time::advance(Duration::from_secs(76)).await;
    assert_eq!(read(&mut ws).await["error"], "expired");
    let finished = timeout(Duration::from_secs(2), f.events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished["finished"], request["request"]);
    let _ = ws
        .send(tokio_tungstenite::tungstenite::Message::Text(
            json!({"code":prompt["code"]}).to_string().into(),
        ))
        .await;
    let next = timeout(Duration::from_secs(2), ws.next()).await.unwrap();
    assert!(next.is_none_or(|r| r.is_err() || r.unwrap().is_close()));
    assert_eq!(
        fs::read_dir(f.app.data_dir.join("paired-v4"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn approval_download_and_revocation_are_scoped_to_one_browser() {
    timeout(Duration::from_secs(15), async {
        let mut f = Fixture::new();
        assert_eq!(
            f.connect("https://other.example", None).await.unwrap_err(),
            StatusCode::FORBIDDEN
        );
        for (protocol, error) in [(3, "version"), (PROTOCOL_VERSION, "invalid")] {
            let (mut ws, _) = f.challenge().await;
            send(&mut ws, json!({"pair":true,"protocol":protocol})).await;
            if protocol == PROTOCOL_VERSION {
                assert!(read(&mut ws).await["request"].is_string());
                send(&mut ws, json!({"code":"incorrect"})).await;
            }
            assert_eq!(read(&mut ws).await["error"], error);
        }
        let (key, ticket) = f.pair().await;
        let mut a = f.editor(&ticket).await;
        assert_eq!(
            f.connect(ORIGIN, Some(&ticket)).await.unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        let (_, other) = f.pair().await;
        let mut b = f.editor(&other).await;
        let store = &f.app.artifacts;
        let staged = store.staging_dir().join("build");
        fs::create_dir_all(store.staging_dir()).unwrap();
        fs::write(&staged, "fixture data").unwrap();
        let id = store
            .register(
                &staged,
                "demo.bin",
                Origin {
                    repo: "demo/orbity".into(),
                    branch: "main".into(),
                    commit: "a".repeat(40),
                    modified: false,
                },
            )
            .unwrap()
            .id;
        let wrong = f.ticket(&key, "ws").await;
        assert!(f.download(&id, &wrong).await.starts_with("HTTP/1.1 401"));
        let purpose = format!("download/{id}");
        let download = f.ticket(&key, &purpose).await;
        let response = f.download(&id, &download).await;
        assert!(response.starts_with("HTTP/1.1 200") && response.ends_with("\r\n\r\nfixture data"));
        assert!(f.download(&id, &download).await.starts_with("HTTP/1.1 401"));
        let outstanding = f.ticket(&key, &purpose).await;
        f.app.access.revoke(key["id"].as_str().unwrap()).unwrap();
        assert!(f
            .download(&id, &outstanding)
            .await
            .starts_with("HTTP/1.1 401"));
        let closed = a.next().await.unwrap().unwrap();
        let tokio_tungstenite::tungstenite::Message::Close(Some(frame)) = closed else {
            panic!("revoking a live browser should send a close frame");
        };
        assert_eq!(u16::from(frame.code), 4001);
        assert_eq!(frame.reason, "revoked");
        send(&mut b, json!({"type":"ping"})).await;
        assert_eq!(read(&mut b).await["type"], "pong");
    })
    .await
    .unwrap();
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new("git");
    for name in INHERITED {
        cmd.env_remove(name);
    }
    let out = cmd
        .current_dir(dir)
        .envs(ISOLATION)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.org",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn project(f: &Fixture, name: &str) -> Value {
    let dir = f.root.join(format!("remote {name}"));
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join("README"), format!("content-of-{name}\n")).unwrap();
    git(&dir, &["add", "README"]);
    git(&dir, &["commit", "-qm", "fixture"]);
    git(&dir, &["branch", "other"]);
    json!({"type":"open", "owner":"demo","repo":name,"branch":"main",
        "head_sha":git(&dir,&["rev-parse","HEAD"]),
        "git_url":reqwest::Url::from_directory_path(dir).unwrap().as_str(),
        "api_base":"http://127.0.0.1:1","tree":[],"changes":[]})
}

async fn event(ws: &mut Socket, kind: &str) -> Value {
    timeout(Duration::from_secs(25), async {
        loop {
            let frame = read(ws).await;
            if frame["type"] == kind {
                return frame;
            }
            assert_ne!(frame["type"], "failed", "{frame}");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("waiting for {kind}"))
}

async fn open(ws: &mut Socket, request: &Value, shells: &[u64]) -> PathBuf {
    send(ws, request.clone()).await;
    assert_eq!(event(ws, "terminals").await["shells"], json!(shells));
    let opened = event(ws, "opened").await;
    assert_eq!(opened["head_sha"], request["head_sha"]);
    PathBuf::from(opened["folder"].as_str().unwrap())
}

// Exercise the same build isolation as the macOS mount suite on standard
// folders, including the exact refusals returned over the wire.
#[tokio::test]
async fn switching_repositories_cannot_delete_or_publish_the_previous_build() {
    let mut f = Fixture::new();
    let orbity = project(&f, "orbity");
    let split = project(&f, "splitproxy");
    let (_, ticket) = f.pair().await;
    let mut editor = f.editor(&ticket).await;
    open(&mut editor, &orbity, &[]).await;
    let store = &f.app.artifacts;
    fs::create_dir_all(store.staging_dir()).unwrap();
    let staged = store.staging_dir().join("tool");
    fs::write(&staged, b"orbity build").unwrap();
    let build = store
        .register(
            &staged,
            "tool",
            Origin {
                repo: "demo/orbity".into(),
                branch: "main".into(),
                commit: orbity["head_sha"].as_str().unwrap().into(),
                modified: false,
            },
        )
        .unwrap();

    open(&mut editor, &split, &[]).await;
    send(&mut editor, json!({"type":"artifacts_list"})).await;
    assert_eq!(event(&mut editor, "artifacts").await["items"], json!([]));
    for (action, what) in [
        ("artifact_delete", "deleting the build"),
        ("artifact_publish", "publishing the build"),
    ] {
        send(&mut editor, json!({"type":action, "id":build.id})).await;
        let denied = event(&mut editor, "failed").await;
        assert_eq!(denied["what"], what);
        assert_eq!(denied["error"], "no such build");
    }
    open(&mut editor, &orbity, &[]).await;
    send(&mut editor, json!({"type":"artifacts_list"})).await;
    let listed = event(&mut editor, "artifacts").await;
    assert_eq!(listed["items"][0]["id"], build.id);
}

async fn show(ws: &mut Socket, id: u32, target: TermTarget) -> u64 {
    send(
        ws,
        json!({"type":"term_open","id":id,"target":target,"cols":140,"rows":32}),
    )
    .await;
    let frame = event(ws, "term_attached").await;
    assert_eq!(frame["id"], id);
    frame["shell"].as_u64().unwrap()
}

async fn input(ws: &mut Socket, id: u32, command: &str) {
    send(
        ws,
        json!({"type":"term_input","id":id,"data":format!("{command}\r")}),
    )
    .await;
}

async fn output(ws: &mut Socket, id: u32, expected: &str) {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut bytes = Vec::new();
    loop {
        let msg = event(ws, "term_output").await;
        if msg["id"] != id {
            continue;
        }
        bytes.extend(STANDARD.decode(msg["data"].as_str().unwrap()).unwrap());
        if String::from_utf8_lossy(&bytes).contains(expected) {
            return;
        }
    }
}

// The working directory must come from the PTY, independently of the banner.
// A redirected result also avoids mistaking the command's echo for output.
async fn verify_pwd(ws: &mut Socket, id: u32, folder: &std::path::Path) {
    let command = if cfg!(unix) {
        "pwd > cwd.txt"
    } else if ferrocode_native::shell::Shell::pick()
        .unwrap()
        .name()
        .eq_ignore_ascii_case("cmd.exe")
    {
        "cd > cwd.txt"
    } else {
        "(Get-Location).Path | Set-Content -Encoding UTF8 cwd.txt"
    };
    input(ws, id, command).await;
    timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(path) = fs::read_to_string(folder.join("cwd.txt")) {
                let path = path.trim_start_matches('\u{feff}').trim();
                if !path.is_empty() {
                    assert_eq!(
                        fs::canonicalize(path).unwrap(),
                        folder.canonicalize().unwrap()
                    );
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("shell must write pwd in the opened repository");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn two_clients_switch_repositories_reconnect_and_trash_one_shared_shell() {
    timeout(Duration::from_secs(90), async {
        let mut f = Fixture::new();
        let orbity = project(&f, "orbity");
        let split = project(&f, "splitproxy");
        let (key, ta) = f.pair().await;
        let (_, tb) = f.pair().await;
        let mut a = f.editor(&ta).await;
        let mut b = f.editor(&tb).await;
        let folder = open(&mut a, &orbity, &[]).await;
        assert_eq!(open(&mut b, &orbity, &[]).await, folder);
        let (one, shared) = tokio::join!(
            show(&mut a, 1, TermTarget::First),
            show(&mut b, 1, TermTarget::First)
        );
        assert_eq!(one, shared);
        verify_pwd(&mut a, 1, &folder).await;
        let readme = if cfg!(windows) {
            "type README"
        } else {
            "cat README"
        };
        input(&mut a, 1, readme).await;
        output(&mut b, 1, "content-of-orbity").await;
        let two = show(&mut a, 2, TermTarget::New).await;
        assert_ne!(one, two);
        assert_eq!(
            event(&mut b, "terminals").await["shells"],
            json!([one, two])
        );

        let new_folder = open(&mut a, &split, &[]).await;
        assert_ne!(new_folder, folder);
        let third = show(&mut a, 3, TermTarget::First).await;
        assert!(![one, two].contains(&third));
        input(&mut a, 2, "echo stale > leaked.txt").await;
        send(&mut a, json!({"type":"term_close","id":2,"force":true})).await;
        verify_pwd(&mut a, 3, &new_folder).await;
        input(&mut a, 3, readme).await;
        output(&mut a, 3, "content-of-splitproxy").await;
        input(&mut b, 1, readme).await;
        output(&mut b, 1, "content-of-orbity").await;

        drop(a);
        let mut a = f.editor(&f.ticket(&key, "ws").await).await;
        assert_eq!(open(&mut a, &orbity, &[one, two]).await, folder);
        assert_eq!(show(&mut a, 4, TermTarget::Join(one)).await, one);
        output(&mut a, 4, "content-of-orbity").await;
        let first = f
            .app
            .session("demo/orbity")
            .unwrap()
            .shells
            .live
            .lock()
            .unwrap()[&one]
            .clone();
        let shell = first.terminal.get().unwrap();
        input(
            &mut a,
            4,
            if cfg!(windows) {
                "ping -n 25 127.0.0.1"
            } else {
                "sleep 25"
            },
        )
        .await;
        timeout(Duration::from_secs(8), async {
            while shell_command(&first).is_none() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        send(&mut a, json!({"type":"term_close","id":4,"force":false})).await;
        assert_eq!(event(&mut a, "term_busy").await["id"], 4);
        // Cancelling sends no force request and both viewers stay attached.
        send(&mut b, json!({"type":"ping"})).await;
        event(&mut b, "pong").await;
        assert!(!shell.has_exited() && first.available());
        send(&mut a, json!({"type":"term_close","id":4,"force":true})).await;
        for (ws, id) in [(&mut a, 4), (&mut b, 1)] {
            let ended = event(ws, "term_exit").await;
            assert_eq!(ended["id"], id);
            assert!(ended["code"].is_null(), "trash must clear every viewer");
            assert!(
                shell.has_exited(),
                "exit arrived before the child was reaped"
            );
        }
        assert_eq!(show(&mut b, 2, TermTarget::Join(two)).await, two);
        input(&mut b, 2, readme).await;
        output(&mut b, 2, "content-of-orbity").await;
        assert!(!folder.join("leaked.txt").exists() && !new_folder.join("leaked.txt").exists());
        let mut change = orbity.clone();
        change["branch"] = json!("other");
        send(&mut a, change).await;
        assert_eq!(event(&mut a, "branch_in_use").await["branch"], "main");
        drop((a, b));
        let _lock = f.app.switching.lock().await;
        for project in ["demo/orbity", "demo/splitproxy"] {
            close_session(&f.app, project, "fixture cleanup", false).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn standard_checkout_syncs_both_ways_and_preserves_unpublished_work() {
    timeout(Duration::from_secs(75), async {
        let mut f = Fixture::new();
        let mut request = project(&f, "project");
        let remote = f.root.join("remote project");
        // Allow pushing to the disposable fixture's checked-out main branch.
        git(
            &remote,
            &["config", "receive.denyCurrentBranch", "updateInstead"],
        );
        let (key, ticket) = f.pair().await;
        let mut ws = f.editor(&ticket).await;
        let folder = open(&mut ws, &request, &[]).await;
        send(
            &mut ws,
            json!({"type":"edit","path":"README","content":"from editor\n"}),
        )
        .await;
        send(&mut ws, json!({"type":"ping"})).await;
        event(&mut ws, "pong").await;
        assert_eq!(
            fs::read_to_string(folder.join("README")).unwrap(),
            "from editor\n"
        );
        fs::write(folder.join("local.txt"), b"from disk\n").unwrap();
        let change = event(&mut ws, "changed").await;
        assert_eq!(change["path"], "local.txt");
        assert_eq!(change["content"], "from disk\n");
        git(&folder, &["add", "README", "local.txt"]);
        git(&folder, &["commit", "-qm", "two-way edit"]);
        git(&folder, &["push", "-q", "origin", "main"]);
        let published = git(&remote, &["rev-parse", "HEAD"]);
        assert_eq!(published, git(&folder, &["rev-parse", "HEAD"]));
        assert_eq!(git(&remote, &["show", "HEAD:README"]), "from editor");
        request["head_sha"] = json!(published);
        send(&mut ws, json!({"type":"close","force":true})).await;
        event(&mut ws, "closed").await;
        drop(ws);
        let mut ws = f.editor(&f.ticket(&key, "ws").await).await;
        assert_eq!(open(&mut ws, &request, &[]).await, folder);
        assert!(git(&folder, &["status", "--porcelain"]).is_empty());
        fs::write(folder.join("private.txt"), b"keep\n").unwrap();
        git(&folder, &["add", "private.txt"]);
        git(&folder, &["commit", "-qm", "only here"]);
        let local = git(&folder, &["rev-parse", "HEAD"]);
        send(&mut ws, json!({"type":"close","force":true})).await;
        event(&mut ws, "closed").await;
        send(&mut ws, request).await;
        let failure = event(&mut ws, "failed").await;
        assert!(
            failure["error"]
                .as_str()
                .unwrap()
                .contains("newer or divergent"),
            "{failure}"
        );
        assert_eq!(git(&folder, &["rev-parse", "HEAD"]), local);
        assert_eq!(fs::read(folder.join("private.txt")).unwrap(), b"keep\n");
        assert_ne!(git(&remote, &["rev-parse", "HEAD"]), local);
    })
    .await
    .unwrap();
}
