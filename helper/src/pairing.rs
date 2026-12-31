//! The unauthenticated socket handles one bounded challenge. A successful
//! exchange grants one short-lived ticket for either an upgrade or a download.
use axum::extract::ws::{Message, WebSocket};
use ferrocode_core::protocol::PROTOCOL_VERSION;
use ferrocode_native::random::{bytes, hex};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;

#[derive(Serialize, Deserialize)]
struct Device {
    id: String,
    origin: String,
    label: String,
    key: [u8; 32],
}
struct Ticket {
    id: String,
    purpose: String,
    issued: Instant,
}
#[derive(Default)]
struct Registry {
    devices: HashMap<String, (Device, watch::Sender<()>)>,
    tickets: HashMap<String, Ticket>,
    attempts: VecDeque<Instant>,
    reset: u64,
}
pub struct Access {
    dir: PathBuf,
    state: Mutex<Registry>,
    notify: Box<dyn Fn(Value) + Send + Sync>,
    pub slots: tokio::sync::Semaphore,
}
pub type Lease = watch::Receiver<()>;
fn valid_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|x| x.is_ascii_hexdigit())
}
fn emit(msg: Value) {
    // Dedicated local channel to the companion or the CLI, never the log bus.
    let _ = writeln!(std::io::stdout().lock(), "FERROCODE {msg}");
}
impl Access {
    pub fn open(data: &Path) -> Result<Arc<Self>, String> {
        let dir = data.join("paired-v4");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let mut state = Registry::default();
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
            let id = entry.file_name().to_string_lossy().into_owned();
            if !valid_id(&id) {
                continue;
            }
            let Ok(file) = fs::File::open(entry.path()) else {
                continue;
            };
            let Ok(device) = serde_json::from_reader::<_, Device>(file) else {
                continue;
            };
            if device.id == id {
                state.devices.insert(id, (device, watch::channel(()).0));
            }
        }
        Ok(Arc::new(Self {
            dir,
            state: Mutex::new(state),
            notify: Box::new(emit),
            slots: tokio::sync::Semaphore::new(16),
        }))
    }
    #[cfg(test)]
    pub(crate) fn capture(&mut self, sink: impl Fn(Value) + Send + Sync + 'static) {
        self.notify = Box::new(sink);
    }
    fn list(&self, state: &Registry) {
        let devices: Vec<_> = state
            .devices
            .values()
            .map(|(d, _)| json!({"id":d.id,"origin":d.origin,"label":d.label}))
            .collect();
        (self.notify)(json!({"devices":devices}));
    }
    pub fn control(self: &Arc<Self>, stop: tokio::sync::oneshot::Sender<()>) {
        self.list(&self.state.lock().unwrap());
        let access = Arc::downgrade(self);
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                let Some(access) = access.upgrade() else {
                    break;
                };
                if line == "shutdown" {
                    let _ = stop.send(());
                    return;
                }
                if let Some(id) = line.strip_prefix("revoke ") {
                    if access.revoke(id).is_err() {
                        (access.notify)(
                            json!({"error":"Could not revoke browser. Check storage permissions."}),
                        );
                    }
                }
            }
        });
    }
    pub(crate) fn revoke(&self, id: &str) -> Result<(), String> {
        let mut r = self.state.lock().unwrap();
        r.reset += 1;
        let ids: Vec<_> = r
            .devices
            .keys()
            .filter(|k| id == "all" || *k == id)
            .cloned()
            .collect();
        for key in ids {
            match fs::remove_file(self.dir.join(&key)) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string()),
            }
            // Dropping the sender wakes every reader and writer for this browser.
            r.devices.remove(&key);
            r.tickets.retain(|_, t| t.id != key);
        }
        self.list(&r);
        Ok(())
    }
    fn begin(&self) -> Option<u64> {
        let mut r = self.state.lock().unwrap();
        r.attempts.retain(|t| t.elapsed() < Duration::from_secs(60));
        if r.attempts.len() >= 6 || r.devices.len() >= 64 {
            return None;
        }
        r.attempts.push_back(Instant::now());
        Some(r.reset)
    }
    fn enroll(&self, epoch: u64, d: Device) -> Result<(), String> {
        let mut r = self.state.lock().unwrap();
        if epoch != r.reset || r.devices.len() >= 64 {
            return Err("cancelled".into());
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(self.dir.join(&d.id))
            .map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, &d).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        r.devices.insert(d.id.clone(), (d, watch::channel(()).0));
        self.list(&r);
        Ok(())
    }
    fn authorize(&self, origin: &str, nonce: &str, req: Proof) -> Option<Value> {
        let mut r = self.state.lock().unwrap();
        let d = &r.devices.get(&req.id)?.0;
        if d.origin != origin
            || !valid_id(&req.client)
            || (req.purpose != "ws" && !req.purpose.starts_with("download/"))
        {
            return None;
        }
        let key = hmac::Key::new(hmac::HMAC_SHA256, &d.key);
        let context = format!("{origin}\n{nonce}\n{}\n{}", req.client, req.purpose);
        hmac::verify(&key, format!("browser\n{context}").as_bytes(), &req.proof).ok()?;
        let ticket = hex::<32>().ok()?;
        let tag = hmac::sign(&key, format!("helper\n{context}\n{ticket}").as_bytes());
        r.tickets
            .retain(|_, t| t.issued.elapsed() < Duration::from_secs(15));
        if r.tickets.len() >= 256 {
            return None;
        }
        r.tickets.insert(
            ticket.clone(),
            Ticket {
                id: req.id,
                purpose: req.purpose,
                issued: Instant::now(),
            },
        );
        Some(json!({"ticket":ticket,"proof":tag.as_ref()}))
    }
    pub fn take(&self, origin: &str, purpose: &str, ticket: &str) -> Option<Lease> {
        let mut r = self.state.lock().unwrap();
        let t = r.tickets.remove(ticket)?;
        let (d, tx) = r.devices.get(&t.id)?;
        (d.origin == origin && t.purpose == purpose && t.issued.elapsed() < Duration::from_secs(15))
            .then(|| tx.subscribe())
    }
    pub async fn handshake(&self, mut socket: WebSocket, origin: String) {
        let result =
            tokio::time::timeout(Duration::from_secs(95), self.exchange(&mut socket, &origin))
                .await;
        let response = match result {
            Ok(Ok(value)) => value,
            Ok(Err(reason)) => json!({"error":reason}),
            Err(_) => json!({"error":"expired"}),
        };
        let _ = send(&mut socket, response).await;
    }
    async fn exchange(&self, ws: &mut WebSocket, origin: &str) -> Result<Value, &'static str> {
        let nonce = hex::<32>().map_err(|_| "unavailable")?;
        send(ws, json!({"protocol":PROTOCOL_VERSION,"nonce":nonce})).await?;
        let mut msg = receive(ws, 8).await?;
        if msg["protocol"] != PROTOCOL_VERSION {
            return Err("version");
        }
        if msg["pair"] == true {
            let epoch = self.begin().ok_or("limited")?;
            let id = hex::<16>().map_err(|_| "unavailable")?;
            let code = format!(
                "{:08}",
                u32::from_le_bytes(bytes().map_err(|_| "unavailable")?) % 100_000_000
            );
            let label = match msg["label"].as_str() {
                Some("Chrome" | "Firefox" | "Safari" | "Edge") => msg["label"].as_str().unwrap(),
                _ => "Browser",
            }
            .to_string();
            let request = &id[..6];
            (self.notify)(json!({"origin":origin,"request":request,"label":label,"code":code}));
            send(ws, json!({"request":request})).await?;
            // This code exists only in this socket's task. One guess, at most 75s.
            let answer = receive(ws, 75).await;
            (self.notify)(json!({"finished":request}));
            if answer?["code"] != code {
                return Err("invalid");
            }
            let key = bytes::<32>().map_err(|_| "unavailable")?;
            self.enroll(
                epoch,
                Device {
                    id: id.clone(),
                    origin: origin.into(),
                    label,
                    key,
                },
            )
            .map_err(|_| "storage")?;
            send(ws, json!({"id":id,"key":key})).await?;
            msg = receive(ws, 8).await?;
        }
        let proof = serde_json::from_value(msg).map_err(|_| "invalid")?;
        self.authorize(origin, &nonce, proof).ok_or("revoked")
    }
}
#[derive(Deserialize)]
struct Proof {
    id: String,
    client: String,
    purpose: String,
    proof: Vec<u8>,
}
async fn send(ws: &mut WebSocket, value: Value) -> Result<(), &'static str> {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .map_err(|_| "closed")
}
async fn receive(ws: &mut WebSocket, seconds: u64) -> Result<Value, &'static str> {
    match tokio::time::timeout(Duration::from_secs(seconds), ws.recv()).await {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str(&text).map_err(|_| "invalid"),
        _ => Err("expired"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tickets_are_bound_single_use_and_revocable() {
        let path = std::env::temp_dir().join(hex::<16>().unwrap());
        let access = Access::open(&path).unwrap();
        let id = hex::<16>().unwrap();
        let origin = "https://editor.example";
        let key = bytes::<32>().unwrap();
        access
            .enroll(
                0,
                Device {
                    id: id.clone(),
                    origin: origin.into(),
                    label: "Chrome".into(),
                    key,
                },
            )
            .unwrap();
        drop(access);
        let access = Access::open(&path).unwrap();
        let make = |purpose: &str| {
            let client = hex::<16>().unwrap();
            let tag = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, &key),
                format!("browser\n{origin}\nnonce\n{client}\n{purpose}").as_bytes(),
            );
            let req = Proof {
                id: id.clone(),
                client,
                purpose: purpose.into(),
                proof: tag.as_ref().to_vec(),
            };
            access.authorize(origin, "nonce", req).unwrap()["ticket"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert!(access
            .take("https://other.example", "ws", &make("ws"))
            .is_none());
        assert!(access.take(origin, "download/a", &make("ws")).is_none());
        let ticket = make("ws");
        let lease = access.take(origin, "ws", &ticket).unwrap();
        assert!(access.take(origin, "ws", &ticket).is_none());
        let expired = make("ws");
        access
            .state
            .lock()
            .unwrap()
            .tickets
            .get_mut(&expired)
            .unwrap()
            .issued -= Duration::from_secs(20);
        assert!(access.take(origin, "ws", &expired).is_none());
        let pending = make("download/b");
        for _ in 0..6 {
            assert_eq!(access.begin(), Some(0));
        }
        assert_eq!(access.begin(), None);
        access.revoke(&id).unwrap();
        assert!(lease.has_changed().is_err());
        assert!(access.take(origin, "download/b", &pending).is_none());
        assert!(Access::open(&path)
            .unwrap()
            .state
            .lock()
            .unwrap()
            .devices
            .is_empty());
        fs::remove_dir_all(path).unwrap();
    }
}
