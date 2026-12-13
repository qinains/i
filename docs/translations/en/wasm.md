# Browser WASM workbench

If a conversation cannot be saved, export unsent drafts, queued messages, and
attachments from the status bar. The export excludes connection settings.
Long history messages show a bounded preview; choose **Download full
message** to keep the original text.

## Build and run

The build requires Rust 1.91+, the `wasm32-unknown-unknown` target, wasm-pack,
Node.js (CI uses 22), and Python 3. Direct connections do not need an agent
server.

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-pack --locked
npm ci --prefix clients/web/app
./scripts/build_web.sh
python3 -m http.server 8080 --bind 127.0.0.1 --directory clients/web/app
```

Open `http://127.0.0.1:8080`. Use localhost or HTTPS, not `file://`.
The main module and package validator use the `min-size` profile; see
[WASM size and measurement](../../wasm-size.md). The build generates
`clients/web/app/pkg/`, `clients/web/app/assets.json`, the service worker, and PNG icons. It skips
the additional wasm-opt download while retaining Rust optimizations. Publish
only the asset allowlist plus `assets.json`, not test files, node_modules, or
the repository. Root or subpath deployments are supported; publish the
entire build together rather than mixing JS and WASM versions.

The PWA precaches only the workbench core. Language packs, the plugin
validator, downloads, and license files load on demand.
Installing a plugin requests persistent storage; clearing site data still
deletes local plugins.

For native development use `cargo run --bin i -- ...`. A regular Cargo build
only builds the root package; use `cargo build -p i-plugins` or build the
workspace if you need native workers. WASM is a library `cdylib`, not an
`i-wasm` binary.

## Model connections and tasks

Under **Model connection**, choose a protocol and enter the **API URL**,
model, and API key. The URL can be a base address or the full endpoint; the
resolved URL is shown and the path is appended only once.

| Protocol | Example API URL | Request URL |
|---|---|---|
| OpenAI-compatible (Chat Completions) | `https://api.deepseek.com` or `https://api.deepseek.com/chat/completions` | `https://api.deepseek.com/chat/completions` |
| Anthropic (Messages) | `https://api.anthropic.com`, `https://api.anthropic.com/v1`, or the full endpoint | `https://api.anthropic.com/v1/messages` |
| OpenAI (Responses) | `https://api.openai.com`, `https://api.openai.com/v1`, or the full endpoint | `https://api.openai.com/v1/responses` |

Custom path prefixes are supported. The workbench does not infer a protocol
from a domain or model. Responses uses native JSON or SSE, `max_output_tokens`,
and `store: false`, and replays opaque reasoning items in compatible sessions
without showing encrypted content. Anthropic supports native Messages JSON/SSE
and replays thinking signatures. Only fully validated tool calls enter
approval. Start a new conversation or explicitly reattach when changing
protocol or account. The browser does not run native workers, but can
[pair with a local connection helper](../../native-connection-helpers.md).

Direct endpoints must allow the page origin, POST, and `Content-Type`.
OpenAI-compatible APIs use Bearer authorization. Anthropic uses `x-api-key`
and `anthropic-version: 2023-06-01`; direct mode adds
`anthropic-dangerous-direct-browser-access: true`. The server must allow
those headers. HTTPS does not bypass mixed-content restrictions. There is
no automatic relay, CORS bypass, or whole-turn network retry.

Chat Completions defaults to `max_tokens`; clear its option if the service
expects `max_completion_tokens`. Anthropic always uses `max_tokens`. The
output cap must be positive. Browser tasks have no step-count cap: they end
when the model finishes, you stop them, an error occurs, or the browser
interrupts them. The status bar shows steps taken, not a fixed budget.
Native CLI step settings are unchanged.

Enter any model ID. For known DeepSeek Chat endpoints, the reference list
includes `deepseek-flash` and `deepseek-v4-pro`; this is not an account
capability check or a promise about third-party proxies. The known-model
shortcut fills the documented `max_tokens` cap of 393,216 but does not save
or silently overwrite custom limits. The cap is not a generation target
and cannot override the combined context window. For these models, thinking
options are provider default, off, low, high, and max. Only explicit options
send DeepSeek `thinking.type` and `reasoning_effort`, and only on future
requests after saving. Unknown models, other providers, and Anthropic do
not receive these DeepSeek-specific parameters. See the [request reference](https://api-docs.deepseek.com/api/create-chat-completion/)
and [thinking guide](https://api-docs.deepseek.com/guides/thinking_mode/).

Connection and streaming options are in **Model connection**. Custom
headers and desktop CORS instructions are shown only in Direct mode;
relay mode shows its access token and keeps hidden Direct settings. See
**Workspace & recovery** for execution limits and **Advanced** for destructive
actions.

### Save connections, language, and appearance

Settings groups are **Model connection**, **Workspace & recovery**,
**Appearance**, and **Advanced**. Choose **Save changes** to apply a
connection. Credentials are in memory by default. **Remember credentials
on this device** stores the complete profile in this origin's
`i_harness_profiles` localStorage, including URL, model, key, protocol,
thinking and token settings, language, transport, streaming, relay token,
and custom headers. Legacy `i_harness_config` v1/v2 data migrates without a
request or recipient change: removed `max_steps` is discarded, missing
thinking uses the provider default, and keys and explicit output caps stay.
Connection tests share the request implementation and can make a small
billable model call.

Turning off credential storage removes saved values but keeps the active
values in memory. **Clear all credentials** clears saved and active values,
not history or files. Connection IDs are not reused; old conversations
must use **Attach selected connection** explicitly. Changing credentials
for an existing account or tenant requires confirmation. Storage failures
are shown. Do not store credentials on shared devices: same-origin scripts
can read localStorage. Credentials are not written to OPFS, conversations,
or ZIPs. Error responses redact custom-header values before truncation;
old records are not rewritten. Connection URLs cannot include a username,
password, query, or fragment. A URL or model change requires a new
conversation or explicit reattachment.

Language changes take effect immediately without a connection. Only the
preference `i_lang` is saved, and clearing credentials does not remove it.
See [internationalization](../../i18n.md) for preference order. Model output,
filenames, connection names, and upstream diagnostics are not translated;
missing interface translations fall back to English. The install manifest
uses the selected language without changing app identity. An installed
shortcut's display name is managed by the browser or OS.

**Appearance** offers System, Light, and Dark. `i_harness_theme` is separate
from credentials and syncs across same-origin windows. System mode tracks
the OS; manual modes do not. It styles the workbench, not the content of
an HTML preview. If storage is unavailable, the change applies to this page
and is reported as unsaved.

### Streaming, queue, and approvals

While AI runs, compose another message and choose **Queue message**.
Queued entries can be edited, cancelled, or paused and resumed. A completed
task advances the queue in order. Stopping, errors, or reloading pause it
until resumed. Queues belong to conversations; switching tabs does not move
messages, and sending the queue does not clear unrelated drafts. See
[composer and queue](../../composer.md).

**Stream** is enabled by default; disable it and retry manually if the
endpoint does not support SSE. Browser idle/total limits are 3/30 minutes
for Direct and 30/60 minutes for Relay or a local helper. The server may
disconnect sooner. Tools run only after the full response is validated.
Cancelled or interrupted streams keep displayed text, not a completed
history turn, and do not roll back completed writes. **New conversation**
does not delete anything; **Clear** only clears the display.

Readable `reasoning_content` (Chat Completions) or Anthropic `thinking`
appears in a collapsed, live-updating, plain-text section. It remains
separate from the answer. Hidden thinking, signatures, and unfinished tool
arguments are not shown. Persistent sessions restore redacted readable
thinking and expansion state after saving. No section is created for
responses without readable reasoning.

Unexpected Chat Completions termination reports the actual `finish_reason`.
`length` suggests changing the output or context cap or splitting the
task; `insufficient_system_resource`, `aborted`, and `content_filter`
identify provider capacity, interruption, or filtering. Other reasons are
reported as incompatible. No pending tool is released, no tokens are added,
and no automatic retry or rollback occurs.

The status-bar mode and `/mode` share per-conversation state. Use
`/mode status`, `/mode ask` (the default), or `/mode auto` to approve
permitted file edits automatically. Auto mode is visibly marked. Shift+Tab
switches when the input is focused, except during IME composition or
completion. The selector and shortcut ask before enabling auto; an explicit
command does not. Persistent conversations remember the mode; temporary ones
do not. Mode changes affect future approvals only: outstanding prompts still
require Allow or Deny. Modes do not enable shell, skip batch validation,
enable preview scripting, or bypass a failed checkpoint.

### Slash commands and titles

Type `/` at the start of the input to list commands and descriptions. Filter
by prefix; use arrow keys and Tab or Enter to fill a suggestion, then submit
with Enter after the menu closes. Escape closes it; touch selection works
and IME composition is not intercepted. Exact typed commands can be
submitted without a self-suggestion. `/mode ` completes arguments,
`/resume ` completes current-workspace session IDs with labels, and
`/download ` completes real paths. `/download PATH` exports only that path.
Slashes in the middle of a task do not trigger completion.

The browser and native consoles share the platform-filtered
`clients/web/app/commands.json`, which is cached as static data. It contains no user
files or sessions. The browser does not offer unimplemented `/compact`
or native approval commands.

A new tab initially uses a generic title. The first non-command task
supplies its first sentence; simple Markdown and whitespace are normalized,
and the visible title is roughly 24 characters. Hover for the full sentence.
Normal later tasks do not rename the tab. Double-click to set a manual title
that survives reload; existing custom titles are left alone, while generic
`Conversation N` labels can learn from the first task. A committed
`Session summary (untrusted historical context):` may update an automatic
title if it includes a recognizable goal or intent. Unfinished logs do not
count. Title extraction sends no request; browser automatic compaction is
not implemented.

## PWA, CORS, and desktop extensions

Direct is the default and needs a CORS-enabled API, not a server or plugin.
Installing a PWA does not remove CORS. A network TypeError might be CORS,
networking, or an invalid address; inspect browser diagnostics rather than
assuming the key is wrong. Desktop users can install a trusted scoped
[lninl helper](../../cors-extension.md) themselves and disable it after testing.
The workbench does not install extensions or change global security settings.
iPhone does not rely on desktop extensions.

For incompatible endpoints, select **Own same-origin relay** and deploy
the [optional service](../../../server/README.md). Your model key passes
through your relay. The relay token is sent only to the same-origin API;
arbitrary third-party relays and automatic failover are not supported. The
gateway remains `/api/chat/completions`; the request body and protocol are
not converted. It checks an exact endpoint allowlist, separates Bearer
and Anthropic credentials, and does not forward the Anthropic direct-browser
header.

On iPhone, open a reachable HTTPS URL in Safari and use **Share → Add to
Home Screen**. Other browsers show **Install app** when available; otherwise
use their manual installation UI. After the first complete online cache,
WASM, OPFS, upload, and ZIP export work offline, but AI needs a connection.
Do not assume the installed instance shares files or configuration with
ordinary tabs. Backgrounding or locking may suspend generation.

The service worker caches only build assets verified against SHA-256, not
model requests or responses, configuration, or keys. Choose **Apply app
update** once all app tabs are idle. Active generation or approvals postpone
updates. Missing or inconsistent assets keep the old build in use. If a
waiting worker cannot be reached, close all app tabs/windows and reopen as
instructed; the workbench does not claim a postponed update succeeded.
Registrations do not lock one another's UI. Removing old app-scope caches
does not delete files or configuration, but clearing site data or browser
eviction can. Export important work.

## Files, workspaces, and downloads

The default workspace keeps the legacy OPFS `workspace/` root. New ones
use `harness/workspaces/<UUID>/`; their display names do not affect paths.
Tabs are separate conversations. Within one workspace they share files;
other workspaces are isolated. Migration from `i_workspaces` keeps the
original labels and maps only the default directory. It does not pretend
the old shared files were separated. Binary uploads, nested directories,
Unicode names, and glob/search/read/write/edit/view_image/list are
supported. Prefer searching first, then batching ranges with `read.files`
and same-file edits with `edit.edits`. Old parameter shapes are not kept.
Read, search, and list share a default 12,000-byte output budget and return
continuation positions. See [file tools](../../file-tools.md). Shell is disabled
in the browser schema, input, and runtime.

File read/write and images are limited to 8 MiB each, with up to eight
images per batch. The textual tool-prefix budget is 1 MiB; a truncation
marker can add up to 12 bytes. Model HTTP requests and responses are
limited to 48 MiB. Upload success requires closing the writable stream.
In ask mode a name collision needs confirmation; auto may allow replacement.
Unavailable OPFS, quota errors, or failed writes do not silently fall back
to fake persistence.

Reload restores files, conversation context, terminal text, drafts, tabs,
and selection from OPFS or IndexedDB `harness_state`. It does not request
the model, replay tools, or restore approvals. Drafts, scroll state, and
streams are batched at 150 ms; abrupt exit can lose uncommitted changes.
Both pre-tool and post-tool checkpoints wait for transaction completion.
An interrupted tool without a committed outcome is marked unknown and
is neither rolled back nor repeated. Failed saves block later side effects
but allow a read-only ZIP. Web Locks and session revisions protect against
old snapshots overwriting newer ones.

The file panel shows collapsible, folder-first `/workspace` and `/tmp`
trees with real file counts even when collapsed. Select a file to see its
path and size. **File actions** contains the upload destination and
temporary-file controls; downloads appear when available. On a phone,
selecting a file closes the drawer; use **Files** in preview to go back.
Persistent workspaces restore expansion, selected file, and preview mode,
excluding `/tmp` selection and expansion. Temporary workspaces save none
of these. **Workspace & recovery** shows the origin and active workspace.
If files appear missing, check the host, port, workspace, and root count.
Under **Workspace & recovery → Recover files**, download the last successful
full writes from a saved conversation or restore only missing files.
Later edits may be missing. Export important work outside the browser.

File editing, listing, ZIP export, and preview snapshots use a workspace
multi-reader/single-writer lock. Queued writes can be cancelled; active I/O
drains before the lock is released. See [OPFS concurrency](../../opfs-concurrency.md)
for scope, multi-file limits, and interactions with IndexedDB.

**Reset conversation** requires confirmation and clears the model context,
not files. Closing a tab preserves history; reopen via **History** or
`/resume`. **Workspace & recovery** can separately remove conversations
without removing files or credentials. ZIP exports contain workspace files,
not the session database. Origin changes (scheme, host, port) show different
storage. Eviction or clearing site data can remove files.

### Temporary workspaces and /tmp

Create a **Temporary workspace** from the workspace selector. Its files,
conversations, and drafts are page memory only, absent from OPFS, IndexedDB,
and restored tabs. Reloading, closing the page, or updating the PWA
discards them. Download first.

Every workspace also has a separate `/tmp` memory mount shared by its tabs.
It survives session switches, not reloads. `/workspace/a.txt` aliases
ordinary `a.txt`; `/tmp/a.txt` is temporary; relative `tmp/a.txt` remains
an ordinary workspace file. Only the browser accepts these two absolute
virtual roots; native path protection is unchanged.

Choose `/workspace` or `/tmp` as the upload destination. **Clear /tmp**
requires confirmation and affects only that workspace's mount.
**Download /tmp ZIP** exports it separately. The default **Download ZIP**
or `download({})` excludes `/tmp`. A tool can explicitly request
`download({"paths":["/tmp"],"filename":"tmp.zip"})`, with relative
`tmp/...` archive entries. If ordinary and mounted files map to the same
entry, export fails rather than overwriting. The 8 MiB per-file limit holds;
a persistent workspace's `/tmp` has 32 MiB, and a temporary workspace
shares 32 MiB across its root and mount. Clearing the mount does not free
ordinary files.

### Source, preview, and HTML snapshots

Use **Source**, **Preview**, or **Split**. Source is read-only UTF-8. JSON
is formatted in Preview while Source preserves the original. Basic Markdown
supports headings, bold, code, and lists, not full CommonMark. Embedded
HTML is escaped and links stay as text; remote images and scripts are not
loaded. Images can be previewed; unknown binary files are not executed or
shown as source. Split is side by side on desktop and stacked on phones.

Preview reads take the workspace lock and have an 8 MiB per-file limit.
Restoring a preview neither calls the model nor restores script approval.
Changing workspace, file, or mode clears approval. A missing file shows
the path and a recovery hint inside the preview. It is not created,
deleted, or retried on the next reload.

**Preview HTML** initially opens `index.html`; choose another HTML file or
enter `/tmp/index.html`. This is a read-only snapshot of the chosen mount,
shown beside the workspace on desktop and over it on a phone. Refresh
resnapshots; closing or changing workspaces destroys the previous preview.
It is not an HTTP server and runs no Node, PHP, or Python backend.

Scripts are disabled by default. Local HTML, CSS, ordinary CSS imports and
URLs, and images can be displayed. **Run JavaScript (trusted files only)**
requires confirmation before inline scripts, external local scripts, and ES
modules run. Local `fetch()` simulates GET/HEAD with relative and rooted paths
and queries; missing files return 404. Scripts can read the entire snapshot.

The iframe has an opaque origin, without same-origin, forms, popups,
downloads, or top navigation permission. Its CSP limits ordinary external
resources; the parent `frame-src about:` prevents navigation to HTTP pages.
Settings, credentials, and sessions never enter the snapshot. **CSP is not
a complete network sandbox.** Do not run hostile code in trusted script
mode.

Modules support inline or `src` entry points, relative and root paths, cycles,
top-level await, and literal dynamic imports. One inline JSON import map can
define exact and prefix aliases in `imports` and `scopes`. Local
`import.meta.url` is a virtual URL usable for loading local data; there is no
`import.meta.resolve`. See `clients/web/app/module-lexer.*` for lexer provenance and license.

For version-pinned `.js` or `.mjs` URLs without queries on jsDelivr and UNPKG, choose
**Download dependencies and preview**. The app fetches modules and their
imports without credentials or redirects (up to 32 files and 4 MiB per
download). They are saved under `preview-dependencies/` in the same mount
for offline reuse. Workspace ZIPs include these files but do not rewrite the
original HTML; outside the workbench, the original import map still applies.

Unmapped npm names, computed dynamic imports, integrity declarations,
JSON/CSS import attributes, and source/defer imports are unsupported.
No module is resolved with scripts off, and a resolution failure prevents
all scripts from running. The iframe does not load from CDNs or support
XHR, cross-page navigation, or a backend. Snapshots are limited to 16 MiB
and 1,000 entries, with up to 1,000 module URLs and 48 MiB expanded HTML.

### ZIP export

The button and `download({paths?, filename?})` use the same Rust writer.
The default recursively exports the workspace and names it `workspace.zip`;
explicit paths can include files and directories. Use a simple `.zip`
filename. Stored ZIP entries preserve bytes and empty directories without
compression. Exceeding 64 MiB total or 10,000 entries fails without a
truncated export. A tool call creates a **Save** link; “ZIP ready” does not
mean it was saved on the device. The button also leaves a link if automatic
download is blocked. Only workspace files are included by default.

Native exports are written to `.i/downloads/`, excluded from whole-workspace
exports. Replacing a file requires approval. Output cannot overlap explicit
inputs or traverse output symlinks. A temporary file in the same directory
is atomically renamed rather than writing through a hard link.

## Verify the build

```sh
npm ci --prefix clients/web/app
./scripts/build_web.sh
(cd clients/web/app && npx playwright install chromium webkit)
npm --prefix clients/web/app test
npm --prefix clients/web/app run test:browser
npm --prefix server test
```

Tests use local fixtures rather than billable requests. Desktop WebKit and
a phone-sized viewport are not a physical iPhone or Safari installation
test. See [verification results](../../verification.md).
