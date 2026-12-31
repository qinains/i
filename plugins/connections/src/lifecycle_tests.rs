use super::*;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use hyper::{body::Incoming, server::conn::http1, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use jsonwebtoken::{encode, EncodingKey, Header};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};
use tokio_rustls::{rustls, TlsAcceptor};

#[derive(Default)]
struct Exchange {
    nonce: String,
    challenge: String,
    requests: Vec<(String, String, String)>,
    affinity: Vec<Option<String>>,
    inference_peers: Vec<std::net::SocketAddr>,
    inference_versions: Vec<hyper::Version>,
    refreshes: usize,
    reject_refresh: bool,
    refresh_503_body: Option<&'static str>,
    refresh_retry_after: Option<&'static str>,
    reject_jwks: bool,
    jwks_retry_after: Option<&'static str>,
    reject_code: bool,
    wrong_subject: bool,
    inference_status: u16,
    json_response: bool,
    inference_mime: Option<&'static str>,
    omit_inference_content_type: bool,
    inference_body: Option<&'static str>,
    interrupted_sse: Option<String>,
}
struct Fixture {
    http: reqwest::Client,
    exchange: Arc<Mutex<Exchange>>,
    task: tokio::task::JoinHandle<()>,
    _keys: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn openssl_program() -> PathBuf {
    // Do not resolve `bash` on Windows: it may be WSL rather than Git Bash.
    #[cfg(windows)]
    for root in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(root) {
            for relative in ["Git/usr/bin/openssl.exe", "Git/mingw64/bin/openssl.exe"] {
                let candidate = PathBuf::from(&root).join(relative);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from("openssl")
}

fn openssl_command(directory: &Path) -> Command {
    let mut command = Command::new(openssl_program());
    command
        .current_dir(directory)
        .env("HOME", directory)
        .env("USERPROFILE", directory)
        // OpenSSL documents the empty string as disabling configuration loading.
        .env("OPENSSL_CONF", "")
        .env_remove("OPENSSL_CONF_INCLUDE")
        .env_remove("OPENSSL_MODULES")
        .env_remove("OPENSSL_ENGINES")
        .env_remove("RANDFILE");
    command
}

fn openssl(directory: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = openssl_command(directory)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("Native OpenSSL is required for ephemeral OAuth test keys");
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "ephemeral OpenSSL {} failed ({}): {}",
        args[0],
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn ephemeral_signing_keys(directory: &Path) -> (EncodingKey, Value) {
    let pem = openssl(directory, &["genrsa", "2048"], b"");
    let signing = EncodingKey::from_rsa_pem(&pem).unwrap();
    let modulus =
        String::from_utf8(openssl(directory, &["rsa", "-noout", "-modulus"], &pem)).unwrap();
    let hex = modulus.trim().strip_prefix("Modulus=").unwrap();
    let modulus: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let jwks = json!({"keys":[{"kty":"RSA","kid":"ephemeral","alg":"RS256","use":"sig","n":URL_SAFE_NO_PAD.encode(modulus),"e":"AQAB"}]});
    (signing, jwks)
}

#[test]
fn ephemeral_key_generation_is_native_path_safe_and_verifiable() {
    let directory = tempfile::Builder::new()
        .prefix("oauth key \u{6d4b}\u{8bd5} ")
        .tempdir()
        .unwrap();
    let command = openssl_command(directory.path());
    let program = Path::new(command.get_program()).file_stem().unwrap();
    assert_eq!(
        program, "openssl",
        "ephemeral key generation must not launch a shell"
    );
    assert!(command
        .get_envs()
        .any(|(key, value)| key == "OPENSSL_CONF" && value == Some(std::ffi::OsStr::new(""))));
    let (first, jwks) = ephemeral_signing_keys(directory.path());
    let (_, second_jwks) = ephemeral_signing_keys(directory.path());
    assert_ne!(
        jwks["keys"][0]["n"], second_jwks["keys"][0]["n"],
        "each fixture needs fresh RSA entropy"
    );
    assert_eq!(jwks["keys"][0]["e"], "AQAB");
    let modulus = URL_SAFE_NO_PAD
        .decode(jwks["keys"][0]["n"].as_str().unwrap())
        .unwrap();
    assert_eq!(modulus.len(), 256, "lifecycle tests require RSA-2048");
    let jwks: JwkSet = serde_json::from_value(jwks).unwrap();
    let token = encode(
        &Header::new(Algorithm::RS256),
        &json!({"exp":now()+60,"fixture":true}),
        &first,
    )
    .unwrap();
    let mut validation = Validation::new(Algorithm::RS256);
    validation.validate_aud = false;
    let claims = decode::<Value>(
        &token,
        &DecodingKey::from_jwk(&jwks.keys[0]).unwrap(),
        &validation,
    )
    .unwrap();
    assert_eq!(claims.claims["fixture"], true);
    assert_eq!(
        fs::read_dir(directory.path()).unwrap().count(),
        0,
        "key generation must not need any file paths"
    );
}
impl Fixture {
    async fn start() -> Self {
        Self::transport(false, false).await
    }
    async fn transport(h2: bool, proxy: bool) -> Self {
        let keys = tempfile::tempdir().unwrap();
        let (signing, jwks) = ephemeral_signing_keys(keys.path());
        let cert = rcgen::generate_simple_self_signed(vec![
            "auth.openai.com".into(),
            "api.openai.com".into(),
        ])
        .unwrap();
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
        if h2 {
            tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        }
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let builder = Auth::inference_client().no_proxy();
        let http = if proxy {
            builder.proxy(reqwest::Proxy::https(format!("http://{address}")).unwrap())
        } else {
            builder
        }
        .add_root_certificate(reqwest::Certificate::from_der(cert.cert.der()).unwrap())
        .resolve("auth.openai.com", address)
        .resolve("api.openai.com", address)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
        let exchange = Arc::new(Mutex::new(Exchange::default()));
        let shared = exchange.clone();
        let task = tokio::spawn(async move {
            let acceptor = TlsAcceptor::from(Arc::new(tls));
            loop {
                let (mut socket, peer) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                let shared = shared.clone();
                let signing = signing.clone();
                let jwks = jwks.clone();
                tokio::spawn(async move {
                    if proxy {
                        // Terminate CONNECT locally; never forward fixture traffic.
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        let mut header = Vec::new();
                        while !header.ends_with(b"\r\n\r\n") {
                            assert!(header.len() < 8192);
                            header.push(socket.read_u8().await.unwrap());
                        }
                        assert!(
                            header.starts_with(b"CONNECT api.openai.com:443 ")
                                || header.starts_with(b"CONNECT auth.openai.com:443 ")
                        );
                        socket
                            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                            .await
                            .unwrap();
                    }
                    let Ok(socket) = acceptor.accept(socket).await else {
                        return;
                    };
                    let service = service_fn(move |request: Request<Incoming>| {
                        let shared = shared.clone();
                        let signing = signing.clone();
                        let jwks = jwks.clone();
                        async move {
                            let path = request.uri().path().to_owned();
                            if path == "/v1/responses" {
                                shared
                                    .lock()
                                    .unwrap()
                                    .inference_versions
                                    .push(request.version());
                                shared.lock().unwrap().affinity.push(
                                    request
                                        .headers()
                                        .get("session_id")
                                        .map(|v| v.to_str().unwrap().to_owned()),
                                );
                            }
                            let auth = request
                                .headers()
                                .get("authorization")
                                .map(|v| v.to_str().unwrap().to_owned())
                                .unwrap_or_default();
                            let body = String::from_utf8(
                                request
                                    .into_body()
                                    .collect()
                                    .await
                                    .unwrap()
                                    .to_bytes()
                                    .to_vec(),
                            )
                            .unwrap();
                            let mut state = shared.lock().unwrap();
                            state
                                .requests
                                .push((path.clone(), auth.clone(), body.clone()));
                            let mut status = 200;
                            let mut content_type = "application/json";
                            let mut output = match path.as_str() {
                                "/.well-known/jwks.json" if state.reject_jwks => {
                                    status = 503;
                                    json!({"error":"private fixture message"}).to_string()
                                }
                                "/.well-known/jwks.json" => jwks.to_string(),
                                "/api/accounts/oauth/token" => {
                                    let form: HashMap<String, String> =
                                        url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
                                    assert_eq!(form.get("client_id").unwrap(), "issued-client");
                                    assert_eq!(form.get("resource").unwrap(), RESOURCE);
                                    let refresh = form.get("grant_type").unwrap() == "refresh_token";
                                    if refresh {
                                        state.refreshes += 1;
                                        assert_eq!(form["refresh_token"], "fixture-refresh-one");
                                    } else {
                                        assert_eq!(form["code"], "fixture-code");
                                        assert_eq!(
                                            URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),
                                            state.challenge
                                        );
                                    }
                                    if !refresh && state.reject_code {
                                        status = 400;
                                        json!({"error":"invalid_grant", "error_description":"fixture-private-access-token"}).to_string()
                                    } else if refresh && state.reject_refresh {
                                        status = 401;
                                        json!({"error":"fixture expired"}).to_string()
                                    } else if let Some(body) = state.refresh_503_body.filter(|_| refresh) {
                                        status = 503;
                                        body.to_owned()
                                    } else {
                                        let mut header = Header::new(Algorithm::RS256);
                                        header.kid = Some("ephemeral".into());
                                        let jwt=encode(&header,&json!({"sub":if state.wrong_subject {"foreign"} else {"fixture-subject"},"iss":ISSUER,"aud":"issued-client","iat":now(),"exp":now()+3600,"nonce":state.nonce}),&signing).unwrap();
                                        json!({"access_token":if refresh {"fixture-access-two"} else {"fixture-access-one"},"refresh_token":if refresh {"fixture-refresh-two"} else {"fixture-refresh-one"},"id_token":jwt,"token_type":"Bearer","expires_in":3600,"scope":SCOPES}).to_string()
                                    }
                                }
                                "/v1/responses" => {
                                    state.inference_peers.push(peer);
                                    assert_eq!(auth, "Bearer fixture-access-two");
                                    let body: Value = serde_json::from_str(&body).unwrap();
                                    assert_eq!(body["store"], false);
                                    assert_eq!(body["stream"], true);
                                    if state.inference_status != 0 {
                                        status = state.inference_status;
                                        json!({"error":{"code":"subscription_sharing_unsupported_capability","param":"reasoning.effort","message":"fixture-private-access-token and prompt"}}).to_string()
                                    } else if state.json_response {
                                        json!({"object":"response","id":"fixture-response","status":"completed","output":[{"id":"msg_fixture","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"offline reply"}]}]}).to_string()
                                    } else {
                                        content_type = "text/event-stream";
                                        let item = json!({"id":"msg_fixture","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"offline reply"}]});
                                        format!(
                                            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\n",
                                            json!({"type":"response.created","response":{"id":"fixture-response","object":"response","status":"in_progress","output":[]}}),
                                            json!({"type":"response.output_item.added","output_index":0,"item":{"id":"msg_fixture","type":"message","status":"in_progress","role":"assistant","content":[]}}),
                                            json!({"type":"response.content_part.added","output_index":0,"item_id":"msg_fixture","content_index":0,"part":item["content"][0]}),
                                            json!({"type":"response.output_item.done","output_index":0,"item":item}),
                                            json!({"type":"response.completed","response":{"id":"fixture-response","object":"response","status":"completed","output":[item]}})
                                        )
                                    }
                                }
                                "/.well-known/openid-configuration" => {
                                    json!({"issuer":ISSUER,"revocation_endpoint":"https://auth.openai.com/revoke"})
                                        .to_string()
                                }
                                "/revoke" => {
                                    let form: HashMap<String, String> =
                                        url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
                                    assert_eq!(form["token"], "fixture-refresh-two");
                                    "{}".into()
                                }
                                _ => {
                                    status = 404;
                                    "{}".into()
                                }
                            };
                            if path == "/v1/responses" {
                                if let Some(body) = state.inference_body {
                                    output = body.into();
                                }
                                if let Some(mime) = state.inference_mime {
                                    content_type = mime;
                                }
                            }
                            let mut response = Response::builder()
                                .status(status)
                                .header("x-request-id", "req_fixture");
                            if path == "/api/accounts/oauth/token" && status == 503 {
                                if let Some(value) = state.refresh_retry_after {
                                    response = response.header("retry-after", value);
                                }
                            }
                            if path == "/.well-known/jwks.json" && status == 503 {
                                if let Some(value) = state.jwks_retry_after {
                                    response = response.header("retry-after", value);
                                }
                            }
                            if path != "/v1/responses" || !state.omit_inference_content_type {
                                response = response.header("content-type", content_type);
                            }
                            let body = match &state.interrupted_sse {
                                Some(prefix) if path == "/v1/responses" => {
                                    // Flush the SSE prefix before truncating HTTP/1.1 or resetting h2.
                                    let first = futures_util::stream::iter([Ok(prefix.clone())]);
                                    reqwest::Body::wrap_stream(first.chain(
                                        futures_util::stream::once(async {
                                            tokio::time::sleep(Duration::from_millis(20)).await;
                                            Err(std::io::Error::from(
                                                std::io::ErrorKind::UnexpectedEof,
                                            ))
                                        }),
                                    ))
                                }
                                _ => reqwest::Body::from(output),
                            };
                            Ok::<_, Infallible>(response.body(body).unwrap())
                        }
                    });
                    if socket.get_ref().1.alpn_protocol() == Some(b"h2") {
                        let _ = hyper::server::conn::http2::Builder::new(
                            hyper_util::rt::TokioExecutor::new(),
                        )
                        .serve_connection(TokioIo::new(socket), service)
                        .await;
                    } else {
                        let _ = http1::Builder::new()
                            .serve_connection(TokioIo::new(socket), service)
                            .await;
                    }
                });
            }
        });
        Self {
            http,
            exchange,
            task,
            _keys: keys,
        }
    }
    fn auth(&self, root: PathBuf) -> Auth {
        let mut auth = Auth::at(root.canonicalize().unwrap()).unwrap();
        auth.http = self.http.clone();
        auth.inference_http = self.http.clone();
        auth
    }
    async fn login(&self, auth: &Auth) -> Result<AccountSummary> {
        let shared = self.exchange.clone();
        let http = self.http.clone();
        auth.login_with(None, move |url| async move {
            let url = url::Url::parse(&url)?;
            assert_eq!(url.origin().ascii_serialization(), ISSUER);
            let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
            assert_eq!(query.get("agent_name_hint").map(String::as_str), Some("i"));
            assert_eq!(query["client_id"], "dynamic_agent_client");
            assert_eq!(query["code_challenge_method"], "S256");
            {
                let mut state = shared.lock().unwrap();
                state.nonce = query["nonce"].clone();
                state.challenge = query["code_challenge"].clone();
            }
            let mut callback = url::Url::parse(&query["redirect_uri"])?;
            callback.query_pairs_mut().extend_pairs([
                ("state", query["state"].as_str()),
                ("code", "fixture-code"),
                ("client_id", "issued-client"),
            ]);
            tokio::spawn(async move {
                http.get(callback).send().await.unwrap();
            });
            Ok(())
        })
        .await
    }
}

#[tokio::test]
async fn failed_code_exchange_is_not_reported_as_a_refresh_and_never_leaks_response() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.exchange.lock().unwrap().reject_code = true;
    let error = fixture.login(&auth).await.unwrap_err().to_string();
    assert!(
        error.contains("code exchange") && error.contains("HTTP 400"),
        "{error}"
    );
    assert!(
        !error.contains("renewed") && !error.contains("fixture-private"),
        "{error}"
    );
    assert!(auth.status().await.unwrap().accounts.is_empty());
}

#[tokio::test]
async fn oauth_tls_lifecycle_rotates_once_across_instances_and_revokes_without_leaking() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    let account = fixture.login(&auth).await.unwrap();
    assert!(account.signed_in);
    assert!(!serde_json::to_string(&auth.status().await.unwrap())
        .unwrap()
        .contains("fixture-access"));
    {
        let mut store = auth.read().unwrap();
        store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
        auth.write(&store).unwrap();
    }
    let second = fixture.auth(root.path().to_path_buf());
    let (a, b) = tokio::join!(auth.access_token(), second.access_token());
    assert_eq!(a.unwrap(), "fixture-access-two");
    assert_eq!(b.unwrap(), "fixture-access-two");
    assert_eq!(fixture.exchange.lock().unwrap().refreshes, 1);
    let result = inference::complete(
        &auth,
        json!({"model":"fixture","input":[{"role":"user","content":"offline test"}]}),
    )
    .await
    .unwrap();
    assert_eq!(result["choices"][0]["message"]["content"], "offline reply");
    inference::complete(
        &auth,
        json!({"model":"fixture","input":[{"role":"user","content":"second model step"}]}),
    )
    .await
    .unwrap();
    {
        let state = fixture.exchange.lock().unwrap();
        assert_eq!(state.inference_peers.len(), 2);
        assert_eq!(state.inference_peers[0], state.inference_peers[1]);
    }
    assert!(auth.logout(None).await.unwrap());
    assert!(second.access_token().await.is_err());
    let stored = fs::read_to_string(root.path().join("accounts.json")).unwrap();
    assert!(!stored.contains("fixture-access"));
    assert!(!stored.contains("fixture-refresh"));
    let state = fixture.exchange.lock().unwrap();
    assert_eq!(
        state
            .requests
            .iter()
            .filter(|(path, _, _)| path == "/revoke")
            .count(),
        1
    );
    assert!(state
        .requests
        .iter()
        .filter(|(path, _, _)| path != "/v1/responses")
        .all(|(_, auth, _)| auth.is_empty()));
}
#[tokio::test]
async fn inference_http_failure_reaches_worker_diagnostics_without_leaks_replay_or_credential_loss()
{
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    {
        let mut store = auth.read().unwrap();
        store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
        auth.write(&store).unwrap();
    }
    auth.access_token().await.unwrap();
    let before = fs::read(root.path().join("accounts.json")).unwrap();
    for (status, temporary) in [
        (400, false),
        (403, false),
        (429, false),
        (503, false),
        (503, true),
    ] {
        fixture.exchange.lock().unwrap().inference_status = status;
        if temporary {
            fixture.exchange.lock().unwrap().inference_body = Some(
                r#"{"error":{"code":"subscription_sharing_user_unavailable","message":"fixture-private"}}"#,
            );
        }
        let error = inference::complete(
            &auth,
            json!({"model":"fixture","input":[{"role":"user","content":"offline test"}]}),
        )
        .await
        .unwrap_err();
        let displayed = inference::worker_diagnostic(&error);
        assert!(
            displayed.contains(&format!("HTTP {status}")) && displayed.contains("req_fixture"),
            "{displayed}"
        );
        assert!(
            !displayed.contains("fixture-private") && !displayed.contains("prompt"),
            "{displayed}"
        );
        let reply = crate::cli::error_reply(json!(42), error);
        assert_eq!(reply["diagnostic_phase"], "http_rejection");
        assert_eq!(reply["error"], displayed);
        assert_eq!(reply["id"], 42);
        if temporary {
            assert_eq!(reply["error_kind"], "subscription_sharing_user_unavailable");
            assert_eq!(reply["retry_after_seconds"], 0);
        } else {
            assert!(reply.get("error_kind").is_none());
            assert!(reply.get("retry_after_seconds").is_none());
        }
        assert_eq!(fs::read(root.path().join("accounts.json")).unwrap(), before);
    }
    assert_eq!(
        fixture
            .exchange
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(path, _, _)| path == "/v1/responses")
            .count(),
        5
    );
}
#[tokio::test]
async fn persistent_goal_wire_format_and_http_rejection_never_replay() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut store = auth.read().unwrap();
    store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&store).unwrap();
    auth.access_token().await.unwrap();
    let backend = backend::Backend::Chatgpt(auth);
    let mut prefix = backend::InputPrefix::default();
    let request = json!({"model":"gpt-6.3-astra","history":[{"role":"user","content":"continue goal"}],
        "extra_body":{"reasoning":{"effort":"persistent"}},"request_audit":true});
    let (reply, _) = backend
        .complete(request.clone(), &mut prefix)
        .await
        .unwrap();
    assert_eq!(reply["choices"][0]["message"]["content"], "offline reply");
    {
        let mut state = fixture.exchange.lock().unwrap();
        state.inference_status = 400;
        state.inference_body = Some(
            r#"{"error":{"code":"invalid_value","param":"reasoning.effort","type":"invalid_request_error"}}"#,
        );
    }
    let failure = backend
        .complete(request.clone(), &mut prefix)
        .await
        .err()
        .unwrap();
    let frame = crate::cli::error_reply(json!(1), failure);
    assert_eq!(frame["diagnostic_phase"], "http_rejection");
    assert!(frame["error"]
        .as_str()
        .unwrap()
        .contains("reasoning.effort"));
    assert!(frame.get("error_kind").is_none());
    fixture.exchange.lock().unwrap().inference_body =
        Some(r#"{"detail":"Unsupported tool type: clock PRIVATE"}"#);
    let failure = backend
        .complete(request.clone(), &mut prefix)
        .await
        .err()
        .unwrap();
    let frame = crate::cli::error_reply(json!(2), failure);
    let error = frame["error"].as_str().unwrap();
    assert_eq!(frame["recovery_hint"], "astra_persistent");
    assert!(error.contains("detail_hint=clock"));
    assert!(error.contains("request_mode=persistent; hosted_clock=true"));
    // The host localizes the structured hint. The raw diagnostic is also
    // printed, so embedding commands in it would show them twice.
    assert!(!error.contains("/model "));
    assert!(error.contains("no automatic fallback"));
    assert!(!frame.to_string().contains("PRIVATE"));
    assert!(frame.get("history_rejection").is_none());
    assert!(frame.get("error_kind").is_none());
    {
        let mut state = fixture.exchange.lock().unwrap();
        let requests: Vec<_> = state
            .requests
            .iter()
            .filter(|r| r.0 == "/v1/responses")
            .collect();
        assert_eq!(requests.len(), 3);
        for (_, _, raw) in requests {
            let body: Value = serde_json::from_str(raw).unwrap();
            assert_eq!(
                body["reasoning"],
                json!({"experimental":{"persistent":{"deadline":"24h"}}})
            );
            assert_eq!(body["tools"], json!([{"type":"clock"}]));
            assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        }
        state.inference_status = 0;
        state.inference_body = None;
    }

    // A new, explicit request after /model ... auto, not a retry of the rejection.
    let mut ordinary = request;
    ordinary["extra_body"] = json!({});
    ordinary["history"] = json!([
        {"role":"assistant","content":"earlier","tool_calls":[],"_responses_output":[
            {"type":"clock_call","id":"cc","call_id":"t"},
            {"type":"clock_call_output","id":"co","call_id":"t","output":"2026-12-07T14:20:00Z"},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"earlier"}]}
        ]},
        {"role":"user","content":"a different task"}
    ]);
    // Filtering time items must not bypass validation of an incomplete message.
    assert!(backend
        .complete(ordinary.clone(), &mut prefix)
        .await
        .is_err());
    ordinary["history"][0]["_responses_output"][2]["status"] = json!("completed");
    let (reply, _) = backend.complete(ordinary, &mut prefix).await.unwrap();
    assert_eq!(reply["choices"][0]["message"]["content"], "offline reply");
    let state = fixture.exchange.lock().unwrap();
    let requests: Vec<_> = state
        .requests
        .iter()
        .filter(|r| r.0 == "/v1/responses")
        .collect();
    assert_eq!(requests.len(), 4);
    let body: Value = serde_json::from_str(&requests[3].2).unwrap();
    assert!(body.get("reasoning").is_none());
    assert!(body.get("tools").is_none_or(|tools| tools == &json!([])));
    let items = body["input"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["content"][0]["text"], "earlier");
    assert_eq!(items[1]["content"][0]["text"], "a different task");
}

#[tokio::test]
async fn clock_detail_without_hosted_clock_never_recommends_a_model_switch() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut store = auth.read().unwrap();
    store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&store).unwrap();
    auth.access_token().await.unwrap();
    let backend = backend::Backend::Chatgpt(auth);
    let mut prefix = backend::InputPrefix::default();
    for (status, detail) in [
        (400, r#"{"detail":"Unsupported tool type: clock PRIVATE"}"#),
        (
            422,
            r#"{"detail":"reasoning.experimental.persistent PRIVATE"}"#,
        ),
    ] {
        {
            let mut state = fixture.exchange.lock().unwrap();
            state.inference_status = status;
            state.inference_body = Some(detail);
        }
        let request =
            json!({"model":"gpt-6.3-astra","history":[{"role":"user","content":"ordinary"}]});
        let error = backend.complete(request, &mut prefix).await.err().unwrap();
        let frame = crate::cli::error_reply(json!(1), error);
        let text = frame["error"].as_str().unwrap();
        assert_eq!(frame["diagnostic_phase"], "http_rejection");
        assert!(text.contains("detail_hint="), "{text}");
        assert!(!text.contains("/model gpt-6.3-astra auto"), "{text}");
        assert!(!text.contains("hosted_clock=true"));
        assert!(frame.get("recovery_hint").is_none());
        assert!(!frame.to_string().contains("PRIVATE"));
        assert!(frame.get("error_kind").is_none());
        assert!(frame.get("history_rejection").is_none());
    }
    let state = fixture.exchange.lock().unwrap();
    assert_eq!(state.inference_versions.len(), 2);
    for (_, _, raw) in state.requests.iter().filter(|r| r.0 == "/v1/responses") {
        let body: Value = serde_json::from_str(raw).unwrap();
        assert!(body.get("reasoning").is_none());
        assert!(body.get("tools").is_none_or(|tools| tools == &json!([])));
    }
}

#[tokio::test]
async fn negotiated_transport_never_replays_incomplete_function_arguments() {
    for (h2, proxy) in [(true, false), (true, true), (false, true)] {
        let fixture = Fixture::transport(h2, proxy).await;
        let root = tempfile::tempdir().unwrap();
        let auth = fixture.auth(root.path().to_path_buf());
        fixture.login(&auth).await.unwrap();
        let mut store = auth.read().unwrap();
        store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
        auth.write(&store).unwrap();
        auth.access_token().await.unwrap();
        let before = fs::read(root.path().join("accounts.json")).unwrap();
        let backend = backend::Backend::Chatgpt(auth);
        let request = json!({"model":"gpt-6.3-astra","history":[{"role":"user","content":"PRIVATE"}],
            "extra_body":{"reasoning":{"effort":"persistent"}},
            "tools":[{"type":"function","name":"read"}]});
        let mut prefix = backend::InputPrefix::default();
        let (reply, _) = backend
            .complete(request.clone(), &mut prefix)
            .await
            .unwrap();
        assert_eq!(reply["choices"][0]["message"]["content"], "offline reply");
        let expected = if h2 {
            hyper::Version::HTTP_2
        } else {
            hyper::Version::HTTP_11
        };
        {
            let mut state = fixture.exchange.lock().unwrap();
            assert_eq!(state.inference_versions, [expected], "proxy={proxy}");
            state.omit_inference_content_type = true;
        }
        let mut wire =
            String::from("data: {\"type\":\"response.created\",\"response\":{\"id\":\"r\"}}\n\n");
        let mut delta_wire = String::new();
        for (event, last) in [
            (
                json!({"type":"response.output_item.added","item":{"type":"function_call","id":"item1","call_id":"c","name":"read","status":"in_progress"}}),
                "function_call_added",
            ),
            (
                json!({"type":"response.function_call_arguments.delta","item_id":"item1","delta":"{\"path\":\"PRIVATE\"}"}),
                "function_arguments_delta",
            ),
            (
                json!({"type":"response.function_call_arguments.done","item_id":"item1","arguments":"{\"path\":\"PRIVATE\"}"}),
                "function_arguments_done",
            ),
            (
                json!({"type":"response.output_item.done","item":{"type":"function_call","id":"item1","call_id":"c","name":"read","status":"completed","arguments":"{\"path\":\"PRIVATE\"}"}}),
                "function_call_done",
            ),
        ] {
            wire.push_str(&format!("data: {event}\n\n"));
            if last == "function_arguments_delta" {
                delta_wire.clone_from(&wire);
            }
            fixture.exchange.lock().unwrap().interrupted_sse = Some(wire.clone());
            let err = backend
                .complete(request.clone(), &mut prefix)
                .await
                .err()
                .unwrap();
            let frame = crate::cli::error_reply(json!(1), err);
            let diagnostic = frame["error"].as_str().unwrap();
            assert!(
                diagnostic.contains("first_non_text=function_call; completed=false; tail_bytes=0"),
                "{diagnostic}"
            );
            assert_eq!(frame["error_kind"], "function_arguments_interrupted");
            assert!(frame.get("recovery_hint").is_none());
            assert!(
                diagnostic.contains(&format!("last_event={last}")),
                "{diagnostic}"
            );
            assert!(!frame.to_string().contains("PRIVATE"));
            assert!(frame.get("data").is_none());
            assert!(frame.get("history_rejection").is_none());
        }
        // A complete SSE event is not a clean HTTP body EOF. Even a finished
        // local call must not be delivered or qualify for a second submission.
        let completed = json!({"type":"response.completed","response":{
            "id":"r","object":"response","status":"completed","output":[{
                "type":"function_call","id":"item1","call_id":"c","name":"read",
                "status":"completed","arguments":"{\"path\":\"PRIVATE\"}"
            }],"usage":{"input_tokens":12,"output_tokens":3,"total_tokens":15}
        }});
        fixture.exchange.lock().unwrap().interrupted_sse =
            Some(format!("{wire}data: {completed}\n\n"));
        let err = backend
            .complete(request.clone(), &mut prefix)
            .await
            .err()
            .unwrap();
        let frame = crate::cli::error_reply(json!(2), err);
        assert_eq!(frame["diagnostic_phase"], "response_body");
        let diagnostic = frame["error"].as_str().unwrap();
        for detail in [
            "content_type=missing",
            "first_non_text=function_call; completed=true; tail_bytes=0; last_event=completed",
            "pending tools were not executed",
            "request may have been billed",
        ] {
            assert!(diagnostic.contains(detail), "{diagnostic}");
        }
        assert!(!frame.to_string().contains("PRIVATE"));
        assert_eq!(
            fixture.exchange.lock().unwrap().inference_versions,
            [expected; 6]
        );
        assert_eq!(frame["recovery_hint"], "tool_stream_after_completion");
        assert_eq!(frame.as_object().unwrap().len(), 4, "{frame}");
        // An unfamiliar frame after a local call makes the interrupted stream
        // ambiguous, even if the item itself was marked completed.
        wire.push_str("data: {\"type\":\"response.PRIVATE\"}\n\n");
        fixture.exchange.lock().unwrap().interrupted_sse = Some(wire.clone());
        let err = backend
            .complete(request.clone(), &mut prefix)
            .await
            .err()
            .unwrap();
        let frame = crate::cli::error_reply(json!(3), err);
        let diagnostic = frame["error"].as_str().unwrap();
        assert_eq!(frame["diagnostic_phase"], "response_body");
        assert_eq!(frame["recovery_hint"], "tool_stream_interrupted");
        for expected_detail in [
            "content_type=missing",
            "first_non_text=function_call; completed=false; tail_bytes=0; last_event=unknown_event",
            "pending tools were not executed",
            "request may have been billed",
        ] {
            assert!(diagnostic.contains(expected_detail), "{diagnostic}");
        }
        assert!(!frame.to_string().contains("PRIVATE"));
        for key in [
            "data",
            "error_kind",
            "history_rejection",
            "retry_after_seconds",
        ] {
            assert!(frame.get(key).is_none(), "{key}");
        }
        assert_eq!(
            fixture.exchange.lock().unwrap().inference_versions,
            [expected; 7]
        );
        // A partial frame can look like a completion. Never parse that tail or
        // attach a replay capability, even if the tools before it looked complete.
        let mut tail = format!("data: {completed}");
        tail.push_str(&" ".repeat(24_628 - tail.len()));
        wire.push_str(&tail);
        fixture.exchange.lock().unwrap().interrupted_sse = Some(wire);
        let err = backend
            .complete(request.clone(), &mut prefix)
            .await
            .err()
            .unwrap();
        let frame = crate::cli::error_reply(json!(4), err);
        let diagnostic = frame["error"].as_str().unwrap();
        assert!(diagnostic.contains("first_non_text=function_call; completed=false; tail_bytes=24628; last_event=unknown_event"), "{diagnostic}");
        assert_eq!(frame["diagnostic_phase"], "response_body");
        assert_eq!(frame["recovery_hint"], "tool_stream_partial_frame");
        assert_eq!(frame.as_object().unwrap().len(), 4, "{frame}");
        assert!(!frame.to_string().contains("PRIVATE"));
        assert_eq!(
            fixture.exchange.lock().unwrap().inference_versions,
            [expected; 8]
        );
        // Unlike a clean boundary after the delta, even a small trailing
        // fragment precludes replay. Pad with an SSE comment, not user data.
        let tail = "data: {\"type\":\"response.fun";
        let padding = "x".repeat(33_654 - delta_wire.len() - tail.len() - 3);
        fixture.exchange.lock().unwrap().interrupted_sse =
            Some(format!(":{padding}\n\n{delta_wire}{tail}"));
        let err = backend.complete(request, &mut prefix).await.err().unwrap();
        let frame = crate::cli::error_reply(json!(5), err);
        let diagnostic = frame["error"].as_str().unwrap();
        assert!(
            diagnostic.contains("content_type=missing; bytes=33654"),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("first_non_text=function_call; completed=false; tail_bytes=27; last_event=function_arguments_delta"), "{diagnostic}");
        assert_eq!(frame["diagnostic_phase"], "response_body");
        assert_eq!(frame["recovery_hint"], "tool_stream_partial_frame");
        assert_eq!(frame.as_object().unwrap().len(), 4, "{frame}");
        assert!(!frame.to_string().contains("PRIVATE"));
        assert_eq!(
            fixture.exchange.lock().unwrap().inference_versions,
            [expected; 9]
        );
        assert_eq!(fs::read(root.path().join("accounts.json")).unwrap(), before);
    }
}

#[tokio::test]
async fn interrupted_inference_keeps_only_terminal_text_without_resending_or_changing_login() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut store = auth.read().unwrap();
    store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&store).unwrap();
    auth.access_token().await.unwrap();
    let before = fs::read(root.path().join("accounts.json")).unwrap();
    let backend = backend::Backend::Chatgpt(auth);
    let mut prefix = backend::InputPrefix::default();
    let request = json!({"model":"fixture","history":[{"role":"user","content":"PRIVATE"}],
        "tools":[{"type":"function","name":"read"}],"request_audit":true});
    let created = json!({"type":"response.created","response":{"id":"r","object":"response","status":"in_progress","output":[]}});
    let text = json!({"id":"m","type":"message","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":"offline reply"}]});
    let tool = json!({"id":"f","type":"function_call","call_id":"c","name":"read",
        "status":"completed","arguments":"{}"});
    let completed = |item: &Value| {
        json!({"type":"response.completed","response":{"id":"r",
        "object":"response","status":"completed","output":[item],"usage":{"input_tokens":12,
        "output_tokens":3,"total_tokens":15,"input_tokens_details":{"cached_tokens":4}}}})
    };
    for (i, (last, tail, expected)) in [
        (completed(&text), "", "success"),
        (completed(&tool), "data: [DONE]\n\n", "response_body"),
        (completed(&text), "data: [DON", "response_body"),
        (
            json!({"type":"response.failed","error":{"code":"server_error","message":"PRIVATE"}}),
            "data: ",
            "response_stream_error",
        ),
        (
            json!({"type":"response.output_text.done","text":"PRIVATE"}),
            "",
            "response_body_interrupted",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        fixture.exchange.lock().unwrap().interrupted_sse =
            Some(format!("data: {created}\n\ndata: {last}\n\n{tail}"));
        let result = backend.complete(request.clone(), &mut prefix).await;
        if expected == "success" {
            let (reply, audit) = result.unwrap();
            assert!(audit.is_some());
            assert_eq!(reply["choices"][0]["message"]["content"], "offline reply");
            assert_eq!(reply["choices"][0]["message"]["tool_calls"], json!([]));
            assert_eq!(reply["usage"]["total_tokens"], 15);
            assert_eq!(backend.status_slots(&reply)[0]["numerator"], 4);
        } else {
            let error = crate::cli::error_reply(json!(i), result.err().expect("expected failure"));
            assert!(!error.to_string().contains("PRIVATE"));
            assert!(error.get("data").is_none());
            if expected == "response_body_interrupted" {
                assert_eq!(error["diagnostic_phase"], "response_body");
                assert_eq!(error["error_kind"], expected);
            } else {
                assert_eq!(error["diagnostic_phase"], expected, "{error}");
                assert!(error.get("error_kind").is_none());
            }
        }
        let state = fixture.exchange.lock().unwrap();
        assert_eq!(state.inference_peers.len(), i + 1);
        assert_eq!(state.refreshes, 1);
        assert_eq!(fs::read(root.path().join("accounts.json")).unwrap(), before);
    }
}

#[tokio::test]
async fn managed_affinity_reaches_only_selected_http_fields() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut store = auth.read().unwrap();
    store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&store).unwrap();
    auth.access_token().await.unwrap();
    fixture.exchange.lock().unwrap().json_response = true;
    let backend = backend::Backend::Chatgpt(auth);
    let mut prefix = backend::InputPrefix::default();
    let mut previous = None;
    let mut lengths = vec![];
    for mode in ["off", "key", "header", "both"] {
        let data = json!({"model":"fixture","history":[{"role":"user","content":"offline test"}],
            "cache_scope":"a".repeat(64),"cache_mode":mode,"request_audit":true});
        let (_, audit) = backend.complete(data, &mut prefix).await.unwrap();
        let shape = i_context_budget::request_audit::Shape::from_worker(json!(audit)).unwrap();
        let stats = shape.compare(previous.as_ref());
        assert!(!stats.to_string().contains("offline test"));
        assert!(!stats.to_string().contains("prompt_cache_key"));
        if let Some(last) = lengths.last() {
            assert_eq!(
                stats["body_bytes_delta"],
                stats["body_bytes"].as_i64().unwrap() - *last
            );
        }
        lengths.push(stats["body_bytes"].as_i64().unwrap());
        previous = Some(shape);
    }
    let state = fixture.exchange.lock().unwrap();
    assert_eq!(
        lengths,
        state
            .requests
            .iter()
            .filter(|(path, _, _)| path == "/v1/responses")
            .map(|(_, _, body)| body.len() as i64)
            .collect::<Vec<_>>()
    );
    let keys: Vec<_> = state
        .requests
        .iter()
        .filter(|(path, _, _)| path == "/v1/responses")
        .map(|(_, _, body)| {
            serde_json::from_str::<Value>(body).unwrap()["prompt_cache_key"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    let id = keys[1].clone().unwrap();
    assert!(Uuid::parse_str(&id).is_ok());
    assert_eq!(keys, [None, Some(id.clone()), None, Some(id.clone())]);
    assert_eq!(state.affinity, [None, None, Some(id.clone()), Some(id)]);
}

#[tokio::test]
async fn nonstream_completed_json_uses_the_same_request_without_replay_and_html_is_rejected() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    {
        let mut store = auth.read().unwrap();
        store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
        auth.write(&store).unwrap();
    }
    auth.access_token().await.unwrap();
    fixture.exchange.lock().unwrap().json_response = true;
    let request = json!({"model":"fixture","input":[{"role":"user","content":"offline test"}]});
    let output = inference::complete(&auth, request.clone()).await.unwrap();
    assert_eq!(output["choices"][0]["message"]["content"], "offline reply");
    fixture.exchange.lock().unwrap().inference_mime = Some("text/html");
    let error = inference::complete(&auth, request).await.unwrap_err();
    let displayed = inference::worker_diagnostic(&error);
    assert!(displayed.contains("content_type=text/html"), "{displayed}");
    assert!(!displayed.contains("offline reply") && !displayed.contains("fixture-access"));
    assert_eq!(
        fixture
            .exchange
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(path, _, _)| path == "/v1/responses")
            .count(),
        2
    );
}
#[tokio::test]
async fn missing_content_type_accepts_only_complete_responses_and_never_retries_or_leaks_bytes() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    {
        let mut store = auth.read().unwrap();
        store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
        auth.write(&store).unwrap();
    }
    auth.access_token().await.unwrap();
    fixture.exchange.lock().unwrap().omit_inference_content_type = true;
    let request = json!({"model":"fixture","input":[{"role":"user","content":"offline test"}]});
    for json_response in [false, true] {
        fixture.exchange.lock().unwrap().json_response = json_response;
        let result = inference::complete(&auth, request.clone()).await.unwrap();
        assert_eq!(result["choices"][0]["message"]["content"], "offline reply");
    }
    for (body, shape) in [
        ("", "empty"),
        ("<html>PRIVATE_TOKEN_AND_PROMPT</html>", "unrecognized"),
        (
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n",
            "sse",
        ),
    ] {
        fixture.exchange.lock().unwrap().inference_body = Some(body);
        let error = inference::complete(&auth, request.clone())
            .await
            .unwrap_err();
        let text = inference::worker_diagnostic(&error);
        assert!(
            text.contains("content_type=missing") && text.contains(&format!("format={shape}")),
            "{text}"
        );
        assert!(!text.contains("PRIVATE_TOKEN_AND_PROMPT"), "{text}");
    }
    assert_eq!(
        fixture
            .exchange
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(path, _, _)| path == "/v1/responses")
            .count(),
        5
    );
}

#[tokio::test]
async fn browser_relay_validates_missing_mime_and_json_before_returning_sse_without_replay() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut store = auth.read().unwrap();
    store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&store).unwrap();
    auth.access_token().await.unwrap();
    let request = json!({"model":"fixture","input":[{"role":"user","content":"offline test"}]});
    for (omit, json_response) in [(false, false), (true, false), (false, true), (true, true)] {
        {
            let mut state = fixture.exchange.lock().unwrap();
            state.omit_inference_content_type = omit;
            state.json_response = json_response;
        }
        let response = inference::response(&auth, request.clone()).await.unwrap();
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let text = response.text().await.unwrap();
        assert!(
            text.contains("response.output_item.added")
                && text.contains("response.output_item.done")
        );
        let completed: Value = text
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| event["type"] == "response.completed")
            .unwrap();
        assert_eq!(
            completed["response"]["output"][0]["content"][0]["text"],
            "offline reply"
        );
    }
    for (body, shape) in [
        ("", "empty"),
        ("<html>PRIVATE_TOKEN_AND_PROMPT</html>", "unrecognized"),
        (
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n",
            "sse",
        ),
    ] {
        fixture.exchange.lock().unwrap().inference_body = Some(body);
        let error = inference::response(&auth, request.clone())
            .await
            .unwrap_err();
        let text = inference::worker_diagnostic(&error);
        assert!(text.contains(&format!("format={shape}")), "{text}");
        assert!(!text.contains("PRIVATE_TOKEN_AND_PROMPT"));
    }
    assert_eq!(
        fixture
            .exchange
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(path, _, _)| path == "/v1/responses")
            .count(),
        7
    );
}

#[tokio::test]
async fn signing_key_outage_does_not_spend_a_rotating_refresh_token() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut saved = auth.read().unwrap();
    saved.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&saved).unwrap();
    let key_requests = {
        let mut state = fixture.exchange.lock().unwrap();
        state.reject_jwks = true;
        state
            .requests
            .iter()
            .filter(|(path, _, _)| path == "/.well-known/jwks.json")
            .count()
    };
    let failure = inference::complete(&auth, json!({"model":"fixture","input":[]}))
        .await
        .unwrap_err();
    let diagnostic = inference::worker_diagnostic(&failure);
    assert!(
        diagnostic.contains("signing keys failed (HTTP 503)"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("private fixture"));
    {
        let mut state = fixture.exchange.lock().unwrap();
        assert_eq!(state.refreshes, 0);
        assert_eq!(
            state
                .requests
                .iter()
                .filter(|(path, _, _)| path == "/.well-known/jwks.json")
                .count(),
            key_requests + 3
        );
        state.reject_jwks = false;
    }
    assert_eq!(auth.access_token().await.unwrap(), "fixture-access-two");
    assert_eq!(fixture.exchange.lock().unwrap().refreshes, 1);
}

#[tokio::test]
async fn signing_key_retry_after_stops_both_local_and_host_retries() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut store = auth.read().unwrap();
    store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&store).unwrap();
    let previous = fs::read(root.path().join("accounts.json")).unwrap();
    {
        let mut state = fixture.exchange.lock().unwrap();
        state.reject_jwks = true;
        state.jwks_retry_after = Some("60");
        state.requests.clear();
    }
    for delegated in [false, true] {
        let error = auth
            .access_token_with_host_retry(delegated)
            .await
            .unwrap_err();
        assert_eq!(inference::retryable_connection_kind(&error), None);
        assert!(inference::worker_diagnostic(&error).contains("retry delay"));
        let mut state = fixture.exchange.lock().unwrap();
        assert_eq!(state.requests.len(), 1);
        assert_eq!(state.requests[0].0, "/.well-known/jwks.json");
        assert_eq!(state.refreshes, 0);
        state.requests.clear();
        assert_eq!(
            fs::read(root.path().join("accounts.json")).unwrap(),
            previous
        );
    }
}

#[tokio::test]
async fn console_delegates_signing_key_retries_without_spending_the_refresh_token() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut store = auth.read().unwrap();
    store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&store).unwrap();
    let previous = fs::read(root.path().join("accounts.json")).unwrap();
    fixture.exchange.lock().unwrap().reject_jwks = true;
    let body = json!({"model":"fixture","input":[]});
    for tried in 1..=4 {
        let error = inference::complete_with_host_retry(&auth, body.clone(), true)
            .await
            .unwrap_err();
        assert_eq!(
            inference::retryable_connection_kind(&error),
            Some("auth_signing_keys_unavailable")
        );
        assert!(inference::worker_diagnostic(&error).contains("signing keys failed (HTTP 503)"));
        let state = fixture.exchange.lock().unwrap();
        assert_eq!(
            state
                .requests
                .iter()
                .filter(|(path, _, _)| path == "/.well-known/jwks.json")
                .count(),
            tried + 1
        );
        assert_eq!(state.refreshes, 0);
        assert!(state.inference_peers.is_empty());
        assert_eq!(
            fs::read(root.path().join("accounts.json")).unwrap(),
            previous
        );
    }
    fixture.exchange.lock().unwrap().reject_jwks = false;
    assert!(inference::complete_with_host_retry(&auth, body, true)
        .await
        .is_ok());
    let state = fixture.exchange.lock().unwrap();
    assert_eq!(state.refreshes, 1);
    assert_eq!(state.inference_peers.len(), 1);
}

#[tokio::test]
async fn oauth_refresh_rejection_or_identity_change_never_replaces_saved_credentials() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    {
        let mut store = auth.read().unwrap();
        store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
        auth.write(&store).unwrap();
    }
    let before = fs::read(root.path().join("accounts.json")).unwrap();
    fixture.exchange.lock().unwrap().reject_refresh = true;
    assert!(auth.access_token().await.is_err());
    assert_eq!(fs::read(root.path().join("accounts.json")).unwrap(), before);
    {
        let mut state = fixture.exchange.lock().unwrap();
        state.reject_refresh = false;
        state.wrong_subject = true;
    }
    assert!(auth.access_token().await.is_err());
    assert_eq!(fs::read(root.path().join("accounts.json")).unwrap(), before);
}

#[tokio::test]
async fn oauth_503_retries_are_only_advertised_for_explicit_temporary_refusals() {
    let fixture = Fixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let auth = fixture.auth(root.path().to_path_buf());
    fixture.login(&auth).await.unwrap();
    let mut store = auth.read().unwrap();
    store.accounts[0].credentials.as_mut().unwrap().expires_at = 0;
    auth.write(&store).unwrap();
    let original = fs::read(root.path().join("accounts.json")).unwrap();
    let request = json!({"model":"fixture","input":[]});
    for (body, delay, retry) in [
        ("<html>private fixture proxy error</html>", "7", false),
        (
            r#"{"error":"server_error","error_description":"private fixture"}"#,
            "7",
            false,
        ),
        (
            r#"{"error":"temporarily_unavailable","access_token":"private fixture"}"#,
            "7",
            false,
        ),
        (
            r#"{"error":"temporarily_unavailable","error_description":"private fixture"}"#,
            "301",
            false,
        ),
        (
            r#"{"error":"temporarily_unavailable","error_description":"private fixture"}"#,
            "7",
            true,
        ),
        (
            r#"{"error":{"code":"temporarily_unavailable","message":"private fixture"}}"#,
            "7",
            true,
        ),
    ] {
        let before = {
            let mut state = fixture.exchange.lock().unwrap();
            state.refresh_503_body = Some(body);
            state.refresh_retry_after = Some(delay);
            state.refreshes
        };
        let error = inference::complete_with_host_retry(&auth, request.clone(), true)
            .await
            .unwrap_err();
        assert_eq!(
            inference::retryable_connection_kind(&error),
            retry.then_some("auth_refresh_not_applied")
        );
        assert_eq!(inference::retry_after_seconds(&error), retry.then_some(7));
        let diagnostic = inference::worker_diagnostic(&error);
        assert!(
            diagnostic.contains("session refresh failed (HTTP 503)"),
            "{diagnostic}"
        );
        assert!(!diagnostic.contains("private fixture"), "{diagnostic}");
        let state = fixture.exchange.lock().unwrap();
        assert_eq!(state.refreshes, before + 1);
        assert!(state.inference_peers.is_empty());
        assert_eq!(
            fs::read(root.path().join("accounts.json")).unwrap(),
            original
        );
    }
    fixture.exchange.lock().unwrap().refresh_503_body = None;
    assert!(inference::complete_with_host_retry(&auth, request, true)
        .await
        .is_ok());
    assert_eq!(fixture.exchange.lock().unwrap().inference_peers.len(), 1);
}
