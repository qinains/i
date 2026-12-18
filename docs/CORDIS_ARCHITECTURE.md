# Cordis composition architecture

The browser uses the actual upstream Cordis core; native Rust implements the selected core semantics.
This is not a port of Cordis's Node loader, HMR or every optional package.

## Reference and build

- Official npm releases: `cordis@4.0.0-rc.15` and `cosmokit@1.8.1`, pinned with integrity in `clients/web/app/package-lock.json`.
- Cordis's tarball omits its MIT license; `third_party/licenses/cordis-MIT.txt` preserves it from the release's source commit.
- Build: `npm ci --prefix clients/web/app && sh scripts/build_web.sh`.
- `npm ci` checks tarball integrity; `node scripts/build_cordis.mjs --check` checks the pins and installed versions.
- Generated browser ESM and notices: `clients/web/app/plugins/vendor/`; offline PWA inventory includes both.
- No runtime CDN, build-time Git fetch, reference-checkout dependency or Node prerequisite for native Cargo builds.

## One authority per host

| Host | Composition owner | Domain and execution adapters |
| --- | --- | --- |
| Browser | Actual upstream Context, Service, Fiber and effects | BrowserAgent WASM, real OPFS, package manager/broker/guest workers |
| Native | `crates/kernel/src/`, mounted by `apps/i/src/application/native.rs` | Native provider/workspace, restored `plugins/runtime`, subprocess workers |

Component definitions, Fiber instances, service bindings and package admission entries have different
identities. Package catalogs and worker protocols are not additional application activation registries.
The old module registry, standalone lifecycle/resolver demos, handwritten browser kernel and demo
wrappers have been removed. There is no old-API compatibility facade.

## Browser ownership

`clients/web/app/application.js` creates one upstream root. The real application in `clients/web/app/app.js` uses it for:

- A lazily mounted package-manager boundary with owned store acquisition and operation draining.
- One explicit shared WorkspaceService per workspace.
- Session components with per-key isolated record, model and adapter bindings.
- Dependent operation components for runs and asynchronous file operations.

Model replacement requests cancellation and retires the old activation before acquiring its replacement.
An admitted task retains its old adapter until its final checkpoint/file call completes. A queued task
that never activated rejects rather than escaping onto a later model. Existing conversation attachment
checks prohibit implicitly switching API accounts, connections or models.

The WASM adapter executes the shared Agent loop and domain tools, not a second Rust composition graph.
Successful file writes and durable history are emissions: unloading does not undo them.
`clients/web/app/task-controller.js` owns task admission and phases, the approval and cancellation state, and
queue dispatch. The DOM calls it and renders its state; session persistence remains with `SessionController`.

## Native ownership

`AgentApplication` supplies scoped provider/workspace access to `ApplicationHost` hooks. The actual
CLI routes provider completion, cache/compaction, plugin approval/tool hooks and checkpoint persistence
through those services. Each run is an instance of one component definition.

Configured native sessions atomically save a tool-batch journal before dispatch, mark calls started
before entering hooks/approval/tools, and persist finished results before the batch checkpoint.
Interrupted started calls recover as unknown outcomes, never automatic replays. Browser and native
adapters and browser startup all use `crates/agent/src/recovery.rs`; browser startup enters through the WASM
bridge. Native CLI runs hold a stable per-session file lock across reads and checkpoints. Journals bypass mutable
save hooks; normal complete-history checkpoints retain the existing hook contract.

`ServiceAccess.call` and `call_async` retain committed bindings without exposing raw Arc handles to
normal consumers. A service resolves dependencies at its definition site; resources created for a caller
use that caller's effect scope. Metadata uses typed provider-defined merging, not ambient thread/task state.

`Context.extend` retains ownership and service realms. `isolate` changes one service key's realm;
it is not authorization and does not clone the entire service universe.

## Compilation boundaries

The root manifest builds the application from `apps/i/src`. Rust code is
linked through Cargo packages, not relative source imports. Local edges are
checked by `cargo test --locked --test architecture` in CI. Every workspace
member must declare its permitted local dependencies in `tests/architecture.rs`,
including an empty list for a leaf. Use Rust modules for child directories;
keep explicit source file overrides in the same directory, including in tests.

| Package | Owns | Local dependencies |
| --- | --- | --- |
| i-agent | Model loop, recovery, bounded analysis | i-policy, i-protocol, i-context-budget |
| i-kernel | Cordis-style scopes, services and shutdown | none |
| i-session | Single writer, journal, history, Share protocol and dispatch | i-protocol, i-context-budget |
| i-tools | File operations, platform traits, tool schemas | i-protocol |
| i-services | Native plugin catalog, provider adapters, goal policy, terminal jobs and observers | i-session, i-context-budget, i-protocol |
| i-terminal | Editor, console, local Share commands | i-session, i-services, i-protocol |
| i-plugins | Native command and worker entry points | i-terminal, i-services, i-session |
| i-web | Browser adapter, OPFS and WASM bindings | i-tools, i-agent, i-context-budget, i-protocol, optional i-wasm-protocol |

The native client supplies a model catalog callback at bind time. SessionHost
checks remote access before calling it, drops the state lock during the call,
then checks access again before publishing. Session storage and history
projection do not depend on the terminal, provider SDK or network transport.
A Share guest never starts another inference loop. The standalone browser
still owns its own workspace; it does not use native session locks.

Use `plugins/catalog.rs` to register a compiled native adapter once. The same
registration drives manifest validation, CLI help and dispatch. A persisted
adapter requests a workspace store; registration never grants execution
permission. External worker plugins still use the manifest protocol.
The kernel manages service lifetimes, not tool permissions.

## Task-scoped capabilities

The compiled catalog selects trusted native adapters. Console and readline
filter the same cached command declarations as the Web client
(`clients/web/app/commands.json`). Status observers contribute data slots,
not terminal control sequences. Native subprocess modules contribute tools
and hooks, **not** arbitrary renderer code. Browser WASM plugins do not get
native process access.

The browser verifies each granted package before indexing descriptors.
All descriptors from a package are admitted together or omitted together:
an invalid or oversized package cannot consume another package's remaining
slots. The 128-tool ceiling applies to accepted descriptors. Guest execution
starts only when the model selects a tool and ends with that invocation;
the task removes its bindings even after cancellation.

Example explicit native plugin manifest (not a portable built-in profile):

```json
{"tools":[],"modules":{"review":{"declaration":"review.json",
  "exec":["/opt/example/review"],"grants":["tool:check","hook:finish"],"disabled":false}}}
```

Adjacent `review.json`:

```json
{"id":"review","version":1,"requires":{},"events":["finish"],
 "tools":[{"name":"check","description":"Validate a document","parameters":{"type":"object"}}]}
```

The operator owns the manifest, executable and grants. Each dependency in
`requires` maps an ID to an exact positive integer version. Unknown fields,
missing grants, cycles and disabled or incompatible dependencies fail before
workers start. Resolution orders declarations; it does not eagerly start
dependencies. A worker starts on first use and is keyed by module, version,
argv and working directory. Failure drops that worker without replay.
A disabled binding or replacement version takes effect at **next task load**;
an active task is not hot patched. Unload releases the worker. Module tools
are high risk. Process separation and registration grants are not an OS
sandbox: install only trusted executables and declarations.

## Runtime map

The console owns the session lock protocol, user decisions and task dispatch.
Native and browser hosts use `crates/protocol/src/goal_input.rs` for direct
promotion requests and `goal_progress.rs` for evidence-based continuation.
Neither dispatches tasks nor reads files. `plugins/services/goal.rs` binds
that policy to native budgets, local constraints and verification attempts.
The host appends a live promotion notice only at the next model boundary;
the model loop does not schedule goal runs. `plugins/tools/native/terminal.rs` defines the validated
model protocol; its optional `background` feature hosts the PTY jobs in the
long-lived console, not in the agent loop. Share dispatch receives revocable
callbacks instead of process handles. Web meter formatting lives in
`clients/web/app/meter.js`, not in the model provider.

The CLI starts one native runner per task. The foreground console or background
Share host can outlive that runner. A Web guest connected to Share is a client,
not another browser-local WASM runner.

### Console event boundaries

The native loop in `clients/terminal/src/console/mod.rs` sequences worker
events, session handoff and UI effects. Keep these decisions outside the loop:

| Change | Owner | Invariant |
| --- | --- | --- |
| Worker lifetime | `console/lifecycle.rs`, `console/process.rs` | One worker at a time. Retire once, retain exit status. EOF drains queued work; explicit exit waits only for the active turn. |
| Input | `console/events.rs`, `console/queue.rs` | Route approval, exit, steering and follow-up separately. Preserve the durable steering inbox and keep held drafts out of automatic dispatch. |
| Commands | `console/commands.rs`, `console/commands/` | Scope command handlers to their dependencies. Context/rewind, memory, task cards/export, quota and jobs do not own the loop. |
| Questions | `console/dialogue.rs` | Claim the displayed prompt once by identity, not text. Release the mutex before resolving a competing Share reply or writing to the worker. |
| Session selection | `console/sessions.rs`, `share/console.rs` | Resolve a host or validate a guest snapshot before stopping the old bridge. A bind error keeps the old publisher and bridge. |
| Share events | `console/shared_events.rs` | Consume a Control ticket at the turn boundary. Do not retain the Share state guard across approval pipe writes. |
| Approval | `console/policy.rs`, `plugins/services/approval.rs` | Launch flags resolve the initial mode. At dispatch, reread the live file; a shared auto grant applies to one Control submission only. A mode write clears it. |
| Turn feedback | `console/activity.rs` | Queue acknowledgements match IDs. Snapshot meters without holding worker locks across UI writes. |
| Inspection | `console/inspection.rs` | Both normal and reflection turns use the same capture policy. Only expose samples for the active session. |
| Preferences | `console/settings.rs`, `plugins/observers/settings.rs` | Menu navigation is transient. Persist validated options in the existing statusline.json format, separately from rendering. |

Both the local loop and the attached terminal in `share/console.rs` project
events through `console_ui/picker.rs` and `console_ui/progress.rs`.
Question IDs and transport acknowledgements belong to Share, not the picker.
Only status transitions trigger alerts; title animation and redraws are not
events. The Web wire format and the model loop do not depend on these UI types.

Regression checks: run `cargo test --locked -p i-terminal --lib` for state
transitions. Run `python3 scripts/check_console.py target/release/i` against
a fresh release binary for end-to-end checks, including a failed session bind
followed by submission over the original offline Share bridge.

### Native runner boundaries

| Responsibility | Code | Boundary |
| --- | --- | --- |
| CLI options, boot and wiring | `apps/i/src/main.rs`, `config.rs`, `commands.rs`, `runner.rs` | Parse arguments, dispatch offline commands before opening a provider, then assemble and run a conversation |
| Activation and scoped services | `apps/i/src/application/native.rs` | Existing native kernel; no additional registry |
| Task lifetime | `apps/i/src/turn.rs` | Fresh usage, projection, network counters, private notes and cancellation handle per task; terminal report after shutdown |
| Shared loop and interrupted tools | `crates/agent/src/lib.rs`, `crates/agent/src/recovery.rs` | Neither terminal rendering nor transport |
| Native host hooks | `apps/i/src/native_host.rs` | Connects the loop to services, steering, verification and checkpoints |
| Request projection | `apps/i/src/projection.rs`, `clients/web/src/runtime.rs` | Platform estimates and request construction; shared reductions in `crates/agent/src/harness.rs` |
| Native inference | `apps/i/src/inference.rs`, `apps/i/src/worker.rs` | Worker classifies failures; request retry policy and task attempt accounting are separate |
| Capability discovery and execution | `apps/i/src/capabilities.rs`, `apps/i/src/execution.rs` | Registration is not authorization. Check policy when dispatching |
| Session state | `apps/i/src/session_store.rs`, `crates/session/src/session_log/mod.rs` | Native adapter and durable snapshot/journal, respectively |
| Session owner | `crates/session/src/share/host.rs` | SessionHost coordinates dispatch, FIFO claims, turns, long polling, history and catalog reads |
| Session protocol | `crates/session/src/share/protocol.rs` | CLI and bridge share typed requests, replies and bounded local framing |
| Access and interaction | `crates/session/src/share/dispatch.rs` | Host checks permissions, questions, approval expiry and receipt visibility independently of transport |
| History projection | `crates/session/src/session_log/index.rs`, `crates/session/src/share/host/history.rs` | Read-only offsets into pinned files; lazy CLI pages and opaque per-reader Share tokens |
| Console | `clients/terminal/src/console/{launch,timing}.rs` | CLI argument and manifest composition, elapsed labels and timing persistence outside the event loop |
| Durable submissions | `crates/session/src/share/store.rs` | Leased checkpoint + incremental journal, independent of transcript and live output |
| Multi-client observation | `crates/session/src/share/events.rs` | One typed HostEvent contract, bounded shared event buffer and access-specific projection |

Terminal rendering, layout, picker, input, tools, output and progress
live under `clients/terminal/src/console_ui/`. The provider connection
facade delegates CLI, account, model and installer work to its children.
The browser runtime separates transport, projection, budgeting, checkpoint,
request, summary and turn glue. Share queue and turn transitions are distinct
from dispatch, storage and transport.

`crates/agent/src/lifecycle.rs` defines observation events shared by native
and WASM runs. A normal tool turn emits turn.started, model.requested,
model.completed, tool.started, tool.completed, another model pair and
turn.completed. Failure ends with turn.failed. There are also question,
approval and fold notifications. These are logical transitions, not a count
of HTTP attempts or a permission grant. Payloads carry no prompts or
arguments. The control bridge projects them separately from live output.
Journal and wire estimates use `crates/context/src/weight.rs`; only journal
projection discards internal metadata. Provider usage and matching-image
calibration are distinct from conservative local estimates.

These are internal modules, not independent processes or new plugin APIs.
The native Api remains a facade over the current run. A local attachment and
the Web bridge use the same SessionHost dispatch path. The Unix adapter owns
socket deadlines, authentication and connection limits, not session decisions.
The bridge maps the shared interactions to guest messages, including streaming
UTF-8 decoding. Terminal control frames and the browser-local WASM API remain
separate adapters: a standalone browser workspace does not join a native
session implicitly. See [Share storage and access](local-session-share.md).

The native built-in tool catalog is cached per plugin set, not in a global
matrix of configuration flags. With deferred file tools the expanded catalog
retains the initial schema prefix. Revealing tools in one runner neither
enables them in another nor changes either runner's approval policy.

### Display contracts

CLI and Share use `Phase`; the standalone Web controller exposes the same
`idle | running | question | approval` vocabulary via `sessionActivity`.
Preparing, admitting and finishing remain internal running phases. Queue
depth counts pending inputs, not active work. A phase is not an approval
grant or evidence of successful execution. A resumed transcript is display
data, never a request to repeat a tool call. Background consoles receive
coalesced wake notifications on accepted inputs, approvals and interrupts;
control-only child frames wake the same queue as text. Interactive resize,
title animation and signal handling retain a 250 ms fallback. Task drafts,
child I/O, inspection commands and clocks live under `console/`; the owner
loop serializes transitions. Host start/finish events are emitted inside the
turn transition, never by a transport. Questions and approvals are exclusive.

### Request projection and recovery

Wire audits report JSON byte counts, not billed tokens. Image parts are
separated from the surrounding message; schema, history, input, system and
tool output are attributed independently. The first changed item and common
prefix length are diagnostics, not cache-hit claims. A third consecutive
identical read adds a transient hint without modifying structured results.
Native and WASM use Run::finish_output for preview, clipping and paging;
only storage and authorization remain host-specific. A bounded native
thread-local index for the last session directory holds up to 4096
(tool, SHA-256) locations from pack headers. Only complete results qualify,
and the candidate is verified against the actual bytes before reuse.
A miss or stale entry can cost an extra copy, not a wrong result. This runs **after** actual execution and never
memoizes authority, skips a tool, or treats a partial match as equal.

The offline suite checks a 4 MiB span-vector ceiling for 100,000 messages
(not process RSS), two concurrent readers and whole call/result pagination.
Evaluation groups count all attempts for success rate; timing covers only
measured rows. Compare costs only for paired correct, fully priced runs;
unknown provider cache usage is not zero. CI also runs browser Share
recovery and local fixture benchmarks, not paid model calls.

Keep the transcript and request view separate. Native and WASM share text fold
targets and the rejection reduction order: one restorable old image, otherwise
eligible old tool results, otherwise eligible old replies. Respect adapter
permissions and retain recent replies. A reduction is not permission to retry:
the adapter must verify the smaller request and apply the existing limits.
Native estimates and browser wire weights are not interchangeable.

The host identifies projected meter notes and selected private context by
origin, not by matching user text. Projection metadata is stripped before
provider serialization. Wire-only byte attribution still uses a label heuristic;
it cannot recover authoritative user intent or exact provider cache hits.

The managed connection retry budget is per logical request. The optional
physical worker limit covers the entire task, including cancelled attempts.
Only explicit retry classifications enter the connection retry loop. The
managed transport-uncertain exception can incur another charge and reserves
another request; diagnostic strings alone never authorize replay. See [network
recovery](network.md) for limits and exceptions.

The console shares one read-only index per thread/revision between dialogue,
input history, task card, recovery notice and usage. It pins handles and byte
spans, not hydrated images. This display cache must not drive authorization,
budget enforcement or execution recovery. The journal writer must be reopened
after an interrupted append, even when the next commit looks unchanged.
Regression cases exit a child without unwinding mid-tool, inject StorageFull
between checksum and payload, reject a corrupt complete frame, and race
eight guests with duplicate submissions. No test fills the user's volume.

The CLI and Share project the same display-only question via the index's
`dialogue_len` and `dialogue_row`. The console uses separate position lists for
prompt recall and deferred tool results. The Share reader retains its own
snapshot lifetime for remote cursors. The local dashboard reads the bounded
event feed instead of reopening the session. Its HTML, CSS, metrics, view
and stream are embedded at compile time; assets need no extra HTTP routes.

Slash command labels, hints, icons and platform availability live in
`clients/web/app/commands.json`. The terminal's `command_catalog.rs` parses
the embedded catalog once. Each (platform, command) pair is unique; disjoint
platforms can have different descriptions for the same name, as with
`/resume`. Help and completion share the approval visibility filter; catalog
visibility itself never grants permission. The editor owns selection and the
renderer uses one candidate list for both selection and display.

In the terminal, tool layout produces rows
without mutating the panel; input transitions are in `console_ui/tools.rs`.
The fixed renderer patches changed rows and freezes the visible selection
until dismissal. Worker calls share a single deadline and receive loop;
external tool calls and managed connections check cancellation while waiting.
An errored worker is discarded rather than reused for another operation.

Native request budgeting reuses prefix digests, byte estimates and image counts
only while exact rows and image policy agree (4096 rows, 2 MiB weight ceiling).
The managed ChatGPT worker also retains an exact prefix of transformed input
items for the life of one worker, under separate 4096-row / 2 MiB weight
limits. It truncates at the first changed row and validates the full assembled
body on every request. It does not shorten the transmitted history. Private
inputs bypass both caches. Provider-specific routing, retry classification
and budget identity live in `apps/i/src/inference/connection.rs`. This is not a cache
of model responses or an assertion about provider billing.

### Session index benchmark (macOS, debug)

Separate local processes, synthetic alternating user/assistant messages,
checkpoint generation with sync, index construction and reads of the newest
32 rows. Times are single observations on a warm filesystem, not an end-to-end
model benchmark. Logical bytes count file payloads, not physical SSD traffic;
`/usr/bin/time -l` reported zero block operations on both runs.

| Messages | Write | First read | Reuse | Peak RSS (bytes) | Logical read / written (bytes) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 100,000 | 36 ms | 429 ms | 8 us | 22,052,864 | 4,551,524 / 4,550,100 |
| 500,000 | 89 ms | 2131 ms | 8 us | 58,179,584 | 22,751,524 / 22,750,100 |

Build with `cargo test -p i-session --lib --no-run`, use the printed test binary
as TEST_BIN and run `I_BENCH_MESSAGES=100000 /usr/bin/time -l "$TEST_BIN" --ignored measure_session_restore --nocapture`.
Repeat with 500000. This measures the read-only path, not writer hydration.

## Transitions and cleanup

- States: PENDING, LOADING, ACTIVE, FAILED, UNLOADING, DISPOSED.
- Independent Fibers progress independently; one Fiber reconciles its latest requested target.
- Setup, rollback and teardown retain the exact admitted binding records.
- Owner provisions remain readable by owner/child disposers after public withdrawal, until owned
  cleanup completes. Manual explicit withdrawal is a separate operation, not an owner shutdown.
- Withdrawal stops new admission, then drains old consumers, including publicly unregistered consumers.
- Provider cleanup follows dependent cleanup. Sibling bindings need not wait for unrelated retirements.
- Independent top-level inverses start in reverse order and drain concurrently; explicit groups serialize.
- A late disposer is collected; partial setup failure rolls back acquired effects.
- FAILED does not retry on ordinary dependency refresh. Explicit update or definition replacement recovers.
- Emit, bail, serial, parallel and continuation-based waterfall are distinct event algorithms.

## Terminal shutdown

Application shutdown is separate from upstream's reusable root restart:

1. Reject new work and request cancellation.
2. Wait for admitted operations and safe persistence/checkpoint boundaries.
3. Drain dependent activations and release their resources.
4. Close persistent stores and return one shared shutdown report.

Bounded waits report retained resources; they never justify freeing resources still in use.
Cleanup continues independently when a caller abandons its waiter. Non-yielding trusted native code
cannot be forcibly preempted. Existing untrusted worker/process hard termination remains intact.
Hooks request ancestor shutdown without awaiting themselves. BFCache suspension cancels only;
non-persisted page teardown requests terminal shutdown.

## Durable tools and security

`read` accepts `files` ranges; `edit` accepts a path and an `edits` batch. Legacy top-level read/edit
forms and contradictory mixed arguments reject before committing a write. Batch atomicity, CRLF,
output budgets, approvals, conditional writes, journals and unknown-result/no-replay recovery remain required.

Plugin packages are validated before installation and again before use. Workspace grants, immutable
snapshots, OPFS locks and worker deadlines remain execution authorization boundaries. Guests never
receive a host Context. Disabling or updating a plugin retires future tool snapshots; a held snapshot
pins the admitted invocation through completion.

Invalid persisted conversations are retained in storage and remain available through raw store export;
a failed validation does not authorize deletion.

## Verification

Focused checks from the repository root (the Share test needs Unix, Share
dependencies, Playwright and Chromium; it uses a temporary home and mock model):

```sh
cargo build --manifest-path tools/test-fixtures/Cargo.toml --target-dir target
cargo test -p i -p i-plugins -p i-terminal -p i-services -p i-session -p i-tools -p i-web -p i-agent -p i-policy -p i-protocol -p i-kernel -p i-context-budget --lib --bins
cargo test -p i --test architecture --test application --test native_application --test agent --test session_lock --test analysis_cli --test tool_efficiency
cargo check --target wasm32-unknown-unknown --no-default-features --features wasm --lib
cargo build --bin i
cargo build --release --locked --manifest-path plugins/share/relay/Cargo.toml --target-dir plugins/share/relay/target
I_SHARE_TEST_BINARY=target/debug/i node --test plugins/share/test.mjs
```

Shared fixtures under `tests/fixtures/cordis/` execute the real upstream core and native kernel using
named barriers. Adapters preserve event ordering and error/state outcomes; watchdogs diagnose stalls,
not schedule them. Focused application tests use real filesystem/WASM/OPFS and guest boundaries.

### Request working set and accounting

The agent builds a sparse projection plan on original message indices.
Handoffs and whole attempts shadow nested changes. Only retained ranges
and replacements are materialized. The archive is not modified. The
`folds` measurement compares two ways of applying the same validated
plan to 32 synthetic 256 KiB tool outputs, verifying identical messages;
it is not a provider latency measurement. Batched reads use the encoded
JSON length of each added line rather than serializing the accumulated
text per line.

`crates/context/src/accounting.rs` validates cache reads and writes for
both task accounting and the cache observer. Missing or conflicting
counters do not become zero-cost requests. A reported write without a
write price leaves that request unpriced. `/meter` separates zero reads on
nonempty append-only prefixes from unavailable data; a stable prefix is
not proof that the provider cached it. Summary calls are a separate lane.

### Interactive plugin lifecycle

Startup validates external manifests (including those without modules)
using the host executable, never the custom task runner supplied by
`--bin`. Startup skips the managed connection check so `/login` remains
available. Builtin-only startup needs no validation subprocess. Expanded
snapshots are limited to 2 MB, matching the native manifest reader.

`/reload` re-reads trusted plugin bindings while idle, resolves declarations
relative to the source file, validates the candidate in the native executable
without starting workers, and atomically replaces the console's temporary
manifest. A failed reload keeps the last snapshot. New tasks get fresh worker
processes; this does not snapshot executable contents or rotate credentials.
Run `node --test scripts/test_console_reload.mjs` after a bundled release
build to exercise a live console through valid changes, rejected worker
arguments and directories, byte-for-byte rollback checks and a final reload.

### Repeatable offline measurements

After building the debug binary, run `node scripts/measure_runtime.mjs`
(macOS or Linux with /usr/bin/time). CI records the JSON in its Chromium
job summary. Startup measures a --version subprocess, **not** time to the first
model token. Each fixture's peak RSS measures the isolated test executable
(including fixture generation), not the compiler. On macOS arm64 debug,
`I_BENCH_MESSAGES=1000000` synthetic messages took 4.39 s to index and
read the last 32. The decoder uses one borrowed anchor per array and
builds the 24-byte spans directly. The benchmark checks the retained
span allocation and reports 256 sparse reads across four threads in
`shared_reads_256_us`. The alternating-role fixture checks every user
position in order and reports the count (`user_positions`) and allocated
vector capacity in bytes (`user_index_bytes`), separate from spans and
process RSS. At one million messages the 500,000 user offsets must fit in
2 MiB. See [verification](verification.md) for peak RSS
and cold-start comparisons. This tests
display pagination, not materializing a million messages for inference.
With 260 commits including journal rotations the writer reported
392,432 bytes vs 18,470,400 bytes of repeated full message serialization.
The test also reopens a legacy snapshot and checks the recovered messages.
This measures logical writes, not physical SSD traffic; durability is retained.

A 3,000-row prefix plus one synthetic 4 MiB image took about 51.2 ms cold
vs 1.23 ms warm (median of seven, clone excluded). A fixed terminal clock
tick wrote 25 bytes vs 160 for the sample full frame. Timing varies by
hardware. These are not provider cache hits or real cost savings. Pass a
version-1 task report as the optional first argument for input, cached input,
output, paired cache counts and reference USD coverage. Without a report,
usage is null. No model is contacted.

`i --clean-disk` reports retained history, images and tool outputs.
Optional unsigned MiB thresholds `I_WARN_HISTORY_MIB`, `I_WARN_IMAGES_MIB`
and `I_WARN_OUTPUTS_MIB` are advisory per workspace. By default only stale, unlocked
journals are candidates. Preview checks one active generation per session;
deletion rechecks it under lock and preserves case aliases. Add
`--orphan-images` to preview aged, digest-verified unreferenced blobs.
Pending or unreadable sessions are skipped, and missing or corrupt referenced
images disqualify the session from image cleanup. Storage preflight
reserves 16 MiB plus snapshot headroom (up to 64 MiB). For deletion, use `--cleanup-age-hours` (minimum 24),
`--cleanup-keep-mib` and explicit `--apply-cleanup` confirmation. Recheck
ownership and size under the session lock; never evict a referenced image
or output merely to meet an advisory budget.

Direct HTTP retries reuse an immutable body. Only transient connection
setup failures are eligible for jittered backoff within the attempt and
deadline limits. A truncated response after a POST is not a safe retry.

See [runtime evidence and limits](cordis-runtime.md) for source audit and verification status.
Local macOS checks do not certify Linux/Windows runtime behavior.
