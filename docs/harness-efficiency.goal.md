# Harness efficiency /goal

First run: stages 1–3. Second run: stages 4–5. Stage 6: [single-host Fleet](fleet-scale.goal.md), in progress.
Preserve the approval, permission, accounting, recovery and cancellation boundaries.
Do not infer that a command can be skipped from its arguments or its previous result.

## Stages

1. **Attribution.** In `--task-report`, compare `usage.resources.prefix_stats`
   (measured primary request body and JSON section bytes) with
   `usage.resources.estimated_usd_breakdown` (priced usage). Reconcile measured
   bytes with loopback HTTP and estimated cost with independently counted usage.
   Sections exclude framing; neither byte counts nor local prefix matches are
   provider cache hits. Unmeasured requests do not add bytes. Summary and
   delegate spend remain in their own lanes.
2. **Evidence.** Save at least 15% simulated cost on both unchanged and
   one-line-edited repeated reads. Verify full line reconstruction, three
   original journal receipts and visibility of the tracked range version in
   an archived preview. Only project consecutive plain OpenAI chat pairs
   (single complete numbered result, 512–65536 bytes, matching arguments,
   path, line positions and total lines, at least 10% smaller). Recompute
   against a visible full receipt on every projection. Never chain deltas.
   Edits, user messages, folds that hide the source, explicit tracking,
   signatures, errors and partial pages fall back to ordinary handling.
   Indexed preview handles are 1-based; page the original before using a delta.
3. **Progress.** Reduce redundant calls by at least 30%. `progress.observed`
   counts eligible complete read/list/glob/search results, `changed` and
   `unchanged` compare the same operation and arguments to the last result
   within eight observations. `unchanged_bytes` is raw output, not wire savings.
   `cycles` counts detections, not skipped calls. Two identical rounds of
   2–4 distinct probes request a strategy change on the next model request.
   Do not repeat the hint until new evidence or a barrier. Non-probes, failures
   and partial pages break the window. Respect disabled read hints and suppress
   advice spanning intervening user input. The existing single-probe advisor
   remains independent. No enforced termination, tool substitution or retry.
4. **Context and tool working set.** Replay long sessions with a
   pinned task brief, open decisions and live evidence; load less-used schemas
   on demand. Target 20% lower long-session input, no loss of discoverability,
   resume fidelity or simple-task latency.
5. **Value-based routing.** Compare single-agent, delegated and
   independent-review outcomes on identical fixtures. Use verifier feedback
   and marginal cost per accepted task, including failures and repairs.
   Target 15% lower cost per acceptance without lowering the acceptance rate
   or removing required reviews.
6. **10,000 logical agents** (in progress). Compare throughput and p95 queue time
   under bounded concurrency, hot tenants, lease expiry and crash/restart.
   Require higher sustained throughput with no regressions in fairness,
   durable completion, side effects, stale-result rejection or accounting.

## Stages 4–5: working sets and feedback

The native plain OpenAI chat projection now keeps up to eight visible,
full range anchors across interleaved reads. The match checks exact arguments,
path, line positions and total lines, not just a filename. Non-read pairs,
ambiguous or missing evidence and user input break reuse. Original messages,
decisions, receipts and executed reads are unchanged. No model summary,
extra planner call or disk cache is needed.

The minimal tool profile keeps initial schemas and the ordered, discoverable
catalog. It projects recently loaded or used schemas over the last six tool
batches (scan at most 128 rows; keep disclosure if history is insufficient).
Blocked or confirmation-gated reloads are pinned. The same working transcript
drives resume, budget estimates and requests. Full disclosure is unchanged.

Auto keeps the existing preflight quotes, concurrency limits and grouping.
For discretionary multi-area work with an explicit time value, after a priced
foreground wave of successful one-shot analysts it compares paid receipt
estimates with this optimistic bound:

```text
max_saved_ms = max(0, sum(child_ms) - max(wave_ms, max(child_ms)) - overhead_ms)
max_value_micros = floor(max_saved_ms * micros_per_second / 1000)
```

`wave_ms` is monotonic elapsed time from the first dispatch loop entry to
the end of the batch, including refills, idle gaps and result handoff, not
parent synthesis. The longest child is a lower bound on that interval.
`agent.route` includes `child_total_ms`, `wave_ms` and `overhead_ms` for
priced feedback. This is a routing estimate, not a measured serial replay.

If even that bound does not beat nonzero spend, keep ordinary follow-up work
local. A repairable host verifier rejection also switches eligible Auto work
to local repair. Both routes preserve independent review, receipt collection
and validated no-charge reuse. The host checks stale proposals as well as
projecting the new schema. New user steering clears the feedback; it cannot
override a pause, exhausted grant or takeover. Manual modes, explicit
separation and Goal windows do not use this heuristic. No cross-session
quality inference is made from a child response. Inspect `--task-report`
under `agent.route` for the decision and `usage.resources` for actual metering.

### Second-run reproduction

Use the same build command as below, but preserve the **post-stage-3**
binary before rebuilding. No provider credentials or existing sessions.

```sh
node scripts/check_harness_routing.mjs /path/to/after-stage-3 target/debug/i
node scripts/check_fleet_coding.mjs target/debug/i
```

Both versions use the same local policies and four-byte simulated input
tokens. All 12 reads are executed and compared with fixture contents. The
last two cases also restart the CLI and reload an idle tool by name without
executing it. Restart checks are outside the 12-read input measurement.

| Long-session case | Baseline input | Candidate input | Reduction |
| --- | ---: | ---: | ---: |
| Three interleaved ranges | 68,507 | 37,822 | 44.8% |
| Same ranges plus eight loaded tools | 91,503 | 49,556 | 45.8% |
| Twelve distinct files plus eight loaded tools | 50,307 | 39,047 | 22.4% |

In the last case, tool results stayed at 57,483 bytes. Schema traffic fell
from 105,341 to 60,296 bytes. In the first case, schemas stayed at 20,137
bytes and tool results fell from 220,249 to 97,504 bytes.

| Same arithmetic/file check, different policies | Baseline micro-USD | Candidate micro-USD | Paid children |
| --- | ---: | ---: | ---: |
| Solo | 6,284 | 6,284 | 0 → 0 |
| Auto, high coordination overhead | 16,954 | 12,580 | 4 → 2 |
| Auto, verifier repair | 20,308 | 15,794 | 4 → 2 |
| Auto, required independent review | 21,760 | 17,090 | 5 → 3 |
| Intentional terminal failure | 9,316 | 9,316 | 2 → 2 |

Four of five accepted in both versions, including one required review and
one repair. Total confirmed spend divided by acceptances: 18,655.5 → 15,266
micro-USD (−18.2%). A separate negative control proposes an ordinary batch
despite the new review-only schema and checks that no extra child is billed.
These are deterministic simulations of a model using the offered tools, not
an estimate of real model quality or of the frequency of redundant dispatches.
LLVM-instrumented runs skip wall timing explicitly; run the normal binaries
without `LLVM_PROFILE_FILE` for the latency gate.

### Second-run verification

The opening tree was dirty `edaed70` including stages 1–3. The second run
uses the build, formatting, Clippy and diff commands below, plus `node --check`
on the three harness scripts. The pre-change binary versus itself failed the
input gate. An intermediate build failed the resume check: the short live
tail was overriding restored disclosure. Refreshing from the actual working
transcript fixed it. One intermediate Node coverage run exceeded the 5%
latency gate (+20.90%); the immediate standalone repeat was −1.30%.
Three consecutive final 25-pair runs with the original 5% threshold passed:
87.17 → 89.96 ms (+3.21%, Node coverage), 71.27 → 70.95 ms (−0.44%),
73.33 → 72.76 ms (−0.78%). Timing is noisy; this does not establish a
production latency guarantee.

The original stage 1–3 fixture still passed against its own pre-stage-1
baseline. The separate coding fixture passed 5/5 per mode both before and
after, with one intentional repair each and unchanged requests and cost;
both Goal amendment and lost-receipt controls passed in each mode.

Rust 1.97.1 / LLVM 22: `cargo test --locked --offline --features bundled -p i --bin i --test agent -- --test-threads=2`
passed 473, ignored 4. In the seven affected Rust files the same Rust-only
scope moved from 3939/4119 lines and 1119/1372 branches to 4203/4393 and
1182/1440. Adding the instrumented routing fixture exercises the remaining
10 changed lines. Counts include inline tests, no generated files, and use
this run's opening snapshot, not HEAD. Paths below are under `apps/i/src`.

| File | Baseline lines | Combined lines | Changed lines | Combined branches |
| --- | ---: | ---: | ---: | ---: |
| `capabilities/discovery.rs` | 182/184 | 289/291 | 116/116 | 77/84 |
| `capabilities.rs` | 759/785 | 759/785 | N/A | 156/188 |
| `inference/excerpts/reads.rs` | 187/187 | 214/214 | 39/39 | 47/48 |
| `fleet/execution.rs` | 598/605 | 600/607 | 2/2 | 156/166 |
| `fleet/delegate.rs` | 1155/1171 | 1162/1178 | 8/8 | 403/452 |
| `native_host.rs` | 1058/1187 | 1064/1193 | 6/6 | 311/466 |
| `fleet/execution/gain.rs` | new | 125/125 | 125/125 | 36/36 |
| Total | 3939/4119 | 4213/4393 | 296/296 | 1186/1440 |

Node 26 test coverage: 414/418 source lines, 294/298 changed lines,
96.94% branches (four uncovered fixture error-handler lines). The new
gain module covers 36/36 branches. Legacy gaps remain, including
`native_host.rs` below 95% lines and 90% branches and
`fleet/delegate.rs` below 90% branches. No whole-project coverage,
real providers, private sessions, cross-platform or stage-6 load tests.

## P8.1–3: routing, excerpts and repeat reviews (2026-12-26)

Four regression tests failed on the opening code and passed after the changes:

- Two lanes, four synthetic 160 ms jobs, 320 ms elapsed and 10 ms overhead:
  the savings bound is 310 ms, not 470 ms. At 1,000 micro-USD/s and 320
  micro-USD spent, the next optional paid wave is blocked. Required review
  and validated free reuse are still available.
- Stateless follow-ups keep the full numbered source index. Both page reads
  and literal searches send only `id` and `content` per new excerpt. For
  `rates.txt` line 3, the serialized excerpt array is 33 instead of 84 bytes.
  This is **not** the reduction in total HTTP bytes, tokens or cost.
- Reversing six unchanged Git file sections in the same turn no longer
  buys a second review. Only the dispatch key is sorted. Preserve original
  input order, check an existing exact dispatch first, and require the same
  accepted scope and section hashes. A pending review cannot be reused.
  See [incremental review](fleet-patches.md#只复核变化的文件).

Opening snapshot: dirty `edaed70`, not HEAD alone. Offline bundled Rust 1.97.1,
LLVM 22 (`-C instrument-coverage -Zcoverage-options=branch`), loopback provider.
Same filters: 59 → 62 passed. Files include inline and integration tests,
not generated code. The single profile mismatch was in Tokio mpsc block
`offset`. These are not workspace-wide coverage or performance gates.

```sh
cargo test --locked --offline --features bundled -p i --bin i --test agent -- \
  fleet::execution fleet::evidence fleet::delegate fleet_delegate_cases::evidence \
  fleet_delegate_cases::inquiry fleet_delegate_cases::planning
```

| Path under apps/i/src/fleet unless noted | Lines before → after | Branches before → after | Changed lines | Changed branches |
| --- | ---: | ---: | ---: | ---: |
| `execution/gain.rs` | 126/126 → 159/159 | 33/36 → 33/36 | 40/40 | — |
| `delegate.rs` | 1324/1393 → 1328/1397 | 392/474 → 395/476 | 8/8 | 2/2 |
| `delegate/delta.rs` | 111/111 → 163/163 | 21/24 → 24/28 | 50/50 | 4/4 |
| `delegate/inquiry.rs` | 195/196 → 195/196 | 45/50 → 46/50 | 10/10 | 2/2 |
| `tests/fleet_delegate_cases/inquiry.rs` (repo root) | 990/992 → 1017/1019 | 121/136 → 125/140 | 33/33 | 6/6 |
| **Total** | **2746/2818 → 2862/2934** | **612/720 → 623/730** | **141/141** | **14/14** |

File totals use LCOV BRH/BRF. Counting positive BRDA records instead gives
621/720 → 634/730, including 23/24 → 28/28 for `delta.rs`. Changed branches
use BRDA on the changed lines. The discrepancy remains; do not infer full
module coverage. A Unix regression test verifies that a symlinked graph
directory is rejected without modifying the patch or graph.

Additional checks (isolated copy for tests):

```sh
cargo build --locked --offline --manifest-path tools/test-fixtures/Cargo.toml --target-dir target
cargo test --locked --offline --features bundled -p i --bin i --test agent --no-fail-fast -- --test-threads=4
cargo fmt --all -- --check
cargo clippy --locked --offline --features bundled -p i --lib --bin i --test agent --no-deps -- -D warnings
git diff --check
```

The first broad run failed 26 login cases without the fixture binary.
After building it: 237 CLI and 256 integration tests passed. After adding
the Unix-only test, the CLI rerun passed 238; three CLI and one integration
test remained ignored. The six loopback cases from `check_harness_routing.mjs`
also behaved as expected in a candidate-only smoke run, including one
required review and two intentional refusals/failures. No paired speed,
cost or endurance benchmark was run here.

## P8.4–6: accepted evidence, review scope and task cost (2026-12-26)

* **Explicit reuse only.** An accepted foreground result in a non-private
  session can survive restart without another model-issued read. Bind the
  exact request, session, policy, Goal, steering and connection before
  rebuilding an excerpt. The graph records page bounds and hashes, not a
  plaintext evidence cache. Check the whole file and exact numbered page
  locally; reprice the same routes and revalidate before handing back the
  original advice. No new read authority, approval, paid fallback or automatic
  search of previous sessions. Old graphs without these receipts miss.
* **Review scope.** With a valid accepted `since` baseline, retain unchanged
  sections in the current review if prior evidence is missing, risks or open
  items remain, or a touched dependency manifest, lockfile or migration
  suggests cross-file impact. Only send the supplied current patch, not old
  findings. This may increase input; it never adds a second reviewer, skips
  a changed section or bypasses the context or spending checks. For other
  high-risk changes explicitly request a fresh full review.
* **Two-turn benchmark.** Build each snapshot with the same toolchain,
  `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked --offline --features bundled -p i --bin i`.
  Preserve both binaries. Run `node scripts/check_fleet_reuse.mjs BEFORE AFTER 4`.
  Alternating pairs use the same loopback fixture. Its simulated model follows
  the advertised reuse contract, reading first unless told no new read tool
  is needed. Each assignment includes the first review and a fresh CLI process
  using the same session. One valid reuse and two refusal controls (edit
  outside the excerpt, still-pending review) per pair and binary. Report
  total cost, input, output and CLI time divided by successful reuses,
  **including** the cost of both controls. This is not the expected production
  mix. Time excludes fixture setup and operator acceptance. Four bytes per
  simulated token, 2/10 micro-USD per input/output token, no cache discount.
  Check usage against loopback counts, including zero pending charges.

[Four paired runs and binary hashes](fleet-reuse.bench.json), before and
after respectively: all four valid reuses succeeded, all eight negative
controls withheld the old advice. Each side made 12 paid child calls, all
in the first turn, and zero on restart. Model-issued reads fell from 24
to 12, total HTTP requests from 84 to 72. No model quality inference.

| Per successful reuse, including controls | Opening | Candidate | Reduction |
| --- | ---: | ---: | ---: |
| Simulated input tokens | 38,770 | 29,547 | 23.8% |
| Simulated output tokens | 730 | 616 | 15.6% |
| Simulated micro-USD | 84,840 | 65,254 | 23.1% |
| CLI ms including cold starts | 1,165.5 | 960.5 | 17.6% |

An unchanged assignment alone used 12,946 → 9,871 input tokens and
28,312 → 21,782 micro-USD. Timing is noisy: the first unchanged assignment
took over a second on each side. A single instrumented smoke pair under
load was slower on the candidate; only the uninstrumented paired run is
tabulated. These cases measure reuse, **not** the cost of expanded patch
reviews, provider cache hit rates, or general latency.

Same Rust filters and instrumentation as P8.1–3; opening tree is the dirty
post-P8.3 snapshot, not a clean checkout. 62 → 64 passed. The old version
required another read after restart and omitted unchanged files with open
risks; a separate regression reproduced the same omission for Cargo.toml.

| Path under apps/i/src/fleet unless noted | Lines before → after | Branches before → after | Changed lines | Changed branches |
| --- | ---: | ---: | ---: | ---: |
| `evidence.rs` | 440/441 → 505/506 | 78/80 → 84/86 | 63/63 | 6/6 |
| `delegate.rs` | 1328/1397 → 1347/1416 | 395/476 → 400/484 | 54/54 | 20/26 |
| `delegate/delta.rs` | 163/163 → 193/193 | 24/28 → 32/36 | 47/47 | 14/14 |
| `tests/fleet_delegate_cases/inquiry.rs` (repo root) | 1017/1019 → 1112/1114 | 125/140 → 141/156 | 99/99 | 18/18 |
| **Rust total** | **2948/3020 → 3157/3229** | **622/724 → 657/762** | **263/263** | **58/64** |

Same LLVM mismatch in Tokio mpsc `offset`; BRDA totals 632/724 → 667/762
instead of the BRH/BRF counts above. The new benchmark separately hit
107/107 lines, 42/43 branches under Node's test coverage (one pair, explicit
argument, default pair count not exercised). Not workspace-wide coverage.
An intermediate tool description exceeded the existing 2,700-byte minimal
catalog limit (2,749). Shortened the text and reran all 15 mode tests without
changing that threshold. No 24-hour or scale benchmark in this run.
Final offline bundled `cargo test -p i --bin i --test agent --no-fail-fast -- --test-threads=4`
with the isolated Rust fixture binary: 239 + 257 passed, four ignored
(session inspection, two storage benchmarks and a separate cache benchmark).
The same formatting, Clippy and diff checks as P8.1–3 passed, plus
`node --check scripts/check_fleet_reuse.mjs`. No real provider or private session.

## Stages 1–3: reproduction

Save a CLI built from the **pre-change working tree** before applying stages
1–3. Build both with the same toolchain, flags and profile. Run without other
builds for the latency gate.

```sh
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
cargo build --offline --locked --features bundled -p i --bin i
# Keep the first build outside the target directory; rebuild after changes.
node scripts/check_harness_efficiency.mjs /path/to/before target/debug/i
```

The runner uses fresh temporary homes, workspaces, sessions and a loopback
provider. The simulated price in microdollars is 2 × input + 10 × output;
each request body and reply message is rounded up separately at four bytes
per simulated token. No cached input. The script checks answers, task status,
provider calls, journal and accounting, then compares median wall time over
25 alternating CLI pairs after warm-up (at most +5%). Baseline vs itself must
fail the improvement gate. This is a protocol test, not a model quality study.

## Measured example

Opening tree: dirty `edaed70`, bundled dev profile, Node 26.13.1. Baseline
vs baseline failed the 15% gate as expected.

| Fixture | HTTP bytes before → after | Simulated microdollars before → after | Result |
| --- | ---: | ---: | --- |
| 60 lines × 3, identical | 34,765 → 24,526 | 18,724 → 13,606 | −27.3% |
| Same, one line edited | 34,483 → 24,445 | 18,584 → 13,566 | −27.0% |
| Alternating probes, follows hint | 45,823 → 23,666 | 26,030 → 13,588 | 6 → 2 redundant calls |
| Alternating probes, ignores hint | 45,813 → 45,944 | 26,022 → 26,088 | 6 → 6; all calls execute |
| 80-line tracked preview | 7,684 → 7,756 | 4,374 → 4,410 | version hidden → visible |

On identical reads, the only changed request section is tool output:
21,054 → 10,815 bytes. System plus tool schemas still cost 11,416 bytes
across four requests. On the two probe policies combined, redundant calls
fell from 12 to 8 (−33.3%). Count the first two distinct probes and the
final answer lookup as productive. The uncooperative case incurs the cost
of one hint; savings depend on the model acting on it.

Simple CLI latency, three consecutive 25-pair runs (baseline → candidate
median in ms): 66.50 → 69.77 (+4.91%, runner coverage enabled),
78.72 → 79.18 (+0.59%), 79.33 → 78.82 (−0.65%). All met the 5% gate;
do not extrapolate these short local runs to production tail latency.

## Verification scope

- `cargo fmt --all -- --check`, `git diff --check`, bundled build above,
  `node --check scripts/check_harness_efficiency.mjs`, and
  `cargo clippy --locked --offline --features bundled -p i -p i-agent -p i-policy -p i-tools -p i-protocol -p i-terminal -p i-session -p i-services --lib --bin i --test native_application --test agent --test fleet_maintenance --no-deps -- -D warnings`.
- `cargo test --locked --offline -p i-agent --lib` and
  `cargo test --locked --offline --features bundled -p i --bin i --test agent`
  with two test threads: 576 passed, 5 ignored. An existing exact snapshot
  initially failed on the new byte fields; updated the expected totals and
  reran. Includes denied writes, steering during approval, budget exhaustion,
  disconnected resume and durable tool failure without replay.
- `node scripts/check_fleet_coding.mjs <binary>` before and after: 5/5 coding
  fixtures per mode, 4/5 first-pass, one intentional repair, plus both
  lifecycle cases (goal amendment and lost receipt) per mode. No change in
  simulated cost or request counts for these independent controls.

Rust 1.97.1, LLVM 22 line/branch instrumentation, union of library, binary
and agent integration coverage. Includes inline tests; no generated files
in the seven-file scope. Baseline is the opening workspace, not a clean
checkout or staged diff. Change counts intersect instrumented lines with
additions since that snapshot.

| Rust file | Baseline lines | Current lines | Changed lines | Current branches |
| --- | ---: | ---: | ---: | ---: |
| `crates/agent/src/usage.rs` | 1020/1030 | 1069/1078 | 49/49 | 187/220 |
| `crates/agent/src/harness.rs` | 1160/1199 | 1241/1280 | 84/84 | 201/252 |
| `crates/agent/src/harness/progress.rs` | new | 141/141 | 141/141 | 32/34 |
| `apps/i/src/turn.rs` | 203/236 | 205/238 | 3/3 | 51/76 |
| `apps/i/src/inference.rs` | 678/740 | 682/744 | 6/6 | 162/210 |
| `apps/i/src/inference/excerpts.rs` | 372/374 | 372/374 | N/A (module declaration) | 94/106 |
| `apps/i/src/inference/excerpts/reads.rs` | new | 187/187 | 187/187 | 47/48 |
| Total | 3433/3579 | 3897/4042 | 470/470 | 774/946 |

Baseline branches: 661/834. Usage branches improved from 180/216 to
187/220, still below the 90% critical-module target. New JS fixture:
Node test-runner coverage 203/207 source lines, 95.96% branches (uncovered
error handlers). Not a whole-project measurement. No live provider, private
session, cross-platform, full workspace or 10,000-agent test was run.
