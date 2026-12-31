//! Wire client shared by the loopback and in-memory tests.
use ferrocode_core::protocol::PROTOCOL_VERSION;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

pub const ORIGIN: &str = "http://localhost:8080";

pub async fn prove<T: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<T>,
    nonce: &str,
    issued: &Value,
    purpose: &str,
) -> String {
    let secret: Vec<u8> = serde_json::from_value(issued["key"].clone()).unwrap();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &secret);
    let client = ferrocode_native::random::hex::<16>().unwrap();
    let context = format!("{ORIGIN}\n{nonce}\n{client}\n{purpose}");
    let tag = ring::hmac::sign(&key, format!("browser\n{context}").as_bytes());
    send(ws,json!({"id":issued["id"],"protocol":PROTOCOL_VERSION,"client":client,"purpose":purpose,"proof":tag.as_ref()})).await;
    let grant = read(ws).await;
    let ticket = grant["ticket"].as_str().unwrap();
    let proof: Vec<u8> = serde_json::from_value(grant["proof"].clone()).unwrap();
    ring::hmac::verify(
        &key,
        format!("helper\n{context}\n{ticket}").as_bytes(),
        &proof,
    )
    .unwrap();
    ticket.into()
}

pub async fn send<T: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<T>, data: Value) {
    ws.send(Message::Text(data.to_string().into()))
        .await
        .unwrap();
}
pub async fn read<T: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<T>) -> Value {
    let msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}
