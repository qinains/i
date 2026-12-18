mod share;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};
struct Viewer {
    assets: HashMap<String, (Bytes, String)>,
}
async fn viewer(State(app): State<Arc<Viewer>>, uri: Uri, h: HeaderMap) -> Response {
    if uri.query().is_some() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = uri.path();
    let name = path.strip_prefix("/s/").unwrap_or(&path[1..]);
    let Some((body, etag)) = app.assets.get(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let headers = [
        ("cache-control", "private, no-cache"),
        ("etag", etag.as_str()),
        (
            "content-type",
            if name.is_empty() {
                "text/html; charset=utf-8"
            } else {
                "text/javascript"
            },
        ),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; connect-src 'self' wss: ws:; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ];
    if h.get("if-none-match").is_some_and(|v| v == etag.as_str()) {
        (StatusCode::NOT_MODIFIED, headers).into_response()
    } else {
        (headers, body.clone()).into_response()
    }
}
#[tokio::main]
async fn main() {
    let limit = std::env::var("I_SHARE_SOCKET_LIMIT")
        .unwrap_or_else(|_| "512".into())
        .parse::<usize>()
        .unwrap();
    assert!((2..=65536).contains(&limit));
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "7466".into())
        .parse::<u16>()
        .unwrap();
    let files: Vec<String> =
        serde_json::from_slice(&std::fs::read("viewer.json").unwrap()).unwrap();
    let mut assets = HashMap::new();
    for file in files {
        assert!(
            file == "index.html"
                || file.strip_suffix(".mjs").is_some_and(|s| s
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
        );
        let bytes = std::fs::read(&file).unwrap();
        let tag = format!("\"{:x}\"", Sha256::digest(&bytes));
        assets.insert(
            if file == "index.html" {
                String::new()
            } else {
                file
            },
            (Bytes::from(bytes), tag),
        );
    }
    let router = share::router(limit, std::env::var("I_SHARE_MQTT").as_deref() != Ok("0"), None)
        .fallback_service(get(viewer).with_state(Arc::new(Viewer { assets })));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    println!("http://{}", listener.local_addr().unwrap());
    axum::serve(listener, router).await.unwrap();
}
