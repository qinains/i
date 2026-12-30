# i · lninl

![lninl — the central i](assets/lninl.svg)

**Small core. Your tools. Your model.**

A Rust coding agent for native terminals and browser WASM. Built-in and plugin tools share a validation and approval pipeline; native plugins use bounded JSON-line workers, while browser plugins use WASM.

[简体中文](README.zh-CN.md) · [Website & docs](https://i.lninl.com/docs/) · [Write a plugin](docs/plugin-development.md) · [Contributing / PR](CONTRIBUTING.md) · [MIT](LICENSE)

## What is implemented

For code ownership, request projection and recovery boundaries, see the
[runtime map](docs/CORDIS_ARCHITECTURE.md#runtime-map) and
[single-executor Share protocol](docs/local-session-share.md).

- [Browser WASM PWA](docs/wasm.md): workspaces, session recovery, file previews, streaming Chat Completions/Responses/Messages and offline startup. Direct mode is default; a [same-origin relay](server/README.md) is optional. Browser plugins use `.hplugin.zip`; shell and native workers do not run in the browser.

- Replaceable provider workers for OpenAI Chat/Responses, DeepSeek and Anthropic Messages; no vendor wire-format branches in the core. See [provider contracts and limits](docs/providers.md).
- Opt-in [DeepSeek Files uploads and scoped file_id reuse](docs/provider-files.md), with host-held credentials and no automatic upload retries; Base64 remains the default. [Remote Files management](docs/provider-files-management.md) supports list/get/delete and explicit reconciliation without generating a model response; ordinary DELETE always asks. [OpenAI Responses/Anthropic Files and opt-in lifecycle maintenance](docs/files-lifecycle.md) are also supported; automated cleanup requires a separate host capability.
- Read, write, exact edit, shell, and image tools; approval gates, validated history, atomic sessions, and bounded I/O.
- Built-in recursive `glob`/`search`, batch range reads and same-file batch edits reduce model round trips and irrelevant context; see [file tools](docs/file-tools.md).
- Optional Rust modules for context budgets, compaction, prompts, memory, web, Skills, cache accounting, and interactive steering.
- Persistent subprocess workers shared by identical argv + canonical working directory. Failed operations are **never automatically replayed**.
- Append-only reference snapshots/deltas, stable public tool schemas, and accounting from **actual provider usage**, not guessed cache hits.
- Desktop configuration under `~/.i/config`, with platform-supplied paths for persistent data, disposable cache, and temporary runtime files.

There is no core provider/model capacity table. Official runtime plugins and the console are Rust; Python is only used by development fixtures and optional examples.

## Install

The terminal banner shows the version and build fingerprint. Use `i --version`
for the version alone, or `i --build-version` to also see the first 12 hex digits
of the executable's SHA-256, which distinguish local builds with the same version.

### From source (recommended)

Requires Rust 1.91+. Build the audited repository rather than assuming a
same-named crates.io package or Homebrew tap is this project:

```sh
git clone https://github.com/qinains/i.git
cd i
cargo install --path . --locked --features bundled --bin i
i setup
```

Homebrew and registry installation are not advertised until those releases have
actually been published and verified. Browser WASM plugins use a separate SDK;
see the [plugin tutorial](docs/plugin-development.md).

### Manual Download

When a release is available, download only the matching published artifact from
[GitHub Releases](https://github.com/qinains/i/releases). The table describes
packaging targets, not a claim that every target is already published:

| Platform | Architecture | File |
|----------|--------------|------|
| macOS | ARM64 (Apple Silicon) | `.tar.gz` |
| macOS | x86_64 (Intel) | `.tar.gz` |
| Linux | x86_64 | `.tar.gz` |
| Linux | ARM64 | `.tar.gz` |
| Windows | x86_64 | `.zip` |
| Windows | ARM64 | `.zip` |

Extract and run:

```bash
# Unix
./bin/i install    # Install to ~/.local/bin
i setup           # Configure provider, model, API key
i --allow-all     # Start in the current directory with tool prompts pre-approved

# Windows
bin\i.exe install  # Install to %LOCALAPPDATA%\Programs\i
i setup
i --allow-all
```

Use plain `i` to keep the usual approval policy. `--allow-all` also pre-approves
unsandboxed shell commands and permits local reads outside the workspace.

New bundled configs resolve built-in workers from the currently running executable, including after relocation:

```text
~/.i/config/
  config.json       # connection settings and portable builtin manifest reference
  plugins.json      # portable profile selection and disabled module names
  builtin.json      # builtin_profile descriptor, no executable paths
  bindings.json     # optional explicit custom worker replacements
  cache.json        # observe-only cache accounting by default
```

Normally use the wizard. An advanced environment-variable configuration can look like this:

```json
{
  "protocol": "openai",
  "base_url": "https://api.deepseek.com",
  "model": "deepseek-flash",
  "api_key_env": "DEEPSEEK_API_KEY",
  "max_tokens": 8192,
  "use_max_tokens": true,
  "plugins": "builtin.json",
  "budget": {"enabled": false},
  "extra_body": {"thinking": {"type": "disabled"}}
}
```

For this example, set the named environment variable privately. The wizard also implements OS credential storage with hidden input and opaque references, not plaintext JSON keys. Actual OS-store read/write has not been exercised against personal stores in offline tests. **Never put keys in prompts, memory, Git, or CLI arguments.** Then run:

```sh
i --runtime console -C /path/to/project --session-name main
```

The desktop console supplies an explicit session path to the core and stores named console sessions outside the project. The default `lean` profile offers on-demand Skills, output paging, and replaceable approval and context budgeting. Set the wire protocol to match your endpoint.

`config.json` is discovered automatically; explicit `--config` wins. CLI model, endpoint, protocol, output budget, plugin manifest and credential-variable flags override configuration. Model and endpoint can also come from `API_MODEL` and `API_BASE_URL`.

The CLI can run without the console; a provider worker is still required (included in bundled builds):

```sh
i --config /path/to/model.json -C /path/to/project \
  --session /path/to/session.json 'Inspect the project and propose a focused change'
```

Repository manifests under `plugins/` are development examples targeting `target/debug/i-plugins`. New bundled installs do not use them. Existing legacy `desktop.json` can be explicitly migrated with `i setup --migrate-builtins --confirm`; detected custom changes are refused and originals kept. Advanced legacy/static manifests can still be generated:

```sh
i --runtime manifest lean > /tmp/desktop.json
# After checking it, replace ~/.i/config/desktop.json with this generated file.
```

Only legacy/static manifests need regeneration after relocation or selection changes. New `builtin.json` resolves profile/disabled/custom bindings at startup. Explicit custom worker paths remain the user's responsibility; neither installation nor setup silently rewrites them.

## Interactive input

The console supports history, bracketed paste, and UTF-8 scalar editing. Background output preserves the draft. See [console controls and terminal limits](docs/console.md) and [input and attachments](docs/composer.md).

## Storage and future mobile hosts

```text
~/.i/
  config/                         # configuration, plugin settings, optional prompt files
  data/
    workspaces.json               # canonical-project digest -> UUID, locked and atomic
    workspaces/<id>/
      sessions/                   # desktop console sessions
      memory.json                 # optional memory
      metrics/cache-stats.json    # durable usage statistics, not disposable cache
  cache/                          # regenerable local cache; no mandatory artifact yet
  runtime/                        # temporary console queues/IPC
```

Override locations independently with absolute `I_CONFIG_DIR`, `I_DATA_DIR`, `I_CACHE_DIR`, and `I_RUNTIME_DIR`. Worker requests can instead carry an explicit `paths` object and `workspace_id`; see the contract documentation. Persistent locations cannot be nested in disposable locations, including currently resolvable symlink aliases. These checks are not a filesystem sandbox.

```sh
i --runtime paths -C /path/to/project
```

Desktop IDs are registered against canonical project paths. Moving a project is not automatic state migration. An explicit mobile workspace ID is a host-owned binding, **not authorization**. Session files still validate their workspace binding.

The low-level core accepts arbitrary explicit `--session FILE` paths. Its standalone `--session-name NAME` / `--sessions list|show|delete` convenience interface remains project-local at `.i/sessions`; it is **not** the desktop console's global session namespace. Use the console or explicit paths for centralized storage. Skill source files may also be project-local.

The mobile boundary is a storage/request contract, **not a shipped mobile backend or SDK**. A future Android/iOS host must supply app-private directories, authorized workspace access, native credential storage, and an in-process/platform/remote execution backend. Arbitrary desktop subprocess plugins cannot be assumed on mobile.

## Tools, workers and approvals

Native and external tools use the same validation → approval → execution → result/image → history pipeline. `before_tool` and `after_tool` hooks surround execution. Complete call batches are validated before any execution, and checkpoints preserve call/result pairing.

- The default ask policy exempts built-in `read`, `view_image`, `list`, `glob` and `search`; writes, edits, shell and external tools require approval.
- `--yolo` (alias `--dangerously-skip-permissions`) selects auto approval; `--yes` was removed. Use only in trusted environments. Explicit ask/deny policies still apply; these flags do not grant Files cleanup permissions.
- File paths reject workspace escape. Reads reject non-regular files; images check type signatures, size, and paths.
- `--image FILE` and tool results support PNG/JPEG/GIF/WebP; at most 8 images per task/batch and 8 MiB per image. Aggregate transport limits can be reached earlier.
- Shell defaults to 120 seconds unless the tool specifies a duration. Set a hard cap with `i start --timeout SECONDS` or `i resume ID --timeout SECONDS`; zero removes the host deadline. Esc twice stops the task. Windows uses `cmd.exe /D /C` and Job Objects through `command-group`.
- Workers have a 15-second call deadline, including blocked writes, and 48 MiB request/response frame caps. Failure evicts and kills the worker; a **later call** can start a fresh one. No transparent retry of side effects.
- Workers are scoped to the running core process, not a daemon shared across separate CLI invocations.

Worker startup reuse is tested. **No measured speedup is claimed**: JSON copying, serialization, IPC, and network latency remain. Lifecycle hooks are trusted automatic code; external tools require approval, but neither is a sandbox. Shell inherits the normal environment except `I_APPROVAL_TOKEN`; workers use a small environment allowlist and do not inherit model-key variables by default.

## Interactive console and branding

```sh
i --runtime console --bin /path/to/i -C /path/to/project --session-name main
```

While a request or tool is running:

- `/steer TEXT`: apply at the next safe boundary.
- `/supplement TEXT`: include context at the next model step without interrupting the tool batch. Web supports both explicit commands; ordinary Web messages still queue.
- Local interactive terminal: Shift+Enter (if supported) or `/questions` opens the asynchronous question picker. Use `/reply ID 2`, `/reply ID TEXT` or `/skip ID`. Web shows separate question cards. Independent work can continue. The original options stay in history; a separate `↪ Re:` entry shows your answer.
- Async question kinds: `optional` allows completion, `decision` (default) allows only independent reads and more questions, `blocking` waits before any more work. Replies are not approvals.
- After a terminal restart, use `/recover` to check tool outcomes and `/questions` for unanswered questions. Replies at idle are drafts: use `/restore`, review and press Enter to send. Opening a draft does not acknowledge it. Use `/restore --discard` to discard reviewed copies.
- During a local Goal, `/goal append` and `/goal append-doc` version the requirements. At a safe boundary the worker drops outstanding calls from the old plan and hands off for replanning, subject to budget and safety checks.
- `/queue TEXT`: submit after the current task ends. `/queue` lists follow-ups and recent input status. Interrupted local follow-ups are held for review, not replayed.
- Managed ChatGPT requests with uncertain submission stop by default. Local foreground interactive users can opt into potentially billable retries with `uncertain_retries` (1–3 or `"unlimited"`), subject to other limits. See [Networking](docs/network.md).
- `/approve`, `/deny`: answer a pending approval.
- When the model asks a question, the console flashes `!`. Enter a choice number or `/answer TEXT`; neither grants tool permission. In Web, answer in the separate question panel. Esc twice in the console, or **Stop task** in Web, cancels the task.
- `/jobs` shows local task state, elapsed time and queued work. It does not poll the model or reconnect a process after a restart.
- The native composer stays at the bottom in terminals that report cursor position. In fixed history mode, click tool calls directly or drag to select and copy displayed text. Esc clears the selection. Ctrl+T toggles native terminal selection. Open a call to see its step, line-numbered changes, arguments, and result. `/tools NUMBER` works without mouse capture. Set `I_NO_MOUSE=1` to disable mouse reporting entirely. Shell output is not treated as a file diff.
- `/approval ask|auto`: switch approval policy mode; `/approval` shows status. The console starts in auto unless launched with `i start --ask`. Replaceable policies can still ask or deny; see [approval plugins](docs/approval.md).
- `/new` starts a fresh session; `/resume [NAME]` lists or selects saved workspace sessions. Neither sends a model request.
- `/exit`: finish the current task, then exit; Ctrl-C aborts the active task and cleans up the console child.

Local steering, supplements and asynchronous replies are kept in a session-scoped inbox until saved. After failure or restart, use `/restore` to review unconsumed inputs; they do not carry into unrelated work. Goal settlement can save late guidance directly to the original goal. Queued follow-ups and unanswered prompts are not crash-durable. Approval frames on stderr use a per-child token.

`/fork --worktree NAME` is native-only and runs from the Git repository root. It creates a detached sibling worktree from committed `HEAD` and a separate saved conversation. Uncommitted files are not copied; the original worktree is not switched. Open the printed directory and run `/resume NAME`.

`/export preview [OUTPUT_ID ...]` previews a Markdown share copy. Native `/export save PATH [OUTPUT_ID ...]` creates a new file without overwriting; in Web use **Save Markdown** in the preview. Export includes dialogue text, and optionally the first 8 KiB of up to four explicitly selected tool outputs. It omits images, tool logs by default, system instructions, raw requests and file-rewind records. A conversation marked as having used private memory exports no dialogue or evidence. Review the preview before sharing: other sensitive content typed into the conversation or selected as evidence may still be present.

The logo is optional presentation code:

```sh
i --runtime logo
i --runtime logo --plain --ascii
i --runtime logo --svg > lninl.svg
i --runtime console --no-logo -C /path/to/project
```

`NO_COLOR` disables ANSI color. The console uses a text rendering of the bundled SVG; neither goes into prompts, tool schemas, or history.

## Budgets, compaction and references

Context budgets use operator-supplied model limits; there is no built-in capacity table. The replaceable `compact` worker preserves complete tool batches and backs up the old history. Memory and Skills append untrusted snapshots and deltas. See [budget settings, worker overrides and the Rust example](docs/compaction.md).

## Optional capabilities

- **Memory:** approved `memory_get/set/delete` tools; locked, atomic workspace state. Store only user-requested facts/preferences, never credentials.
- **Skills:** discover metadata under `.agents/skills` and `.i/skills`; load bodies/references on demand. Default roots cannot escape through symlinks. External roots require explicit configuration. Scripts are never autoexecuted.
- **File search (built in):** `glob` and `search`, with regex/glob/case options, filename-only results, bounded context and continuations. No search plugin required; see [batch file-tool interfaces](docs/file-tools.md).
- **Web:** configurable JSON GET/POST search and bounded public HTTP(S) text fetch; DNS/address checks, checked redirects, no environment proxy or JavaScript. Private-network access requires explicit trusted configuration.
- **Prompts:** embedded defaults; `config/prompts.json` selects the system prompt. The default compactor uses `config/compact.json`'s `prompt` path. Explicitly registered prompts hooks can still use `--system` / `--compact`.

Settings such as `compact.json`, `web.json`, `skills.json`, `prompts.json`, and `cache.json` are discovered under the platform configuration directory. See `examples/` and [the detailed contract](docs/plugins.md).

## Actual cache usage, not a promise

`i --runtime cache-report -C /path/to/project` reports actual provider cache usage. The default `observe` mode does not change requests. **99% is a configurable target, not a guarantee.** See [cache accounting and diagnostics](docs/cache.md).

## Low-cost DeepSeek smoke test

After setting a fresh `DEEPSEEK_TEST_API_KEY` privately:

```sh
cargo build --workspace --locked
work=$(mktemp -d)
./target/debug/i --config "$PWD/examples/deepseek.smoke.json" \
  -C "$work" --max-steps 1 'Reply only OK.'
./target/debug/i-plugins cache-report -C "$work" \
  --config "$PWD/plugins/smoke-cache.json"
```

This profile disables thinking, removes advertised tools, caps generation at 32 tokens, rejects unexpected tool calls before execution, and records separate observe-only smoke statistics. It still makes a billable provider request. The configured model can be overridden with `--model`. One request cannot establish a 99% hit rate. Parameter reference: [DeepSeek Chat Completions](https://api-docs.deepseek.com/api/create-chat-completion/).

For a thinking + image smoke test, use `examples/deepseek.thinking-vision.json` with `--image FILE -C IMAGE_DIRECTORY`; its policy permits up to 1,024 output tokens, still without tools. The smoke worker accepts explicit `--output-cap 1..1024`; its default remains 32.

## Network recovery, proxies and resume

Transient model failures can retry without replaying local tools. To resume, use the same console session name and workspace, or load an explicit `--session FILE`. See [proxy settings, retry limits and recovery](docs/network.md).

## Native release packages

See the [packaging guide](docs/packaging.md) for builds and offline validation. Published artifacts and checksums are listed on the [download page](https://i.lninl.com/downloads/).

## Current verification scope

See [verification](docs/verification.md) for tested commits, the native and browser CI matrices, and known gaps. Integration results are not signed-distribution acceptance.
