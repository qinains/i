mod hub;
mod mqtt;
use axum::{
    Router,
    body::Bytes,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, Uri},
    response::Response,
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use hub::Hub;
use serde_json::{Value, json};

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    time::{Instant, timeout},
};

#[derive(Clone)]
struct Out {
    tx: mpsc::Sender<(Message, OwnedSemaphorePermit)>,
    close: watch::Sender<bool>,
    bytes: Arc<Semaphore>,
}
fn size(msg: &Message) -> usize {
    match msg {
        Message::Text(s) => s.len(),
        Message::Binary(b) | Message::Ping(b) | Message::Pong(b) => b.len(),
        Message::Close(_) => 0,
    }
}
impl Out {
    fn stop(&self) {
        let _ = self.close.send(true);
    }
    fn send(&self, msg: Message) {
        let Ok(permit) = self.bytes.clone().try_acquire_many_owned(size(&msg) as u32) else {
            return self.stop();
        };
        if self.tx.try_send((msg, permit)).is_err() {
            self.stop();
        }
    }
    fn json(&self, v: Value) {
        self.send(Message::Text(v.to_string().into()));
    }
}
pub type Turn = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;
struct App {
    turn: Option<Turn>,
    hub: Mutex<Hub>,

    enabled: bool,
    limit: usize,
    data: Arc<Semaphore>,
    mqtt: Arc<Semaphore>,
}
async fn upgrade(
    State(app): State<Arc<App>>,
    uri: Uri,
    h: HeaderMap,
    mut ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    let denied = StatusCode::FORBIDDEN;
    let host = h.get("host").ok_or(denied)?.to_str().map_err(|_| denied)?;
    if h.get_all("origin").iter().count() > 1 {
        return Err(denied);
    }
    let origin = h
        .get("origin")
        .map(|v| v.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| denied)?;
    let local = host
        .parse::<axum::http::uri::Authority>()
        .is_ok_and(|a| matches!(a.host(), "localhost" | "127.0.0.1") && !host.contains('@'));
    if origin.as_ref().is_some_and(|s| {
        *s != format!("https://{host}") && !(local && *s == format!("http://{host}"))
    }) {
        return Err(denied);
    }
    if uri.query().is_some() {
        return Err(denied);
    }
    let path = uri.path().strip_prefix("/r/").ok_or(denied)?;
    let route = if path == "mqtt" {
        if !app.enabled || !h.get("sec-websocket-protocol").is_some_and(|v| v == "mqtt") {
            return Err(denied);
        }
        ws = ws.protocols(["mqtt"]);
        None
    } else {
        let (id, role) = path.split_once('/').ok_or(denied)?;
        if id.len() != 36
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || b"abcdef-".contains(&b))
            || !matches!(role, "host" | "guest")
        {
            return Err(denied);
        }
        Some((id.to_owned(), role == "host"))
    };
    let slot = if route.is_none() {
        &app.mqtt
    } else {
        &app.data
    }
    .clone()
    .try_acquire_owned()
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    // The local Caddy proxy overwrites X-Forwarded-For. Reject multi-hop
    // values; an untrusted browser field can never choose a quota bucket.
    let owner = if app.turn.is_some() && h.get_all("x-forwarded-for").iter().count() == 1 {
        h.get("x-forwarded-for")
            .and_then(|ip| ip.to_str().ok())
            .and_then(|s| s.parse::<std::net::IpAddr>().ok())
            .map(|ip| match ip.to_canonical() {
                std::net::IpAddr::V4(ip) => ip.to_string(),
                std::net::IpAddr::V6(ip) => {
                    std::net::Ipv6Addr::from(u128::from(ip) & (u128::MAX << 64)).to_string()
                }
            })
    } else {
        None
    };
    Ok(ws
        .max_frame_size(65536)
        .max_message_size(65536)
        .read_buffer_size(4096)
        .write_buffer_size(4096)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            serve(app, socket, route, origin, owner).await;
        }))
}
struct Rate {
    start: Instant,
    frames: usize,
    bytes: usize,
}
impl Rate {
    fn check(&mut self, n: usize, mqtt: bool) -> bool {
        if self.start.elapsed() >= Duration::from_secs(10) {
            self.start = Instant::now();
            self.frames = 0;
            self.bytes = 0;
        }
        self.frames += 1;
        self.bytes += n;
        if mqtt {
            self.frames <= 160 && self.bytes <= 262144
        } else {
            self.frames <= 4096 && self.bytes <= 16777216
        }
    }
}
async fn serve(
    app: Arc<App>,
    socket: WebSocket,
    route: Option<(String, bool)>,
    origin: Option<String>,
    owner: Option<String>,
) {
    let signal = route.is_none();
    let (tx, mut rx) = mpsc::channel(256);
    let (close, mut stopped) = watch::channel(false);
    let out = Out {
        tx,
        close,
        bytes: Arc::new(Semaphore::new(if signal { 131072 } else { 1048576 })),
    };
    let (mut writer, mut reader) = socket.split();
    let peer = if let Some((id, hosting)) = route {
        let user = app.hub.lock().unwrap().join(
            &id,
            hosting,
            origin.clone(),
            out.clone(),
            app.enabled,
            app.limit,
            owner,
        );
        if user.is_none() {
            let _ = writer.close().await;
            return;
        }
        user
    } else {
        None
    };
    let mut session: Option<(String, String, String)> = None;
    let mut rate = Rate {
        start: Instant::now(),
        frames: 0,
        bytes: 0,
    };
    let mut pending = Vec::new();
    let mut fragments = 0;
    let mut subscribed = false;
    let mut waiting = false;
    let mut ping = tokio::time::interval_at(
        Instant::now() + Duration::from_secs(25),
        Duration::from_secs(25),
    );
    let limit = Instant::now() + Duration::from_secs(8);
    let write = async {
        while let Some((msg, _permit)) = rx.recv().await {
            if !matches!(
                timeout(Duration::from_secs(10), writer.send(msg)).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    };
    let read = async {
        loop {
            let frame = tokio::select! {
                _ = tokio::time::sleep_until(limit), if signal && !subscribed => break,
                _ = ping.tick(), if !signal => {
                    if waiting { break; }
                    waiting = true;
                    out.send(Message::Ping(Bytes::new()));
                    continue;
                }
                packet = reader.next() => match packet {
                    Some(Ok(frame)) => frame,
                    _ => break,
                }
            };
            match frame {
                Message::Close(_) => break,
                Message::Pong(_) => {
                    waiting = false;
                    continue;
                }
                Message::Ping(data) => {
                    if !rate.check(data.len(), signal) {
                        break;
                    }
                    out.send(Message::Pong(data));
                    continue;
                }
                _ => {}
            }
            if let Some(id) = &peer {
                if !rate.check(size(&frame), false)
                    || app
                        .hub
                        .lock()
                        .unwrap()
                        .data(id, frame, app.enabled, app.turn.as_deref())
                        .is_none()
                {
                    break;
                }
                continue;
            }
            let Message::Binary(chunk) = frame else { break };
            fragments += 1;
            if chunk.is_empty() || fragments > 64 || pending.len() + chunk.len() > 131072 {
                break;
            }
            pending.extend_from_slice(&chunk);
            let mut offset = 0;
            loop {
                let bytes = &pending[offset..];
                let Ok(part) = mqtt::take(bytes) else { return };
                let Some((size, b)) = part else { break };
                if !rate.check(size, true) {
                    return;
                }
                let mut hub = app.hub.lock().unwrap();
                if let Some((id, client, up)) = &session {
                    if hub.packet(id, client, up, bytes[0], b).is_none() {
                        return;
                    }
                    subscribed = true;
                } else {
                    if bytes[0] != 16 {
                        return;
                    }
                    let Some((client, pass)) = mqtt::connect(b) else {
                        return;
                    };
                    let Some((id, up)) = hub.login(client, pass, &origin, out.clone()) else {
                        return;
                    };
                    session = Some((id, client.into(), up));
                    out.send(Message::Binary(vec![32, 2, 0, 0].into()));
                }
                fragments = 0;
                offset += size;
            }
            pending.drain(..offset);
            if pending.is_empty() && pending.capacity() > 4096 {
                pending = Vec::new();
            }
        }
    };
    tokio::select! {
        biased;
        _ = stopped.changed() => {},
        _ = write => {},
        _ = read => {},
    }
    let mut hub = app.hub.lock().unwrap();
    if let Some(id) = peer {
        hub.leave(&id);
    }
    if let Some((id, client, _)) = session {
        hub.detach(&id, &client);
    }
}
/// Anonymous invitation rooms have no access to Account sessions or TURN keys.
pub fn router(limit: usize, enabled: bool, turn: Option<Turn>) -> Router {
    assert!((2..=65536).contains(&limit));
    let app = Arc::new(App {
        hub: Mutex::default(),
        turn,

        enabled,
        limit,
        data: Arc::new(Semaphore::new(limit)),
        mqtt: Arc::new(Semaphore::new(limit)),
    });
    let sweep = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            sweep.hub.lock().unwrap().sweep();
        }
    });
    Router::new()
        .route("/r/{*path}", get(upgrade))
        .with_state(app)
}
