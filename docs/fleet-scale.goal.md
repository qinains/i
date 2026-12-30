# P6 — single-host Fleet (original soak passed; separate two- and four-lane gate runs)

Scope: logical, already-ready jobs; not 10,000 OS processes, parallel model
calls, or autonomous coding sessions. No distributed service, provider keys
or private conversations. Preserve the existing stream for one-at-a-time
delivery, untrusted consumers and dynamic splits. See the [pool protocol](fleet-threads.md#同机批量派发可选).

## P6.1–3: measurement, storage and fairness

* Freeze the pre-change binary **before** rebuilding (dirty edaed70 plus the
  previous stages). On macOS, use the bundled dev profile, debug info and
  incremental builds off. Binary SHA-256s and [paired observations](fleet-scale.bench.json)
  identify the comparisons, not a clean checkout of HEAD.
* `node scripts/check_fleet_scale.mjs BEFORE AFTER 10000 3` alternates order.
  Compare four original stream processes to a single trusted multiplexer with
  four logical slots, identical tasks and FULL commits. Measure from handoff
  of an initialized ready graph, including startup, until each ticket arrives;
  throughput includes durable drain. Report cumulative SQLite writer admission
  time, not CPU utilization or worker idle time. RSS is the largest individual
  CLI process, **not** aggregate memory. No real model latency is simulated.
* One writer transaction to lease and send a wave; one transaction for its
  receipts. No DB or Goal lock across pipe I/O. Inspectability is unchanged:
  every paid attempt still has its own leased/sent events and budget entry.
  Window halves at 2 s, grows by one after two consecutive responses within
  750 ms, and respects graph/host lease limits and a four-ticket transport
  budget per live local worker. This is a closed-loop batch, not preemption.
* Select the smallest next virtual finish (completed + 1)/weight, per graph
  within **one** pool. In the first 256 assignments for two equal queues, a
  double-weight queue and a three-task urgent queue: 64/64/125/3, Jain 1.0
  for the equal pair. All urgent tickets arrived first. Round-robin slot
  counts are logical assignments, not evidence that OS workers ran equally.

2026-12-24: medians of three paired runs at 10k; other sizes one pair each.
All answers exact, all jobs done, no outstanding charge after reconciliation.

| jobs | stream/s | pool/s | stream P95 ms | pool P95 ms |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 55 | 63 | 13.49 | 13.32 |
| 10 | 170 | 501 | 28.69 | 17.29 |
| 100 | 1,143 | 2,215 | 64.20 | 40.73 |
| 1,000 | 2,031 | 3,188 | 426.25 | 294.90 |
| 10,000 | 2,431 | 4,268 | 3,899.06 | 2,227.89 |
| 100,000 | 2,568 | 3,630 | 37,221.00 | 26,181.38 |

At 10k: throughput +75.6%, P95 -42.9%, summed lock wait 12,235,910 to
22,789 us (-99.8%), peak process RSS 19,628,032 to 22,642,688 bytes.
These are not worst-case guarantees. An early two-ticket implementation
missed P95 (-18.6%). A separate **single** Node coverage run under load also
missed (-18.9%); the three-pair coverage run passed. Coverage timings are
not included in the primary sample. The 100k P95 reduction was 29.7%, below
30% if applying the 10k threshold to 100k. A single job sends 2,034 rather
than 1,976 bytes. Don't route normal simple turns through the pool.

## P6.4–5: evidence, invalidation and recovery

The multiplexer receives graph context once and a per-wave dictionary of the
union of direct dependency results. A job references only its own inputs.
Do not fan out that dictionary to untrusted agents. The dictionary is
discarded, not reused across waves, origins or revisions. Materialize
hierarchical reductions as explicit dependent tasks, not lossy summaries
of private transcripts. At 10k context bytes fell from 17,580,000 to
4,395,000 (-75%), total dispatch bytes from 19,825,699 to 6,620,699 (-66.6%).
This is **transport** reuse, not verified provider tokens or cache savings.

Separately, `node scripts/check_fleet_projection.mjs BEFORE AFTER` runs a
39-node DAG against a loopback HTTP analyst: two private lookups, 32
shareable multiplications, four reductions, one final sum. It compares
individual stream requests to the opt-in `scripts/fleet_pool.mjs` adapter
on the pool. The mock measures received JSON bodies (including framing
inside JSON, excluding headers), computes from the actual projected inputs,
checks every dependency against the plan, and never receives ticket fences.
Requests fell from 39 to 27 and input from 51,502 to 36,766 bytes (-28.6%),
with 39/39 accepted and 39 logical charges on each side. This does not
estimate token prices or claim any saving on isolated or review jobs.
Delaying one batch by 2.05 s exercised widths 2,4,2,2,3,3,4. A separate
two-request disconnect retained the known sibling via its original ticket
and left one unconfirmed charge, with no replay. Mixed cohorts, retries,
incomplete, reordered and oversized answers, invalid IDs and missing
evidence are tested independently; malformed input must send nothing.

A non-cloneable Wave borrows the issuing graph and authority. Settlement
consumes it and checks cardinality, order and all ticket fields against the
issued frame. Durable idempotence remains in SQLite; losing a Wave is not
permission to execute again. Reject the entire input on a malformed ticket.
Preserve revoked answers for review without unlocking descendants. Steering
an in-flight attempt can release its replacement, never supply the old answer
to a reducer. Expiry does not refund a sent ticket.

The graph tests exercise split/reduce, per-job steering, writer contention,
revocation and SQLITE_FULL on the second job of both transactions. The CLI
fixture SIGKILLs the multiplexer after dispatch, observes four unconfirmed
holds and no fresh work, resubmits originals twice and rejects conflicts.
The later fixture also rejects a dynamic graph during mixed preflight
before dispatching from the valid one. The earlier scale samples predate
that extra assertion; the timed ready-queue scenario is unchanged.

## P6.6: acceptance and reproducibility

* 2026-12-25 sustained repeat, same pinned P5/P6 binaries, 10,000 tasks
  × 9 alternating rounds: throughput +53.04%, P95 −36.34%, lock wait
  −99.84%, projected evidence bytes −75%, mixed equal-share Jain 1.0.
  Separate from the 24-hour recovery and auto vs solo timing gates.

* `node scripts/check_fleet_threads.mjs target/debug/i 10000 --measure all`
  passed static, dynamic and interrupted modes. Repeated at 100,000:
  static local 26.93 s, original stream 151.76 s, dynamic 24.82 s, SIGKILL
  recovery 60.58 s. The interrupted run held the lost ticket and settled
  100,000/100,000 after the original receipt, zero left unconfirmed.
  The old stream still exists;
  this is not a speedup claim for that interface.
* `node scripts/check_fleet_coding.mjs target/debug/i`: deterministic HTTP,
  solo and auto each accepted 5/5, first pass 4/5. Three runs of the
  `scripts/harness_fixture.mjs` latency helper (auto ping as in
  `check_harness_routing.mjs`, 25 warm pairs each) gave +1.32%, -3.93%,
  +0.01%. No real providers.
* Separate auto-vs-solo gate: `node scripts/fleet_endurance.mjs evaluate`
  **failed** twice while the recovery matrix was active. Chat overhead
  +6.91% and +5.62% exceeded 5%; reads +1.67% and +2.38%, parallel
  -49.81% and -43.63%, cost +19.85%, quality unchanged. In a separate
  `node scripts/check_fleet_autonomy.mjs BIN 36 --measure` diagnostic,
  opening chat/read/parallel deltas were -1.52%/-4.57%/-50.95%, current
  +0.74%/+1.81%/-49.63%. The longer samples don't replace the failing
  12-pair gate. See the post-soak checks below.
  The bundled cargo build used by evaluate selects binary SHA-256
  `6fd86026e1183d64b4d2b6428881af76f4a872ac5bf1e0d6e10e8140bc07a2ef`;
  the pooled timing samples above use the separately identified test build.
* `node scripts/fleet_endurance.mjs smoke DIR 1701` passed. A first isolated
  launch lacked two example JSON build fixtures and earned no credit.
  After copying the fixtures, `node scripts/fleet_endurance.mjs soak DIR 1701`
  started on the frozen source, revision
  `32ec21a255847d61cd877a05df6ef306a7ca63497484f855d6ad9f7c4e92e2be`.
  **Passed** at 2026-12-25 23:53:33 +08:00: progress.json recorded
  86,405,191.67 ms across 5,667 passing batches (51,003 case runs).
  Final log entry: soak_pass=true; owner exited and released its lock.
  This is the existing nine-case recovery/approval matrix, including
  pool revocation under writer contention, not 24 hours at 100k saturation.
  Resume only with the same revision, mode, state directory and seed,
  after verifying the previous owner is gone.
  At 3,574 credited batches the execution environment restarted. The dead
  owner's lock was archived and the interrupted batch rerun. A later
  rebuild during batch 3,623 found a missing generated markdown.js include.
  Restored it from the frozen plugins/share/markdown.mjs (SHA-256
  `c118d8cb0dd82e45a0dc3edf6fd645311cfce01da355ebccbc0cd6a3271f6f60`,
  also identical to the earlier generated copy). The failed build and
  downtime received no credit. Batch 3,623 passed on restart. The Rust
  source, matrix, seed and state directory stayed fixed.
  After 3,822 passing batches the free-space guard (<1 GiB) stopped
  admission before the next batch. Cleared only rebuildable local Cargo
  cache and resumed at 3,823; downtime was not credited.
  The guard stopped again after 3,915, 4,081, 4,106, 4,148 and 4,159.
  A bounded local supervisor from 4,082 onward resumed only on this error,
  with at least 1.5 GiB free. No change to the runner or acceptance clock.
  Checked the seeded order of every completed batch in batches.log:
  only 1, 3,575 and 3,623 had extra uncredited prefixes (1, 5, 7 cases).
  The log has case starts throughout but per-batch JSON only from 3,575;
  earlier timing relies on the persisted checkpoint. Subsequent counters
  were contiguous, durations positive and under 300 s, with matching seed,
  revision, threshold and final state. Not an uninterrupted uptime claim.
* After soak, ran `node scripts/fleet_endurance.mjs evaluate` once on the
  frozen sources. The rebuild produced a different executable; repeated
  the same two fixtures separately against the preserved bundled binary:
  `node scripts/check_fleet_autonomy.mjs BIN 12 --measure` and
  `node scripts/check_fleet_coding.mjs BIN`. Full hashes and metrics are
  under evaluateAfterSoak in the [record](fleet-scale.bench.json).
  Chat/read harness overhead: −1.48%/+0.79% rebuilt, +1.19%/+1.91% pinned,
  both within +5%. Each coding arm accepted 5/5, first pass 4/5. Cost:
  92,822 → 111,244 mock microUSD (+19.85%, limit +20%).
  **Overall evaluate exited 1**: the separate four-range parallel speedup
  was 24.78% rebuilt and 24.89% pinned, short of 30%. All 24 auto samples
  reached only two active children; Darwin memory pressure read 2 after
  testing, consistent with the adaptive limit in plugins/fleet.rs. This
  was not a per-request pressure trace. Kept the cap and the threshold.
  The parallel fixture is distinct from both 10k ready-queue P95 and
  the 24-hour test; no claim of passing all performance checks.
* `cargo fmt --all -- --check`, bundled offline build, Clippy -D warnings
  (i, i-agent, i-policy, i-tools, i-protocol, i-terminal, i-session,
  i-services; libs, i, native_application, agent, fleet_maintenance).
  Rust 1.97.1 / LLVM 22 line and branch instrumentation:
  `cargo test --locked --offline --features bundled -p i-services -p i --lib --bin i --test fleet_maintenance`
  (574 passed, 6 ignored), plus instrumented pool and original --both CLI
  fixtures. Six touched Rust files including tests: opening 1,336/1,466 lines,
  154/182 branches; after 1,862/1,913 lines, 196/214 branches. The after
  scope includes extra CLI exercises. P6 additions against the opening
  snapshot: 445/451 lines, including 286/289 outside the scheduling test file.
  CLI entry 9/9, pool 189/191, graph 12/12, wave 76/77, scheduling tests
  159/162; config help has no mapped executable change. Critical paths
  combined 190/206 branches; older threads.rs alone remains at 43/52.
  Node test coverage on check_fleet_scale.mjs: 183/183 lines, 90.67%
  branches. Node test coverage on fleet_pool.mjs: 51/51 lines, 100% branches;
  check_fleet_projection.mjs: 206/209 lines, 97.65% branches (uncovered
  mock assertion handler). The standalone bundled agent integration suite
  passed 253 tests, 1 ignored. Not full-workspace or staged-vs-HEAD coverage.

## 2026-12-26 follow-up: local CLI latency (not the frozen P6 soak)

Current working tree, separate Cargo target, bundled offline builds with
debug info and incremental builds off. Unmodified
`node scripts/check_fleet_autonomy.mjs BIN 12` (dev runs with `--measure`
to collect failures). Each row has one warm-up pair and 12 alternating
pairs per scenario. Simple columns compare harness time, parallel compares
wall time. Binary IDs are SHA-256 prefixes.

| Build | Chat | Read | Parallel solo → auto, ms | Reduction |
|---|---:|---:|---:|---:|
| Dev before, `99a0e9a13230` | +0.24% | +9.82% | 766.36 → 583.50 | 23.86% |
| Dev buffered, `b86a1b7fb6a4` | +0.70% | −0.58% | 765.25 → 569.01 | 25.64% |
| Release buffered, `6a0e9c6eb4db` | +0.82% | +0.30% | 759.39 → 543.46 | 28.43% |

**Parallel still fails** (required 30%). Every auto sample peaked at two
children, not four. Darwin pressure read 2 around the runs, not continuously.
Neither resource limits nor durability settings were changed. A separate
non-scoring trace on a temporary fixture copy merged overlapping HTTP
handler intervals. Median auto time between disjoint intervals was 100 ms
in dev and 79 ms in release, versus 365/364 ms inside handlers. These gaps
include dispatch, persistence and transport, not just SQLite lock waits.
Release needs another 11.89 ms at the scored solo median. Do not attribute
the difference between runs or profiles solely to buffering.

* The 128-row JSON regression reproduced 4,099 underlying writes before
  buffering; it now requires at most two, with identical bytes. The 16 KiB
  buffer drains before sync and atomic replacement. Tests cover disk full
  during streaming and final drain, and cleanup after a denied rename.
* `node scripts/check_fleet_coding.mjs BIN` on buffered dev: both 5/5
  successful, 4/5 first pass; 92,822 → 111,244 simulated micros (+19.85%).
* `cargo +1.97.1 test --locked --offline -p i-session --lib` with LLVM 22
  branch instrumentation: 156 passed, two ignored. In `state.rs` only,
  61/64 → 125/125 lines, 2/4 → 6/6 branches. Changed lines 62/62
  including tests, 7/7 production. Both merges excluded the truncated
  profile from the file-size-limited fault child. Not workspace coverage.
* `cargo test --offline --locked --features bundled -p i -p i-services --lib --bin i --test agent fleet`:
  269 passed. Workspace format check and `i-session` library/test Clippy
  with `--no-deps -- -D warnings` passed.
* `node scripts/verify_fleet.mjs checklist` blocked before running the group:
  existing `check_console.py` differs from the manifest (377de87c vs
  4aed66dc). Other five pins match. No repinning or new soak.

## 2026-12-26 follow-up: foreground handoff

The plain native foreground path now stores available replies as **review**,
claims contiguous tickets, checks the current grant/window and commits
dispatch before polling the provider. It never awaits a sibling inside the
transaction. An aborted refill stops dispatch; valid receipts are retried
individually in SQLite, never by repeating HTTP calls. Background delivery,
external ledger holds, multi-round inquiries, evidence/revision checks,
checklist and one-lane dispatch keep their individual boundaries.

* Reproduction: abort the transition to sent on task 2. The previous two
  individual pulls left task 1 sent with one unconfirmed slot. The new
  transaction leaves all four tasks ready and the full budget available on
  reopen. Also exercised revocation just before commit, out-of-order and stale
  receipts, and duplicate delivery without a second charge. A loopback test
  holds one socket open, verifies a third request arrives without a barrier,
  and checks cancellation on a second run (two requests, no third).
* Non-scoring trace: in an isolated copy of the fixture, read the graph WAL
  on arrival of each child POST and count commit frames (nonzero database
  size in the frame header, matching salts). Four auto runs with two lanes:
  before, cumulative counts [3,3,7,7] in all four; batched prototype
  [2,2,4,4] three times and [2,2,3,3] once. Includes creation, excludes
  final settlement. Not a measurement of fsync count or elapsed speedup.
* Discarded a separate experiment overlapping transcript sync and marker
  writes: read overhead +7.14%, parallel reduction 26.14%. No snapshot
  changes retained. No change to the pinned fixtures, resource cap,
  SQLite synchronous=FULL, journal syncs or approval gates.

The system pressure reading subsequently returned to 1. Reran the **original**
`node scripts/check_fleet_autonomy.mjs BIN 12` without `--measure` on the
final builds, then on the preceding buffered binaries. All four runs
passed, with peak 4 on every auto parallel sample:

| Build (SHA-256 prefix) | Chat | Read | Parallel solo → auto, ms | Reduction |
|---|---:|---:|---:|---:|
| Dev before, `b86a1b7fb6a4` | +0.69% | −2.47% | 762.83 → 392.05 | 48.61% |
| Dev handoff, `d79ac648c35d` | −1.14% | +2.27% | 769.21 → 393.38 | 48.86% |
| Release before, `6a0e9c6eb4db` | +1.60% | +3.02% | 754.73 → 362.74 | 51.94% |
| Release handoff, `c3190bd1bb0c` | +1.17% | −3.09% | 762.88 → 373.16 | 51.08% |

These are **auto vs solo** comparisons, not improvements over the previous
binary. At pressure 2 the old release and two handoff prototypes respectively
measured 27.97%, 28.21% and 27.63% reductions at peak 2. This does **not**
establish a 30% win under memory pressure. No forced pressure signal.

To separate the code change from the lane count, a non-scoring copy of the
parallel fixture alternated old/new **auto** release binaries, one warm-up
pair and 36 measured pairs. All 72 samples peaked at four. Medians were
357.32 → 356.89 ms (−0.12%); the new build was faster in 20/36 pairs.
No material wall-time gain demonstrated. The improvement established here
is fewer commits on the dispatch path and atomic failure handling.
`node scripts/check_fleet_coding.mjs BIN` on the final release: both
5/5 successful and 4/5 first pass; 92,822 → 111,244 simulated micros
(+19.85%). This was not a repeat of the full pinned verifier or 24-hour soak.

Validation: isolated
`cargo +1.97.1 test --locked --offline --features bundled -p i -p i-services --lib --bin i --test agent fleet`
with LLVM 22 branch
instrumentation: 274 passed (82 + 74 + 118). Opening to final line coverage
in the three core Fleet files: delegate.rs 1203/1228 → 1306/1337,
graph/delivery.rs 175/178 → 216/220, graph/tests/maintenance.rs
212/222 → 297/317. The previous integration test binary was overwritten;
the old profile against a newer binary warned of mismatches, so no reliable
opening total for tests/fleet_delegate_cases/autonomy.rs (now 263/269).
Changed executable lines against the four opening files: 160/166, 41/42,
79/82 and 43/43, respectively. Changed branch outcomes 53/60, 12/12, 0/0
and 8/8. Full-file LLVM branch summaries respectively 425/494, 27/28,
13/20 and 31/42; the delegate file is below the 90% critical target.
Not whole-project coverage. Bundled offline dev/release builds,
`cargo fmt --all -- --check`, `git diff --check` and Clippy on the same
Fleet targets with `--no-deps -- -D warnings` passed.

## 2026-12-26 follow-up: delegation coverage and verifier

* Audited the console fixture against its pinned copy; the old manifest
  remains available in [records](records/fleet-autonomy-2026-12-24.verify.json).
  After the console hash mismatch, the verifier also reported 39 instead of
  32 tasks: seven link bullets were being counted as checkboxes. The updated
  [template](fleet-autonomy.verify.json) is only for new Goals.
  `node scripts/verify_fleet.mjs checklist`, `console` and `cli` passed with
  isolated binaries, as did the host-protocol and followup-recovery PTY checks.
  `node --test --experimental-test-coverage scripts/test_verify_fleet.mjs`
  hit 79/88 lines and 14/15 branches in the verifier (including the changed
  matcher) and 36/36 lines, 6/6 branches in its new tests.
* Consolidated foreground admission and completion checks. A Goal test
  retires a middle task and fails the last one: no partial advice escapes
  and all four paid responses settle. The child ledger conversion used to
  accept −0.0000001 USD as negative zero; it now rejects negative input
  before ledger settlement. This is a conversion regression test, not
  evidence of a negative charge from a provider.
* Same instrumented Fleet command as above: 278 passed (85 + 75 + 118).
  Opening → final: delegate.rs 1307/1337 → 1369/1393 lines, 426/494 →
  437/474 branches (92.19%). The denominator changed with the shared
  dispatch implementation and consolidated predicates. Integration file
  autonomy.rs 263/269 → 277/283 lines, 31/42 → 33/44 branches.
  Against this round's opening copies: 77/77 and 18/18 changed lines,
  40/44 and 2/2 changed branch outcomes, respectively. No full-workspace
  coverage or new soak. Format, diff whitespace and bundled offline Clippy
  with warnings denied passed for the Fleet targets.
* Core check (`cargo test --offline --locked --features bundled -p i -p i-protocol -p i-session -p i-terminal -p i-agent --lib --bin i --test fleet_maintenance`):
  first failed at the socket existence assertion in the killed-worker test.
  It passed in isolation before editing, so the initial cause is uncertain.
  Replaced the test's file-existence poll with an actual connection check
  before and after live retirement. No production socket change. Core rerun:
  868 passed, seven ignored. The socket case also passed 20/20 repetitions.
  The 35 steering tests alone hit 926/963 → 934/971 lines in steering.rs
  and 134/166 branches both times (changed test: 9/9 lines, 2/2 branches).

All parallel samples below peaked at two children (pressure readings of 2).
Original fixture, one warmup and alternating pairs, no threshold changes:

| Build (SHA-256 prefix) | Pairs | Chat | Read | Parallel solo → auto, ms | Reduction |
|---|---:|---:|---:|---:|---:|
| Opening Release `c3190bd1bb0c` | 12 | +0.66% | −3.70% | 754.39 → 536.93 | 28.83% |
| Final Release `bf62d4ef099e` | 12 | +2.10% | −2.27% | 750.40 → 528.99 | 29.51% |
| Final Release, extended | 36 | −0.30% | +0.88% | 756.57 → 544.74 | 28.00% |
| Final dev `f3cde075af49` | 12 | −1.53% | −0.75% | 770.96 → 575.82 | 25.31% |

**The benchmark group still exits 1 at two lanes.** At the extended solo
median the target is 529.60 ms, 15.14 ms below the observed auto median.
The independent Release coding check passed, 5/5 and 4/5 first pass for
both modes, +19.85% simulated cost. A bounded worker for timing hints
measured 29.75% vs solo; alternating auto binaries for 36 pairs measured
540.65 ms synchronous vs 540.03 ms with a worker (worker faster in 17/36).
Removed the experiment rather than retain a thread without a clear win.

## 2026-12-26: two-lane critical path

Isolated offline bundled Release, Darwin arm64. The original verifier and
fixtures were not changed. Each run uses one warm-up pair, alternating
order, loopback only, four 160 ms jobs, six auto requests vs one solo.
Every scored auto parallel sample peaked at **two**; the cap was four.
Pressure read 2 at spot checks; no overrides. [Samples and build IDs](records/fleet-two-lanes-2026-12-26.json).

| Release | Pairs | Chat | Read | Parallel solo → auto, ms | Reduction |
|---|---:|---:|---:|---:|---:|
| Opening | 12 | −9.87% | −2.01% | 747.23 → 521.79 | 30.17% |
| Warm provider | 12 | +3.98% | −2.68% | 739.59 → 523.92 | 29.16% |
| Plus compact Fleet receipts | 12 | +6.83% | +4.19% | 746.38 → 523.58 | 29.85% |
| Plus disposable timing cache | 36 | +0.21% | −1.44% | 741.03 → 518.53 | 30.03% |
| Same cache build, pinned group | 12 | −5.01% | +10.14% | 745.16 → 530.60 | 28.79% |
| Final incl. compact reads, pinned group | 12 | −1.18% | −2.57% | 746.98 → 516.85 | 30.81% |
| Final extended | 36 | +0.49% | +1.13% | 739.90 → 517.01 | 30.12% |

The final `node scripts/verify_fleet.mjs benchmark` and
`node scripts/check_fleet_autonomy.mjs BIN 36` both exited 0. The extended
median has just **0.92 ms** headroom; 22/36 individual pairs reached 30%.
Nearest-rank P95 wall time 752.08 → 534.63 ms. Do not infer a stable 30%
minimum or attribute the difference between separate runs to one patch.
The coding fixture scored 5/5 each, 4/5 first pass, 15 → 29 requests,
42,507 → 46,422 tokens, 92,822 → 111,244 simulated micros (+19.85%).

**What changed, holding Auto fixed:** separate non-scoring fixture copies
alternate two Auto binaries on the same loopback scenario. Earlier vs warm
only (18 pairs), start to first POST 60.14 → 45.33 ms (18/18 faster).
Opening vs final (36 pairs), wall median 527.32 → 508.02 ms (−3.66%,
30/36 faster), startup 54.36 → 42.27, gaps 74.18 → 64.86, merged HTTP
handler intervals 360.21 → 361.06, exit 40.25 → 41.25 ms. Phase medians
do not add. Gaps include IPC, transport, graph and journal work, not
SQLite lock time alone. The 30% gate measures Auto vs Solo, not this delta.

* Start only the exact default bundled provider while saving the first
  editable turn. It waits on stdin: no early payload, HTTP or approval.
  The same worker slot and normal request gates apply. No worker per child.
* For successful, single-field native read and delegate output within the
  inline limit, save the final receipt at the first finished checkpoint.
  Compare the exact ID-bound result before emitting the event. External
  tools, output hooks, failures and paging retain their original paths.
  The new journal assertion saw three rows before and two after (executing,
  finished); the rendering-hook case still has three and no raw answer.
* Only disposable `fleet-timing.json` uses atomic rename without forcing
  sync. A power loss may discard hints. No change to SQLite FULL, session
  log, accounting, or approval durability. An over-limit cache update used
  to replace a readable file; the regression now requires rejection and
  preservation of the last readable sample. No extra telemetry thread.

### Test scope for the two-lane change

* `cargo build --offline --locked --features bundled -p i --bin i --release`
  and the original `node scripts/verify_fleet.mjs` groups `checklist`,
  `cli`, `console`, `benchmark` individually passed (Release linked into
  an isolated verifier root). The last edit only restored the Unix guard
  to the descriptor test; it does not compile into the CLI.
* `cargo test --offline --locked --features bundled -p i -p i-services --lib --bin i --test agent fleet`:
  283 passed (89 + 76 + 118). The suites below overlap this selection.
* `cargo test --offline --locked --features bundled -p i -p i-protocol -p i-session -p i-terminal -p i-agent --lib --bin i --test fleet_maintenance`:
  872 passed, 7 ignored. `cargo fmt --all -- --check`, `git diff --check`
  and `cargo clippy --locked --offline --features bundled -p i -p i-services -p i-session --lib --bin i --test agent --no-deps -- -D warnings` passed.
* Same-scope opening and final isolated source copies, Rust 1.97.1,
  LLVM 22, `-C instrument-coverage -Zcoverage-options=branch`,
  `cargo +1.97.1 test --offline --locked --features bundled -p i --bin i --test agent -- fleet worker_pool lifecycle_hooks_modify interrupted_native_batch goal_shell_proof failed_worker_operations read_progress_precedes lean_can_disable_paging lean_archives_long_tool_outputs`:
  87 + 81 → 91 + 82 passed. Includes hook redaction, receipt mismatch,
  parallel reads, interrupted archive and crash recovery. In a diagnostic
  copy of the read fixture both modes also went from three tool records
  to two. LLVM reported one mismatched function on both sides; `-dump`
  identified Tokio mpsc block offset, outside these five files. Only the
  labeled LLVM profiles were merged, not default profiles of subprocesses
  which clear their environment.

| File | Lines before → after | Branches before → after | Changed lines | Changed branches |
|---|---|---|---:|---:|
| capabilities.rs | 496/863 → 539/907 | 99/190 → 104/196 | 60/60 | 8/8 |
| native_host.rs | 993/1351 → 1052/1410 | 235/482 → 248/494 | 70/70 | 21/22 |
| runner.rs | 605/770 → 605/770 | 180/264 → 180/264 | 1/1 | N/A |
| fleet/execution/history.rs | 126/126 → 140/140 | 8/10 → 8/10 | 16/16 | N/A |
| tests/fleet_delegate_cases/mod.rs | 712/728 → 765/779 | 98/118 → 101/120 | 48/48 | 2/2 |

Changed executable lines 195/195, branch outcomes 31/32 (the remaining
outcome is in the ordinary placeholder fallback). Relative to the dirty
opening files, not HEAD. Whole-file targets remain open; not a full
workspace, multi-platform, real-provider, or new 24-hour run.

## Async-safety boundary

[The vHarness paper](https://arxiv.org/html/2612.20556v1) motivates short,
synchronous admission transitions and single-use capabilities. It is not
a proof of this implementation. Fleet spans processes; a per-process epoch
alone cannot replace durable fences, holds or atomic graph updates.

For subsequent native work see [P7](harness-async-safety.goal.md). Its
single-use admissions and bounded interleavings are not a Verus proof
or OS sandbox. The P6 soak did not cover later P7 or product changes.
