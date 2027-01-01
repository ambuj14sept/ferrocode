mod common;

use futures_util::StreamExt;
use serde_json::json;
use std::{
    io::Write,
    process::{Command, Stdio},
    time::Duration,
};

struct Fixture(std::process::Child, std::path::PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}
#[tokio::test]
async fn only_approved_browsers_can_upgrade_and_revocation_closes_live_connections() {
    let occupied = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let root = std::env::temp_dir().join(ferrocode_native::random::hex::<12>().unwrap());
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrocoded"));
    command
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--standard-folders",
            "--data-dir",
        ])
        .arg(root.join("data"))
        .arg("--cache-dir")
        .arg(root.join("cache"));
    #[cfg(windows)]
    {
        // Match the Tauri sidecar's CREATE_NO_WINDOW launch.
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    // A second launch must leave a running helper's data and CLI untouched.
    let mut duplicate = tokio::process::Command::from(command);
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        duplicate.kill_on_drop(true).output(),
    )
    .await
    .expect("port conflict must return promptly")
    .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("could not listen"));
    assert!(!root.exists());
    drop(occupied);
    let child = duplicate
        .as_std_mut()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut helper = Fixture(child, root);
    let approval = common::Approvals::new(helper.0.stdout.take().unwrap());
    tokio::time::timeout(Duration::from_secs(20), async {
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let (mut wrong, _) = common::hello(port).await;
    common::send(&mut wrong, json!({"protocol":3,"pair":true})).await;
    assert_eq!(common::read(&mut wrong).await["error"], "version");
    let (mut bad, _) = common::hello(port).await;
    common::send(&mut bad, json!({"protocol":4,"pair":true})).await;
    assert!(common::read(&mut bad).await["request"].is_string());
    common::send(&mut bad, json!({"code":"incorrect"})).await;
    assert_eq!(common::read(&mut bad).await["error"], "invalid");
    let ticket = approval.ticket(port, "ws").await;
    let mut forbidden = common::request(port, &ticket);
    forbidden
        .headers_mut()
        .insert("origin", "https://other.example".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(forbidden).await.is_err());
    let (mut ws, _) = tokio_tungstenite::connect_async(common::request(port, &ticket))
        .await
        .unwrap();
    assert_eq!(common::read(&mut ws).await["protocol"], 4);
    assert!(
        tokio_tungstenite::connect_async(common::request(port, &ticket))
            .await
            .is_err()
    );
    // Leave the desktop control pipe open while the real helper launches Git.
    // The same pipe must still handle revocation after checkout.
    checkout_with_control_pipe(&helper.1, &mut ws).await;
    writeln!(helper.0.stdin.as_mut().unwrap(), "revoke all").unwrap();
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let message = ws.next().await.expect("revocation close frame").unwrap();
            if let tokio_tungstenite::tungstenite::Message::Close(frame) = message {
                assert_eq!(u16::from(frame.unwrap().code), 4001);
                break;
            }
        }
    })
    .await
    .unwrap();
}

async fn checkout_with_control_pipe(root: &std::path::Path, ws: &mut common::Socket) {
    let origin = root.join("test origin");
    std::fs::create_dir(&origin).unwrap();
    let config = root.join("empty.gitconfig");
    std::fs::write(&config, "").unwrap();
    let git = |args: &[&str]| {
        let mut cmd = Command::new("git");
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG",
        ] {
            cmd.env_remove(key);
        }
        let out = cmd
            .current_dir(&origin)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.org",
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
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(origin.join("README"), "checked out").unwrap();
    git(&["add", "README"]);
    git(&["commit", "-qm", "fixture"]);
    let head = git(&["rev-parse", "HEAD"]);
    let url = reqwest::Url::from_directory_path(&origin).unwrap();
    common::send(
        ws,
        json!({
            "type":"open", "owner":"demo", "repo":"site", "branch":"main",
            "head_sha":head, "git_url":url.as_str(), "api_base":"http://127.0.0.1:1",
            "tree":[], "changes":[]
        }),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let msg = common::read(ws).await;
            assert_ne!(msg["type"], "failed", "{msg}");
            if msg["type"] == "opened" {
                assert_eq!(msg["head_sha"], head);
                let folder = std::path::Path::new(msg["folder"].as_str().unwrap());
                assert_eq!(
                    std::fs::read_to_string(folder.join("README")).unwrap(),
                    "checked out"
                );
                break;
            }
        }
    })
    .await
    .expect("checkout blocked with the helper control pipe open");
}
