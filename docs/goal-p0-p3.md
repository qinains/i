# Runtime acceptance plan

Only mark a row complete after its checks pass. Keep live requests, publishing
and installation separate from offline validation.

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
