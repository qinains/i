# Runtime acceptance plan

2026-12-17: pinned macOS idle runs `110b65cf2464` and `697e607c4e66`
passed 480 samples each over 8 hours, zero idle output, maximum CPU
0.0126% and 0.0125%, final minus initial median RSS -0.141 and -0.094 MiB.
These results predate login recovery and external reads.

Only mark a row complete after its checks pass. Keep live requests, publishing
and installation separate from offline validation.

## macOS offline regression (2026-12-17)

### P0-P3 acceptance record, indexed input paging

The local install in both bin directories matches min-size SHA-256
`dccf5b3391707735cc50a9a39bb8ce92557b04c288d31463282b8858b8b1ddaf`.
No release or deployment. Evidence by scope:

- P0: 13 session console tests, including the 1 MiB recall scan with a
  preserved draft, and 16 worker/retry tests passed. The PTY suite checked
  queue order by receipt, disconnect, rejoin, clean exit, abrupt owner
  death and exact provider history after recovery. The disk-full checks
  below were run separately, before this input-only change.
- P1: `scripts/check_console.py` passed, including focus suppression and
  resync, frozen selection, folded output and restored transcript navigation.
  Streaming edit P95 was 1.27 ms fixed and 1.26 ms inline. A 3-run smoke
  benchmark with 20 probes and idle disabled measured 15.652 / 49.850 /
  123.834 / 122.280 ms median starts in the four fixture shapes below.
  Maximum history P95 was 0.037 ms. This does not replace the strict run.
- P2: loopback checks passed for host verification, range deltas and the
  native/browser cost basis. Dashboard filters, neighboring request diffs,
  fold estimates, paired cache coverage and invoice comparison passed offline.
  Billing inputs were fixtures. No subscription charge was inferred.
- P3: six architecture tests and the web command catalog checks passed.
  Kernel and worker coverage includes queued cancellation, blocked writes,
  process reuse, timeouts and shutdown. Local results are not remote CI.

Re-audited the pinned Host build `4369b0fda069` with
`node scripts/check_console_soak.mjs <run.jsonl> <pinned-binary>`:
28,800.01 seconds, 480 samples, zero idle bytes, max CPU 0.0126%,
last minus first hourly median RSS -2.016 MiB. This is the 8-hour
baseline, not an 8-hour claim for each subsequent patch.

### Separate live comparison (2026-12-17)

Build `39aa41b5e614`, evidence and cross-file, four steps, 26 of 32 allowed
requests. With full tools, Sol 6.2 and Luna 6 both passed 2/2 (5 vs 7
requests, 11.2 vs 20.8 seconds, $0.0107459 vs $0.00076777 reference).
Discard the minimal-vs-full comparison: the fixture policy denied built-in
tool discovery and both minimal Luna runs exhausted the step budget.
The policy regression test now distinguishes built-in and external tools.
No paid rerun or invoice data was used for this correction.

### Workspace file links and emergency storage

Installed SHA-256 `53b740f66b0620f9271cbfa0bbe87b651e95e6fd48bf4917cef32c941c803979`.
The strict 30-run, 50-probe stress benchmark reported median starts of
13.264 / 45.270 / 122.612 / 120.385 ms (empty, 4800, 50000, dense 50000).
Maximum fixture P95: 1.424 ms first input, 0.048 ms steady input and
0.040 ms history. Short idle samples: zero output and at most 0.009% CPU.
The terminal suite passed 159 tests with one ignored. File tests cover
wrapped labels, spaces, URL encoding and workspace containment, not
launching GUI applications. Do not attribute earlier eight-hour runs to this build.

Before adding file links, a 64 MiB private test volume and loopback mock
verified that the model received a low-space notice. The session library's
16 MiB full-volume recovery test and partial-frame fault injection both
passed. Neither test asks a real model to delete files.

### Local install with login recovery and explicit outside reads

The two installed binaries and min-size artifact matched SHA-256
`580bd4d52e25fda6298d21b1ead4c4351c134b9999dfe2193a775b65b1ca3572`.
With `scripts/bench_console.py target/min-size/i --strict --stress --runs 30 --probes 50`:

| Fixture | Median start ms | First edit P95 ms | History P95 ms | Steady edit P95 ms |
|---|---:|---:|---:|---:|
| Empty | 12.499 | 1.094 | n/a | 0.036 |
| 4800 calls | 44.034 | 1.133 | 0.032 | 0.041 |
| 50000 calls | 122.870 | 0.994 | 0.036 | 0.041 |
| 50000 calls in one turn | 122.137 | 0.995 | 0.038 | 0.040 |

Short idle probes: zero bytes and at most 0.010% CPU. A separate pinned
eight-hour check started at 09:44 local time. No durations are pooled.

- P0: network (11) and application (4) tests passed. The agent suite had
  one mock login timeout at default parallelism; the full three-thread rerun
  passed 143 with one ignored. The login PTY checks killed plain and goal
  turns, a completed shell step and an unresolved shell step. No OS reboot.
- P1: fixed and inline PTY stream edit P95 1.30 and 1.35 ms respectively;
  the same suite checked focus suppression, selection and host recovery.
- P2/P3: the embedded Chromium dashboard, six architecture tests, workspace
  libraries, 73 CLI tests (one ignored), formatting and Clippy passed.
  Model cost tests use fixtures, not a new provider billing measurement.

### Installed build soak and browser plugin checks

At 03:53 local time, started a separate 28,800-second run against a
pinned copy of the installed Host fix (SHA-256 in Share browser matrix
below). Do not combine durations or memory readings with the two earlier
builds. The acceptance check is
`node scripts/check_console_soak.mjs <run.jsonl> <pinned-binary>` after
clean exit. This exercises the offline 50k-call PTY and history transitions,
not eight hours of live provider traffic.

The bundled feature alone runs zero tests in `browser_plugins`. The
Chromium CI job now also runs the native-host Rust tests with
`--no-default-features --features wasm`: browser_analysis, browser_plugins,
browser_provider and browser_recovery (23 passed locally). The schema check
compares OpenAI, Anthropic and Responses request tools to the public registry.
These tests do not replace the browser engine matrix.

### Live selection during tool output

`python3 scripts/check_console.py target/min-size/i` passed on the installed
Host fix. In the fixed-screen PTY, a drag kept the visible text unchanged
while 59 additional tool results arrived and a timer tick elapsed. One Esc
removed the hint, showed the 60-call group and retained the unsent draft.
The original task then finished once. The drag was cancelled without
writing to the clipboard. During the separate continuous tool stream,
edit P95 was 1.83 ms fixed and 3.47 ms inline.

### Versioned reads on the wire

The installed CLI and the existing local WebAssembly bundle passed the same
seven-request fixture in `tests/fixtures/tracked-reads.mjs`. It checks the
tool result in the outgoing model request. With explicit range tracking,
an unchanged file returned no lines. Changing line 2 and removing line 3
returned only line 2 and the new length. Reusing the old version in another
task in the same session returned the full current range. This reduces
duplicate tool output, not filesystem permission checks or earlier messages.
The offline native evaluation suite passed 22 tests; the lean browser harness
passed 15 each on Chromium and WebKit.

### Share browser matrix

Both installed CLI paths matched SHA-256
`4369b0fda069431a2d9efc6f8e27a76890d101804db75a60434e768759088708`.
Run `I_SHARE_TEST_BINARY="$HOME/.local/bin/i" I_SHARE_TEST_BROWSER=chromium node --test plugins/share/test.mjs`
and repeat with `webkit` and `firefox`. Local results: Chromium 40/40,
WebKit 39/39, Firefox 40/40. These counts include common tests repeated
per engine, not 119 distinct cases. The isolated loopback fixture used
the workspace Share plugin, synthetic provider and temporary account data.
It exercised control and read-only clients, revocation, ordered delivery,
reconnect and signaling recovery. The live relay-to-direct upgrade case
ran only in Chromium and Firefox; WebKit used relay. This does not test
installed plugin packaging, separate devices or public networking.

### Real volume exhaustion

The opt-in macOS test
`cargo test --offline --locked -p i-session --lib full_volume_recovers_committed_history_without_replay -- --ignored`
passed with a private 16 MiB HFS+ disk image. It checks that the fixture is
on a different device before filling it, with an independent 32 MiB write
ceiling. Both the filler and a real journal append reported StorageFull.
Before freeing space the reader saw only the two committed messages. After
freeing space, reopening and committing the same change twice produced
exactly three messages; the original reader still saw two. The reader thread
must exit before detach to release the thread-local index. The initial run
needed manual detach; the revised test detached automatically. This is not
a host-volume or power-loss test. The regular session suite passed 85 tests
with two opt-in tests skipped.

### Host crash and takeover

With the model fixture holding the response open after reading a seventh
request and another guest task queued, killing the host left the previous
runner connected beyond five seconds. The regression now checks for socket
closure, abnormal guest exit, the interrupted-turn recovery notice and no
additional requests through reopening and exiting. This proves local
cancellation, not rollback at the provider.

The full macOS PTY suite passed with the per-turn lease on installed build
`4369b0fda069431a2d9efc6f8e27a76890d101804db75a60434e768759088708`.
Bundled CLI and agent: 73 and 141 passed, one ignored in each suite.
Strict 30-run benchmark: 11.896 / 41.572 / 111.638 / 110.662 ms median
launch in table order. Worst first-edit and history P95: 1.524 / 0.035 ms;
short idle probes emitted zero bytes and used at most 0.009% CPU.
This is a subsequent build, not one of the long-running fixtures.

On that same build, the extended `check_local_guests` fixture also passed
with an active shell. A local model issued one shell call, the PTY explicitly
approved it, and a waiting shell's descendant held a file lock. After SIGKILL
of the host the lock became available within the five-second check (the
descendant would otherwise sleep 20 seconds). The descendant did not inherit
the owner lease variable. Reopening showed the recovery notice, with exactly
one start marker and no further model request through exit. This tests the
tracked Unix process group, not a deliberately detached process.

Both installed paths and the min-size artifact matched
`d91f910e6bc23f2d9ffc95d9cef8249ac0367933bbbc8b799a8b1bcde6234bc1`.
`python3 scripts/check_console.py ~/.local/bin/i` passed. After concurrent
queues, rejoin and clean shutdown, the test reopened the same session,
completed a fifth request and killed the idle host with SIGKILL. The guest
restored its terminal, reported the disconnect and exited with status 1.
Without removing the stale endpoint, the next owner and guest recovered
the fifth reply and completed a sixth request. The loopback server checked
the ordered non-system transcript at every step, not just the final answer.
This does not simulate losing the host mid-submission.

Tool stream edit P95: 3.25 ms fixed / 2.38 ms inline. The 30-run strict
benchmark against the installed CLI gave 11.787 / 41.028 / 109.641 / 108.483
ms startup in table order. Worst first-edit P95 1.250 ms, first history P95
0.036 ms, repeated recall P95 0.033 ms, short idle CPU at most 0.008% with
no idle bytes. The two earlier soaks are separate builds.

### Dashboard follow-up

The Chromium CI job also runs
`cargo test --locked -p i-terminal --lib embedded_dashboard_in_chromium -- --ignored`
after installing Chromium and the locked dependencies in `plugins/verify`.
Locally this passed with the actual Rust loopback server, embedded assets
and CSP. A request without the capability received 404. The browser rendered
two successive model summaries on a single NDJSON response without replacing
the first article, then cleared the feed and totals on disable. No external
provider or interactive desktop is needed. The four separate browser rendering
checks passed locally too; those use synthetic routes to control ring eviction
and session switching. This is local verification, not a hosted CI result.

The adjacent request comparison now pairs prefix measurements with their
request sequence even when the body exceeds the capture limit. Idle NDJSON
streams send a blank line every 15 seconds instead of rebuilding a snapshot.
The socket tests cover two consecutive heartbeats, delivery after append,
and disabling capture. A separate subscription test checks the four-tab cap,
slot reuse and no spurious notifications from connecting another tab.

Both local paths matched the verified build
`1837f7e66875a5b560466a0a1c8c8ac34d6d712ae3fed75e0c0aeec4baf592f1`.
Terminal library: 155 passed; native Node group: 35 passed; bundled workspace
Clippy passed. The same strict benchmark as below gave 11.644 / 41.347 /
112.397 / 110.845 ms startup in table order. Worst first-edit P95: 1.570 ms;
first history P95: 0.038 ms. Maximum short idle CPU: 0.011%, zero idle bytes.
Neither ongoing soak measures this build.

### Earlier runs

Both local installations matched the 6,685,296-byte min-size build
`697e607c4e6690dab5e71ecd4267022f8f7867c12fd8b0e9b410961992c5ae26`.
A separate 8-hour soak started on this hash at 01:05 local time, independent
of the 00:12 run below. Neither covers the subsequent network diagnostic
fix (`fbbf750c0f2511ce313dab55f9165a190509db9913f1865be1b0ddb7fac83719`).
For that fix, the bundled CLI and agent suites passed 73 and 140 tests,
including `bounded_managed_attempts_preserve_earlier_submission_uncertainty`.
Repeating the strict command below on the installed diagnostic fix gave
11.641 / 41.612 / 114.018 / 113.495 ms median startup in table order.
Worst first-edit and history P95 were 1.316 and 0.036 ms respectively;
the four short idle probes emitted no bytes and used at most 0.009% CPU.
The following PTY run on the 01:05 build passed
`python3 scripts/bench_console.py target/min-size/i --strict --stress --runs 30 --probes 50`.
Startup is the median of 30 processes, not cold filesystem latency.

| Calls / turns | Start ms | First edit P95 ms | Steady edit P95 ms | First history P95 ms | Repeated recall P95 ms |
|---|---:|---:|---:|---:|---:|
| Empty | 11.951 | 1.352 | 0.043 | - | - |
| 4,800 / 120 | 41.501 | 0.893 | 0.038 | 0.035 | 0.031 |
| 50,000 / 500 | 112.966 | 0.916 | 0.037 | 0.037 | 0.030 |
| 50,000 / 1 | 111.696 | 0.887 | 0.036 | 0.036 | 0.034 |

Each fixture's first process produced zero idle bytes; maximum idle CPU
across those four short probes was 0.011%. The native Node CI group
(evaluation, reload, dashboard and soak checker) passed 34 tests. Python
discovery passed 29, skipping the Linux procfs check.

The bundled workspace library suite passed 568 tests and the agent suite
passed 139. Separately ran the three ignored `measure_` benchmarks and the
offline cache fixture in both session modes. Debug profile: 10,000 messages
restored in 62.59 ms initially and 14.63 us with a reused index; prefix
budget median 36,582 vs 979 us; sparse projection 395 vs 544 us for cloning.
The opt-in paid model probe and standalone browser fixture were not part
of this run. Workspace fmt and bundled all-target Clippy with warnings
denied passed. These are local checks, not cross-platform CI results.

## CLI follow-up (local only, 2026-12-16)

- P0: journal writes validate the whole change, then write and sync before
  updating the live writer. On write/sync failure, reopen the poisoned writer
  before making further changes. A sync error is not proof that the disk lacks
  a complete frame: inspect recovery state instead of replaying a tool.
  `cargo test --locked -p i-session --lib` injects short writes and a failing
  publish callback for all nine change types, not a physical disk failure.
  On macOS and Linux, a separate child also hits the kernel file-size
  limit during a real append (EFBIG, not ENOSPC). The parent checks the
  incomplete tail, committed prefix, index and idempotent retry after exit.
  `killed_tool_writer_recovers_only_complete_results` also kills a child
  during a tool-result append, either halfway through its payload or after
  sync but before acknowledgement. On macOS both SIGKILL cases passed:
  the partial result stayed executing, the synced result was present once,
  and an existing index reader retained its old view. These test-only
  stop points exercise process loss, not a machine power failure.
- P0: three simultaneous interactive opens during delayed endpoint publication
  retry discovery only on lease contention. A launch carrying input must not
  silently attach. Run the i-terminal test `concurrent_session_open`.
  On macOS the PTY suite also ran three real consoles with a loopback
  model fixture (build `1b210f064a1f2e813f160c3ea7474d75b25e68bef74f2a16e795e49c1dcdf8ad`).
  Two guests queued while one turn was held. One detached and rejoined;
  both observed replies in receipt order. The model received four requests
  for four tasks. Both caught-up guests exited successfully and restored
  terminal settings on host shutdown. Run `python3 scripts/check_console.py
  target/min-size/i` on Unix. This does not test a network bridge.
- P0: keep approval visible when space permits, distinguish running and next
  model, and verify reconnect without replay. The offline network suite passed
  11 cases, including direct reconnect with a live countdown and cancellation
  during backoff. The PTY suite switches from connection setup to TLS/proxy
  backoff and checks only one countdown remains, then none on completion.
  It also restores 12 saved tools, expands and dismisses the
  panel with one Esc, checks for blank runs before the composer during a new
  turn and after closing completions, and verifies no replay in either layout.
  A missing mouse-up is tested both across focus changes and while focused:
  drag from the bottom row, move one column (one row redrawn), repeat that
  position (no bytes over a timer tick), then dismiss with Esc and type.
  The hint uses the bottom or top row outside the selection; a full-height
  selection has no spare row. This is not a multi-hour terminal test.
- P1: compact project/branch and numeric fields, keep separate hit regions,
  warn on high context and low quota. Layout tests cover 7–99 columns with
  wide characters, emoji and reversed fields. Verify colors on real terminals.
- P1: keep the first restored page, two wrapped pages and the bounded Markdown
  cache. Older pages retain an index cursor and tool range instead of decoded
  messages. Page metadata still scales with history visited. The i-terminal
  tests `indexed_pages_release` and `evicted_page_rejects` revisit a 12-page
  fixture at three widths and exercise a modified snapshot, respectively.
  Check the original tool results, code copy text, row count and absence of
  stale actions; these tests do not measure process RSS over time.
- P1: when browsing fixed-screen output, resizing reanchors the top line
  in live or saved history instead of counting from the bottom in old
  screen rows. Within a soft wrap the position is estimated from the
  previous width, not a byte offset. Wide graphemes, indents and reflowed
  tables can shift the exact character. Inline tool expansion retains its
  separate marker positioning. The two `reflow_keeps` tests cover mixed
  history, a wrapped link and its hit area, no-op repaint and bottom follow.
- P2: reuse footer metadata for up to two seconds on meter-only refreshes;
  configuration and turn changes bypass it. Recheck history paging, file
  version deduplication and dashboard cost comparisons before extending them.
- P3: separate footer state from screen geometry. PTY stream edit P95:
  fixed 2.18 ms, inline 2.61 ms. Continue checking command metadata and
  parity across live, restored and Web views. A new 8-hour soak started at
  00:12 on December 17 local time on the indexed paging build
  `110b65cf2464e617101fbabbfd30b5f3170dfdea853fb5afbb1e5d1f3ade8a83`.
  Only count a clean summary checked against that binary, not subsequent builds.
- P3: the 15-second tool/hook budget includes waiting for a busy worker and
  launching it. Cancellation while queued must not send the request or discard
  the active process. The IPC writer checks the deadline after encoding and
  before the first write. Only host-side preflight failures can carry
  `worker_preflight`; this classification does not authorize a retry.
  Worker stderr is drained with a cumulative byte limit, not stored as logs.
  Connection reuse requires matching argv, directory,
  managed provider, I/O limit and environment. Run
  `cargo test --locked --features bundled --bin i worker_` and
  `cargo test --locked --features bundled --test agent chatgpt_reuses_the_worker`.

| Priority | Acceptance | Evidence required |
|---|---|---|
| P0 | Goal acceptance uses the host verification policy; repeated work, refusal and decisions pause | Fixture turns, changed files, failing and denied checks, explicit resume |
| P0 | Recovery describes pending and uncertain effects without replay | Kill before and after dispatch, inspect checkpoint and restart |
| P0 | Detached owner keeps jobs alive | Disconnect, attach twice, read log and stop once |
| P0 | Share catches up beyond eight pages | Stable IDs, overlap, reconnect, lost anchor and concurrent clients |
| P1 | History and pixels load on demand; overflow fallback preserves current input | Context and image fixtures |
| P1 | Prefix changes identify messages/tools; budgets span turns | Paired usage, partial prices, restart and limit tests |
| P1 | Completion wakes opted-in model; tools discovered on demand | No idle model polling or extra default schemas |
| P2 | Clients share permissions, decisions, context and terminal events | Revocation, reconnect, read-only and control tests |
| P2 | Plugin lifecycle stays out of agent core | Load, unload, fault isolation, architecture tests |
| P2 | Native platform coverage | macOS, Linux, Windows PTY and abnormal exit |
| P3 | Offline baselines | Four ignored benchmarks, fmt, Clippy, unit and end-to-end tests |
| P3 | Online evaluation | Sol/Luna matched tasks, request totals, paired cache, priced coverage and cost |
| P3 | Release | CI, cross-device smoke, local and Share version checks, rollback |

## Offline recheck (macOS arm64, min-size, 2026-12-16)

Socket optimization build SHA-256 `3ff73bd7ee68df44be756e1057bf0e5a3a712e93b244aa5e2a3534ce1dba94f9`.
Only the Unix socket discovery descriptor skips the disk barrier. It still
uses a private temporary file and atomic replacement. Persistent session
and submission writes are unchanged. The restart test retains the old inode
and checks that the old nonce cannot authenticate to the new socket.
Alternating the previous and new CLI for 50 empty launches each gave first
edit P95 5.507 vs 1.149 ms. This isolates one source of delay but cannot
attribute every historical spike to storage.

Independent `python3 scripts/bench_console.py target/min-size/i --strict --stress --runs 50 --probes 50`:

| Fixture | Median start ms | First edit P95 ms | History P95 ms | Repeated recall P95 ms |
|---|---:|---:|---:|---:|
| Empty | 11.030 | 0.837 | n/a | n/a |
| 120 turns x 40 calls | 41.948 | 0.903 | 0.034 | 0.025 |
| 500 turns x 100 calls | 114.288 | 0.953 | 0.037 | 0.030 |
| 1 turn x 50000 calls | 113.296 | 0.915 | 0.032 | 0.031 |

Steady input P95 at most 0.036 ms; each three-second idle probe reported
0 bytes and 0.0% CPU. The eight-hour memory check remains on hold.

### Prior measurements

The mixed-batch answer index adds a 32-bit lookup key per tool result, not
the result text. It rechecks the full ID after reading a candidate. Tests
`restoring_an_answer_skips_unrelated_results_in_the_same_batch` and
`answer_filter_rechecks_ids_and_tracks_replaced_journal_rows` cover a
modified sibling over 1 MiB, escaped ID, collision and journal replacement.
CLI SHA-256 `1558776ae3898fa9c54df7df22e0acdc238134f7a100770732497d572486165a`:
strict 20-run check failed the dense first-edit P95 (17.254 ms). An unchanged
30-run repeat with 50 probes passed (5.827 ms dense, 5.894 ms worst across
fixtures). Median launches: 12.613 / 41.174 / 114.922 / 113.501 ms in the
order below. First-edit variance is unresolved.

Pre-paging local build `985e5f564cff6d15b85110e93a5a6c4afb2618b19e692725fa46a605c77ba285`:
`python3 scripts/bench_console.py target/min-size/i --strict --stress --runs 30 --probes 50`.
macOS uses libproc user + system ticks converted via the Mach timebase,
cross-checked against process CPU time. No idle PTY bytes during the first
three-second sample per fixture. This is a short measurement, not a soak.

| Calls | Median launch ms | First edit P95 ms | Steady edit P95 ms | First recall P95 ms | Idle CPU % |
|---|---:|---:|---:|---:|---:|
| Empty | 10.977 | 0.974 | 0.035 | n/a | 0.005 |
| 120 x 40 | 42.775 | 0.995 | 0.042 | 0.041 | 0.005 |
| 500 x 100 | 115.837 | 0.952 | 0.040 | 0.036 | 0.007 |
| 1 x 50000 | 115.934 | 0.959 | 0.043 | 0.033 | 0.011 |

Previous baseline:

CLI SHA-256 `966cd76909db142b02f41ea9a8b8326412d5f8c90c0266b101d81f9b68dba9b1`.
`python3 scripts/bench_console.py target/min-size/i --strict --stress --runs 20 --probes 50`
uses warmed launches; startup is the median, not a worst-case bound.

| Fixture | Start ms | First edit P95 ms | History P95 ms | Repeated recall P95 ms |
|---|---:|---:|---:|---:|
| Empty | 12.241 | 5.440 | n/a | n/a |
| 120 turns x 40 calls | 40.702 | 5.480 | 0.033 | 0.027 |
| 500 turns x 100 calls | 105.591 | 5.906 | 0.036 | 0.031 |
| 1 turn x 50000 calls | 104.569 | 5.818 | 0.035 | 0.034 |

First run of each fixture sampled idle for three seconds: 0.0% reported CPU
and zero PTY output bytes. This is not a long-term memory measurement.
Linux samples user and system ticks from procfs rather than whole-second
ps output. Zero means no measurable change at the sampling resolution.
The separate connection worker's loopback test truncates a 200 response
before and after initial body bytes and checks that neither yields a retry
kind. The host attempt tests use synthetic workers, not provider traffic.

Web uses the same blocker names. Before fetch, validation errors are
`before_model_submission`; without response headers the outcome remains
`model_submission_unknown`. Non-2xx headers give `provider_http_error` even
if reading the body fails. Broken successful responses give
`provider_invalid_response`. Only a fully read 400/422 with the structured
`context_length_exceeded` code allows one shorter follow-up. No error
message text is used to infer that code. With a rebuilt WASM package, run
`node_modules/.bin/playwright test tests/lean-harness.spec.mjs --workers=1`
from `clients/web/app` for Chromium and WebKit request-count checks, and
`node --test tests/platform.test.mjs` for the interrupted error-body case.

## Local baselines (macOS, unoptimized test profile, 2026-12-13)

- Sparse projection: 8,388,608 bytes to 7,850 visible; 374 us vs 574 us clone/replace.
- Long-prefix budget median: 1,004 us with reuse vs 36,738 us without.
- Session restore (10,000 messages): 33.16 ms cold, 13.96 us reused index.
- Cache benchmark runner: fresh and same-session offline fixtures passed.

These are individual local runs, not provider savings. Reproduce with
`I_BENCH_MESSAGES=10000 cargo test -p i-services -p i-agent -p i-session --lib measure_ -- --ignored --nocapture --test-threads=1`
and, after building the Rust fixtures,
`cargo test --features bundled -p i --test agent cache_benchmark_exercises -- --ignored`.

## Live comparison (2026-12-13)

Sol 6.2 and Luna 5.6, evidence and cross-file, six steps per arm, no
automatic retries. 20/48 requests issued; 19 responses. Full files: 4/4
correct, 11 requests, 0/23,405 cached input, $0.0253594 reference total.
Deferred files: 3 correct, one Luna cross-file connection error, 9 requests,
1,536/15,183 paired cached input, $0.0177518 recorded, **total unknown**.
The three jointly correct pairs cost $0.0239664 vs $0.0177518 (25.93%
lower on that subset). A single sample with missing usage is not evidence
of an overall win. Binary SHA-256:
`424bb0109237530b7cb63d092716c13eaaad04250331a0ae02901d7c58cb3b50`.

## Client checks (2026-12-13)

- Browser: rebuilt the WASM bundle; Chromium and WebKit passed the three
  verification scenarios each, including persisted goal reload with no
  repeat submission and a failed check followed by a verified repair.
- Share: the local Chromium + native CLI suite passed 19 tests. The
  control client inspected goal/context and interacted with the explicitly
  granted PTY. The host rejects private and unauthorized status reads.
  This is loopback evidence, not a physical second device test.
- Session indexing: the projection test reads counts across an initial
  snapshot, journal commit and undo. Only the current fold record is decoded
  for the query; the summary text is not part of the numeric response.
- Regression notes: Windows ConPTY requested its initial cursor location
  before consuming input. Linux PTY tests caught completion intercepting
  bare `/goal` after the catalog update. Keep both tests in the release gate.
