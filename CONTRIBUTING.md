# Contributing

Source: https://github.com/qinains/i · Documentation: https://i.lninl.com/docs/

## Start here

- [System overview](docs/system-overview.md)
- [Build your first plugin](docs/plugin-development.md)
- [Browser WASM plugin reference](docs/wasm-plugin-reference.md)
- [Native worker contract](docs/plugins.md)
- [Security reporting](SECURITY.md)

Rust 1.91+, Node.js and Python 3 are development prerequisites. Do not use a real
API key for unit/browser tests. Keep model traffic mocked unless a maintainer
explicitly authorizes a paid integration test.

## Development

```sh
cargo build --workspace
npm ci --prefix clients/web/app
sh scripts/build_web.sh
cd clients/web/app
npx playwright install chromium webkit
npm test
npm run test:browser -- tests/settings.spec.mjs tests/pending.spec.mjs
```

Run relevant Rust tests as well. For a plugin change:

```sh
cargo test -p i-wasm-sdk -p i-wasm-protocol -p i-wasm-package
sh scripts/build_plugin_fixtures.sh
cd clients/web/app
npm run test:browser -- tests/plugin-agent.spec.mjs tests/plugin-broker.spec.mjs
```

Report exact commands, failures and skipped tests. Distinguish targeted runs
from the full suite; see [verification history](docs/verification.md).

## Coverage policy

Use the same rules for human and agent contributions (see [AGENTS.md](AGENTS.md)).
These are review requirements, not a claim that every target has an automated gate.

| Scope | Line coverage | Branch coverage target |
| --- | ---: | ---: |
| Project-wide target | 85% | 80% |
| New or modified executable lines per change | 90% minimum | — |
| Each critical module: permissions, approvals, budgets, billing, storage, backup and recovery | 95% target and 95% minimum on changed lines | 90% |

Before commit, check the staged snapshot for formatting, compilation, new dead-code
warnings (none allowed) and relevant tests (all must pass). Compare covered lines
with all instrumented executable lines in scope, not an average of file percentages.
For changes, intersect those lines with additions in the staged diff against HEAD.
Check critical modules separately so unrelated hits cannot mask a gap. Report test
and generated code inclusion. No executable changes means N/A; missing instrumentation
means unverified, not a pass. Never exclude uncovered paths to reach a threshold.

Ratchet legacy coverage from the last accepted comparable baseline without regression,
even below target. Establish missing baselines first. Record the revision, toolchain,
features and test scope; do not compare incompatible reports. The changed-line minima
apply immediately. Supplement them with assertions on critical success, denial and
failure paths, including side effects after interruption. Zero hits alone do not
justify deletion: check cross-crate callers, dynamic registration and feature gates.

Before push, run full unit and integration tests and review merged coverage and
fault-injection results. Before release, verify supported platforms, UI, migration,
recovery and security checks. Document failed or unavailable checks and obtain
explicit maintainer approval for any exception before committing; record the reason,
risk and follow-up. Documentation-only changes need no executable coverage run.

### Local changed-line pilot

Run `scripts/pre-commit-coverage` from the repository root to check staged
`crates/protocol/**/*.rs` changes against HEAD. To opt in locally, if there is
no existing hook or custom hooks path, install that executable as
`.git/hooks/pre-commit`. Do not replace existing hooks. Run `git hook run pre-commit`
to verify the installation. To disable this pilot, remove only that local copy.

This offline pilot uses Python 3, cached Cargo dependencies and Rust-compatible
`llvm-profdata` and `llvm-cov` (tested with Rust 1.97.1 and LLVM 22). It runs
`i-protocol` library tests on an isolated index snapshot. The 90% gate counts
LLVM-mapped additions including test code. A changed Rust file with added lines
but no line map requires manual investigation and blocks the check. Module totals
are informational. This pilot does not enforce baseline, critical-module or
branch requirements, or measure other packages. Keep checking those separately.

### Offline Rust repository coverage

Run in a disposable public source checkout with cached Cargo dependencies,
Node 26, native PTY support and matching Rust/LLVM versions (tested on Apple
Silicon with Rust 1.97.1 and LLVM 22). Use a new output directory for each run:

```sh
node --test scripts/test_workspace_coverage.mjs
RUSTUP_TOOLCHAIN=1.97.1 node scripts/workspace_coverage.mjs --out /tmp/coverage-before --llvm /path/to/llvm/bin
RUSTUP_TOOLCHAIN=1.97.1 node scripts/workspace_coverage.mjs --out /tmp/coverage-after --llvm /path/to/llvm/bin --baseline /tmp/coverage-before/summary.json
```

The plan in `scripts/workspace_coverage.json` lists features, independent manifests,
integration targets and exact test filters. Review any additions for offline isolation.
The runner builds with an empty HOME and temporary target directory, instruments
local Rust packages only and exports one merged LLVM profile for tests and real
executables. It includes mapped test code, counts each source line once and uses
LLVM's complete branch totals, not the subset with individual branch records.
Review `targets.json` for failed, skipped, ignored and filtered tests, and
`summary.json` for both workspace and standalone counts, missing mappings and
comparable deltas. A module root may have no mapped lines even when its children
ran. The native report is not a pass for the changed-line or critical-module gates.
It does not measure benchmarks, doctests, other host platforms, wasm32 execution,
browser JavaScript, scripts or other non-Rust code.

## Pull requests

1. Fork the repository, create a focused branch from the default branch.
2. Describe the user-visible problem and the selected behavior before code.
3. Add a regression test that fails before the fix. For protocol changes, test
   malformed messages, cancellation, permissions, limits and partial effects.
4. Preserve unrelated edits. Avoid blanket formatting and generated artifacts.
5. Update user-facing docs and examples in the same PR.
6. Fill in the PR template: summary, interface changes, test evidence, security,
   compatibility, and known gaps. Screenshots help with UI changes.

Never commit `.env`, real keys, SSH material, browser profiles, local harness
configuration, OPFS/IndexedDB exports, real conversations or private endpoints.
Use unmistakable placeholders and synthetic fixtures. Run the release scanner
against the exact export before publishing. Do not attach raw network headers.

## Plugin submissions

Supply source, MIT-compatible licensing, a bounded manifest/schema, minimal
permissions, reproducible build commands, a synthetic test input/output and
failure behavior. Native subprocesses are trusted local programs, not a sandbox.
Browser plugins must use the WASM SDK and approved host operations, not DOM,
network, shell or native filesystem access. Installation is not permission to
enable a plugin silently in every workspace.

Contributions are licensed under the repository's MIT license. Preserve upstream
copyright and license notices; MIT for this project does not relicense vendored
dependencies or third-party assets.
