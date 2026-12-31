use ferrocode_core::protocol::PROTOCOL_VERSION;
mod wire;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
pub use wire::{read, send, ORIGIN};

pub type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub struct Approvals {
    rx: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Value>>,
}
impl Approvals {
    pub fn new(stdout: std::process::ChildStdout) -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(data) = line.strip_prefix("FERROCODE ") {
                    let _ = tx.send(serde_json::from_str(data).unwrap());
                }
            }
        });
        Self {
            rx: tokio::sync::Mutex::new(rx),
        }
    }
    pub async fn ticket(&self, port: u16, purpose: &str) -> String {
        let (mut ws, nonce) = hello(port).await;
        send(&mut ws, json!({"pair":true,"protocol":PROTOCOL_VERSION})).await;
        let request = read(&mut ws).await;
        let prompt = tokio::time::timeout(Duration::from_secs(8), async {
            let mut rx = self.rx.lock().await;
            loop {
                let msg = rx.recv().await.unwrap();
                if msg["code"].is_string() && msg["request"] == request["request"] {
                    break msg;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(prompt["origin"], ORIGIN);
        send(&mut ws, json!({"code":prompt["code"]})).await;
        let issued = read(&mut ws).await;
        wire::prove(&mut ws, &nonce, &issued, purpose).await
    }
}
pub async fn hello(port: u16) -> (Socket, String) {
    let mut req = format!("ws://127.0.0.1:{port}/pair")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert("origin", ORIGIN.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let msg = read(&mut ws).await;
    assert_eq!(msg["protocol"], PROTOCOL_VERSION);
    (ws, msg["nonce"].as_str().unwrap().into())
}
pub fn request(port: u16, ticket: &str) -> tokio_tungstenite::tungstenite::http::Request<()> {
    let mut request = format!("ws://127.0.0.1:{port}/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", ORIGIN.parse().unwrap());
    request.headers_mut().insert(
        "sec-websocket-protocol",
        format!("ferrocode.{ticket}").parse().unwrap(),
    );
    request
}
