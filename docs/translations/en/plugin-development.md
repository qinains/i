# Build a Rust plugin from scratch

This guide covers two different plugin types: browser `.hplugin.zip` packages
and native NDJSON workers. Neither needs a real API key to build or test.
The CORS browser extension is not an agent plugin.

## Prerequisites

Work from the repository root with Rust 1.91+, Cargo, Node.js, and Python 3.
Browser tests also need the npm dependencies and Playwright browsers.

```sh
git clone https://github.com/qinains/i.git
cd i
rustup target add wasm32-unknown-unknown
```

The SDK is a repository path dependency; a crate of the same name is not
assumed to be published on crates.io.

## Tutorial 1: a browser word-count plugin

### Build the example

```sh
sh scripts/build_wasm_plugin.sh examples/wasm-word-count dist/plugins
```

The output is `dist/plugins/example.word-count-1.0.0.hplugin.zip`. The script
declares a memory maximum, compiles the module, copies the license, validates
the package, and updates the digest. Do not zip the entire crate directory.

### Match the Rust code to the manifest

`examples/wasm-word-count/Cargo.toml` uses `cdylib` and the repository SDK:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
i-wasm-sdk = { path = "../../plugins/wasm-sdk" }

[profile.release]
panic = "abort"
opt-level = "z"
lto = true
strip = true
```

The implementation is in `examples/wasm-word-count/src/lib.rs`:

```rust
use i_wasm_sdk::*;
#[derive(Default)]
pub struct WordCount;
impl Plugin for WordCount {
    fn start(&mut self, request: ToolRequest) -> StepOutput {
        if request.data.name != "count_words" {
            return StepOutput::Error { error: "unknown tool".into() };
        }
        match request.data.arguments["path"].as_str() {
            Some(path) => host_read(1, path),
            None => StepOutput::Error { error: "path required".into() },
        }
    }
    fn resume(&mut self, response: HostResponse) -> StepOutput {
        if !response.ok {
            return StepOutput::Error { error: response.error.unwrap_or_else(|| "read failed".into()) };
        }
        let result = response.result.unwrap_or(Value::Null);
        match result["text"].as_str() {
            Some(text) => StepOutput::Done {
                output: json!({"words":text.split_whitespace().count(),"characters":text.chars().count()}).to_string(),
            },
            None => StepOutput::Error { error: "invalid text response".into() },
        }
    }
}
export_plugin!(crate::WordCount);
```

The plugin never opens a file directly. It yields `fs.read`; the host checks
the active workspace and `workspace:read` grant, then returns text to
`resume`. The tool schema and local name come from `manifest.json`. This
example counts whitespace-separated words and Unicode scalar values, not
linguistic words or model tokens.

### Install and verify in the browser

```sh
npm ci --prefix clients/web/app
sh scripts/build_web.sh
cd clients/web/app
node serve.mjs
```

Open the localhost URL printed by the server. From **Plugins** in the top bar,
choose the package, review its permissions, install it, and enable it for
the current persistent workspace. Upload `notes.txt` containing
`hello world`. With a configured model, ask it to count the words; expect
`words:2,characters:11`. This calls your provider. Do not include your API
key in an issue or test log.

To test without a model account, start from the repository root:

```sh
sh scripts/build_plugin_fixtures.sh
cargo test -p i-wasm-sdk -p i-wasm-protocol -p i-wasm-package
cd clients/web/app
npx playwright install chromium webkit
npm run test:browser -- tests/plugin-agent.spec.mjs tests/plugin-broker.spec.mjs
```

The browser tests use a mock model and real WASM/OPFS. They do not establish
permissions on a live provider account.

### Adapt the example

Copy `examples/wasm-word-count` to a sibling directory. Change the crate name,
plugin ID, display name, tool name, and schema; keep the SDK path valid.
For pure computation use `workspace:none,storage:false`. Request
`read-write` only if you write files and storage only for persistent private
state. See `examples/wasm-json-format` for a pure computation example.
Increment the version and rebuild for each release.

Test valid input, missing or mistyped fields, unknown tools, denied writes,
path escape rejection, binary files, limits, invalid host IDs, timeouts and
cancellation, reloads, and workspace isolation. See the
[WASM plugin reference](../../wasm-plugin-reference.md).

## Tutorial 2: a persistent native NDJSON worker

```sh
cargo build --manifest-path examples/rust-plugin/Cargo.toml --release
printf '%s\n' '{"id":1,"event":"tool","workspace":"/tmp","data":{"name":"rust_word_count","arguments":{"text":"hello world"}}}' | examples/rust-plugin/target/release/i-plugin-example
```

Expect one JSON line with ID 1 and a `data.output` string containing
`words:2,characters:11`. Stdout is reserved for the protocol; terminate
and flush each frame and send logs to stderr. Return error strings with the
same ID. Do not silently replay a timed-out or failed operation; it might
already have produced a side effect.

`examples/rust-plugin.json` registers the worker. Relative executable paths
resolve against the manifest directory. To run from source:

```sh
cargo run --features bundled --bin i -- --plugins examples/rust-plugin.json -C /path/to/project
```

Missing model configuration prompts setup or reports an error. Core-only
builds also need a provider binding. Prefer explicit absolute `exec` and
`cwd` values in production; see `examples/rust-plugin.windows.json` for
Windows. Do not interpolate untrusted inputs into shell commands.

Native plugins are trusted OS processes, not WASM-sandboxed code. Hooks can
run automatically and need source review; tool calls still require host
approval. See the [worker contract](../../plugins.md) for lifecycles and frame
limits.

## Example: verify browser session recovery

In a trusted checkout, build WASM, install Playwright and its Chromium build,
and register the verification worker in a standalone manifest. This example
has no hooks, does not alter the system prompt, and uses no real provider
credentials for the acceptance tests:

```sh
npm ci --prefix clients/web/app
sh scripts/build_web.sh
(cd clients/web/app && npx playwright install chromium)
i -C "$PWD" --plugins examples/verification-plugin.json \
  'Run verify_project_check for browser-session-recovery. If it returns running, wait retry_after_ms and poll with the same run_id; do not start a second run. Report the observed result and evidence paths.'
```

The agent command itself requires a configured model and the usual approval
for an external tool. The test only uses a local browser with regression
fixtures. The worker accepts a fixed `check_id`, not commands, paths, URLs,
or extra arguments. It verifies two behaviors using real WASM and browser
storage: restoring an uninitialized session and draft after reload, and
exporting the old tab's own draft and attachments after a two-tab conflict
without overwriting what the other tab saved.

A run first returns `running`. Poll by `run_id` within the same `i` process.
Final outcomes are `passed`, `failed`, and `not_run`; missing dependencies,
unexecuted tests, incomplete output, and timeouts cannot count as passing.
JSON reports, stderr, summaries, and failure traces are kept in a local
temporary directory. The agent gets the summary and paths, not automatic
reads or uploads of raw logs. Each worker runs one check at a time and
retains only the latest result for polling. It does not edit sources,
commit, or publish; run native tests only in a checkout you trust.

Test the worker with `node --test examples/verification-plugin.test.mjs`.
Browser CI also runs the regressions independently of the agent.

## What to include in a pull request

Include source, license, manifest, reproducible build instructions, synthetic
inputs and outputs, a permissions rationale, test evidence, and any side
effects that can remain after a failure. Do not commit build output, real
files, API keys, or model conversations. See [Contributing](../../../CONTRIBUTING.md).
