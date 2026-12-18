# Install and configure the native client

The official release ships a single bundled Rust executable. It does not need
a source checkout, Cargo, Python, or a `target/` directory. `scripts/start.sh`
is for development. The commands below require bundled `i`; a core-only build
still needs an explicit external worker and environment-based credentials.

## Install

Download the package for your OS and architecture, verify its source and
checksum, then extract it and run:

```sh
./bin/i install
```

By default, the installer writes to `~/.local/bin/i` on macOS and Linux and
`%LOCALAPPDATA%\Programs\i\bin\i.exe` on Windows. These are per-user defaults,
not the only locations supported by the OS.

- `--bin-dir /absolute/path`: use another directory, including an existing
  `~/.cargo/bin` installation.
- `--replace`: authorize replacement without prompting. By default, replacing
  a different executable requires confirmation. The installer keeps a uniquely
  named backup.
- `--sha256 HASH`: verify the executable, not the archive. The installer also
  checks matching entries in the adjacent `SHA256SUMS` and reports when no
  independent checksum is available.
- `--add-to-path`: explicitly authorize changes to the user PATH. On supported
  POSIX shells the installer backs up the login configuration and preserves
  unrelated content; edit unsupported shells manually. Windows changes the
  user PATH only. An earlier executable of the same name triggers a warning
  and is not deleted.

The installer stages, verifies, and syncs the executable before replacing it.
It rejects symlink targets and non-regular files and leaves API settings and
conversations alone. If editing PATH fails, the installed binary remains
available at the printed path. Open a new login shell and check `command -v i`
(Windows: `Get-Command i`); a child process cannot update its parent's PATH.

The self-installer does not download releases, authenticate signatures, or
update automatically. SHA-256 checks integrity, not publisher identity. The
site offers a signed and notarized macOS installer; locally built archives do
not include that signature. Use your package manager to update an installation
it manages.

## First-time setup

```sh
i setup
i start -C /path/to/project
```

Running `i` alone in an interactive terminal also opens the console, starting
the setup wizard if the connection is missing. Supply the provider, URL, model,
and key; a provider or URL alone does not reliably identify a model. The setup
wizard does not fetch model lists or make billable test requests.

| Provider selection | Internal protocol | Default URL |
|---|---|---|
| `deepseek` | `deepseek` | `https://api.deepseek.com` |
| `openai` / `responses` | `responses` | `https://api.openai.com/v1` |
| `openai-chat` | `openai` | `https://api.openai.com/v1` |
| `gemini` / `google` | `gemini` (Chat Completions, GEMINI_API_KEY) | `https://generativelanguage.googleapis.com/v1beta/openai` |
| `xai` / `grok` | `xai` (Responses, XAI_API_KEY) | `https://api.x.ai/v1` |
| `anthropic` / `claude` | `anthropic` | `https://api.anthropic.com` |
| `bailian-plan` | `bailian-plan` (Anthropic Messages, BAILIAN_PLAN_API_KEY) | `https://coding.dashscope.aliyuncs.com/apps/anthropic` |
| `ark-plan` | `ark-plan` (Anthropic Messages, ARK_PLAN_API_KEY) | `https://ark.cn-beijing.volces.com/api/plan` |

Change the URL for a compatible self-hosted service. A different wire protocol
still needs an advanced provider configuration. CLI model and URL options
override stored settings. The wizard respects `~/.i` and `I_*_DIR` and does not
silently move user data.

Plan presets use separate Bearer keys for eligible interactive coding clients only. Use a model listed in your plan, e.g. `i setup --provider ark-plan --model MODEL_ID --key-env ARK_PLAN_API_KEY`. Check plan status on InvalidSubscription. If Bailian returns 405 for an unsupported client, use a supported tool. No automatic fallback to metered `qwen` or `doubao`, and no automatic import from Claude.

Additional Chat Completions presets. The first name is the saved protocol. Regional endpoints are separate and do not fail over to each other.

Use `auto` for model defaults. For `qwen`, `glm`, `zai`, `mimo`, `kimi` and `kimi-global`, `none` disables thinking and explicit levels enable it without guaranteeing a particular intensity. OpenRouter uses `reasoning.effort`. Explicit native fields take precedence. Check model support for tools and thinking; if an option is rejected, try `auto` and review `extra_body`.

| Selection | Default key variable | Default URL |
|---|---|---|
| `qwen` / `dashscope` | `DASHSCOPE_API_KEY` | `https://dashscope.aliyuncs.com/compatible-mode/v1` |
| `kimi` / `moonshot` | `MOONSHOT_API_KEY` | `https://api.moonshot.cn/v1` |
| `kimi-global` | `MOONSHOT_GLOBAL_API_KEY` | `https://api.moonshot.ai/v1` |
| `glm` / `zhipu` | `ZHIPU_API_KEY` | `https://open.bigmodel.cn/api/paas/v4` |
| `zai` | `ZAI_API_KEY` | `https://api.z.ai/api/paas/v4` |
| `minimax` | `MINIMAX_API_KEY` | `https://api.minimax.cn/v1` |
| `minimax-global` | `MINIMAX_GLOBAL_API_KEY` | `https://api.minimax.io/v1` |
| `doubao` / `ark` | `ARK_API_KEY` | `https://ark.cn-beijing.volces.com/api/v3` |
| `mistral` | `MISTRAL_API_KEY` | `https://api.mistral.ai/v1` |
| `cohere` | `COHERE_API_KEY` | `https://api.cohere.ai/compatibility/v1` |
| `groq` | `GROQ_API_KEY` | `https://api.groq.com/openai/v1` |
| `openrouter` | `OPENROUTER_API_KEY` | `https://openrouter.ai/api/v1` |
| `siliconflow` | `SILICONFLOW_API_KEY` | `https://api.siliconflow.cn/v1` |
| `ollama` | `OLLAMA_API_KEY` | `http://127.0.0.1:11434/v1` |
| `hunyuan` | `HUNYUAN_API_KEY` | `https://api.hunyuan.cloud.tencent.com/v1` |
| `stepfun` | `STEPFUN_API_KEY` | `https://api.stepfun.com/v1` |
| `mimo` | `MIMO_API_KEY` | `https://api.xiaomimimo.com/v1` |
| `longcat` | `LONGCAT_API_KEY` | `https://api.longcat.chat/openai/v1` |
| `inclusionai` / `ling` | `LING_API_KEY` | `https://api.ant-ling.com/v1` |
| `meta` / `muse` | `META_API_KEY` | `https://api.meta.ai/v1` |

For example, use `i setup --provider grok --model MODEL_ID --key-env XAI_API_KEY`. Select an actual tool-capable model ID. For local Ollama without auth, pass `--key-env OLLAMA_API_KEY` and leave it unset.

Use `/login chatgpt` or `/login claude` for managed sign-in, separate from API keys. Kling/Vidu video generation, BAAI BGE/GTE retrieval and TypeSafe AI classification are not chat providers.

For unattended setup, set `OPENAI_API_KEY` securely before running:

```sh
i setup --provider openai --model YOUR_MODEL --key-env OPENAI_API_KEY
```

Do not put the key itself in shell history. Updating an existing connection
also requires `--confirm` and preserves advanced fields such as budgets,
`extra_body`, and custom bindings. Setup writes the existing API schema
(`protocol/base_url/model/api_key_env` and related fields). In advanced API JSON
`provider` denotes a worker binding, not the provider name from the wizard.

Setup does not guess the context window. A new connection without a budget
gets `budget.enabled:false` and a notice that budgeting and automatic
compaction are disabled. The default output cap is 1,024 tokens, not a
statement about model capability. Supply a verified `--context-window N` to
enable a budget. Existing budgets and output settings are kept; review them
when switching models. Transport, I/O, step, and approval limits still apply.
The wizard does not turn on uploads, automatic refresh, remote cleanup, or
automatic approval; existing explicit policy stays in place.

## Credentials

- Interactive key entry turns off echo before showing the prompt. Normal
  errors, Ctrl-C and SIGTERM restore terminal mode; SIGKILL and abort cannot.
- Use an environment variable or the system credential store. Default variable
  names are `DEEPSEEK_API_KEY`, `OPENAI_API_KEY`, and `ANTHROPIC_API_KEY`.
- macOS uses the native Keychain API, service `org.lninl.i`, with a new random
  reference for each setup. Linux optionally uses `secret-tool` / Secret
  Service and reports missing or locked storage. It never falls back to a
  plaintext file; an environment variable remains an option.
- Windows uses PowerShell and current-user DPAPI. Encrypted entries are stored
  under `credentials/` in the configuration directory and are not portable
  plaintext keys.
- `--key-stdin` reads from a pipe into the system store and is mutually
  exclusive with `--key-env`. There is no `--key ACTUAL_SECRET` option. Keys do
  not appear in subprocess arguments or ordinary JSON settings.
- The configuration stores only an `I_CREDENTIAL_<random-id>` reference. A
  nonempty variable with that name takes precedence over the system store.
  The host resolves the key directly, not through provider-worker RPC. A store
  may require unlocking or authorization after an upgrade.

If committing the configuration fails, setup attempts to remove the new entry.
A crash can still leave an unused entry. Older credentials stay available for
configuration rollback; the installer does not clean the system store.
Credentials exist in host memory. There is no guarantee of memory zeroization
or protection from malicious same-user code. Native workers are trusted, not
sandboxed.

Offline checks did not use real API keys or personal credential stores. The
macOS binding was compiled and hidden input and cancellation had PTY coverage.
Actual Keychain reads and writes and local Linux/Windows store operation were
not verified. These checks do not establish cross-platform authentication.

## Portable bindings and legacy configuration

Bundled setup creates `builtin.json`:

```json
{"builtin_profile":"configured","tools":[]}
```

At startup, `plugins.json` selects or disables profiles, and `bindings.json`
provides explicit replacements. The launcher constructs `i --runtime MODULE`
using the current executable, so built-in bindings keep working after it is
moved. Settings still reside under `I_*_DIR` or `~/.i`. You own the paths of
custom bindings.

The installer does not rewrite legacy `desktop.json` automatically. To migrate
recognized built-ins:

```sh
i setup --migrate-builtins --confirm
```

Migration requires a recognized command shape, matching profile and schema,
and matching working directory. It rejects detectable custom arguments or
mismatches. A command named `i` or `i-plugins` is not proof of provenance;
review locally named programs before authorizing migration. The operation
backs up API settings, changes the manifest reference, and keeps the original
`desktop.json`. It does not rewrite separate `bindings.json` entries or
explicit API `provider` bindings.

For core-only builds, standalone `i-plugins init` still writes an explicit
desktop manifest; regenerate it after moving the executable. Core-only builds
report a bundled-only descriptor instead of ignoring its plugins.
`i install/setup/start` are reserved bundled entry points. Use a form such as
`i -- setup` to submit the word as a task.
