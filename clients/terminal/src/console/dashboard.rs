use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, BufWriter, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    process::Command,
    sync::{Arc, Mutex, Weak, mpsc},
    time::Duration,
};

mod capture;
pub(super) type Samples = Arc<Mutex<capture::Capture>>;

#[derive(Default)]
struct Snapshot {
    usage: String,
    enabled: bool,
    samples: Option<Samples>,
    last: Option<u64>,
    listeners: Vec<Listener>,
}

struct Listener {
    alive: Weak<()>,
    wake: mpsc::SyncSender<()>,
}

impl Snapshot {
    fn subscribe(&mut self) -> Option<(Arc<()>, mpsc::Receiver<()>)> {
        self.listeners
            .retain(|listener| listener.alive.strong_count() > 0);
        if self.listeners.len() >= 4 {
            return None;
        }
        let alive = Arc::new(());
        let (wake, rx) = mpsc::sync_channel(1);
        self.listeners.push(Listener {
            alive: Arc::downgrade(&alive),
            wake,
        });
        Some((alive, rx))
    }
}

pub(super) struct Dashboard {
    url: String,
    address: SocketAddr,
    state: Arc<Mutex<Snapshot>>,
    stop: std::sync::mpsc::Sender<()>,
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        // Wake a blocking accept without polling the listener while idle.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(100));
    }
}

impl Dashboard {
    pub(super) fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let host = address.to_string();
        let (stop, stopped) = std::sync::mpsc::channel();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let url = format!("http://{host}/#{token}");
        let state = Arc::new(Mutex::new(Snapshot::default()));
        let worker = Arc::downgrade(&state);
        std::thread::Builder::new()
            .name("i-local-dashboard".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopped.try_recv().is_ok() {
                        break;
                    }
                    let Some(state) = worker.upgrade() else { break };
                    match stream {
                        Ok(stream) => {
                            let _ = serve(stream, &host, &token, &nonce, &state);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            url,
            state,
            address,
            stop,
        })
    }

    pub(super) fn sync(&self, usage: String, enabled: bool, samples: Option<Samples>) {
        let last = samples
            .as_ref()
            .and_then(|rows| rows.lock().unwrap().rows.back()?.get("sequence")?.as_u64());
        let mut state = self.state.lock().unwrap();
        let changed = state.usage != usage || state.enabled != enabled || state.last != last;
        state.usage = usage;
        state.enabled = enabled;
        state.samples = samples;
        state.last = last;
        if changed {
            state.listeners.retain(|listener| {
                !matches!(
                    listener.wake.try_send(()),
                    Err(std::sync::mpsc::TrySendError::Disconnected(_))
                )
            });
        }
    }

    pub(super) fn open(&self) -> std::io::Result<()> {
        open_url(&self.url)
    }

    pub(super) fn url(&self) -> &str {
        &self.url
    }
}

pub(crate) fn open_url(url: &str) -> std::io::Result<()> {
    let mut command = if cfg!(target_os = "windows") {
        Command::new("rundll32.exe")
    } else if cfg!(target_os = "macos") {
        Command::new("/usr/bin/open")
    } else {
        Command::new("xdg-open")
    };
    if cfg!(target_os = "windows") {
        command.arg("url.dll,FileProtocolHandler");
    }
    let mut child = command
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn serve(
    mut stream: TcpStream,
    host: &str,
    token: &str,
    nonce: &str,
    state: &Arc<Mutex<Snapshot>>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    let mut reader = BufReader::new(&mut stream).take(8192);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let request = line.trim().to_owned();
    let mut valid_host = false;
    let mut authorized = false;
    let mut after = 0;
    let mut live = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("host") {
                valid_host = value.trim() == host;
            }
            if name.eq_ignore_ascii_case("x-i-dashboard") {
                authorized = value.trim() == token;
            } else if name.eq_ignore_ascii_case("x-i-after") {
                after = value.trim().parse::<u64>().unwrap_or(0);
            } else if name.eq_ignore_ascii_case("x-i-live") {
                live = value.trim() == "1";
            }
        }
    }
    let (status, mime, body) = match (valid_host, request.as_str(), authorized) {
        (true, "GET / HTTP/1.1", _) => (
            "200 OK",
            "text/html; charset=utf-8",
            include_str!("dashboard.html")
                .replace("@NONCE@", nonce)
                .replace("@STYLE@", include_str!("dashboard/style.css"))
                .replace(
                    "@MARKDOWN@",
                    &include_str!("../../../../plugins/share/markdown.mjs")
                        .replace("export function ", "function "),
                )
                .replace(
                    "@SCRIPT@",
                    concat!(
                        include_str!("dashboard/metrics.js"),
                        "\n",
                        include_str!("dashboard/view.js"),
                        "\n",
                        include_str!("dashboard/folds.js"),
                        "\n",
                        include_str!("dashboard/stream.js")
                    ),
                ),
        ),
        (true, "GET /data HTTP/1.1", true) => {
            let subscription = live.then(|| state.lock().unwrap().subscribe()).flatten();
            if let Some((alive, rx)) = subscription {
                let weak = Arc::downgrade(state);
                std::thread::Builder::new()
                    .name("i-dashboard-stream".into())
                    .spawn(move || {
                        let _alive = alive;
                        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n")?;
                        stream_updates(stream, weak, after, rx, Duration::from_secs(15))
                    })?;
                return Ok(());
            }
            (
                "200 OK",
                "application/json",
                delta(state, after).to_string(),
            )
        }
        (true, path, true) if path.starts_with("GET /raw/") => {
            let raw = path
                .strip_prefix("GET /raw/")
                .and_then(|s| s.strip_suffix(" HTTP/1.1"))
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|seq| {
                    let state = state.lock().unwrap();
                    if !state.enabled {
                        return None;
                    }
                    let samples = state.samples.as_ref()?;
                    let capture = samples.lock().unwrap();
                    capture.bodies.get(&seq).cloned()
                });
            match raw {
                Some(body) => ("200 OK", "application/json", body),
                None => ("404 Not Found", "text/plain", String::new()),
            }
        }
        _ => ("404 Not Found", "text/plain", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; connect-src 'self'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; frame-ancestors 'none'; base-uri 'none'\r\n\r\n{body}",
        body.len()
    )
}

fn stream_updates(
    stream: impl Write,
    state: Weak<Mutex<Snapshot>>,
    mut after: u64,
    rx: mpsc::Receiver<()>,
    heartbeat: Duration,
) -> std::io::Result<()> {
    let mut out = BufWriter::new(stream);
    loop {
        {
            let Some(snapshot) = state.upgrade() else {
                return Ok(());
            };
            let frame = delta(&snapshot, after);
            drop(snapshot);
            after = frame["samples"]
                .as_array()
                .and_then(|rows| rows.last())
                .and_then(|row| row["sequence"].as_u64())
                .unwrap_or(after);
            writeln!(out, "{frame}")?;
            out.flush()?;
        }
        loop {
            match rx.recv_timeout(heartbeat) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    writeln!(out)?;
                    out.flush()?;
                }
            }
        }
    }
}

fn delta(state: &Mutex<Snapshot>, after: u64) -> Value {
    let (usage, enabled, queue) = {
        let state = state.lock().unwrap();
        (state.usage.clone(), state.enabled, state.samples.clone())
    };
    let (origin, first, samples, folds, totals, recording, recording_error) = queue
        .filter(|_| enabled)
        .map(|queue| {
            let capture = queue.lock().unwrap();
            let rows = &capture.rows;
            let first = rows.front().and_then(|v| v["sequence"].as_u64());
            let delta = rows
                .iter()
                .filter(|v| v["sequence"].as_u64().is_some_and(|id| id > after))
                .cloned()
                .collect::<Vec<_>>();
            (
                capture.origin,
                first,
                delta,
                capture
                    .folds
                    .iter()
                    .filter(|v| v["sequence"].as_u64().is_some_and(|id| id > after))
                    .cloned()
                    .collect(),
                json!(capture.totals),
                capture.recording(),
                capture.recording_error.clone(),
            )
        })
        .unwrap_or_default();
    let mut frame = json!({"usage":usage,"enabled":enabled,"origin":origin,"first":first,"recording":recording,"recording_error":recording_error});
    frame["samples"] = Value::Array(samples);
    frame["folds"] = Value::Array(folds);
    frame["totals"] = totals;
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires plugins/verify Playwright and Chromium"]
    fn embedded_dashboard_in_chromium() -> std::io::Result<()> {
        let dashboard = Dashboard::start()?;
        let queue = Samples::default();
        let append = |id, sequence, model| {
            queue.lock().unwrap().push(json!({
                "sequence":sequence, "stage":"metrics.turn",
                "body":{"model":model,"requests":1,"verified":true,"failed":false}
            }));
            dashboard.sync(format!("turn {id}"), true, Some(queue.clone()));
        };
        append(1, 1, "first-model");
        let mut browser = Command::new("node")
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugins/verify"))
            .arg("dashboard-live.mjs")
            .env("I_TEST_DASHBOARD_URL", dashboard.url())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        // Advance only after Chromium has rendered each frame.
        let mut lines = BufReader::new(browser.stdout.take().unwrap()).lines();
        let first = lines.next().transpose()?;
        {
            let mut capture = queue.lock().unwrap();
            capture.debug = true;
            capture.push(json!({"sequence":2,"stage":"debug.fold","body":{
                "event":"summary","retained":0,"tail":0,
                "before":{"total":2,"bytes":300,"rows":[[1,"user",100,0],[2,"reply",200,0]]},
                "after":{"total":1,"bytes":80,"rows":[[1,"system",80,0]]}
            }}));
            capture.push(json!({"sequence":3,"stage":"debug.fold","body":{
                "event":"edit","retained":4,"tail":2,
                "before":{"total":8,"bytes":6144,"rows":[
                    [1,"user",120,1],[2,"reply",60,0],[3,"call",100,0],[4,"tool",3872,0],
                    [5,"reply",1500,0],[6,"user",212,3],[7,"call",80,4],[8,"tool",200,5]]},
                "after":{"total":7,"bytes":1024,"rows":[
                    [1,"user",120,1],[2,"reply",240,0],[3,"user",212,6],[4,"call",80,7],
                    [5,"tool",200,8],[6,"call",80,0],[7,"tool",92,0]]}
            }}));
        }
        append(2, 4, "second-model");
        let second = lines.next().transpose()?;
        dashboard.sync(String::new(), false, None);
        let disabled = lines.next().transpose()?;
        dashboard.sync("reopened".into(), true, Some(Samples::default()));
        let status = browser.wait()?;
        assert_eq!(first.as_deref(), Some("loaded"));
        assert_eq!(second.as_deref(), Some("appended"));
        assert_eq!(disabled.as_deref(), Some("disabled"));
        assert!(status.success(), "{status}");
        Ok(())
    }

    #[test]
    fn fold_deltas_outlive_tool_noise_but_not_debug_or_session() {
        let dashboard = Dashboard::start().unwrap();
        let queue = Samples::default();
        {
            let mut capture = queue.lock().unwrap();
            for id in 1..=15 {
                capture.debug = id > 1;
                capture.push(json!({"sequence":id,"stage":"debug.fold","body":{
                    "event":"fold","before":{"total":1,"rows":[[1,"tool",302,0]]},
                    "after":{"total":0,"rows":[]},"retained":0,"tail":0
                }}));
                if id == 1 {
                    assert!(capture.folds.is_empty());
                }
            }
            assert_eq!(capture.rows.back().unwrap()["body"]["before"], 1);
            for sequence in 16..=80 {
                capture.push(json!({"sequence":sequence}));
            }
        }
        dashboard.sync(String::new(), true, Some(queue.clone()));
        let frame = delta(&dashboard.state, 0);
        assert_eq!(frame["first"], 33);
        assert_eq!(frame["folds"].as_array().unwrap().len(), 12);
        assert_eq!(frame["folds"][0]["sequence"], 4);
        assert_eq!(frame["folds"][0]["before"]["rows"][0][2], 302);
        assert_eq!(
            delta(&dashboard.state, 14)["folds"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(delta(&dashboard.state, 15)["folds"], json!([]));
        dashboard.sync(String::new(), false, Some(queue));
        assert_eq!(delta(&dashboard.state, 0)["folds"], json!([]));
        dashboard.sync(String::new(), true, Some(Samples::default()));
        assert_eq!(delta(&dashboard.state, 0)["folds"], json!([]));
    }

    #[test]
    fn capture_origin_survives_eviction_but_not_session_switch() {
        let dashboard = Dashboard::start().unwrap();
        let queue = Samples::default();
        for sequence in 1..=100 {
            queue.lock().unwrap().push(json!({"sequence":sequence}));
        }
        dashboard.sync(String::new(), true, Some(queue));
        let page = delta(&dashboard.state, 2);
        assert_eq!(page["first"], 53);
        assert_eq!(page["origin"], 1);
        let other = Samples::default();
        other.lock().unwrap().push(json!({"sequence":101}));
        dashboard.sync(String::new(), true, Some(other));
        assert_eq!(delta(&dashboard.state, 100)["origin"], 101);
        dashboard.sync(String::new(), false, None);
        assert!(delta(&dashboard.state, 101)["origin"].is_null());
    }

    #[test]
    fn subscribing_does_not_wake_other_tabs_and_reclaims_closed_slots() {
        let mut state = Snapshot::default();
        let mut tabs: Vec<_> = (0..4).map(|_| state.subscribe().unwrap()).collect();
        assert!(state.subscribe().is_none());
        tabs.pop();
        assert!(state.subscribe().is_some());
        for (_, rx) in tabs {
            assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        }
    }

    #[test]
    fn idle_stream_sends_only_blank_heartbeats() {
        let state = Arc::new(Mutex::new(Snapshot::default()));
        let (tx, rx) = mpsc::sync_channel(1);
        let (mut socket, reader) = {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            (client, listener.accept().unwrap().0)
        };
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let weak = Arc::downgrade(&state);
        let worker = std::thread::spawn(move || {
            stream_updates(&mut socket, weak, 0, rx, Duration::from_millis(10))
        });
        let mut lines = BufReader::new(reader).lines().map(Result::unwrap);
        assert!(lines.next().unwrap().contains("samples"));
        assert_eq!(lines.next().unwrap(), "");
        assert_eq!(lines.next().unwrap(), "");
        drop(tx);
        worker.join().unwrap().unwrap();
    }

    #[test]
    fn live_stream_wakes_on_append_and_clears_on_disable() {
        let dashboard = Dashboard::start().unwrap();
        let (url, token) = dashboard.url().split_once("/#").unwrap();
        let host = url.strip_prefix("http://").unwrap();
        let queue = Samples::default();
        queue.lock().unwrap().push(json!({"sequence":1}));
        dashboard.sync(String::new(), true, Some(queue.clone()));
        let mut socket = TcpStream::connect(host).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "GET /data HTTP/1.1\r\nHost: {host}\r\nX-i-Dashboard: {token}\r\nX-i-Live: 1\r\n\r\n"
        )
        .unwrap();
        let mut lines = BufReader::new(socket).lines().map(Result::unwrap);
        assert!(
            lines
                .by_ref()
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .iter()
                .any(|line| line.contains("application/x-ndjson"))
        );
        let mut next = || serde_json::from_str::<Value>(&lines.next().unwrap()).unwrap();
        assert_eq!(next()["samples"][0]["sequence"], 1);
        queue.lock().unwrap().push(json!({"sequence":2}));
        dashboard.sync(String::new(), true, Some(queue));
        assert_eq!(next()["samples"], json!([{"sequence":2}]));
        dashboard.sync(String::new(), false, None);
        assert_eq!(next()["enabled"], false);
    }

    #[test]
    fn dashboard_serves_live_data_only_to_the_local_capability() {
        let dashboard = Dashboard::start().unwrap();
        let (url, token) = dashboard.url().split_once("/#").unwrap();
        let host = url.strip_prefix("http://").unwrap();
        let fetch = |path: &str, header: &str, authority: &str| {
            let mut stream = TcpStream::connect(host).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: {authority}\r\nX-i-Dashboard: {header}\r\n\r\n"
            )
            .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        };
        let page = fetch("/", "", host);
        assert!(!page.contains(token));
        assert!(page.contains("function markdown(source)"));
        assert!(!page.contains("export function markdown"));
        assert!(!page.contains("@MARKDOWN@"));
        assert!(fetch("/data", "", host).starts_with("HTTP/1.1 404"));
        assert!(fetch("/data", token, "example.invalid").starts_with("HTTP/1.1 404"));
        dashboard.sync("usage fixture".into(), true, None);
        let response = fetch("/data", token, host);
        assert!(response.contains("Cache-Control: no-store") && response.contains("usage fixture"));
        let queue = Samples::default();
        queue.lock().unwrap().push(json!({"sequence":1}));
        queue.lock().unwrap().push(json!({"sequence":2}));
        dashboard.sync(String::new(), true, Some(queue.clone()));
        let response = fetch("/data", &format!("{token}\r\nX-i-After: 1"), host);
        let data: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(data["first"], 1);
        assert_eq!(data["samples"], json!([{"sequence":2}]));
        let raw = json!({"prompt":"x".repeat(100_000),"signature":"synthetic"}).to_string();
        queue.lock().unwrap().debug = true;
        queue
            .lock()
            .unwrap()
            .push(json!({"sequence":3,"raw_body":raw}));
        assert!(!fetch("/data", token, host).contains("synthetic"));
        assert!(fetch("/raw/3", "", host).starts_with("HTTP/1.1 404"));
        assert!(fetch("/raw/3", token, "example.invalid").starts_with("HTTP/1.1 404"));
        assert_eq!(
            fetch("/raw/3", token, host)
                .split_once("\r\n\r\n")
                .unwrap()
                .1,
            raw
        );
        dashboard.sync(String::new(), false, Some(queue));
        assert!(fetch("/raw/3", token, host).starts_with("HTTP/1.1 404"));
        assert!(!fetch("/data", token, host).contains("sequence"));
    }
}
