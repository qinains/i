# Cross-platform verification

## Upgrade and rollback gate

Exercise installation and relocation with the same bundled binary as packaging.
An unoptimized executable can exceed the 64 MiB installer limit even without
debug info. Keep the limit in place. On Unix, from the repository root:

```sh
cargo build --locked --features bundled,packaging --bin i --bin i-package --profile min-size
I_DEPLOYMENT_TEST_BINARY="$PWD/target/min-size/i" cargo test --locked --features bundled,packaging --test deployment
```

On Windows set `I_DEPLOYMENT_TEST_BINARY` to the absolute path of
`target/min-size/i.exe`. The test harness uses temporary homes and workspaces.

Check latency on the same distribution profile, not just the faster default
release build. On a quiet Unix host use
`python3 scripts/bench_console.py target/min-size/i --strict --runs 31 --probes 100 --check`.
The profile preserves per-message SHA-256 integrity checks and compiles only
the hashing dependency at speed level 3. Both large payloads and many short
records matter; see [console benchmarks](console.md) for fixture details.

Use two **trusted** bundled executables for the same OS/architecture. A
checksum beside a package detects corruption, not publisher identity. Never
run the integration checks on an untrusted download. The Python and Rust
package checks require one checksum per extracted file except SHA256SUMS,
including the executable. Verify the archive sidecar before extraction.

```sh
python3 scripts/test_check_package.py
cargo test --locked --manifest-path tools/native-tool/Cargo.toml
python3 scripts/check_package.py "dist/*-min-size.tar.gz" "dist/*-min-size.tar.xz"
python3 scripts/check_upgrade.py /absolute/path/to/previous/i /absolute/path/to/candidate/i
```

CI builds the previous release from its pinned commit, not a moving tag.
The rehearsal uses an isolated installation, temporary home and four
loopback inference requests. It verifies a refused bad checksum leaves the
old binary intact, the replacement keeps an exact backup, and the new
binary reads both the old conversation and its own subsequent turn. It
then moves the upgraded state aside and restores the old state and binary
together. The last request must contain only the original history and the
new rollback prompt. The executable hashes, not the version strings,
distinguish builds. This does not test live credentials or imply that an
old release can safely read new data.

For an actual rollback stop all writers first (including Share hosts).
Before replacing the binary, back up configuration, session data and
associated journals, image blobs and tool archives together, keeping
their permissions. Record the previous executable hash. On failure,
quarantine the post-upgrade state, restore the matching snapshot and
verified executable, check `i doctor` and inspect the last session
before resuming. Do not replay actions with unknown outcomes.

## Failure injection and session measurements

```sh
cargo test --locked -p i-session --lib session_log
cargo test --locked -p i --features bundled --bin i storage_wait
cargo test --locked -p i --features bundled --bin i net::tests
cargo test --locked -p i --features bundled --test agent native_kill
cargo test --locked -p i --features bundled --bin i measure_session_checkpoints_and_recovery -- --ignored --nocapture
```

The log tests cut a final record at each byte and separately inject
storage exhaustion. They do not fill the user's disk. The transport tests
contrast connection refusal before submission with a truncated response
after a POST. The checkpoint benchmark uses synthetic 1/8/32 MiB histories
and reports 12 samples per size. Compare like profiles and filesystems;
resume time here excludes process startup and network activity.

On macOS arm64, 12 consecutive runs of the following six filtered tests
passed (72 executions). This combines real child-process termination,
local network failures and injected storage faults; it does not demonstrate
survival of physical disk failure or network conditions outside loopback.

```sh
cargo test --locked --offline --features bundled -p i -p i-session --lib --bins --test agent -- native_kill refused_connection_recovers full_disk_mid_frame cancellation_wins simultaneous_restarts native_tool_failure_recovers
```

## Fast checks before native CI

With the corresponding Rust targets installed, the following checks exercise
target-specific branches (including test code) without linking or accessing
credential stores. They catch issues that a macOS-only Clippy run misses:

```sh
cargo clippy --locked --target x86_64-pc-windows-msvc -p i-terminal -p i-services -p i-session -p i-tools -p i-agent --all-targets -- -D warnings
cargo clippy --locked --target aarch64-pc-windows-msvc -p i-terminal -p i-services -p i-session -p i-tools -p i-agent --all-targets -- -D warnings
cargo clippy --locked --target x86_64-unknown-linux-gnu -p i-session -p i-tools -p i-agent --all-targets -- -D warnings
```

These are not native execution results. Linux services also need target
OpenSSL headers and libraries; the Windows bundled executable needs a C
toolchain and target SDK for ring. Run the full native CI matrix on the
revision being released. The historical results below do not verify a
modified working tree. Share's local socket and guest command entry points
are Unix-only; a Windows build does not verify those paths.

## Share browser verification

Use the bundled native binary, the locked npm dependencies in `plugins/share`
and `clients/web/app`, and the Playwright browsers installed for the latter.
From the repository root on macOS:

```sh
export I_SHARE_TEST_BINARY=target/release/i
cargo build --release --locked --manifest-path plugins/share/relay/Cargo.toml --target-dir plugins/share/relay/target
I_SHARE_TEST_BROWSER=chromium node --test plugins/share/test.mjs
I_SHARE_TEST_BROWSER=firefox node --test plugins/share/test.mjs
I_SHARE_TEST_BROWSER=webkit node --test plugins/share/test.mjs
bash plugins/share/deploy/test.sh
```

In the 2026-12-13 macOS run with `target/debug/i`, Chromium and Firefox
each passed 17 checks including relay-to-direct upgrade. WebKit passed
16 checks without the direct upgrade test. The pairing tests restart the
persistent bridge twice, once after trust and once after revocation. The
same browser must reconnect only in the first case, and an independent
browser must still require approval. Separate tests verify that revocation
keeps the existing inode and size, a malformed roster cannot grant access,
and an aborted peer cannot dispatch a deferred mutation through the audit
boundary. Simulated timers cover missed invitation notifications, watcher
failure, guest arrival and departure. The loopback test also requires
the persistent bridge to exit successfully within five seconds of revoke.
These tests do not measure energy consumption or fill the physical disk.
Protocol v2 rejects incompatible
ranges and missing pairing hooks rather than falling back to bearer access.
All three exercised write/control/view, reconnect, approvals, images, idle
timers, theme changes and a 320 x 395 viewport. Firefox uses a touch viewport
without mobile user-agent emulation. These are local loopback tests with a
fixture model, not physical phones, cross-network NAT or production traffic.
The browser fixture launches the relay from a freshly unpacked CI archive
outside the checkout and checks that the manifest, relay, probe, host entry
point and dependency metadata are not public URLs. The activation fixture
removes a listed module and checks that the service is not restarted, the
pointer is unchanged and no orphan staging directory remains.
Deployment tests restart real local relays with a simulated service manager;
they do not exercise production SSH permissions or systemd.

The Linux x86-64 and ARM64 CI jobs install bubblewrap and netcat, run the
release fixture with real `flock`, and include the normally ignored Share
process-isolation tests. The 24.04 ARM release runner can reject private
loopback setup with `RTM_NEWADDR: Operation not permitted`. On that exact
probe failure the job tests rejection without executing the command.
A separate 26.04 ARM job always requires all positive isolation tests,
as does the Linux x86-64 job. No job changes host namespace policy.
A competing activation with a valid archive must
fail at lock acquisition without staging, restarting, or changing the
release pointer. A macOS run exercised the lock branch using a Ruby
`File.flock` stand-in; neither that run nor the workflow definition proves
native Linux behavior. Check both jobs against the exact release revision.

## Local recovery and performance (2026-12-13)

To check idle behavior and local attachment teardown:

```sh
cargo test --locked --offline -p i-session -p i-terminal --lib
cargo build --locked --offline --features bundled -p i
python3 scripts/check_console.py target/debug/i
```

The Unix socket tests cover a partial frame, a saturated writer, an expired
deadline with fresh bytes available, and shutdown while another attachment
leaves its header unfinished. The partial-read test counts read attempts, not
watts. The terminal tests exercise focus notifications and coalesced wakes.
The PTY fixture runs a local background process while a mock agent turn is
paused and checks that the saved goal can be resumed after restarting.
These checks do not prove power savings on a particular terminal emulator.

The native matrix also runs a two-process goal recovery check without a
PTY. Both consoles reach the input prompt in the same workspace and named
session before the driver releases competing objectives. Exactly one
submission must reach the loopback model. A different session must not
inherit the goal. Selecting the original session must not submit; explicit
resume must include both the winning objective and the previous answer;
marking it done prevents another submission. On macOS arm64, 20 consecutive
pairs passed. This is not a Windows or Linux execution result.

```sh
I_EVAL_TEST_BINARY=target/debug/i node --test --test-name-pattern='concurrent goal' scripts/test_eval_lean_native.mjs
```

The storage wait, concurrent queue, interrupted recovery and orphan image
filters passed six tests. The console reload probe preserved the active
manifest after an invalid reload. To repeat on a bundled debug build:

```sh
cargo test --locked --offline --features bundled -p i -p i-session --lib --bins -- storage_wait orphan_collection concurrent recovery
I_EVAL_TEST_BINARY=target/debug/i node --test scripts/test_console_reload.mjs
I_BENCH_MESSAGES=1000000 CARGO_NET_OFFLINE=true node scripts/measure_runtime.mjs
I_BENCH_TURNS=50000 python3 scripts/check_console.py target/debug/i --measure-startup
```

The optional POSIX PTY benchmark starts three fresh CLI processes over one
synthetic snapshot, waits for an editable prompt and verifies Up recalls the
last user message. It measures wall time with 30 ms polling, not a cold disk
or the first model response. On macOS arm64 (debug, 50,000 turns, 3,739,041
bytes), observed prompt times were 268, 201 and 206 ms; maximum child RSS
was 25,427,968 bytes. No model or real session is used.

### 2026-12-14 synthetic runtime check (macOS arm64)

The comparison uses bundled min-size builds of `9e8475e` and `5cd3e8f`,
not the earlier v0.1.4 tag. The tag is suitable for the separate upgrade
exercise but did not produce the required task reports in the runtime harness.
One run per arm, no automatic retries. These observations predate the JSON
dependency update and are not release-build certification.

```sh
node scripts/eval_lean.mjs --run "$NEW" gpt-6.2-sol --single-model --suite runtime-ab --baseline-binary "$OLD" --steps 6 --max-requests 24 --rates scripts/eval_lean_rates.json
node scripts/eval_lean.mjs --run "$NEW" deepseek-flash --single-model --deepseek --suite runtime-ab --baseline-binary "$OLD" --steps 6 --max-requests 24 --rates scripts/eval_lean_rates.json
```

| Model / build | Correct | Reference USD incl. cache | Requests | Seconds | Cached/input |
|---|---:|---:|---:|---:|---:|
| Sol before | 2/2 | 0.034166 | 7 | 19.4 | 0/15163 |
| Sol after | 2/2 | 0.025720 | 6 | 15.0 | 0/12045 |
| Flash before | 1/2 | 0.001484898 | 8 | 6.7 | 22016/28199 |
| Flash after | 1/2 | 0.001099326 | 6 | 4.0 | 14592/19909 |

Both Flash runs returned 4427 cents and four records instead of 3127 and
three, consistent with counting the superseded B sale. Only the archive
task was correct on both Flash arms ($0.001045986 vs $0.000396810).
Totals include failed answers; prices use the local rate table, not a bill.
Do not promote a capability or route models from one pair.

In a macOS arm64 debug comparison with one million synthetic messages,
building spans during decoding instead of retaining a separate array of
borrowed rows reduced peak RSS from 93,192,192 to 76,546,048 bytes.
Cold indexing plus reading the last 32 rows took 4.264 s vs 4.433 s;
this is a memory improvement, not evidence of faster startup.
The extended fixture also checks the 24,000,000-byte span ceiling at
one million rows. Four threads sharing one pinned index verified 256
rows distributed from first to last in 869 microseconds including thread
startup (76,890,112 bytes peak RSS for the extended run). This is not
four independent cold starts. A separate unit test rechecks old rows
after a writer replaces progressively longer suffixes down to row zero.
The terminal tick wrote 25 bytes versus
160 for a full frame. These are local observations, not performance gates
or measurements of model latency.

## Native file-tool cost smoke test

The CLI and browser share five synthetic meter responses in
`tests/fixtures/provider-meter.mjs`: conflicting counters, explicit zero,
cache read + write with image input, impossible totals and unknown cache.
The two priced responses together cost $0.000450 at the fixture rates.
Run `node --test scripts/test_eval_web_harness.mjs` on Unix with the
built app and Playwright Chromium to exercise the evaluation script itself.
Its loopback Responses fixture checks rejection at the one-request limit
and a three-request repair including a write and runtime status. At the
fixture rates the latter reports 25% cached input and $0.0006075 total;
the $0.0001425 read discount is already reflected in that total. The
fixture has no upstream provider and does not use a saved login.
Run `I_EVAL_TEST_BINARY=target/debug/i node --test scripts/test_eval_lean_native.mjs`
and the browser `lean-harness.spec.mjs` to check both consumers.
For a separate wasm-pack build, run
`node scripts/stage_web_package.mjs target/goal-meter-fresh/pkg` after building
into that directory and set `I_TEST_WEB_PACKAGE` to its absolute path for
Playwright. Only the mock server uses this override; the app being served to
users is unchanged. The mock server uses the same inventory builder as the
release build to generate the worker and asset hashes in memory for the
selected package. Serving alternate WASM bytes under the installed worker's
original hashes prevents the PWA from installing.

```sh
I_TEST_WEB_PACKAGE="$PWD/target/goal-meter-fresh/pkg" npm --prefix clients/web/app exec -- playwright test --config clients/web/app/playwright.config.mjs --workers=1
```

In the verification and blocker-reporting tests, wait for the application's
Ready state before creating an additional BrowserAgent. A second concurrent
wasm-bindgen initialization can fetch the module twice. These tests use
intercepted responses and do not call a live provider.

On macOS (2026-12-13), the initial two-browser run had 413 passes,
two opt-in public registry skips and one Chromium timeout in the blocker
test. After waiting for Ready and adding transactional history cleanup,
the Chromium rerun passed 209 with the public registry test skipped.
WebKit reran the affected history-cleanup, output-archive, verification
and PWA suites (16/16), not the entire updated suite. Browser tests used
the separate WASM package; all 82 core and 45 optional asset hashes were
checked separately on the local site and the mock server. Node tests
passed 232/232. The deletion tests simulate a concurrent save from a
second database connection, check rollback of a batch with images and
tool evidence, then reload and explicitly confirm deletion again.

### Historical model comparison

Historical run, **not** a measurement of every subsequent build. The same
two synthetic tasks ran once per model and tool set, three steps per arm,
without automatic retries (21 of 24 authorized requests). The Sol model
was the configured connection default. Reference USD per million input /
cached input / output tokens: Sol 2 / 0.1 / 10, Luna 0.2 / 0.02 / 1.2.
All 21 responses were priced and reported zero cached tokens. This run
therefore cannot estimate savings from warm caches or actual account charges.

| Model | Task | Tools | Result | Requests | Input | Output | Reference USD |
|---|---|---|---|---:|---:|---:|---:|
| gpt-6.2-sol | evidence | full | step limit | 3 | 5958 | 112 | 0.0130360 |
| gpt-6.2-sol | evidence | deferred | correct | 3 | 5829 | 89 | 0.0125480 |
| gpt-5.6-luna | evidence | deferred | correct | 3 | 6158 | 140 | 0.0013996 |
| gpt-5.6-luna | evidence | full | correct | 3 | 6899 | 126 | 0.0015310 |
| gpt-6.2-sol | cross-file | deferred | correct | 2 | 3190 | 36 | 0.0067400 |
| gpt-6.2-sol | cross-file | full | correct | 2 | 3700 | 36 | 0.0077600 |
| gpt-5.6-luna | cross-file | full | correct | 2 | 3816 | 108 | 0.0008928 |
| gpt-5.6-luna | cross-file | deferred | correct | 3 | 5144 | 174 | 0.0012376 |

Including the unfinished run, full cost $0.0232198 (3/4 correct) and
deferred cost $0.0219252 (4/4). On the three jointly correct pairs the
totals were $0.0101838 and $0.0093772 respectively. Luna used one more
request on cross-file with deferred tools; neither strategy always wins.

Reproduction parameters for `scripts/eval_lean.mjs`: `--compare-file-tools
--steps 3 --max-requests 24 --rates scripts/eval_lean_rates.json`, smoke
suite, one repeat. A live rerun needs separate authorization. SHA-256:

- Binary: `a851e78c439259b3ff776e13c95fbefe94730beda1a621c80a9b38b7fe6817da`
- Controls: `c8a249cbeb304d809edf910755284f61d881d2170a71fd94d30065834b117e92`
- Evidence: `3dc0c327be1c289004a0e0edd282764fb65a0bf468e579e423b380879ba4d077`
- Cross-file: `bc730b196a1711935b0774f7c3836d33d625d6ade393911b75325851bb775417`

## Cordis integration baseline

[Integration CI](https://github.com/qinains/i/actions/runs/46425739823) on
`690e81d1222721c8749a3fec7701444fe4535a57` passed all nine jobs: the six native
targets, Chromium, WebKit, and the third-party notice check. The separate
[security audit](https://github.com/qinains/i/actions/runs/46425741276) and
[site build](https://github.com/qinains/i/actions/runs/46425750115) passed on the
same commit. This verifies the integration, not a new published release.

### Rechecking dependency and package changes

Inspect the resolved features and duplicate versions on the target you are
measuring. This example uses macOS arm64; change the target for other builds:

```sh
cargo tree --locked -p i --features bundled,packaging --target aarch64-apple-darwin -d
cargo tree --locked -p i --features bundled,packaging --target aarch64-apple-darwin -e features -i regex-automata
```

Repeated entries marked `(*)` in `cargo tree` are not duplicate copies. A lockfile
entry or a symbol attributed to a dependency is not a measurement of its effect
on the shipped binary. Compare the installed executable and each archive format
using the same target, toolchain, profile, and features. Keep historical numbers
separate from current results.

On Unix, `python3 scripts/package.py --profile min-size` creates both archives.
Pass the exact filenames from that build to `scripts/check_package.py`; don't
reuse an older archive from `dist/`. In particular, a socket closing before the
TLS ClientHello is not evidence of certificate rejection. The offline TLS check
requires a handshake attempt and a trust failure, not a panic or a retry. See
the [packaging guide](packaging.md) for build and validation commands.

## Earlier Cordis acceptance runs

The earlier [acceptance CI](https://github.com/qinains/i/actions/runs/44225806048)
passed all eight jobs on `f233dbcfc30ae7cbeba233284bfba49e1faaa3f1`:
six native targets plus 144/144 tests each in Chromium and WebKit.

Independently audited package source commit: `e409fc665d37724ea193bc37b8d73d78ad36e69c`.

GitHub Actions: [six-platform acceptance run](https://github.com/qinains/i/actions/runs/44214997537).
The verification branch is `ci/cordis-acceptance-20261118T003215Z`.
That run was red overall: all native jobs and Chromium passed, but both
WebKit attempts failed one test each. See the browser section for follow-up runs.

### Native matrix

These are native-architecture GitHub-hosted runners, not local ARM-to-x64
emulation. They are not a bare-metal performance benchmark.

| Runner | Target | Default tests | Bundled + packaging tests |
| --- | --- | ---: | ---: |
| ubuntu-latest | x86_64-unknown-linux-gnu | 373 | 386 |
| ubuntu-24.04-arm | aarch64-unknown-linux-gnu | 373 | 386 |
| macos-latest | aarch64-apple-darwin | 373 | 386 |
| macos-15-intel | x86_64-apple-darwin | 373 | 386 |
| windows-latest | x86_64-pc-windows-msvc | 360 | 372 |
| windows-11-arm | aarch64-pc-windows-msvc | 360 | 372 |

All six native jobs passed. Each test matrix also retains one explicitly
ignored historical 1,024-line guard. Platform-specific test counts differ.
The jobs additionally check strict Clippy, formatting, minimal features,
documentation tests and Python script regressions.
Unix runners also pass real PTY editing/setup restoration and offline TLS
rejection checks; those dedicated checks are not run by Windows CI.

### Packages

All six targets build optimized `min-size` packages. Each gzip/xz package, plus
each Windows ZIP, passes offline integration checks on its corresponding runner:

- SHA256 integrity, build metadata, and a single bundled executable;
- self-installation followed by source-directory relocation;
- portable worker bindings, all 17 advertised tools, and a synthetic model task;
- Unicode literal/regex search, bundled memory workers, and usage accounting.

All 14 archives were downloaded separately for an independent SHA256,
target/profile/layout, binary-size, and raw ZIP-name audit. All passed.
In particular, Windows ZIP member names contain forward slashes, not Windows
path separators. An earlier CI-green snapshot failed this independent audit;
its ZIP writer and validator were corrected before this verification.

Windows relocation verification allows only a bounded three-second wait for
Win32 access/sharing errors on the exact directory rename. Persistent errors
and unrelated failures still fail the check; installation is not replayed.
The specific owner of the transient access denial seen in an earlier run
was not identified.

### Browser and Cordis

CI rebuilds WASM and Cordis assets from committed source; locally ignored
generated bindings are not included in the verification snapshot.
The Chromium suite passed 144 tests. Node unit tests passed 150 tests and
Cordis build tests passed five tests. Python script tests passed 17 tests.

The first WebKit attempt passed 143 of 144 tests. The two-real-plugin test
reported the JSON plugin unavailable during task snapshot acquisition, then
failed waiting for approval. Its unavailable-plugin cause was not retained by
the existing snapshot API. An unchanged-code full WebKit rerun also passed
143/144, but the two-plugin test passed and a different file-preview test
failed during `browserContext.newPage` with the context/browser already closed.
The second failure occurred before that test's application assertions.
These different failures do not establish a shared cause or a runtime fix.
Local controls passed the same two-plugin test ten times, then both the
two-plugin and offline-plugin-PWA tests five times each. These controls do not
prove that the intermittent failure is fixed. No speculative runtime fix,
automatic test retry, or removed assertion is used to hide it.

Diagnostic follow-up: [CI on `20069e8`](https://github.com/qinains/i/actions/runs/44222983826).
It records the failing plugin-snapshot stage and an allowlisted error class,
without logging package paths or exception text. WebKit CI records browser
process output and labels OPFS setup separately from test-page creation.
The two-plugin and file-browser specs passed three local repetitions (15
tests); all 151 Node tests passed after regenerating PWA asset hashes. These
local results do not establish a root cause for either original CI failure.
All six native jobs and Chromium passed again. The follow-up CI also passed
143/144 on WebKit: both previous failures passed,
but the corrupt-transcript test did not see the expected recovery alert.
Its setup waited for `Saved`, which can appear before the startup flush; the
fixture now waits for `Ready` and verifies the corrupt record remains unopened
and a real workspace file survives. This is a test precondition fix, not a
shared explanation for the other intermittent WebKit failures.
The local full diagnostic WebKit suite passed 144/144 before the fixture
change, and the strengthened test passed five local WebKit repetitions.
A local probe reproduced the fixture race by delaying the startup UI write:
corruption injected before `Ready` was overwritten, while corruption injected
after `Ready` was isolated on reload. The complete Chromium security spec
passed three local repetitions (15 tests).
Both browser suites passed 144/144 in the acceptance rerun after the fixture
fix, and 151 Node tests passed. Neither of the two original WebKit failures
recurred, but their causes remain unconfirmed.

## Remaining boundaries

- The intermittent WebKit plugin-unavailable failure still needs a captured
  underlying inspection/storage error before claiming a root-cause fix.
  The separate WebKit context/page startup failure also remains unexplained.
- Windows ARM64 local TTY checks cover editing, approvals, cancellation and
  terminal-mode restoration, not full resize/soak parity or x64 TTY behavior.
- Prior bounded DeepSeek `deepseek-flash` synthetic live checks cover native
  tools/approvals/session recovery and real browser WASM streaming/reload/cancel.
  This CI run uses no real provider credentials or paid model requests.
- Other provider accounts, Developer ID distribution signing, Apple
  notarization, and performance improvements are not verified.
- No merge, tag, GitHub Release publication or Pages deployment was performed.
  Build/integration evidence is not formal signed-distribution acceptance.
