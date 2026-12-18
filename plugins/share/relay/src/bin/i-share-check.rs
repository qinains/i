use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt, future::try_join_all};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

fn assets(root: &Path) -> Result<Vec<String>> {
    let regular = |name: &str| -> Result<()> {
        let m = fs::symlink_metadata(root.join(name)).with_context(|| format!("Missing {name}"))?;
        ensure!(m.is_file() && m.len() > 0, "Invalid asset: {name}");
        Ok(())
    };
    regular("viewer.json")?;
    let names: Vec<String> = serde_json::from_slice(&fs::read(root.join("viewer.json"))?)?;
    let mut seen = std::collections::HashSet::new();
    for name in &names {
        ensure!(
            seen.insert(name.as_str())
                && (name == "index.html"
                    || name.strip_suffix(".mjs").is_some_and(|s| s
                        .starts_with(|c: char| c.is_ascii_lowercase())
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))),
            "Invalid manifest"
        );
        regular(name)?;
    }
    ensure!(
        seen.contains("index.html") && seen.contains("guest.mjs"),
        "Incomplete manifest"
    );
    Ok(names)
}

async fn socket(base: &Url, path: &str) -> Result<Socket> {
    let mut url = base.join(path)?;
    url.set_scheme(if base.scheme() == "https" {
        "wss"
    } else {
        "ws"
    })
    .unwrap();
    let mut req = url.as_str().into_client_request()?;
    req.headers_mut()
        .insert("origin", base.origin().ascii_serialization().parse()?);
    if path == "/r/mqtt" {
        req.headers_mut()
            .insert("sec-websocket-protocol", "mqtt".parse()?);
    }
    Ok(connect_async(req).await?.0)
}

async fn receive(s: &mut Socket) -> Result<Message> {
    loop {
        let m = s.next().await.context("Disconnected")??;
        if !matches!(m, Message::Ping(_) | Message::Pong(_)) {
            return Ok(m);
        }
    }
}
async fn event(s: &mut Socket, key: &str) -> Result<Value> {
    loop {
        let v: Value = serde_json::from_str(receive(s).await?.to_text()?)?;
        if v.get(key).is_some() {
            return Ok(v);
        }
    }
}
async fn send(s: &mut Socket, v: Value) -> Result<()> {
    s.send(Message::text(v.to_string())).await?;
    Ok(())
}

async fn mqtt(base: &Url, g: &Value) -> Result<()> {
    let mut s = socket(base, "/r/mqtt").await?;
    let id = g["clientId"].as_str().context("Missing client ID")?;
    let scope = g["scope"].as_str().context("Missing scope")?;
    let ticket = g["ticket"].as_str().context("Missing ticket")?;
    ensure!(
        (id.len(), scope.len(), ticket.len()) == (22, 22, 43),
        "Invalid MQTT grant"
    );
    // All three probe packets fit a single MQTT remaining-length byte.
    let mut connect = vec![0, 4, b'M', b'Q', b'T', b'T', 4, 194, 0, 40];
    for field in [id, "i-share", ticket] {
        connect.extend([0, field.len() as u8]);
        connect.extend(field.as_bytes());
    }
    let topic = format!("i-share/v1/{scope}/{id}/down");
    let mut sub = vec![0, 1, 0, topic.len() as u8];
    sub.extend(topic.as_bytes());
    sub.push(0);
    for (header, body, ack) in [
        (0x10, connect, vec![32, 2, 0, 0]),
        (0x82, sub, vec![144, 3, 0, 1, 0]),
        (192, vec![], vec![208, 0]),
    ] {
        let mut frame = vec![header, body.len() as u8];
        frame.extend(body);
        s.send(Message::binary(frame)).await?;
        let mut reply = receive(&mut s).await?;
        // The relay publishes presence immediately after SUBACK, before PINGRESP.
        while header == 192 && matches!(&reply, Message::Binary(b) if b.first() == Some(&0x30)) {
            reply = receive(&mut s).await?;
        }
        ensure!(
            reply == Message::binary(ack),
            "MQTT handshake failed at {header}"
        );
    }
    Ok(())
}

async fn room(base: &Url) -> Result<()> {
    let id = Uuid::new_v4();
    let mut h = socket(base, &format!("/r/{id}/host")).await?;
    let ready = event(&mut h, "ready").await?;
    ensure!(
        ready["binary"] == true && ready["peerClose"] == true,
        "Missing relay capabilities"
    );
    if ready["mqtt"] == true {
        send(&mut h, json!({"signal":"ticket"})).await?;
        mqtt(base, &event(&mut h, "ticket").await?).await?;
    }
    let mut g = socket(base, &format!("/r/{id}/guest")).await?;
    let hello = event(&mut g, "ready").await?;
    let peer = hello["ready"].as_str().context("Missing peer")?;
    let probe = Uuid::new_v4().to_string();
    send(&mut g, json!({"data":probe})).await?;
    let reply = event(&mut h, "data").await?;
    ensure!(
        reply["peer"] == peer && reply["data"] == probe,
        "Host mismatch"
    );
    send(&mut h, json!({"peer":peer,"data":probe})).await?;
    ensure!(
        event(&mut g, "data").await?["data"] == probe,
        "Guest mismatch"
    );
    let packet = Message::binary(format!("{peer}{probe}").into_bytes());
    g.send(packet.clone()).await?;
    ensure!(receive(&mut h).await? == packet, "Host binary mismatch");
    h.send(packet.clone()).await?;
    ensure!(receive(&mut g).await? == packet, "Guest binary mismatch");
    send(&mut h, json!({"close":peer})).await?;
    ensure!(
        event(&mut h, "close").await?["close"] == peer,
        "Close mismatch"
    );
    Ok(())
}

async fn check(root: &Path, base: &Url) -> Result<()> {
    let names = assets(root)?;
    let http = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6))
        .build()?;
    let http = &http;
    try_join_all(names.iter().map(|name| async move {
        let url = base.join(if name == "index.html" { "." } else { name })?;
        let mut response = http.get(url).send().await?;
        let bytes = fs::read(root.join(name))?;
        let mut rest = &bytes[..];
        while let Some(chunk) = response.chunk().await? {
            rest = rest
                .strip_prefix(chunk.as_ref())
                .with_context(|| format!("Unexpected deployed asset: {name}"))?;
        }
        ensure!(
            response.status().is_success() && rest.is_empty(),
            "Unexpected deployed asset: {name}"
        );
        Ok::<_, anyhow::Error>(())
    }))
    .await?;
    timeout(Duration::from_secs(8), room(base))
        .await
        .context("WebSocket timeout")?
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = args.next().context("Expected release directory")?;
    let root = Path::new(&dir);
    let Some(address) = args.next() else {
        assets(root)?;
        return Ok(());
    };
    let base = Url::parse(&address)?;
    ensure!(
        base.scheme() == "https"
            || (base.scheme() == "http"
                && matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
        "HTTPS required"
    );
    for delay in [500, 1000, 2000] {
        if check(root, &base).await.is_ok() {
            return Ok(());
        }
        sleep(Duration::from_millis(delay)).await;
    }
    check(root, &base).await
}
