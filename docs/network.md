# Networking, proxies and session recovery

The native core model transport is asynchronous `reqwest` with Rustls and bundled Mozilla trust roots. The optional `plugins/runtime` web worker uses `ureq` 3.4.2 with native platform TLS; its `native-tls` connector feature must remain enabled. The bundled build (`--features bundled`) has one executable: ordinary arguments run the core; `i --runtime ...` runs the optional console/plugins. Workers remain separate bounded processes, but share the same executable file.

TLS certificate and hostname verification remain enabled. For the native-TLS web worker, macOS uses Security.framework, Windows uses Schannel, and Linux uses OpenSSL/system CA certificates (build prerequisites: `pkg-config`, `libssl-dev`; runtime: compatible OpenSSL libraries and CA certificates). Core Rustls and worker platform trust stores can differ. No external curl command or insecure TLS fallback is used. The core does not follow redirects. The native Windows/Linux paths have CI configuration but were not locally executed on this macOS host.

## Configure an Xray proxy

Merge these fields into your API configuration; keep the existing model, endpoint, credential-variable and plugin settings:

```json
{
  "proxy": "socks5h://127.0.0.1:3067",
  "network_retries": 5
}
```

The scheme must match Xray's configured inbound protocol:

| Setting | Behavior |
|---|---|
| `http://127.0.0.1:3067` | HTTP forwarding; CONNECT for HTTPS destinations |
| `socks5://127.0.0.1:3067` | SOCKS5, resolve the destination locally |
| `socks5h://127.0.0.1:3067` | SOCKS5, let the proxy resolve the destination |
| `"proxy": ""` | Force direct connections, overriding proxy environment variables |
| Omit `proxy` / use null | Inherit proxy environment configuration |

Port 3067 alone does not identify the inbound protocol. Xray must be started separately. The application does not modify personal Xray or global proxy configuration.

An alternative for a SOCKS5 inbound is:

```sh
HTTPS_PROXY=socks5h://127.0.0.1:3067 ./scripts/start.sh /path/to/project
```

For an HTTP inbound, replace `socks5h://` with `http://`. Inherited proxy selection follows reqwest's scheme-specific environment configuration, with `ALL_PROXY` as a fallback; `NO_PROXY`/`no_proxy` exclusions apply to inherited proxies. Explicit `proxy` configuration wins and does not inherit exclusions. A valid explicitly selected proxy failing does **not** cause a direct-connection fallback. Unsupported explicit proxy schemes fail before sending a model request. Do not put proxy passwords in committed configuration or paste authenticated proxy URLs into logs/chat; prefer private environment configuration.

API JSON settings configure the agent, not Cargo/git or the whole OS. Environment variables may also affect those development tools. `I_API_CONFIG=/absolute/path/to/config.json ./scripts/start.sh PROJECT` selects another API config for the source launcher; its generated manifest uses the default `lean` profile.

Web tools intentionally do not inherit API proxies. They disable environment proxies, resolve with a timeout, validate the actual addresses passed to the connector, and revalidate each redirect. This preserves private/reserved-network protections rather than allowing a proxy to bypass them.

## Reconnect and retry

`i doctor` prints a local, credential-free JSON report: config source, endpoint
scheme, proxy source, and the managed plugin release/integrity and saved login
state when available. `i doctor --online` also reads the managed model catalog
(the helper may renew its existing login). Neither mode submits a generation
request or changes configuration. A successful catalog read verifies the
catalog path only, not the selected model's inference entitlement. Older helpers
may return an unclassified error; the report does not guess whether it was TLS
or proxy. For unmanaged connections no online probe is sent.

- `network_retries` is 0..8, default 5. Zero disables retries; the smoke-test examples explicitly use zero.
- Only temporary failures during connection setup are retried. Delays start at 1, 2, 4, 8, 16 seconds and never exceed the remaining network budget. HTTP responses and interrupted response bodies are not retried.
- Each logical model request has a 180-second network budget including backoff; connection and DNS phases are capped at 15 seconds. Plugin hooks have their own bounded call deadlines and may add wall-clock time.
- Authentication/configuration errors, TLS verification errors, malformed complete JSON, HTTP redirects, oversized bodies, invalid tool batches and plugin failures are not automatically retried.
- The fully prepared model request is reused byte-for-byte. The normal preparation/response hooks are not replayed. Registered `request_retry` observers are notified before another physical attempt; the cache module counts it as an additional preparation. Missing responses remain unknown, never invented hits.
- Local tools/commands and failed worker operations are **not** replayed. Partial model responses are never executed, and the host does not resend a model request whose submission outcome is unknown.
- For the managed ChatGPT connection, the host separately retries timeouts, unreachable peers, or premature closes confirmed during connection establishment. It starts at 1 second and doubles to a maximum of 5 minutes between attempts; `network_retries: 0` disables this behavior. An explicit positive value also caps retries per model request across connection and refresh failures. Without an explicit value, pre-submission connection retries can continue until cancellation or a managed attempt cap. Inference HTTP errors, TLS validation failures, and ambiguous inference submissions are not retried here. The current model step is retried without replaying a task or its local tools.
- An exhausted or disabled safe reconnect can report `failure_stage: "before_model_submission"` in the task resources record. It describes the final failing model step, not earlier successful steps. An unclassified failure does not imply that the provider never received the request.
- For managed connections the task meter records worker attempts, elapsed time inside completed worker calls (excluding backoff and any in-flight call cancelled by the user), completed safe retries and the last classified safe failure. Console backoff labels show the classified reason and retry number. A connection reset before setup completes does not distinguish a proxy tunnel reset from a TLS reset unless the transport can positively identify it.
- Native API configs can set `managed_attempt_limit` (1–16) to reserve and cap all managed worker dispatches in a task, including first attempts and dispatches interrupted by cancellation. This never authorizes an ambiguous retry. When set, the task report includes a bounded per-attempt trace; an unclassified or interrupted in-flight dispatch has unknown submission status. This counts managed model worker dispatches, not individual connection-layer packets or OAuth requests.
- The ChatGPT worker disables HTTP redirects and reqwest inference retries; the host owns the retry budget. An older separately installed worker may have a different transport policy until it is upgraded.
- The report can carry a separate, allowlisted `diagnostic_phase` (for example, `connector`, `http_rejection` or `response_body`). That field describes where an error was observed; it never grants retry permission. Older workers omit it for unclassified failures.
- The native host reports worker startup, pipe, wait and frame-decoding failures separately from provider diagnostics. If it observes the process exit before cleanup, the report includes only the numeric exit code or signal; it does not copy raw worker stderr. A failed pipe or process exit is not evidence that inference was never submitted.
- Where available, `worker_io_kind` records an allowlisted outcome such as `unexpected_eof` or `broken_pipe`; worker stderr read/size failures are tagged without storing stderr content. These fields do not enable retries.
- During token refresh, the host can also back off if connection setup failed before submission or the authorization endpoint returned HTTP 503 with an explicit OAuth `temporarily_unavailable` rejection. It does at most three such retries by default (or the configured `network_retries` limit), releases the account lock between attempts, and respects `Retry-After` up to five minutes. It does not resend a rotating refresh token on an opaque 503, a truncated response, HTTP 400/401/403, or an ambiguous submission. Sign-in code exchange is not retried by this policy.
- Model steps in one ChatGPT task can reuse a healthy connection worker and its TLS connection. A proxy rule change or failed worker discards that worker. During a console task, a transient signing-key GET failure **before** token refresh uses the same cancellable host backoff, with one GET per attempt. Other signing-key lookups retain at most two short retries. A server-directed `Retry-After` on signing keys stops the automatic loop and is reported to the user.
- Longer reconnect intervals use up to 20% jitter and remain below the five-minute ceiling. Backoff releases the credential lock before sleeping and does not restart the console or replay completed tool calls.
- Esc in the console aborts the active task without leaving the console. No perpetual background reconnect daemon is installed.

## Resume an existing session

In the console, use `/resume` to list saved sessions in the current workspace, then
enter its number or run `/resume NAME` with the original session ID. The next task loads that conversation; selecting it
does not send a model request. You can also start directly in a named session:

```sh
i start -C /path/to/project --session-name=test
# Enter: Continue from the last saved result.
```

`./scripts/start.sh PROJECT` uses the `test` console session. Re-running it for the same workspace and platform data directories resumes that history. If `--session-name` is omitted, the console creates a new generated name; it does not automatically select the most recent session.

The low-level core can instead load an explicit checkpoint:

```sh
i --config /path/to/api.json -C /path/to/project \
  --session /absolute/path/to/session.json 'Continue from the saved results.'
```

Console sessions live under `data/workspaces/<id>/sessions/`. Standalone core `--session-name NAME` uses project `.i/sessions/`, a **different namespace**; do not interchange the two expecting the same file. `i --runtime paths -C PROJECT` shows the platform locations. Existing checkpoints validate the workspace, session version and complete tool-call/result pairing.

If network recovery is exhausted, configured checkpoints retain the user input and completed tool batches. This does not restore an in-flight generation, unsent UI queue, or partial tool batch. A crash/force-kill during tool execution can leave real side effects ahead of the last checkpoint; inspect them before continuing. No cross-process exactly-once guarantee is claimed.

## Offline checks

`tests/network.rs` tests recovery from connection refusal, checkpoint preservation without replay after a truncated response or HTTP failure, malformed JSON, proxy routing/local-vs-remote DNS/environment inheritance/direct override, and bundled worker dispatch. `scripts/check_tls.py --web` uses a temporary self-signed local TLS server with a matching SAN. It requires real ClientHello, a certificate/trust error, correct exit/error framing, no HTTP data and no panic/retry for both model and web clients. A socket EOF alone is not certificate rejection: the old test made this mistake and could pass an HTTPS panic. A separate Rust ClientHello regression covers provider dispatch. On non-Windows hosts the packager and package checker run the stricter test against the actual binary. Package checks run an actual console task and its memory/steering workers from the one delivered binary. No paid API requests are required by these checks.
