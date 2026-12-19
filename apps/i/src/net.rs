use super::*;

pub struct ApiResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl ApiResponse {
    pub fn status_obj(&self) -> http::StatusCode {
        http::StatusCode::from_u16(self.status).unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR)
    }
}

type Reply = Result<ApiResponse>;

pub fn client(proxy: Option<&str>) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(180))
        .connect_timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none());

    if let Some(proxy_url) = proxy {
        builder = builder.no_proxy();
        if !proxy_url.is_empty() {
            let parsed = reqwest::Url::parse(proxy_url).context("invalid proxy URL")?;
            ensure!(
                matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h")
                    && parsed.host_str().is_some(),
                "unsupported proxy scheme or missing host"
            );
            builder = builder.proxy(reqwest::Proxy::all(proxy_url)?);
        }
    }

    Ok(builder.build()?)
}

fn transient(error: &anyhow::Error) -> bool {
    if error.chain().any(tls_failure) {
        return false;
    }
    error
        .downcast_ref::<reqwest::Error>()
        .map(|e| e.is_timeout() || e.is_connect() || e.is_request() || e.is_body() || e.is_decode())
        .unwrap_or(false)
}

fn tls_failure(mut error: &(dyn std::error::Error + 'static)) -> bool {
    // io::Error::source skips nested wrappers; inspect their payload explicitly.
    for _ in 0..32 {
        if error.is::<rustls::Error>() {
            return true;
        }
        let next = error
            .downcast_ref::<std::io::Error>()
            .and_then(|inner| {
                inner
                    .get_ref()
                    .map(|value| value as &(dyn std::error::Error + 'static))
            })
            .or_else(|| error.source());
        let Some(next) = next else { return false };
        error = next;
    }
    false
}

use i_context_budget::request_audit::WritingSignal;

#[test]
fn writing_signal_waits_for_visible_text_across_chunk_boundaries() {
    let mut signal = WritingSignal::default();
    let mut input =
        b"data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"note\"}\n".to_vec();
    input.extend_from_slice(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[]}}]}\n");
    assert_eq!(signal.observe(&input), None);
    for byte in b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\r" {
        input.push(*byte);
        assert_eq!(signal.observe(&input), None);
    }
    input.push(b'\n');
    assert_eq!(signal.observe(&input), Some(2));
    assert_eq!(signal.observe(&input), None);
    let mut signal = WritingSignal::default();
    let events = "data: bad\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"你好\"}\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"!\"}}\r\n";
    assert_eq!(signal.observe(events.as_bytes()), Some(3));
}

async fn read_response(mut response: reqwest::Response) -> Result<ApiResponse> {
    let status = response.status().as_u16();
    const LIMIT: usize = 48 * 1024 * 1024;
    ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= LIMIT as u64),
        "API response exceeds 48 MiB"
    );
    let mut body = Vec::new();
    let streaming = response.status().is_success()
        && console_tools_enabled()
        && response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            });
    let mut writing = WritingSignal::default();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len().saturating_add(chunk.len()) <= LIMIT,
            "API response exceeds 48 MiB"
        );
        body.extend_from_slice(&chunk);
        if streaming && let Some(chars) = writing.observe(&body) {
            console_frame(&format!(":writing:{chars}"));
        }
    }
    crate::wire_response(status, &body);
    Ok(ApiResponse { status, body })
}

pub async fn exchange(
    client: &reqwest::Client,
    request: http::Request<Vec<u8>>,
    remaining: Duration,
) -> Reply {
    let request = reqwest::Request::try_from(request).context(blockers::Kind::BeforeSubmission)?;
    execute(client, request, remaining).await
}

async fn execute(
    client: &reqwest::Client,
    mut reqwest_request: reqwest::Request,
    remaining: Duration,
) -> Reply {
    if remaining.is_zero() {
        return Err(anyhow::Error::new(blockers::Kind::BeforeSubmission)
            .context("model request deadline exceeded"));
    }
    *reqwest_request.timeout_mut() = Some(remaining);
    if let Some(bytes) = reqwest_request.body().and_then(reqwest::Body::as_bytes) {
        crate::wire_sample(bytes);
    }
    let response = client.execute(reqwest_request).await.map_err(|err| {
        let kind = if err.is_connect() || err.is_builder() {
            blockers::Kind::BeforeSubmission
        } else {
            blockers::Kind::SubmissionUnknown
        };
        anyhow::Error::new(err).context(kind)
    })?;
    let status = response.status();
    let kind = if status.is_success() {
        blockers::Kind::ProviderInvalidResponse
    } else {
        blockers::Kind::ProviderHttpError
    };
    read_response(response).await.map_err(|err| {
        let message = format!(
            "HTTP {status}; response body unavailable: {err}; the model request was not repeated"
        );
        err.context(kind).context(message)
    })
}

pub(super) async fn backoff(
    meter: &crate::task_meter::Meter,
    delay: Duration,
    stage: &str,
    attempt: u32,
    message: String,
) {
    let seconds = delay.as_secs();
    if env::var_os("I_CONSOLE_LIVE_RETRY").is_none() || env::var("I_APPROVAL_TOKEN").is_err() {
        eprintln!("[{message} in {seconds}s]");
    }
    // Cancellation can drop the sleep future before its normal return.
    struct RetryFrame;
    impl Drop for RetryFrame {
        fn drop(&mut self) {
            console_frame(":retry-done");
        }
    }
    console_frame(&format!(":retry:{seconds}:{stage}:{attempt}"));
    let _frame = RetryFrame;
    let _span = meter.span("backoff");
    tokio::time::sleep(delay).await;
}

pub async fn send(
    client: &reqwest::Client,
    request: http::Request<Vec<u8>>,
    retries: u8,
    meter: &crate::task_meter::Meter,
    mut on_retry: impl FnMut() -> Result<()>,
) -> Reply {
    let deadline = Instant::now() + Duration::from_secs(180);
    // Convert once so retries share immutable body bytes, including large inline images.
    let request = reqwest::Request::try_from(request).context(blockers::Kind::BeforeSubmission)?;
    use std::hash::BuildHasher;
    let jitter = std::collections::hash_map::RandomState::new();

    for attempt in 0..=retries {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context(blockers::Kind::BeforeSubmission)
            .context("model reconnect deadline exceeded")?;

        let result = execute(
            client,
            request
                .try_clone()
                .context(blockers::Kind::BeforeSubmission)
                .context("non-reusable request body")?,
            remaining,
        )
        .await;
        let delay = reconnect_with_jitter(attempt.into(), jitter.hash_one(attempt));

        match &result {
            Ok(_) => return result,
            Err(error)
                if matches!(
                    blockers::terminal(error),
                    blockers::Kind::ProviderHttpError | blockers::Kind::ProviderInvalidResponse
                ) =>
            {
                return result;
            }
            Err(error) if !transient(error) => return result,
            Err(error)
                if !error
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(reqwest::Error::is_connect) =>
            {
                return result
                    .context("request outcome unknown; the model request was not repeated");
            }
            Err(_) => {}
        }

        if attempt == retries || deadline.saturating_duration_since(Instant::now()) <= delay {
            return result.context("model request failed; reconnect exhausted");
        }

        let retry = attempt + 1;
        backoff(
            meter,
            delay,
            "connection_setup",
            retry.into(),
            format!("connection setup retry {retry}/{retries}"),
        )
        .await;
        on_retry()?;
    }

    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn nested_io_certificate_errors_are_permanent() {
        let certificate =
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        let inner = std::io::Error::new(std::io::ErrorKind::InvalidData, certificate);
        let outer = std::io::Error::other(inner);
        assert!(tls_failure(&outer));
        assert!(!tls_failure(&std::io::Error::from(
            std::io::ErrorKind::ConnectionRefused
        )));
    }

    async fn endpoint(
        header: &'static str,
        delay: Duration,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 4096];
            assert!(socket.read(&mut bytes).await.unwrap() > 0);
            tokio::time::sleep(delay).await;
            socket.write_all(header.as_bytes()).await.unwrap();
        });
        (url, task)
    }

    #[tokio::test]
    async fn exchange_respects_the_remaining_logical_deadline() {
        let (url, task) = endpoint(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            Duration::from_millis(300),
        )
        .await;
        let request = http::Request::builder().uri(url).body(Vec::new()).unwrap();
        let result = exchange(
            &client(Some("")).unwrap(),
            request,
            Duration::from_millis(40),
        )
        .await;
        task.abort();
        assert_eq!(
            blockers::terminal(&result.err().unwrap()),
            blockers::Kind::SubmissionUnknown
        );
    }

    #[tokio::test]
    async fn refused_connection_recovers_before_a_single_post() -> Result<()> {
        // Keep the address reserved, but only listen once the first connect fails.
        let socket = tokio::net::TcpSocket::new_v4()?;
        socket.bind("127.0.0.1:0".parse()?)?;
        let url = format!("http://{}/", socket.local_addr()?);
        let mut reserved = Some(socket);
        let mut server = None;
        let request = http::Request::post(url).body(b"recovery-test".to_vec())?;
        let client = client(Some(""))?;
        let meter = crate::task_meter::Meter::default();
        let reply = tokio::time::timeout(
            Duration::from_secs(30),
            send(&client, request, 2, &meter, || {
                let listener = reserved
                    .take()
                    .context("unexpected second retry")?
                    .listen(1)?;
                server = Some(tokio::spawn(async move {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut received = Vec::new();
                    while !received.ends_with(b"\r\n\r\nrecovery-test") {
                        assert!(received.len() < 4096);
                        assert!(socket.read_buf(&mut received).await.unwrap() > 0);
                    }
                    assert!(received.starts_with(b"POST / "));
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await
                        .unwrap();
                }));
                Ok(())
            }),
        )
        .await??;
        server.unwrap().await?;
        assert_eq!(reply.body, b"ok");
        Ok(())
    }

    #[tokio::test]
    async fn truncated_post_response_must_not_repeat_a_submission() {
        let (url, task) = endpoint(
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{",
            Duration::ZERO,
        )
        .await;
        let request = http::Request::post(url).body(b"{}".to_vec()).unwrap();
        let response = send(
            &client(Some("")).unwrap(),
            request,
            3,
            &crate::task_meter::Meter::default(),
            || panic!("a submitted request must not be retried"),
        )
        .await;
        task.await.unwrap();
        assert_eq!(
            blockers::terminal(&response.err().unwrap()),
            blockers::Kind::ProviderInvalidResponse
        );
    }

    #[tokio::test]
    async fn truncated_rejection_and_connection_refusal_have_distinct_outcomes() {
        let (url, task) = endpoint(
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 100\r\n\r\n{",
            Duration::ZERO,
        )
        .await;
        let client = client(Some("")).unwrap();
        let request = http::Request::post(url).body(vec![]).unwrap();
        let err = send(
            &client,
            request,
            2,
            &crate::task_meter::Meter::default(),
            || panic!("do not repeat rejected requests"),
        )
        .await
        .err()
        .unwrap();
        task.await.unwrap();
        assert_eq!(blockers::terminal(&err), blockers::Kind::ProviderHttpError);
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let request = http::Request::post(format!("http://{}/", socket.local_addr().unwrap()))
            .body(vec![])
            .unwrap();
        // A bound, non-listening socket may drop SYNs instead of refusing.
        // Expire connection setup before the whole-request deadline.
        let direct = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(150))
            .build()
            .unwrap();
        let err = exchange(&direct, request, Duration::from_secs(2))
            .await
            .err()
            .unwrap();
        assert_eq!(
            blockers::terminal(&err),
            blockers::Kind::BeforeSubmission,
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn declared_oversized_body_is_rejected_before_collecting_it() {
        let (url, task) = endpoint(
            "HTTP/1.1 200 OK\r\nContent-Length: 50331649\r\n\r\n",
            Duration::ZERO,
        )
        .await;
        let request = http::Request::builder().uri(url).body(Vec::new()).unwrap();
        let error = exchange(&client(Some("")).unwrap(), request, Duration::from_secs(1))
            .await
            .err()
            .unwrap();
        task.abort();
        assert!(error.to_string().contains("48 MiB"), "{error:#}");
    }
}
