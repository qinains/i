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

For search only, use `/proxy search 3067` (local HTTP proxy), `/proxy search socks5h://127.0.0.1:3067`, `/proxy search no` (direct), or `/proxy search default` (inherit the global setting, then environment). Only fixed search providers and the configured public endpoint use this trusted proxy. Search redirects are disabled. Configured private-network searches and arbitrary `web_fetch` URLs stay direct. Fetch checks destination addresses again on redirects.

## Reconnect and retry

For the managed ChatGPT connector, enable continued recovery of a stream
interrupted during a local function call in the native API config:

```json
{
  "uncertain_retries": "unlimited",
  "retry_interrupted_tools": true
}
```

These are two separate opt-ins. The second defaults to false. Omit
`network_retries` and `managed_attempt_limit` for no fixed attempt count.
Only the local interactive foreground path qualifies. Each replay submits the
current **model request** again and may incur another charge. It does not
resume from an SSE byte offset or rerun committed tools. An interrupted
function must match an advertised local tool. Recovery covers a call being
announced, argument deltas, finished arguments, and a finished tool item
before the whole response completes. For parallel calls, every event must
match a known item and each call ID must be unique. Even a finished tool
item is discarded, never executed from the interrupted stream.
Partial frames, ambiguous calls, provider errors and
completed replies never qualify for this additional retry path.

The tool-stream delay doubles from 2 seconds to a maximum of 60 seconds.
While the local network has no route, the console checks routes once a second.
For explicitly configured numeric loopback proxies it also waits for the
listener to accept TCP connections, checking every two seconds without
transmitting content or credentials. A listening proxy does not prove that its
upstream is reachable. A failed connection worker is discarded. Esc, changed
input, exhausted budgets or closing the console can stop recovery.

`/network` or `/network status` shows the most recent turn's managed worker
attempts, failures, average time and retries. `/network stats` aggregates those
counters in memory for the current console session. Tool retries are included
in potentially billed retries, not additional to them. No raw traffic logging
is needed.

Native HTTP and managed ChatGPT failure reports distinguish setup before
submission (`before_model_submission`), ambiguous delivery (`submission_unknown`),
provider rejection (`provider_rejected`) and an incomplete or invalid response
(`response_incomplete_or_invalid`). For example, a truncated direct HTTP 200 is
an invalid response, while a truncated HTTP 400 is still a rejection. These
diagnostics do not grant retry permission. A response can be billable even
when no tool call was executed.

`i doctor` prints a local, credential-free JSON report: config source, endpoint
scheme, proxy source, and the managed plugin release/integrity and saved login
state when available. `i doctor --online` also reads the managed model catalog
(the helper may renew its existing login). Neither mode submits a generation
request or changes configuration. A successful catalog read verifies the
catalog path only, not the selected model's inference entitlement. Older helpers
may return an unclassified error; the report does not guess whether it was TLS
or proxy. For unmanaged connections no online probe is sent.

If `/model` lists an effort but saving it returns `Unknown effort`, check
`i --build-version` in that terminal. The bundled host, not the separate
connection worker, owns this menu. A current host builds the choices from the
selected model's catalog and policy and checks them again before saving.
Use `/model refresh` to reload the catalog and `/model status` to check the
session selection. A listed effort does not guarantee remote entitlement.

- `network_retries` is 0..8, default 5 for direct HTTP providers. Zero disables retries; the smoke-test examples explicitly use zero.
- Direct HTTP retries temporary failures during connection setup. Delays start at 1, 2, 4, 8, 16 seconds and never exceed the remaining network budget. Interrupted response bodies are never retried. The direct Goal exception for HTTP 429 requires a numeric Retry-After, a wait of at most 60 seconds and remaining budget (at most two retries).
- A normal direct HTTP model request has a 180-second network budget including backoff; connection and DNS phases are capped at 15 seconds. Plugin hooks have their own bounded call deadlines and may add wall-clock time.
- Authentication/configuration errors, TLS verification errors, malformed complete JSON, HTTP redirects, oversized bodies, invalid tool batches and plugin failures are not automatically retried.
- With no new input the fully prepared model request is reused byte-for-byte. The normal preparation/response hooks are not replayed. Registered `request_retry` observers are notified before another physical attempt; the cache module counts it as an additional preparation. Missing responses remain unknown, never invented hits.
- During transport backoff and offline waits, non-private native main requests check the inbox on entry, on wake-up and before retry. Direct HTTP also checks after a `request_retry` hook. A wake-up only prompts a fresh read: it does not restart the countdown, cancel an in-flight request, shorten Retry-After or restart a stopped task. If both local routes disappear, the interactive terminal pauses transport retries until a route returns; this offline wait does not count against the direct retry deadline.
- New steering, supplements and asynchronous answers invalidate a safe retry. The agent prepares a fresh logical request, consuming a step and normal request budget. A local Goal revision hands control back to the console to check the latest saved version. A possible prior submission, an unreadable inbox, or an active direct provider operation stops replay for review instead.
- Local tools/commands and failed worker operations are **not** replayed. Partial model responses are never executed.
- A later connection failure cannot prove an earlier POST was never submitted.
  If a managed retry fails before submission after an ambiguous transport
  interruption, the last attempt records `before_model_submission` but the
  logical request retains `failure_stage: submission_unknown`. The attempt
  limit still applies; this distinction does not grant another retry.
- Managed ChatGPT backs off from 1 second to 5 minutes. With no explicit retry setting, classified pre-submission connection failures retry until cancellation or an applicable limit. Losing both routes pauses attempts until a route returns.
- A classified `response_transport_uncertain` or `response_body_interrupted` failure **stops by default**, even if `network_retries` is positive. Check `/recover`, session history, actual effects and provider usage before resuming. To opt in to resending only the current model step, set `"uncertain_retries": 1` in the native API config (0–3 per task, default 0), or use `"uncertain_retries": "unlimited"` to remove that particular cap. Only local interactive non-private, non-shared foreground requests qualify; summaries do not. Each resend can incur another charge and consumes a request slot. Omit `network_retries` and `managed_attempt_limit` for no fixed retry count; an explicit limit still applies, as do task resource limits. `network_retries: 0` disables retries. With no applicable limit, retries back off up to 5 minutes and continue until recovery or cancellation. New input during an uncertain retry stops replay for review. Completed tools are not replayed.
- Managed ChatGPT only: a complete error-only HTTP 503 `subscription_sharing_user_unavailable` or HTTP 429 `rate_limit_exceeded` can retry the same model step. Both host and worker must support this. With `network_retries` omitted, retry while the task is running until recovery, cancellation or an applicable limit. Backoff doubles from 1/2/4 seconds to a 300-second ceiling with up to 20% downward jitter. A persistent outage can keep the task waiting indefinitely. For bounded runs set `network_retries` (0–8, counts prior retries of the same step) or `managed_attempt_limit` (all managed dispatches in the task). A valid Retry-After raises the minimum wait; duplicate, invalid or >300s directives stop retries. Esc cancels the wait. Refusals remain `provider_rejected`, not evidence of zero billing. No automatic account/provider switch. Opaque 5xx including 502/504, unknown worker failures, authentication denial, explicit stream failures and malformed responses with no transport error never authorize a retry. After terminal failure check usage and `/recover` before `/goal resume`; this update does not restart saved tasks.
- The interactive CLI shows one transient retry countdown instead of appending log lines. Noninteractive runs retain stderr diagnostics.
- An exhausted or disabled safe reconnect can report `failure_stage: "before_model_submission"` in the task resources record. It describes the final failing model step, not earlier successful steps. An unclassified failure does not imply that the provider never received the request.
- For managed connections the task meter distinguishes safe retries from retries with unknown submission status, and records the last classified failure of each kind. Console backoff labels show the reason and retry number. A connection reset before setup completes does not distinguish a proxy tunnel reset from a TLS reset unless the transport can positively identify it.
- Native API configs can set `managed_attempt_limit` (1–16) to reserve and cap all managed worker dispatches in a task, including first attempts and dispatches interrupted by cancellation. When set, the task report includes a bounded per-attempt trace; an unclassified or interrupted in-flight dispatch has unknown submission status. This counts managed model worker dispatches, not individual connection-layer packets or OAuth requests.
- The ChatGPT worker disables HTTP redirects and reqwest inference retries; the host owns the retry budget. An older separately installed worker may have a different transport policy until it is upgraded.
- The report can carry a separate, allowlisted `diagnostic_phase` (for example, `connector`, `http_rejection` or `response_body`). That field describes where an error was observed; it never grants retry permission. Older workers omit it for unclassified failures.
- A broken HTTP body is never a safe connector retry. The managed ChatGPT worker can keep a **complete text reply** already received in `text/event-stream` if only HTTP framing failed. It validates the entire SSE input, matching response IDs, the [Responses completion event](https://developers.openai.com/api/docs/guides/streaming-responses), completed assistant messages and input/output usage. Native `object: "response"` replies need no extra `[DONE]`; a compatibility stream without that object field still needs a separate `[DONE]` frame. This uses the original reply and usage, not a second POST.
- A text-part `done` event alone cannot complete a response. Tool events (even if missing from the final output), refusals, invalid completions and partial trailing frames cannot produce a recovered reply. A complete provider failure remains `response_stream_error` without a history-repair signal, even if the following frame was cut. A rejected terminal reply or the worker's body deadline is `response_body` without a retry code.
- For transport loss without a terminal reply, a current worker sends the distinct code `response_body_interrupted` with phase `response_body`. Older hosts that might resend `response_transport_uncertain` by default do not recognize the new code and stop. A matching host counts the error-only frame against the same **opt-in** uncertain-retry policy as pre-header transport loss, preserving the body phase. A phase label alone is never sufficient. Neither the worker nor `/recover` replays tools or confirms billing.
- The native host reports worker startup, pipe, wait and frame-decoding failures separately from provider diagnostics. If it observes the process exit before cleanup, the report includes only the numeric exit code or signal; it does not copy raw worker stderr. A failed pipe or process exit is not evidence that inference was never submitted.
- Where available, `worker_io_kind` records an allowlisted outcome such as `unexpected_eof` or `broken_pipe`; worker stderr read/size failures are tagged without storing stderr content. These fields do not enable retries.
- During token refresh, the host can also back off if connection setup failed before submission or the authorization endpoint returned HTTP 503 with an explicit OAuth `temporarily_unavailable` rejection. It does at most three such retries by default (or the configured `network_retries` limit), releases the account lock between attempts, and respects `Retry-After` up to five minutes. It does not resend a rotating refresh token on an opaque 503, a truncated response, HTTP 400/401/403, or an ambiguous submission. Sign-in code exchange is not retried by this policy.
- Model steps in one ChatGPT task can reuse a healthy connection worker and its TLS connection. A proxy rule change or failed worker discards that worker. During a console task, a transient signing-key GET failure **before** token refresh uses the same cancellable host backoff, with one GET per attempt. Other signing-key lookups retain at most two short retries. A server-directed `Retry-After` on signing keys stops the automatic loop and is reported to the user.
- Longer reconnect intervals use up to 20% jitter and remain below the five-minute ceiling. Backoff releases the credential lock before sleeping and does not restart the console or replay completed tool calls.
- Esc in the console aborts the active task without leaving the console. No perpetual background reconnect daemon is installed.

## Check a failed ChatGPT step before resuming

Update both the CLI and the separately installed [ChatGPT helper](native-connection-helpers.md)
for localized guidance. The helper can attach a `recovery_hint` to an error. The CLI
recognizes only known hints with the matching failure phase. A hint never grants a retry.

- **`http_rejection` with `detail_hint=clock` or `persistent`:** If the request
  used `request_mode=persistent; hosted_clock=true`, the connection may not support
  that combination. Use `/model gpt-6.3-astra auto` to leave persistent mode, then
  `/model status` to verify. This does not resend the failed step. A mention of
  `clock` alone is not evidence that the request used the hosted tool.
- **`response_body` with `first_non_text=function_call`, `completed=true` and
  `last_event=completed`:** The connector saw `response.completed`, but reading
  the HTTP body then failed. `tail_bytes=0` only means no partial SSE frame was
  left in the bytes received. It does not establish a clean end of the HTTP
  stream. Only verified text-only output can be retained on disconnect. The
  pending tools were not delivered, and even opted-in interrupted-tool retries
  do not resend a completed response. `body_error=decode` alone cannot tell
  whether the network, proxy, provider or decoder interrupted the response.
  If offline, reconnect first. Check `/network status`, `/events network`,
  `/history`, `/recover`, actual changes and provider usage. Then continue only
  unfinished work. This is a new model request, not a byte-level resume.
- **`response_body` with `first_non_text=function_call`, `completed=false` and
  `last_event=unknown_event`:** The worker could not verify completion. It did not
  deliver the pending calls for execution. `unknown_event` and `body_error=decode`
  do not identify the cause. If `tail_bytes` is positive, bytes remained after
  the last complete event boundary. They are **not** a count of the bytes still
  missing. Even a tail that looks like a completion cannot verify the calls or
  authorize a retry of this interrupted tool stream. Check provider usage and
  existing changes, then inspect `/events network`, `/history` and `/recover`
  before deciding whether to continue. Earlier tool effects are not rolled back;
  resending can cost extra.

`model_submission_unknown` describes the whole model step. For example, an
opted-in retry after a possibly submitted request can end in `response_body`;
the later failure does not settle the earlier submission. Older builds could
print the same status twice. Do not count error lines to infer requests or
charges. Use the attempt records in `/events network` and check provider usage.

The `Context updated` notice reports a local transcript change, not a provider failure.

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

If network recovery is exhausted, configured checkpoints retain the user input and completed tool batches. The journal preserves known results without replaying an interrupted batch. This does not restore an in-flight generation or the independent follow-up queue. Check `/recover` for operations with unknown effects and `/restore` for held local input. A crash/force-kill during tool execution can leave real side effects ahead of the last checkpoint; inspect them before continuing. No cross-process exactly-once guarantee is claimed.

## Offline checks

`tests/network.rs` tests recovery from connection refusal, checkpoint preservation without replay after a truncated response or HTTP failure, malformed JSON, proxy routing/local-vs-remote DNS/environment inheritance/direct override, and bundled worker dispatch. `scripts/check_tls.py --web` uses a temporary self-signed local TLS server with a matching SAN. It requires real ClientHello, a certificate/trust error, correct exit/error framing, no HTTP data and no panic/retry for both model and web clients. A socket EOF alone is not certificate rejection: the old test made this mistake and could pass an HTTPS panic. A separate Rust ClientHello regression covers provider dispatch. On non-Windows hosts the packager and package checker run the stricter test against the actual binary. Package checks run an actual console task and its memory/steering workers from the one delivered binary. No paid API requests are required by these checks.
