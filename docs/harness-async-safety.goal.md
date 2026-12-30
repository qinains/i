# Harness async safety — P7

The P6 recovery run remains pinned to its own pre-P7 source snapshot. It
does not certify these changes. No formal verification claim.

## P7.1 Native tool admission

[Protocol and limits](harness-events.md#原生工具的一次性授权p71).
In Rust, retain the exact immutable post-hook argument object rather than
serializing or storing a second digest. The policy check issues an
`ActionPermit` only on success. Its consuming entry point checks the name
and argument identity. The host's FnOnce closure captures the call ID,
chosen tool and the pre-hook `ToolAdmission`. A separate reusable policy
check cannot emit a start. The verifier uses the same final admission
without inventing a model tool ID. Goal operations retain their dedicated
checks; this does not add a generic approval prompt for Goal reads.

Regression: before the change, repeating a start for an outstanding ID
passed. The new assertion in
`scoped_worker_can_only_publish_into_its_own_turn` failed before and passed
after. Also tested replacement of a turn, changing Goal revision while
keeping the turn, acknowledged steering, cancellation, sealing, history
eviction, duplicate admissions spanning a completion, new authorized use
of a previously completed ID, mismatched name/arguments and refusal before
a pinned verifier could write its marker.

2026-12-25, local fixtures only:

* `cargo fmt --all -- --check`, `cargo build --offline --locked --features bundled -p i --bin i`,
  Clippy with -D warnings on the P6 eight-package native scope, and diff checks passed.
* `cargo test --locked --offline --features bundled -p i -p i-session --lib --bin i --test native_application --test agent`:
  629 passed, 6 ignored. Additional `-p i --test 'cordis_*'`: 65 passed.
  `python3 scripts/check_console.py BIN --approval-revision-only` passed.
* Rust 1.97.1 and LLVM 22 line/branch instrumentation, same Rust suites
  except native_application and Cordis, plus isolated CLI exercises of
  terminal authorization and denied sub-reads. Baseline is the pre-P7
  snapshot including P6, not HEAD. The first snapshot lacked a web
  include and then the test worker and smoke manifest; after supplying
  these fixtures, the baseline passed (617 tests, 6 ignored). The
  candidate passed 620, 6 ignored. Five Rust files including tests:
  3,757/4,050 lines and 780/1,080 branches before; 3,999/4,231 lines
  and 828/1,106 branches after including the extra CLI exercises.
  Changed: execution 56/56, native_host 20/20, steering/events 130/130,
  verification 25/26 (test-only unreachable fixture mismatch), steering
  re-export N/A. No comparable staged or whole-project measurement.
  Historical whole-module line and branch targets are not all met.

## P7.2–6 · native scope, 2026-12-25

* **Worker lifetimes.** Reproduced an old after-save hook acknowledging
  carried input when a continuation reused its logical turn. Terminal workers
  now receive the durable launch sequence in the same transaction that
  creates the admission. Retirement clears it even if the turn is kept.
  Hooks get the host's epoch, not a value supplied by an earlier plugin.
  Journal appends (including rotation) serialize with worker handoff. No
  model request, approval prompt or child execution holds this lock.
  Cancellation alone permits an admitted effect to save its receipt. A
  retired process cannot save, publish a result or capture a fresh admission.
  In-process turn-only helpers and unscoped CLI calls are not worker launches.
* **Context.** Reproduced a torn Responses request. The final native
  projection and bundled provider encoders check call/result pairs including
  replay IDs. Out-of-order results in one batch are legal; duplicates,
  orphans, interpolated messages, mismatched replay and open batches are not.
  The editable partial view, budget estimation and durable journal remain
  different representations. This does not inspect arbitrary bytes emitted by
  third-party plugins or implement a browser process fence.
* **Service lifetimes.** Reproduced withdrawal completing while an external
  async service call was suspended. Admission now takes a per-binding read
  lease before looking up the service. Replacement can serve new work;
  retirement waits for dependent cleanup and admitted callbacks, including
  cancellation by dropping the future. Do not await retirement of a binding
  from its own callback. This is not a lease for arbitrary detached work.
* **Effects.** Reproduced a second finished write replacing the first. New
  journal writes distinguish a durable verdict, a rendered archive preview
  and a complete result. Enrichment must preserve both typed verdicts.
  Validate the entire archive batch before append. Interrupted previews do
  not satisfy Goal verification. Historical WAL replay remains readable.
  No new accounting authority: transport submission and Fleet holds stay
  with their original ledgers. A missing receipt is not a refund, replay
  permit, proof of rollback or proof that a process stopped.
* **Finite transition verification.** The Rust compiler checks all 7×7×2×2
  cases of the actual journal admission predicate. Rank is strictly
  increasing except for an approval self-loop. A durable verdict cannot
  change, an archive promotion can only leave Preview, and Complete is
  terminal. Starting at Pending, induction gives at most one entry to
  Executing or Question and no restart from a receipt. A separate fixed-point
  test explores reachable states with dispatch, verdict and archive counters.
  Assumptions: a fresh call starts pending, rejected writes do not publish,
  one serialized writer, correct identity/epoch and verdict extraction,
  trusted executor and durable filesystem. This is **not** a Verus proof of
  the host, approval code, network, OS, SQLite, or the full asynchronous loop.

Offline Rust 1.97.1 / LLVM 22 line and branch instrumentation, P7.1 dirty
snapshot vs current source, 17 P7 files including tests. Command scope:
`cargo test --locked --offline --features bundled -p i-kernel -p i-protocol -p i-terminal -p i-agent -p i-session -p i --lib --bin i --test agent --test native_application --test 'cordis_*' --no-fail-fast -- --quiet --test-threads=2`.
Baseline 1,160 passed, 8 ignored; candidate including I01 tests 1,173 passed,
8 ignored. Candidate coverage also includes a local CLI fixture.
P7 files 8,173/8,858 lines, 1,571/2,086 branches before;
8,642/9,327 lines, 1,633/2,158 branches after. Changed lines 484/485:
all production changes covered, one cancellation-only future's normal
return unobserved. New journal gate 139/139 lines and 31/38 branches.
The historical whole-module and branch targets are not all met. No
whole-workspace, staged-diff, 24-hour P7 or external provider claim.

An additional regression exposed worker binding variables in local children.
Shell and verification now scrub them; the regression passed. In
`share_sandbox.rs` and `execution.rs`: 1,010/1,126 lines, 181/254 branches
before; 1,023/1,141 lines, 181/256 branches after; changed 21/21.
The wider suite initially failed an Anthropic replay test using an unpaired
tool call. Assert rejection first and then check opaque replay and tampering
with a paired result. Isolated `cargo test --locked --offline -p i-services
--lib providers::adapter::provider_tests`: 13 passed on each side;
`provider_tests.rs` 340/340 to 343/343 lines, 14/14 branches both, changed 8/8.

Final broader native regression: 1,541 passed, 11 ignored. Same offline
bundled test command as above with `-p i-policy -p i-services --test network
--test application --test fleet_maintenance` added and three test threads.
Format, bundled build, diff checks and Clippy with warnings denied passed
(Clippy includes i-tools; libs, i, native_application, agent, fleet_maintenance
and cordis_*; no dependency linting). This is not a full-workspace pass.

Isolated PTY: `python3 scripts/check_console.py BIN` with each of
`--approval-revision-only`, `--goal-revision-only`, `--fleet-goal-only`,
`--questions-only` and `--question-gates-only` passed. The P6 endurance
process uses its original snapshot.
