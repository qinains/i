# Console editing and task controls

## Editable working context

See the [entry-point and recovery checks](freehand-context-parity.md).

Local saved sessions (interactive and one-shot) use `<session-file>.context/transcript.json`.
The system prompt gives the model the path. Shell edits require the normal
permissions. Edit `{"items":[...]}` or write a bare array, in the active
API's format:

- Chat Completions: user, assistant and tool messages.
- Responses (including managed ChatGPT): messages, `function_call` and
  `function_call_output` items, paired by `call_id`.
- Anthropic Messages: assistant `tool_use` and user `tool_result` blocks,
  paired by `id` and `tool_use_id`.

Keep image references intact; these are session blob references, not
upload URLs. Keep complete call/result pairs. Only exact, previously seen
assistant output can retain signed provider state. A pending edit is read
in the old format before switching API. The new view drops old reasoning,
keeps visible text and results and reports the conversion to the model.
Native and Web requests map incompatible Anthropic call IDs consistently
without changing the original journal. The host owns the system prompt,
canonical recovery checkpoint and execution journal. These are working
items, not complete wire requests (no credentials or tool definitions).

Before each model call the host checks for edits and appends any new tool
batch and user input. An accepted request updates `transcript.last_good.json`.
On filesystems without cloning, this private checkpoint can be an index
into `transcript.last_good.pages/`. Keep the directory with its index when
backing up a session. Edit only `transcript.json`. New private indexes use
content-defined boundaries (16–64 KiB, with a possibly shorter last page).
An insertion can reuse later pages once the boundaries realign. The first
save of an old fixed-page index may rewrite the private checkpoint once.
When an edit is loaded, the model sees the before/after item counts and
how many newer items were kept. On acceptance the previous view including
the new tail is saved as `transcript.before_edit.json` if it fits the 48 MiB
snapshot limit. This is a single recovery slot, not a second archive.
To restore, merge the needed items into `transcript.json` between turns;
keep subsequent user requests and complete tool pairs. This only changes
model input, not execution state.

The accepted recovery snapshot also has an `edit` object. Item and image
changes compare the edited prefix in the original API dialect, not the
newly appended tail. When the current turn has provider input usage, the
display estimate scales JSON characters excluding image payloads, with
1,500 estimated tokens per image. It is not a request limit or a charge.
Within a turn, adding or swapping images with at most 400 characters of
new labels and no other substantive changes is reported as an image view.
Only image references already known to the session can be reused. A
sealed resume can recognize an earlier plain reference without loading
the original conversation. Unknown references and external URLs are not
accepted. Fileless edits return the same item and image counters in
`edit`; they do not have a file byte count or a billing estimate.
Invalid file edits fall back locally with a note to the model. An edit
that exceeds the local input budget is rolled back before trying automatic
compaction. An explicit provider context-limit rejection first attempts a
bounded summary of the edited view when permitted, then falls back to
rolling back the pending edit if no summary fits. Without a pending edit the usual context relief
policy applies. A rejected edit
(HTTP 400, an indexed input schema error on 422, or an explicit tool-pair
validation failure before any streamed output) can retry once with the
prior view plus the new tail. Effort and tool-definition errors are not
repaired by removing history. The host can omit rejected images or
incompatible reasoning metadata without deleting the original messages.
Web and non-file runs apply the omission only to the current turn's request
view. A transport interruption is not an edit rejection. The working file is a
snapshot, not an append-only log; the original session remains separate.
On macOS and Linux, snapshots of at least 64 KiB attempt a filesystem
clone into a temporary file and write changed spans per 64 KiB block
plus the new tail. Both files still serialize a complete JSON document.
An edit near the beginning, or a volume without clone support, can
require a full write. The replacement is synced and renamed, never
patched in place. To measure payload bytes (not device writes), run
`cargo test -p i-session --lib state::snapshot -- --nocapture`.

The fallback threshold is max(1, window minus 16,384 tokens). The target
tail is 20,000 estimated tokens, subject to safe turn boundaries and the
hard request budget. A soft pass without a safe cut leaves history intact.
Only hard overflow or an explicit provider rejection permits a shorter tail.
Set `budget.compaction` (Web: `context_budget.compaction`) to e.g.
`{"enabled":true,"reserve_tokens":16384,"keep_recent_tokens":20000,"model_overrides":{"responses/my-model":{"threshold_tokens":60000}}}`.
Overrides use the protocol and model, not an account or endpoint. A
threshold can trigger earlier but never enlarge the window. Existing
`auto_summary:false` and request caps still apply.

Select a panel such as `/config`, `/model`, `/resume`, `/context` or `/history`
and press Enter once to open it, even from a partial command. Tab only
completes. Selecting a partial action like `/exit` or `/share` fills it first.
In `/config` → User → Appearance, press Enter on **Command sort** to switch
between **Frequency** (default) and **Name (A-Z)**. This applies immediately
to slash commands, their catalogued subcommands and the goal picker, and
persists across restarts. Name order uses the command, not the translated
label. Counts continue to accumulate; switching back or resetting appearance
restores frequency order without clearing counts.
Exact matches precede prefix matches. The goal picker ranks command actions but
keeps draft and confirmation slots fixed. Approval defaults are unchanged.
Only registered names (including fixed subcommands) and counts are kept in
`command-counts.json`, not free-form arguments or draft contents.
Inside `/config`, ←/→ cycle through User, Project and Session. Session opens first.
Session overrides Project, which overrides User. Inherit removes a session
or project override; it does not copy a default. Session choices survive
resume and model changes. Only the strategy is saved under the configuration
directory in `session-contexts/`, keyed by a hash of the absolute session path.
After selecting a session strategy, Apply to Project or Apply to User copies
only that choice, leaving the session override in place. Project writes
`.i/context.json` in the workspace with just a strategy (model-managed,
hybrid or adaptive). Opening settings alone creates no project files.
User → Context sets the shared fallback in the active configuration
(`--config` or `~/.i/config/config.json`); Restore default removes that setting.
Changes apply next turn without restarting an active task. Appearance, status
lines and notifications are user settings. Prompt improvement models have
their own overrides at all three scopes, independent of the chat model.

### Scoped preferences

Select a category, then a field. Esc returns one level. The value and its
source are shown **at the selected level**; Session shows the turn's settings,
including explicit CLI model/effort flags. Editing either in Session clears
only that flag. Inherit deletes the local value. Apply to Project/User copies
one explicit session field, not the provider configuration. Changes do not
restart a running turn. Model choices use the local catalog; open `/model`
to populate it. The model and effort are inherited separately.

The project file `.i/settings.json` accepts a flat allowlist, for example:

```json
{
  "model": "example-main",
  "effort": "medium",
  "summary_model": "example-small",
  "enabled": true,
  "threshold_tokens": 65536,
  "reserve_tokens": 16384,
  "keep_recent_tokens": 20000,
  "max_requests": 50,
  "shell": "ask"
}
```

Use model IDs available on your connection. Invalid values, unknown keys and
symlinked preference files are rejected. No endpoints, credentials, hooks or
executable paths are imported. Session model/effort stay keyed by session
and provider in `session-models/`; other fields above use `session-settings/`
under the user configuration directory. User values use the active config's
`model`, provider-specific `extra_body`, `budget.compaction`, `resources`
and `tool_policy`. Existing per-model compression overrides take priority over
user defaults; editing such a field edits that model's override.

Request and estimated USD limits use the smallest applicable per-turn cap.
`max_estimated_usd` needs user-configured `resources.rates` for the model;
missing prices do not disable a configured cap. Tool keys are `shell`, `read`,
`write`, `edit`, `search` and `view_image`. Only `ask` or `deny` are accepted;
deny wins, explicit confirmation survives `--allow-all`, conditional user
rules and Share restrictions still apply. These are tool gates, not a sandbox.

User → Language selects the terminal locale for the next launch, stored
in `language.json` under the user configuration directory. System uses the
OS locale. A non-empty `I_LANG` overrides both. Strings without translations
fall back to English. This does not instruct the model to change languages.

### Context strategy
Model-managed (`"strategy":"model-managed"`)
is the default. It leaves fitting history to the model without soft folds
or identical-read substitution. Fixed thresholds default to null and are
ignored unless enabled (default false; explicit legacy `auto_summary:true`
also opts in when enabled is absent). Window reserve, hard limits, explicit
edits, output paging and provider rejection recovery still apply.
`"strategy":"adaptive"` opts into soft folding, as does a legacy
`compact_ratio` without a strategy. `"strategy":"hybrid"` defers soft folds
until urgent pressure when the last measured cache discount exceeds 12%
of full input cost. Unknown rates do not defer folding.

Shell calls may include a short `description` in the user's language.
It labels the disclosure, not the command or approval decision. Expand
the call to see the command. History diagnostics retain recognized nested
paths such as `messages[2].content[0].text`, not arbitrary server text.

Optional: set `summary_model` inside the same compaction object to a
compatible model ID on the **same connection**, e.g.
`{"summary_model":"small-handoff","keep_recent_tokens":20000}`. This
selects only the bounded automatic summary requests, not ordinary turns,
manual analyses or tool execution. It does not configure another endpoint
or switch accounts. Omit it to use the main model. Configure both model
IDs in `resources.rates` for cost accounting: unpriced requests are not
free and a monetary cap requires known rates. The host checks against
the main window; choose a summarizer able to accept the bounded excerpt.

If a digest would overflow its source budget, it reserves room for the
last user correction and recent evidence. The offline handoff retains
the initial goal as well as recent excerpts. Neither is a substitute for
the original records. Exact repeated reads of at least 1 KiB in the same
turn can reference the first visible result in the request only. New user
messages and other tools reset this optimization. Reads still run, and
original tool calls and outputs are not rewritten.

When the recent tail begins inside a long task, the host may cut after
a complete tool batch and before the next assistant message. Earlier
history and the early part of that task are summarized separately, with
no tool definitions. Both requests and the continuation must fit the
request count limit. Only the combined handoff is committed, and the
exact task prompt and newer batches remain visible on resume. A virtual
prefix replacement or an overlapping prior summary prevents a split
that would disclose hidden records.

On validation failure the next repaired request reports the HTTP status
or stream phase, recognized message index, failure category and corrective
action. Raw provider messages, request IDs, credentials and arbitrary
field names are not copied into the prompt. Explicit model refusals end
the turn before dispatching any tool calls in the same response.

Before the native host commits a smaller automatic
summary it saves `compaction-<cursor>-<digest>.json` next to the working
file. Its `items` hold the pre-summary input. Its `compaction` object records
the API format, estimated token counts, counts of added and removed items
and whether the summary used local excerpts. Failed summaries do not
replace a concurrent edit. To recover evidence, merge the relevant items
into the current view in the matching API format between turns.
Before a manual edit, reversible folds still point
to the original evidence. After edits, working indexes belong only to the
edited view and cannot rewrite the archive's fold indexes.

On clean completion the session journal's meter frame can include a
`working_seal`. This binds the accepted file digest, archive generation,
snapshot stamp, workspace, row count and append position. A matching seal
allows the writer to reopen only the working file and a bounded header and
journal tail (128 KiB each). The archive retains absolute message indexes;
rotation and explicit `context_history search/read` can still load it.
Unfinished batches, missing/oversized seals, altered files, and standalone
reversible folds use the full recovery path. No tool is replayed to repair
a missing result.

### Working context without local file access

The browser agent, unsaved native tasks and sandboxed Share tasks can
edit a virtual working view through `context_history`. For example:

```json
{"action":"edit","end":4,"items":[{"index":1},{"text":"Inspected the status. No changes made."}]}
```

This replaces original indexes 1 through 3 in model input, not in the
execution log. Keep original rows by increasing index or insert assistant
notes. A single `{"start":1,"end":401}` keeps original rows 1 through
400 and counts as one edit item. Ranges must be ordered, non-overlapping,
and must not leave a partial tool batch. The system row, newer input and tool results after the boundary
are automatic. Retain the current user request and entire call/result pairs.
Folded evidence must be unfolded separately. Up to 256 items and 16 KiB
of serialized edits are allowed. Use `{"action":"reset_edit"}` to remove
the replacement without removing other folds. Read/search always use
the original indexes.

Alternatively, include `"format":"chat"`, `"format":"responses"` or
`"format":"anthropic"` and supply native messages as items, without the
system row. For example:

```json
{"action":"edit","format":"chat","end":3,"items":[{"role":"assistant","content":"Inspected status; no changes."}]}
```

Only assistant text may be new. User rows and tool records must match
originals in order. Use index references instead of native messages for
large, opaque or transformed records; do not copy private replay fields.
The host retains provenance, validates call/result pairs, and reports
edit statistics without replacing the archive.

The browser checkpoints the edit only after the provider accepts the view.
On reload it validates the referenced history prefix. Share and unsaved
native edits are turn-local: no path to the owner's editable file is
provided and the edit is not saved in the owner's projection. Normal tool
arguments/results still appear in the session journal. An explicit history
rejection can restore the prior view and retry the model, not the tools.
Native private turns and personal-memory turns do not expose this editor.

Browser state schema v6 keeps history and transcript arrays of 64 KiB or
more in 32 KiB UTF-8 pages. Revision, changed pages, images and pending
tool state commit atomically. Older records migrate on their next save.
Reload checks page lengths and SHA-256 digests before using a session;
failure leaves the stored record untouched and does not stop other sessions.
The first visible streaming text schedules a checkpoint, then at most once
per 15 seconds during the stream and again at completion or failure.
Reloading an interrupted stream does not resubmit it.

Startup reads session heads, not the pages or history images for other
idle, paged sessions with no draft, queue, attachments or migration due.
Opening such a conversation checks its workspace and revision, then loads
and validates its pages once. Interrupted sessions still recover immediately.
For the active session, idle checkpoints can separate at least 64 KiB
of hidden tool and assistant text from the working rows. This includes
tool batches, accepted edits and summarized prefixes. The Rust encoder
keeps original indexes and checks that projecting both histories produces
identical model input before splitting. The original text and the working
rows commit together; a detached checkpoint without its host handle
cannot overwrite the originals. Versions through v5 migrate on save.

An eligible warm open reads working rows without fetching detached text.
An authorized history lookup verifies and rejoins the session's evidence
in a temporary view. Changing folds restores the originals before the
edit; a fork, history search and raw export also read originals. An
archive read loads the entire detached text group, not individual ranges.
Invalid archives are never used as evidence. User messages, recent
unfolded rows, image references, and the UI transcript are not removed
by this optimization. Small or incompatible histories use ordinary full
checkpoints. Browser saves still serialize and hash the resident arrays.
This bounds writes for tail appends, not all reads or CPU.
Editing an earlier row can change later pages. The offline Playwright
fixture in `session-pages.spec.mjs` counts page payloads passed to IndexedDB,
not total filesystem writes or device wear.

The WASM checkpoint callback receives a full `history` at the start of
each turn. Returning `history-delta-v1` after a successful save opts in
to `history_offset` (the expected number of prior rows) and
`history_append` (the new rows) for subsequent checkpoints. A journal
transition can append zero rows. The journal and context folds remain
complete snapshots. Replacing an earlier row forces a full history.
The browser rejects a mismatched base rather than applying a delta to
another history. Other callback return values keep full snapshots.

Run the synthetic, offline warm-open benchmark with
`cargo test --bin i --features bundled,packaging measure_sealed_working_resume -- --ignored --nocapture`.
It measures the working-copy reader, not the terminal process startup or
model latency.

Use `I_FREEHAND=0 i resume ID` to return to the original archive without
deleting the working copy. Private turns, shared tasks and plugins
requiring inline history stay on the original path.

Local interactive sessions and ordinary noninteractive runs without a
custom manifest initially advertise `shell`, `read` and `tools`.
The model can request e.g. `tools({"names":["edit","search"]})`. The next
request includes these schemas in disclosure order. In the minimal profile,
after six tool batches without use or lookup, a schema can leave the request.
The name remains discoverable via `tools`; requesting it again restores its
arguments. If policy blocks or requires approval for that lookup, the loaded
schema stays visible. Resume reconstructs disclosure and recent use from
available history, ignoring tools no longer available. This changes
discovery, not execution permissions. Noninteractive runs with explicit
question or blocker channels keep their dedicated schemas. A custom
plugin named `tools` keeps legacy discovery. Stock sandboxed Share defers
write, search and download via `runtime_status({"file_tools":true})`.
The browser uses the same flag for extended file schemas, keeping read,
write, harness tools and explicitly enabled plugins available initially.
The browser has no shell. These defaults do not disable approval checks.
Use `I_TOOL_PROFILE=full i` for direct disclosure, or
`I_TOOL_PROFILE=minimal i` to opt in on a noninteractive invocation.

While Auto can delegate, the native coordinator uses shorter tool descriptions.
Direct disclosure still lists every available function, but initially shows
common arguments for file browsing, images, archives and history. For example,
to fold history or page multi-range output, the model can call
`runtime_status({"full_schema":true})` alone. The next request includes full
schemas for the rest of the turn. This costs a tool round trip. In minimal
mode only Fleet help and the status hint change; load `runtime_status` via
`tools` first. Explicitly loaded tools keep their arguments. If policy blocks
the discovery path, the coordinator keeps full descriptions. No grants,
approval checks or Goal bindings change. Explicit Solo, Parallel and Fleet
modes keep their normal schemas.

Compare profiles with `node scripts/eval_lean.mjs --plan target/min-size/i MODEL --single-model --compare-tool-injection`
before authorizing a paid run. The read-only comparison counts discovery
requests; fewer schema bytes do not necessarily mean lower total cost.

- For video outside the workspace, type `/video "../test clip.mp4"` or `/video --start 15 "/absolute/path/demo.mov"` in the local terminal. This is a user-initiated attachment even in ask mode, not a model-callable `view_video` tool. Staging frames does not send them.

- Local `--allow-all` in auto mode lets `read`, `list`, `glob`, `search`, `view_image`, `write` and `edit` use explicit absolute paths or `../` outside the workspace. External structured writes use checked replacements, not symlinks. Eligible changes store the absolute path and prior text in session history; external rewind needs the same local authorization. This does not extend Share tasks, browser tools, ZIP destinations or ask mode. Shell is **not sandboxed**. Read content can be sent to the model.
- macOS: run `python3 scripts/login_resume_macos.py enable "$(command -v i)"` from the checkout, then start a new bundled interactive console. Replace `enable` with `disable` to remove the login item. No resident daemon. At the next graphical login after a hard crash, Terminal opens the interrupted session in ask mode. Only eligible local text turns using default storage are checkpointed. An unchanged, committed checkpoint can trigger a new billable model request; commands are not replayed from the log. Unresolved tool effects or questions require review. Normal completion and explicit exit remove the ticket. This is not a restore of shell processes, environment variables or unsent drafts.

- Local interactive console only: `/video "demo clip.mp4"` or `/video --start 15 demo.mov` stages up to six ordered PNG samples at approximately one frame per second, starting at the specified whole second. This is **not** native video upload or audio analysis. Short events between frames can be missed. Use another offset for later segments.
- `/camera capture` takes one still from the first video device on macOS or `/dev/video0` on Linux. Allow camera access only when intended. Both commands require FFmpeg on PATH, time out after 20 seconds and use a private temporary directory. Esc cancels extraction. Wait for the attachment markers, add a question and press Enter to send to a vision-capable model, or Ctrl-U to discard. No model has a tool to initiate this capture.
- After a model change, the active model's input budget applies. If automatic summarization encounters a provider or response failure and another request is allowed, the console can use bounded local excerpts from previous turns. It checks the projected budget again before continuing. Original history remains available; excerpts are incomplete and not verification of prior work. If the current turn still cannot fit, switch back to a larger window or shorten the draft.

- In the fixed composer, click an HTTP(S) Markdown link or its URL to open it. Dragging selects instead. Use `/search github rust-lang/rust`, `/search wikipedia Rust`, `/search wikipedia-zh Rust` or `/search configured QUERY` for a local picker without a model turn. The search provider receives the query. See [network settings](network.md) for a dedicated search proxy.
- `/debug` starts local capture for subsequent turns. The page streams events over loopback with sequence-based catch-up. It follows at the bottom and preserves your position when reading earlier entries. The CLI keeps the latest 48 events. If the entire window rolls over while you read, the tab can also keep the article at the top of your viewport. It is not paired with new requests across a gap. Jumping to the latest entry or switching captures releases that article. Model totals and ranked argument errors accumulate independently for this capture, even while the browser is closed. Each counter map has at most 32 named buckets plus overflow. Previews are redacted and size-limited (48 KiB); raw request bodies are separate and unredacted; missing bodies are not evidence of empty requests. Treat the URL as private. `/net off` clears the panel and counters.
- Model comparisons rank host-verified pass rate first, then lower per-turn cache-adjusted reference cost, request count, duration and finally higher paired-token cache hit rate. Incomplete prices never count as free. Models without verification follow, ordered first by runtime completion rate. Check coverage and task mix before comparing models: these are session observations, not controlled benchmarks.
- Switch between Overview, Timeline, Network, Tools, Context, Cache and Verification. Filter failures, search JSON, compare consecutive visible requests of the same stage and inspect paired responses. The sample summary covers retained usage only; cumulative model costs cover the capture. Neither is an invoice. Prefix changes help explain cache misses but do not establish provider cache state. A proposed command is not proof of execution.
- For large requests, match the turn and request number to `metrics.prefix`. When wire measurements are available, this records byte deltas, the first changed input or tool (zero-based), and whether the prefix scan reached its limit, even when the body was omitted. Section sizes are diagnostic estimates, not additive token counts.
- Queued means pending; Included means the local context was saved, not that a provider accepted it. Tool argument errors identify invalid fields before execution. Repeated invalid calls receive correction hints. The first history page suggests fold candidates by estimated savings; no candidate is automatically selected. Large shell output previews can include byte offsets for errors outside the head and tail.
- Expand Shell to see the command, duration and exit status when available. Copy buttons for shell commands and fenced code copy source text without display styling and briefly show [Done] on success. History redraws only changed visible rows when the layout is stable.
- Shell completions for CLI flags and subcommands are in `completions/`. For Oh My Zsh, install `i.zsh` as `$ZSH_CUSTOM/completions/_i` and open a new shell.
- In expanded live and restored Shell calls, the command is separate from other arguments and the result. For context management, `context_history` action `list` accepts `limit` (1–8) and `start` from `next_start`. Use a listed batch ID with `fold`, not a range. Skip folded entries and those with zero note budget. For earlier attempts, use `list_attempts` and `fold_attempt` with evidence.

The optional `i --runtime console` frontend (also used by `scripts/start.sh`)
owns terminal input and redraws the input area after background output.

## Session goals and local background commands

In the terminal, `/goal TEXT` saves one objective per workspace session and starts
continuous execution with no fixed turn cap. `/goal --paused TEXT` saves a new
objective without sending a model request. Use `/goal resume` to start it.
Open `/goal` to view progress, manage drafts, pause, edit, resume or clear.
In the terminal, `/goal review draft` and the older hint `/goal · review draft`
open the draft menu, never a new objective. With no draft, or outside an
interactive terminal, neither starts a turn. Select **Start draft** to run a
proposal; cancelling the menu or failing to save leaves it available for review.
Use `/goal --paused review draft` to save those exact words as an objective.
`/goal status` prints the checklist directly. The timer between
session and turn tracks active time and completed/total across turns.
`Goal(1/14 running)` changes during approval, questions, verification, retry,
reconnection and rate-limit waits. Saved stops distinguish failed checks,
repeated failures and stalled work when the cause is known. A generic
`blocked` means execution has stopped, not that an automatic retry is queued.
Inspect `/goal status` before resuming.
The menu highlights a saved in-progress item or an eligible task, never a
blocked dependency. The live phase distinguishes host and independent review
from reconnects, rate-limit backoff and approval waits. A verification phase
means checks are running, not that they have passed.

In the browser, `/goal TEXT` also runs continuously using `get_goal` and
`update_goal`. `/goal status` shows saved task IDs, progress, and unmet
prerequisites. Neither chat text nor `/goal done` can certify completion.
Reloading does not restart work. Use `/goal resume` to restart with the
saved checklist and a new explicit request allowance. Automatic turns share
the allowance. `/goal verify JSON_PLAN` followed by a newline and the objective
requires browser file checks on the latest attempt. Browser goals use local
workspace storage, not the terminal's session files or environment options.

Optional native terminal safeguards (set before launching `i`):

- `I_GOAL_REVIEW=1` requires a separate, tool-free review of each valid
  completion proposal. This sends saved goal data and the proposed update,
  not the full transcript, using the configured summary model (otherwise the
  current model). It costs an additional request per proposal, subject to
  usage limits. Only an explicit PASS is accepted. This is a coverage check,
  not independent proof of the work; configured host checks still apply.
- `I_GOAL_RECONNECT=1` extends the native HTTP connection-setup retry window
  for goal turns to at most one hour (24 retries unless network retries are
  explicitly configured). Each attempt remains capped at 180 seconds. Cancel
  normally to stop waiting. Unknown submission outcomes are not replayed;
  rate limits still use the separate short Retry-After policy. This does not
  restart an exited console or repeat a tool call.

The local model reads saved milestones with `get_goal` and submits one
`update_goal` per turn. The first update supplies task titles; subsequent
updates need only include changed entries. Use id 0 for new tasks and the saved positive ID for changes or renames. States: todo, in_progress, done, blocked.
Use `depends_on` for prerequisite IDs, or `[]` for independent tasks. New IDs
are assigned in insertion order. Prerequisites accumulate; renaming an item
cannot remove them. Missing IDs, cycles and attempts to start or finish a task
before its prerequisites are done are rejected. `get_goal` reports `ready_ids`.
The console shows unfinished prerequisites and pauses when the only unfinished
work is blocked or waiting on blocked work. Dependencies guide scheduling;
they do not grant permission to run a tool or prove a task was completed.
Each done or blocked task needs a note. Unchanged tasks remain on the list.
Only a matched tool result in a saved turn can advance the goal. The console
requires fresh work and evidence, not just model claims or goal tool calls.
The terminal also fingerprints complete edit/write previews, independently of
reads or test output. If two- or three-step changes repeat without an increase
in completed items, it asks for a different approach and pauses if the cycle
persists on the next change. This does not detect arbitrary shell mutations,
omitted previews or semantic equivalence. The completion report distinguishes
model review from configured host checks. Use `/goal status` for all notes.
The terminal tracks failed standalone test commands (for example `cargo test`,
`pytest`, `node --test`, and `npm test`) across committed goal turns. An
unrelated successful command does not resolve them: the same trimmed command
must pass. The goal stores fingerprints, not copies of commands. Check history
before retrying; do not replay unsafe actions. Compound shell expressions,
custom runners and the actual scope of tests are not verified by this rule.
The model should continue independent work if some items are blocked. A
missing update after one restricted correction (when steps allow), repeated work, exhausted budget or only blocked items stops
continuation. Completion requires an explicit complete update with all tasks
done and ordered review notes covering the objective and each saved constraint. Model reports are not independent checks; checked goals additionally
require host verification. Normal tool approvals still apply.

The `/goal` menu and slash suggestions pair commands with short action hints.
The menu only offers actions available in the current state; draft-only actions
have no command prefix. Choosing Clear in the menu still requires confirmation.

Esc twice or `/goal pause` interrupts the turn;
`/goal resume` explicitly starts another turn with the saved objective and
current session history, including after a restart. A new goal creates its
session checkpoint before the first request. Even if interrupted before
the first answer, select it in `/resume` and use `/goal resume` to continue.
Selecting it alone sends no request. No process is reattached.
Use `/goal clear` to clear the objective (not prior chat). Ordinary turns do not
silently restart the goal. The same approval and per-task limits apply.

To turn an ordinary task into a goal in the local console or standalone
browser, enter `/goal current` or a direct request such as
`帮我转成/goal处理` or `把当前任务升级为 /goal`. During an ordinary turn this
saves the objective without restarting the task or interrupting a tool.
If another model request is needed, the worker appends a one-time notice
after the current tool batch. The running task keeps its existing tools,
approvals and limits. It cannot commit goal progress or mark the goal done.
Use `/goal resume` to start a goal turn after the task finishes. Promotion
alone never adds a request to a running task.

When idle (including after reopening a session), promotion uses the latest
eligible local task in the same conversation. If it was a question such as
`还有哪些需要改进？` and the answer includes a proposal, the objective is to
check, implement and validate that proposal under the original constraints.
This is a local heuristic, not authorization of assistant-written commands.
The discussion stays in history; assistant replies and image bytes are not
copied into the objective. For a particular recommendation, name it explicitly:
`帮我转成/goal处理：修复登录超时`. `好，继续帮我转成/goal处理` and
`把上面讨论的方案升级成 /goal 来执行` refer to the current task. A named
scope is kept literally: `好，将P0-P3转成 /goal 并完成` selects `P0-P3`,
while `修复登录超时，转成/goal处理` selects `修复登录超时`. For ambiguous
requests, use `/goal current` or `/goal TEXT` explicitly.

Recognition is local, single-line and requires the literal `/goal`. It
does not interpret a bare agreement, a quoted example or a question as
an instruction. It cannot override an open goal or parse commands inside
an objective. Resolve pending work first. If the latest task is private,
shared, lacks usable text or has unknown provenance in an older native
session, specify `/goal TEXT` instead; no older task is selected automatically.
Idle terminal promotion uses the same continuous mode, including accepted AI
drafts. A conversational `/goal` mention outside known commands can prompt
the model to propose a draft via `create_goal`. Open `/goal` to edit, start
or discard the draft. An explicit local request such as `把上面的计划做成 /goal，并自动启动`
can start the proposal directly when idle. Idle browser promotion also uses
continuous mode: another turn requires progress, available resources and no
pending work. To specify a turn limit, use `/goal auto N TEXT`.

`/goal status` shows the objective, progress and latest stop reason when
available. `/goal edit TEXT` updates an open, unchecked goal without starting
work. This resets automatic continuation and previous progress, not the
native budget. Committed local steering during a native goal is retained in
order on pause or resume, with overflow stored as versioned instructions. The host checks
up to 512 recent messages for the matching attempt. Unsent drafts and remote
steering are not promoted to local constraints. Shared follow-ups take
precedence over automatic continuation. See [Share controls](local-session-share.md)
for host confirmation of remote edit and resume proposals.

`/bg run COMMAND` directly runs a **local, unsandboxed** shell command in
the workspace, not a model tool. Use it for foreground programs such as a
dev server, without a trailing `&`. It inherits the local environment, has
no stdin or PTY, and does not ask the model for permission. The interactive
host shows a running count; use `/bg` to list, `/bg tail 1` for the latest
16 KiB of combined output or `/bg stop 1` to terminate a running group.

`/bg pty COMMAND` instead starts a local unsandboxed pseudo-terminal
(80x24, TERM=dumb). Use `/bg resize 1 120 40`, `/bg send 1 hello` (one
line including Enter, up to 4096 bytes), or `/bg send 1` for Enter.
Do not enter secrets: commands may appear in history and PTYs can echo.
Input is queued without blocking the console. For either mode use
`/bg follow 1` to print new output and `/bg unfollow 1` to detach the
display without stopping the command. A slow viewer sees a gap notice.
This is a text log, not a full-screen terminal emulator.

Up to eight jobs run concurrently. The last 16 entries are held in memory
across session switches, not persisted. Normal console exit stops tracked
groups. Detached daemons are not managed.

**Model access is off by default.** At the idle local prompt, use
`/bg model on` to offer `background_terminal` to eligible local tasks.
The model can start unsandboxed PTYs, list, tail, send a line to, or stop
only jobs created under this grant. The model can call `wait` once for a
job's exit and log. The console stays responsive and requires no additional
model requests during the wait. Completion does not start a new task after
the current one ends. Start and send also pass shell policy.
With `--allow-all`, commands may execute without a prompt. Logs returned to
the model can enter saved history. Do not send secrets. `/bg model off`
revokes access, not the processes; use `/bg stop ID` to stop them.
Re-enabling does not restore access to old jobs.

**Detached jobs.** On Unix start `i host demo`, then use
`i host demo bg pty 'your command'`. Attach with `i start --session-name demo`
to inspect with `/bg tail 1`. Unlike foreground jobs these survive client exit.

**Share is separate.** In a foreground Unix control share, use
`/bg share 1 read` for the log or `/bg share 1 input` for the log and line
input to that job. Input can execute commands as you. Revoke with
`/bg share off`. See [Share permissions](local-session-share.md).

## Goal budgets

Prefix an objective with `budget REQUESTS TOKENS USD`, for example
`/goal budget 12 150000 0.75 inspect the failing test` or
`/goal budget 6 - - verify checks.json finish the parser`. Requests are
mandatory; `-` disables either of the other limits. See `/goal` for totals.
Resuming a goal does **not** reset these limits.
Clear and start a new goal only after reviewing the previous run.

The worker reserves one logical provider request before dispatch (including
summaries; transport retries are not additional logical requests). A crash
doesn't refund it. Token and USD thresholds stop the **next** request: the
last response can overshoot. Tokens include full input, including cached
tokens, plus output. USD uses configured reference rates and cache accounting,
not the account bill. A USD cap requires rates. Missing required usage or
an unsettled request blocks further spending under a token or USD cap.

The terminal budget summary warns at 80% of any configured limit. Goal status
includes up to 12 recent checkpoint notes (a bounded preview, not an audit log).
Resume retains prior work fingerprints and refuses an unresolved tool journal.
A failed last shell batch prevents completion. Repeated identical shell failure
output prompts a different approach on the second turn and blocks on the third.
This heuristic is not a substitute for an independent verification plan.

### Isolated goal stress test

`I_GOAL_STRESS=1 I_EVAL_TEST_BINARY="$(command -v i)" node --test --test-name-pattern='goal survives 100' scripts/test_eval_lean_native.mjs`
uses a loopback provider. It checks ordered random file proofs, completion after
100 turns, and settled request accounting in a temporary workspace.

Only with an approved provider budget, run `node scripts/goal_stress.mjs --live TOKEN_LIMIT`
with a positive integer in place of `TOKEN_LIMIT`. This uses the installed `i`
and configured provider, ask mode, a fresh data directory, and up to 450 logical
requests. The token threshold stops the next request, not the current response;
it is not a billing cap. The test removes its own temporary data even on failure
and does not automatically resume or approve prompts.

## Recovery

After selecting a session, use `/recover` to review unfinished calls by
ordinal, tool name and checkpoint state. The guide never displays arguments
or sends a request. Inspect `/history`, `/outputs` and the actual workspace
for effects with unknown outcomes before deciding whether to resume.
`/restore` is separate: it restores held input drafts.

## Checked goals

The standalone browser supports `/goal TEXT`, `/goal status`, `current`,
`auto`, `edit`, `pause`, `resume`, `done` and `clear`. It uses the browser
workspace rather than host paths. For example, submit these lines together:

```text
/goal verify {"checks":[{"kind":"file_exists","path":"result.json"}]}
Create result.json with the final counts.
```

Web checks use the same WASM verifier as `/verify` (file existence and JSON
schema only). The saved plan is reused on explicit resume, with a new attempt
ID. Reload does not start a request. Temporary workspaces do not persist.
Browser auto turns share the execution's configured request and reference
cost allowance. Manual resume is a new execution. Cumulative `/goal budget`
limits across resumes and host command checks require native execution.

`/goal verify plan.json TEXT` selects a workspace-relative JSON plan (no
spaces in the path) for a checked turn. This uses the native `--verify`
checks and approvals at proposed completion, not during active progress. Terminal goals allow one repair by default; set repair_attempts to 0 to disable or 2 for two repairs.
Example: `{"checks":[{"kind":"file_contains","path":"result.txt","text":"expected"}]}`.
The runner receives a private copy. If the file changes, resume refuses the
new bytes. Review before clearing and creating a new goal. Each explicit
resume starts a fresh attempt. Only the most recent matching host pass
allows automatic completion; a model claim or a previous attempt is not enough.

Local native plans may include `pinned_files`, a map of 1-16 simple
workspace-relative paths to lowercase SHA-256 digests (up to 1 MiB per file,
no symlinks). When present, each command must start with `node`, `python3`
or `sh` followed by a pinned script. Approval still applies to the declared
command. The host checks the digests, stages read-only copies together and
runs the script from that private tree with the workspace as its working
directory. Resolve pinned fixtures relative to the script. Resume and final
acceptance recheck the files. This does not freeze the code under test, the
interpreter or unlisted dependencies. See the [Fleet plan](fleet-autonomy.verify.json).

For a pinned test runner, add `"test_counts":true` to its command check.
Require a zero exit and a single JSON object on stdout (at most 512 bytes),
for example `{"passed":3,"failed":0,"skipped":0}`. All three fields must be
unsigned integers. Zero passes, skips, malformed or missing output cannot
pass or authorize an automatic repair. Ordinary command checks keep their
exit-code semantics; they are not evidence of a test count.

In a native `--task-report`, top-level `status` describes the turn.
`delivery.status` separately records `verified`, `unverified`, `blocked`,
`failed` or `unknown` from host observations. Read `delivery.verification`
alongside the checks selected for that turn. A local cost estimate is not a
bill; missing or partial pricing is unknown. A passed check alone does not
mean code was committed, deployed or published.
Opening a named local session or using `/resume` also shows the last recorded
model, delivery status, check outcome and estimated cost when available.
`/meter` includes the same line. This is
the last metered turn, not an assertion that an interrupted job is live.

## Input

Submitted messages and the editable `>` draft use separate backgrounds.
Choice headings and the selected option are highlighted; tool labels and the
footer stay subdued. `NO_COLOR` disables the styling; redirected output stays plain.
The terminal shows live activity above the draft while a task is active.
It distinguishes work, Shell execution and deadline, and
waiting for approval. A running timer does not imply the subprocess is making
progress. Elapsed time reads as `42s`, `2m 05s`, or `1h 02m 03s`.
`Session` sums recorded task time (including the current task), excluding idle
time between tasks. It is saved at task completion or interruption and restored
with `/resume`. `Turn` is the current or just-completed task's elapsed time,
including approval waits and network retries. `Tool` tracks the current or most
recent tool call in that turn, starting after its initial approval; `--` means
no tool has run yet. While waiting for the model, that slot shows `Model` and
the current model wait time instead. The timing row sits above the draft.
Session updates every 30 seconds; Turn, an active Tool, and Model update every
second. If the timing row has no ticking field, the activity status shows the
turn clock. Completion or interruption displays the actual elapsed times.
Compatible terminals can show an activity spinner via OSC 9;4, and attention
or unread completion badges via OSC 7501. For terminals that display the window
title in the sidebar or tab, the title shows a spinner while running and
distinct prefixes for approval, questions, success and failure. The terminal's
underlying attention status stays blocked until the user responds. Titles stay
static during network backoff and in VS Code, Windows, and WSL. Set
`I_NO_TITLE_ANIMATION=1` to opt out. Completion is acknowledged when the
terminal reports focus or the user types; badge appearance depends on the terminal.
In `/config` → Appearance, Title status and Title animation are independently switchable.
In `/config` → Notifications, choose Desktop notifications, Bell fallback
and individual events (completion, failure, approval, question). Each is on by default.
Automatic goal continuations do not send turn-complete alerts. Goal completion
uses the completion preference; a stopped goal needing review uses the failure
preference. Approval and question alerts still apply during goal execution.
After the terminal reports focus loss, entering an enabled state sends a single
notification with the session name (or short identifier) and event, never the task
or tool output. No focus reports means no background alerts. Session names may be
visible on the lock screen. Title and terminal status reporting are independent.

Zed Terminal Threads use BEL so that clicking Zed's own notification focuses
the originating thread instead of opening Script Editor. The host controls
notification permissions and sound. Direct kitty sessions use OSC 99 with focus on activation. iTerm2, WezTerm and
Ghostty use OSC 9. Clicking a notification returns to the originating terminal
only where supported by the host. Apple Terminal, VS Code, Cursor, Windsurf,
Warp, Alacritty, JetBrains terminals, Windows Terminal and multiplexers use
Bell fallback. Enable visual bells or tab indicators in the host as needed.
macOS never uses Script Editor for notifications. Other local terminals may use
Windows PowerShell toast notifications or Linux /usr/bin/notify-send.
SSH skips local OS helpers. If desktop delivery is disabled or no supported
route is available, Bell fallback requests a terminal bell. Set
`I_NO_DESKTOP_NOTIFICATIONS=1` for bell-only operation. Disable both channels
to silence background alerts. Hosts may suppress a notification without
reporting an error; check terminal settings, OS notification permissions and
Focus/Do Not Disturb. No additional notification daemon is installed.
Shell defaults to 120 seconds unless the tool requests its own duration.
`i start --timeout 900` or `i resume ID --timeout 900` sets a hard 15-minute cap;
zero disables the host deadline. After 30 seconds without stdout or stderr the
console shows a quiet indicator. Output clears it without extending the deadline.
Timeout returns partial output to the model, not an automatic replay.
During an interactive goal turn, a short status question such as `现在进度如何？`
shows local `/goal progress` without sending a model request. Recognized additions
(`另外也要支持 iTerm2`, `其他终端也一样`) and changes (`修改需求：…`) open an
editable `/goal append-doc` draft; `新任务：…` suggests `/queue`. Review the
text and press Enter again to submit, or Ctrl+C to discard. An amendment adds
a version, never overwrites an earlier requirement. Include the relevant task
number and context explicitly. These are local phrase matches, not a model
classifier. Answers and approvals retain precedence. Use `/steer TEXT` to bypass
suggestions. Unrecognized plain text still steers the active task.

On a running local Goal, a successful `/goal append` or `/goal append-doc`
also signals the current worker. Before dispatching another tool, retrying
a safe request or accepting a final answer, the worker can return control
to the console. The console verifies the turn, original prompt, new document
version and checkpoint before starting a new planning turn. A pending
approval or an in-flight call is not rolled back; an unresolved question,
denial, uncertain outcome or exhausted budget can still require review.

While a task is running, plain text or `/steer TEXT` queues a user message.
The current tool can finish, but pending steering skips the rest of its tool
batch before the next dispatch. The next model request receives completed tool
results, explicit skip results, and then the queued user messages in order.
`/supplement TEXT` supplies additional context without skipping pending calls.
Before executing an approved operation the native host checks for new steering
again. Neither command rolls back an operation already in progress. A late
instruction can invalidate an uncommitted final answer. For local goals,
known superseded calls are not denials or work evidence. A changed scope
invalidates the old completion review and can start a fresh planning turn
if budget, queue, dependencies and safety checks permit. An explicit denial
or an unknown execution outcome still requires review.

Local steering, supplements and submitted asynchronous answers are written
to the session inbox under the workspace data store, with a turn ID.
After a failure or restart, `/restore` copies unconsumed local input to the
editor for review, not straight into the next request. The original survives
another crash until the new message is checkpointed. The editor carries
the source IDs through a merge or edit. Submitting the reviewed draft
transfers them together; typing identical text into an unrelated draft
does not acknowledge them. Use `/restore --discard` to discard reviewed
copies explicitly. A goal checkpoint
may consume late instructions directly as constraints. Private tasks do not
accept this channel. Shared inputs are never promoted to local drafts.
Once the worker seals a final reply, a late local correction, supplement or
question response is not sent. The console returns it to the editor or, if
another draft is open, holds it in memory for `/restore` when idle. Review
before resending. Late Share steering stays with its Share receipt and is
marked interrupted when the turn ends.

In Web, normal messages still queue; use `/steer TEXT` or `/supplement TEXT`
during a non-private active request. Web checkpoints live input with the
session; on reload review unconfirmed delivery before resending. For a Web
goal, `/goal append` invalidates outstanding actions on the old version.
Review the amended objective before `/goal resume`.

`/queue TEXT` instead starts a separate follow-up after the current task.
Use `/queue` to see pending local follow-ups and recent live input status.
Queued, included in context and model response received are distinct stages;
none means approval. Ordinary local follow-ups survive interruption as
reviewable drafts. Private and shared tasks do not persist a local follow-up
copy. Their IDs do not shift when
another turn starts. Use `/queue --edit ID TEXT`, `/queue --drop ID`, or
`/queue --before ID TARGET`. These operations never change an active turn,
steering, held drafts, internal goals or submissions already sent to Share.

`/events` shows recent session events, newest first in the terminal. Filter
by kind with `/events tool`, `/events network`, `/events approval` or
`/events goal`. These views do not print messages, provider call IDs,
approval tokens or tool arguments. A network reconnect event does not prove
whether the provider billed an earlier request. Check provider usage before
resending work with an uncertain submission status.
Use `/jobs` for current activity, outstanding questions and live input status.
Both idle `/jobs` and `/queue` show how many local drafts are held for
`/restore`; these are not queued for automatic execution.
An approval request is not a tool start. A skipped tool never ran; an unknown
outcome means the worker stopped without a confirmed result. Inspect the
workspace and `/recover` before deciding whether to repeat that operation.

In the local interactive console, `/continue keep going 10` sends "keep going"
ten times, one turn at a time. The first reply starts immediately if idle,
otherwise after the running turn succeeds. `/continue 是，继续 一直回复`
or `/continue keep going infinite` has no count limit: even a final answer
starts another billable turn. Use `/continue status` to see the remaining count
and `/continue stop` or Esc to stop future replies without cancelling the
current turn. A failed turn, an approval prompt, a user question or a new
manual message stops repetition. Plans do not survive restart.

Press Esc twice within two seconds to interrupt a task or exit when idle.
One Esc dismisses a menu; typing cancels exit confirmation. Pending steering and
follow-ups are appended to the draft, not submitted. If the draft cannot fit
everything, use `/restore` to retrieve the remaining items kept in memory.
Ctrl-C still exits the console. A timed-out
command is not automatically relaunched by the Shell runner; check its partial
results before retrying.

See [composer.md](composer.md) for pending clipboard images (`Ctrl-V`) and folded
long/multiline text. Images wait for Enter and allow an optional caption.

- UTF-8 grapheme boundaries for insert, Backspace, Delete, Left and Right.
- Home/End or Ctrl-A/Ctrl-E; Ctrl-U clears the draft; Ctrl-K deletes its suffix.
- Up/Down recalls up to 50 submissions and restores an unsubmitted draft. Resuming a
  session loads the latest available user inputs from its checkpoint; recalled text
  is editable and is never sent until Enter. Image captions are recalled without
  reattaching the images.
  Approval responses, `/approval`, `/new` and `/resume` are excluded from history.
- `/history [QUERY]` searches saved user text. Add `--assistant` or `--tool` to search
  saved answer text or tool transcript text. It shows at most 20 previews and
  does not send a model request or include image data.
- `/outputs` lists archived tool text; `/outputs ID [OFFSET]` reads a bounded page,
  even after resuming the session. `/outputs --find ID OFFSET QUERY` searches
  an archive for literal text in bounded windows and returns byte offsets for reading.
  Long text is archived once per completed
  tool batch, not as output arrives. Small single-call results can share the
  latest pack without changing earlier IDs. The local archive allows 4,096
  packs and 128 MiB per session. At 80% of either limit the writer tries
  lossless Zstd compression on older packs, keeping the newest two hot.
  Update older clients before sharing these files; they cannot read compressed packs.
  Folding context does not reclaim archive
  space; use `/new` at capacity to keep the old session intact.
  Keep the adjacent `.outputs` directory
  when moving a session file. It may contain sensitive local tool output.
- `/cache` shows task diagnostics without a provider lookup. Structural changes
  include the first different message and tool index (zero-based), and whether
  the tool was added, removed, reordered/renamed or its schema changed.
  Tool names and schemas are not exported by the comparison. Only responses with
  valid input and cached token counts contribute to the weighted hit rate.
  Tokens not read from cache may include cache writes. The signed read
  discount covers priced responses only; it is already reflected in the
  reference cost, not an extra credit. Local system/tool/history comparisons
  cannot establish a provider cache hit. The agent's temporary pressure
  reminder refreshes on upward crossings of [input pressure bands](lean-context.md)
  (60/75/85/95% of usable capacity by default),
  at 80/90/95/100% of the cost limit, and when one request remains.
- `/meter` separates task and summary requests, reference cost, and provider-reported
  cache coverage. The wire-prefix comparison is structural, not proof of a cache hit.
  Both `/meter` and `/usage` show session totals for recorded non-private turns
  since tracking began. The cache ratio weights paired input tokens; estimated
  discounts compare priced cache reads with uncached input, not actual charges.
  Model menus compare the last reported input with the candidate's full window.
  This excludes new attachments, output reserves and any tokenizer differences.
- On Unix, `i host NAME run < task.txt` starts a detached host with one local
  owner task (UTF-8, max 64 KiB). Use `i start --session-name NAME` to attach,
  `/leave` to disconnect and `i host NAME status` to check the host. This
  requires no terminal multiplexer. The host still uses ask mode: unattended
  local approvals are denied, not transferred to an attached guest. Startup
  is not a completion receipt; check the session before submitting again.
- `i host NAME wait` waits for the current background turn to finish, or returns
  `idle` immediately. It uses local event notifications, not model requests.
  Share remembers unconfirmed submissions in this tab's session storage when
  available. Reloading checks receipts by ID; it never resubmits a draft.
- `/context show` lists the saved context projection, recent user message indexes,
  text bytes by role, savings and omitted images. These are UTF-8 content
  sizes, not tokens or total wire bytes. When an undo is available,
  `previous_projection` compares the two views over the same archive,
  reporting common prefix and tail lengths, changed rows and byte delta
  without printing the replaced text. `/context undo` restores the
  previous projection once, only when it fits the configured model budget. It
  does not contact the model, replay work, or change workspace files.
  An independent or externally edited native working transcript blocks
  projection undo. Merge the relevant evidence as described above instead;
  the journal cannot safely replace an independent working view.
- `/fork [USER_MESSAGE_INDEX]` starts a distinct session without changing the
  source. An index is zero-based and exclusive: the identified user input and
  later messages are not copied. Only referenced archived evidence follows the
  branch; approvals and queued work never do. Both sessions share the same files.
  New branches record the source and fork point. On resume, look for
  `Thread forked from ...`; it identifies the source, not a live synchronization.
- `/agents` shows pending questions and up to five recent batches in this session,
  with the first eight child IDs, epochs, state, Goal bindings and ledger holds.
  Use `/agents inspect NAME ID` to see one reply. Inspecting never accepts it.
- `/fleet NAME` shows local task counts and dispatch units for an existing graph.
  It does not start workers or accept results. Use `i --fleet fork NAME ID EPOCH`
  to turn one selected reply into a session, then use the printed `/resume`
  command. With explicit `collaboration` and `delegate` grants, priced models
  can also request a batch of tool-free analyses via `fleet_delegate` in
  native chat and goals. On native HTTP without a persistent Goal budget,
  `background: true` lets one independent parent request overlap a batch.
  `fleet_collect` waits locally; otherwise the host collects before the next
  synthesis. A running receipt is not evidence of Goal progress.
  See [Fleet threads](fleet-threads.md) for limits and recovery, and the
  [Fleet goal](fleet-autonomy.goal.md) for the unified checklist and offline
  [verification plan](fleet-autonomy.verify.json).
- `/rewind list` lists recorded text changes and complete turn groups within
  the last eight records. Preview a file or turn with `/rewind ID`, read the
  next page with `/rewind ID@2`, then use `/rewind apply ID` for the whole
  entry. Current contents are checked before applying and again per file.
  A new conflict stops the operation; earlier files are not rolled back.
  To include Shell writes, explicitly name up to eight small UTF-8 files,
  e.g. `I_SHELL_REWIND_PATHS='["src/main.rs","README.md"]' i` in a local
  session with change recording enabled. Previous contents are saved in
  the session; exclude secrets. This restores text, not permissions,
  directories, commands, plugin effects or other process state.
- Repeated session images are written once per session. Keep the adjacent
  `.blobs` directory and active journal with the checkpoint, or use the session
  backup command to create a portable copy. Old inline checkpoints still load.
  The default native lean runner keeps history images as per-session references
  while restoring and folding messages. Only images in the outgoing context
  are expanded and hash-checked. A legacy fold signed over inline pixels can
  require a one-time read to verify and migrate the signature; interrupted
  tool recovery and plugins requiring full history can also read image data.
  This is lazy image loading, not paging of the text transcript. Missing or
  damaged image data still blocks a request that actually needs that image.
- The Ctrl+P hint follows the available action, even with timing disabled.
  It moves to a separate line when space permits.
- At an empty interactive prompt, Ctrl+P opens **project notes**, even while
  a task runs. Left/right switches between project and global notes when not
  editing. Type a new note or paste text; Enter saves it locally. Up/down or
  PageUp/PageDown selects an entry. Enter edits the selection; Enter saves
  changes at the top. Esc cancels an edit or closes the list. Ctrl+D twice
  deletes a selected entry. Tab copies a saved note into an empty idle prompt
  without removing it; review it before pressing Enter to submit. Notes are not
  sent to the model, added to the queue, or treated as goal amendments.
  When a question or approval arrives, leave the panel before answering.
  Saved entries persist across restarts in plaintext `notes.json` under the
  workspace state directory or the global data directory (default `~/.i/data`).
  Each list supports 4096 entries, 64 KiB per note and 4 MiB serialized total.
  Unsaved edits are not persistent. On a conflict, keep a copy of the edit and
  reopen the list. Do not store secrets here.
- With a draft, even while a task runs, Ctrl+P opens the same menu with
  improvement selected. Polishing, structuring and Add to notes (text only)
  are optional. Opening the menu does not send the draft. Ctrl+P remembers your model selection for this session only.
  In /config, choose Session, Project or User with ←/→, then select the prompt
  model. Session overrides project (`.i/prompt-model.json`), then user
  (`~/.i/config/prompt-model.json`). Inherit removes an override; Use current
  explicitly follows the chat model even when a parent sets a different one.
  Apply to Project or User copies the selected session model, not the draft.
  I_PROMPT_MODEL adds a custom ID to the picker. Only draft text (including
  folded text and literal image placeholders) goes to the selected provider.
  This separate request may cost tokens. It has no tools or conversation
  history. Enter applies the preview without submitting; Tab retries, Esc
  cancels. Ctrl+P offers undo while the applied draft is unchanged.
- Enter submits. A terminal supporting **bracketed paste** inserts pasted newlines
  without submitting them. A paste of up to 512 Unicode scalar values
  stays directly editable, even across lines. From 513 onward it folds to a localized label showing the count and up to ten graphemes at
  each end. After submission, up to 200 characters on at most six lines
  appear in full. Click a longer submission's preview in live terminal history
  to expand or collapse it without sending it again. The task retains the full text,
  including line breaks and tabs. Unfolded tabs appear as `\t` in the editable row.
  Other pasted control characters are removed.
- Left/Right step over each staged image or folded paste. Click inside a
  placeholder to move to its start. At the opening bracket of a folded paste,
  a temporary hint shows that Enter expands it for editing without submitting.
  The hint disappears when the cursor moves away. At the end of the draft,
  Enter still submits. Backspace/Delete remove a whole adjacent placeholder.
- In the main console, a leading `/` opens the supported-command menu with descriptions. Prefix typing filters; Up/Down selects; Tab or Enter only fills a candidate. Press Enter again with the menu closed to execute, or Escape while idle to dismiss it. Enter on `/approval` shows the current mode; choose `ask` or `auto` to change it. Pending approval commands appear only when there is a pending request. Slash characters inside prose do not open the menu.
- `/help` and the menu use the same platform-filtered `clients/web/app/commands.json` catalog as the browser. Unknown commands, multiline slash commands and invalid arguments on argumentless commands never become model tasks or steering instructions. The old raw `i` readline fallback retains Tab prefix completion, not the full popup; its help no longer advertises placeholder setup/language/session operations or a fake resume action.
- Ctrl-D on an empty draft closes input (the current task can finish); with a
  nonempty draft it deletes at the cursor. Ctrl-C aborts the current task/console.
- Local interactive drafts accept up to 1 MiB of UTF-8 after expanding folded
  pastes. Larger pastes are rejected whole, never split into commands.
  Above 8 KiB the bundled console sends a length-delimited task over stdin
  instead of argv; later approvals and answers remain separate. This does
  not raise limits for Ctrl+P, remote guests or shell commands. A saved
  session can summarize an over-budget plain text task in up to eight
  tool-free sections when the model and request budgets permit it.

The draft wraps at the terminal width and displays up to six rows, depending
on available height. Longer drafts scroll vertically around the cursor; display
wraps do not insert line breaks into the submitted task. Printable Unicode
(including curly quotes, combining accents, and common emoji) is displayed
directly. Editing and wrapping respect grapheme boundaries and Unicode terminal
cell widths. The editor escapes control codes, bidi formatting controls and
standalone zero-width graphemes rather than interpreting them on the terminal;
these display escapes do not rewrite the underlying submitted text.
Ambiguous-width characters use the narrow convention; terminal settings and
fonts may render some characters differently.

## Approval modes

The console starts in `auto` unless launched with `i start --ask`.
Use `/approval ask` or `/approval auto` to change the mode, and `/approval` to inspect it.
Auto is not a sandbox or a policy bypass: a custom
approval worker can still ask or deny. A pending question still needs an explicit
answer after a mode switch. Mode changes apply to subsequent requests, not
already-started actions. See [replaceable approval contract](approval.md).

## Terminal choices

`/debug` opens a local browser page with live usage and model request samples.
Search the samples and choose JSON indentation or a compact display in the
browser. Opening the dashboard enables sampling for subsequent turns. The
page binds to loopback only and stops when the console exits. Use `/net on`
to enable previews without opening a browser. `/debug network` lists the active or latest captured
turn's samples; `/net NUMBER` opens a preview as formatted JSON. `/debug off` clears
the view and disables future capture. Samples are bounded and held in local
console memory; they are not saved to the session or sent through Share.
For subsequent local turns, expand `wire.request` to see or copy the unredacted
JSON body immediately before a send attempt, including inline images, tools and
history. This is not a delivery receipt. Native providers and updated ChatGPT
and Claude workers support it. A `before_plugin` event shows the input to the
adapter, not the final payload; older workers may show only this input.
Raw bodies are fetched on demand (16 MiB per body, 64 MiB total, latest 48
events). Treat them as sensitive. The inspector does not capture HTTP auth
headers, cookies, login exchanges or unrelated traffic. Expand `wire.response`
for captured UTF-8 JSON or SSE before normalization. Interrupted streams, some
HTTP failures, unsupported workers and oversized bodies may lack this event.

`/debug record` also starts an append-only JSONL file under `~/.i/debug/`
for the current session, starting now, not retroactively. It includes raw
model and tool data, which can contain secrets. Keep it private. The live
window still rolls over. At 512 MiB or a write error, recording stops but
live inspection continues. `/debug off` stops capture without deleting files.
Run `node scripts/debug_trace.mjs PATH_TO_JSONL` for a streaming report.
Use turn, request and sequence to identify retries. Common prefix bytes are
not provider cache hits. The final hit rate weights paired input tokens;
known costs sum completed turn reports only, not a provider invoice.

Turn samples compare the first and last reported main-model input token
counts, excluding automatic summary requests. Missing endpoints omit the
comparison. Prefix counts distinguish system, tools, history and image
changes from stable and unknown comparisons. Zero cache reads can occur
even after an append. These observations cannot establish a provider's
cache eviction or routing decisions.

The summary groups captured turn-end samples by model, including evicted
samples when the host supplies cumulative counters. Completion means the
runner finished, not that the answer was correct. Costs are reference estimates
with cache discounts already applied. Turn details show priced requests and
the costs of uncached input, cache reads, cache writes and output when all
four components reconcile with the priced subtotal. Missing prices are not
zero and these estimates are not invoices. The model summary distinguishes runtime
completion from the last completed host verification in each turn. No check
result is not a pass. Verification coverage counts turns, while cache coverage
counts responses reporting paired cached and input tokens. Neither measures
task difficulty. Unpriced requests are counted separately;
cache rates use paired input and cached token totals. For models tied through
elapsed time, complete paired response coverage ranks before a partial rate.
Contradictory pair counts do not contribute tokens. Turn records show estimated
tokens removed and restored by folding, the net estimate and measurement
coverage. A separate cache-read delta compares adjacent reported responses;
it does not attribute that change to folding. Argument errors count detected schema
mismatches, not every nonzero shell exit. Expanding a request comparison shows
the preceding retained request of the same stage, not a global trace.

`/model` opens the picker when the current connection
offers a model catalog. `/login` picks an enabled provider, then a model after
sign-in. Use Up/Down and Enter, type a listed number or model ID, or press Esc
to cancel. After choosing a model, select its thinking effort before saving.
If the catalog does not declare supported levels, the picker offers only
`auto`. Listing models does not send an inference request.
Select `auto` to use the provider default. For scripts, use `/model MODEL EFFORT`.
The console saves model and effort per session and connection. Switching during
a turn applies on the next turn, without changing defaults for other sessions.
Press Esc to cancel while the model list loads.

Launch with `i -m gpt-6-luna --effort low` or
`i resume ID --model gpt-6.2-sol --effort medium`. Choose a level supported
by the model. A subsequent picker selection replaces these launch overrides.
The managed `/model` picker shows the last main request's reported input as
an integer percentage of the selected model's context limit only for a matching
account, endpoint and model. This is historical usage, not the current prompt
size. Other candidates and unattributed or missing samples show `—` when the
limit is known. Summary requests do not substitute for main usage.

The managed model picker reuses the account-scoped catalog for 24 hours;
`/model refresh` bypasses this cache. ChatGPT reference prices refresh separately
in the background when opening the picker after 24 hours. Reopen to see new
prices. Offline, the last snapshot or built-in rates remain available.
Set `I_OFFLINE_RATES=1` to skip public rate checks. These are display prices,
not billing overrides.

Use `/model capabilities` or `/model history` for local evidence, and
`/model check` to refresh metadata without inference. On the official DeepSeek
Chat API, `/model test` runs up to four paid synthetic requests. Automatic
testing is off unless enabled with `/model test auto on`; turn it off with
`/model test auto off`. See [model capabilities](model-capabilities.md).

`/resume`, `/memory`, and `/tools` use the same keyboard controls.
`/tools NUMBER` still jumps directly to a recent call's details; choosing a call
never reruns it. Archived output remains under `/outputs`.

In a local interactive terminal or supported non-private Web session,
`ask_user_async` can register up to three questions. The tool returns a
pending ID, not an answer. Its `kind` controls the scheduler:

- `optional`: a nonessential preference. It does not prevent completion.
- `decision` (default): allow independent built-in reads, not writes, arbitrary
  shell commands, goal completion or finalization. A reply or skip requires
  replanning before outstanding operations.
- `blocking`: wait locally before another tool or model request. A supplement
  does not answer this question.

Waiting does not poll the model. See [Harness events](harness-events.md).
Press Ctrl+O or use `/questions` to open the first pending question without
replacing the main draft. Shift+Enter also works in terminals that distinguish
it from Enter (CSI u or modifyOtherKeys). If your terminal sends ordinary
Enter instead, use it **with an empty prompt** while a question is pending.
This opens the question; it does not answer it. With a draft, use Ctrl+O so
Enter does not submit your draft. Use `/reply ID 2`,
`/reply ID B: details`, `/reply ID TEXT` or `/skip ID` for a specific question.
Replies are separate user events, never tool authorizations. Web shows one
card per pending question, with choice, additional text and skip controls.
After a Web Goal answer or skip, review `/goal` before `/goal resume`.
Remote attached clients retain synchronous questions.

Question text and options stay where the question was asked. The answer
appears separately as `↪ Re: <question>` followed by the selected label and
any extra text, a custom answer or a skip marker. Independent tool output
between the question and reply remains in order.

After an interruption the local terminal looks for accepted, unanswered
questions in the interrupted turn's saved results and journal. The startup
summary and `/recover` are read-only. While idle, `/questions` also looks
back for unanswered questions from earlier turns, with a bounded scan.
`/reply` and `/skip` only hold a local draft; inspect it with
`/restore` and press Enter to send a new message. No previous approval,
tool call or in-flight generation is resumed by answering. If the scan was
incomplete, review history before continuing.

When the agent invokes `ask_user`, the task pauses for a reply. Calls planned
after it in the same batch are skipped so the model sees the decision first. It can ask
an open question or offer 2–6 choices. Use Up/Down and Enter, a letter or
number, or combine a choice and details (`B: only in staging`). Type a custom
answer directly, or choose **手动输入…** after the last option and press Enter.
Enter submits a single line (up to 2048 bytes) as text, even for `A`, `1`,
`!pwd` or a slash command. Esc leaves this editor and restores the previous draft.
On the host, `/answer TEXT` forces literal text even for `B` or a slash
command. An attached local terminal uses the same picker and manual editor.
While a synchronous question is open, ordinary replies answer it. The attached terminal also accepts
`/answer B: details` as a choice with details. Esc outside its manual editor
detaches instead of stopping the host. A repeated snapshot of the same
question keeps the draft; closing the question restores the previous input.

In Web, type details before clicking an option, or submit the text
alone. In the Web reply field use Up/Down to focus an option, then a letter
or number to move to another option and Enter to confirm. Switching tabs
keeps your unsent reply in memory for that question. Esc twice in the host terminal
or Web question panel stops the task. This is separate from permission prompts, and
numbered lists in ordinary assistant text are not treated as questions.
Restored conversations show saved replies alongside their questions. A synchronous question
interrupted before its answer was saved is shown as history, not an active
prompt. Reply with a new message; the old tool call is never retried.

## Sessions and status line

`/new` starts a fresh session without deleting the old one or calling a model.
`/resume` lists saved sessions for the current workspace, newest first, with the
age of the last session file update (for example, `5m ago`). Use Up/Down and
Enter or type the number; Esc cancels. `/resume NAME` also accepts the original session ID.
You can use `/resume` again after opening a session with saved local input.
That input stays in its original session. Return there and use `/restore` to
copy it to your draft without sending it. Running tasks, queued work and
input held only in memory still block switching.
If the target session cannot be bound, the current session and Share link stay
active. A successful switch stops the old bridge; it does not transfer the
old link to the new workspace conversation.
Generated sessions take their title from the first user's task; use `/rename TITLE`
to change the display title without changing its ID or history.
Interactive terminals receive the saved session title (OSC 0), including on
resume. With no saved title, a named session shows `i · agent-fleet` and an
automatically generated session shows a short ID such as `i #beedf34f`.
The fallback never scans chat history. Saved titles may include text from the
first task; use `/rename TITLE` to choose a public label before screen sharing.
Zed, iTerm2 and other terminals can override or ignore these sequences; use a
dynamic terminal title rather than a pinned tab label. No editor settings change.
Each new console gets a separate session unless started with `i start --session-name NAME`.
Interactive startup shows the welcome logo before restoring history.
Use `i resume ID --no-logo` to skip it.
Use `i resume ID` for saved sessions. For generated names, omit `console-`;
both 32 hexadecimal digits and hyphenated UUIDs work. Use `-C DIR` to select
the original workspace. Unknown IDs do not create empty sessions.
After Ctrl-C, the terminal prints an `i resume ID` command for the
current workspace session. Run it from the same workspace to reconnect; an
interrupted task is not automatically replayed.
If the current process was started with `--allow-all`, the printed command
includes it; an active `ask` mode is preserved with `--ask`.
`/approval ask` and `/approval auto` are saved per workspace session and
restored when it is reopened or selected. For this launch, `--ask` takes
precedence over `--allow-all`, which takes precedence over saved settings.
Without an explicit override, corrupt settings fail closed to `ask`.
After an interrupted tool batch, a local console started with `--allow-all`
uses the live approval mode for new calls; it does not replay the old batch.
On the recovery turn a command matching a started or finished command, a
write/edit to the same relative path, or a matching external call still needs
fresh approval. This does not detect equivalent commands written differently.
Web requires fresh approval for mutations after a possibly executed batch
until a normal task succeeds.
Shared recovery and standalone batch checks are unchanged.
`--allow-all` is never stored in the session; it must be explicitly supplied
on each launch, including when using the suggested reconnect command.
See [recovery limits](network.md#resume-an-existing-session).

The timing row sits immediately above the input, after any running status. It
keeps the previous turn's time when idle. The row below the input is ordered and
configurable; when space runs out, later fields are omitted.
In fixed-composer terminals, scrolling away from the latest output shows
`Back to bottom`. Press Ctrl+End, or Esc with an empty draft, to follow the
latest output again. Clicking the hint also works while terminal mouse
interaction is enabled; native selection mode does not intercept clicks.

The optional bottom Compression field shows the estimated net token
change from measured fold/restore operations in this turn, or a change
count if unmeasured. It is hidden before any changes. Click for `/context`.

Use `/config` to open Appearance, either Status line, or Notifications. Select a
category, then toggle fields and icons. Fields appear in selection order;
clear all fields before selecting a new order. Changes are saved in
`~/.i/config/statusline.json` (or `I_CONFIG_DIR`) and applied immediately.
Restore defaults affects only the current category. Clear all status fields
empties both lines. The default lower line looks like:
`GPT-6.3-Astra medium · 7d 62% left · repo/main · Ctx 93% · Cache 84% · ~$0.012 · Main [auto]`.
Quota shows the lowest remaining percentage among active windows. Click it
for all windows. Project, cache and estimated cost appear by default when available.
Project and branch are separate click targets on either side of the slash.
On narrow screens long names shorten first; approval and model take precedence.
With styling enabled, context turns yellow at 85% used and red at 95%;
quota turns yellow at 15% left and red at 5%. An arrow between models
indicates the current selection followed by the selection for the next turn.

While waiting for the model, `Turn(42) 37:03 · Model 01:00` means step 42,
37 minutes 3 seconds into this turn and one minute into the model wait.
The compact line replaces the separate waiting label only when it fits
and Model timing is visible. With Turn hidden, the step follows Model.
Warnings and approval prompts stay separate. When scrolled up, the centered
Back to bottom control shares a row with activity only if they do not overlap.

Read-only `/help`, `/meter`, `/cache`, `/usage`, `/context [show]`,
`/task [show]`, `/goal [status]`, `/approval [status]`, `/jobs`, `/events`, `/raw`,
`/history`, `/outputs`, `/skills`, and `/rewind` previews open a temporary scrollable panel in
interactive terminals. Up/Down or Page Up/Down navigates; Esc or Enter closes
it. These commands do not become conversation messages. During a running
turn, `/context` shows the latest in-memory meter snapshot, which may be stale.
Context undo and file rewinds still require an idle session. Non-interactive
output remains plain text.
Click the Goal counter or its timer to inspect saved task progress, dependencies
and notes. Esc closes the read-only list without submitting the draft. Use
`/goal archive` for archived tasks. Mouse tracking must be enabled.

The footer `Cache` defaults to the current task's main-model total: sum of
cached input tokens divided by sum of input tokens for responses reporting
both. This excludes summaries and cache refreshes. To show only the last
main-model response, enable **Cache: last request only** under `/config` →
user → Status line below input (`cache_last_request: true` in statusline.json).
Turn it off to return to cumulative display. Legacy plugins without model
lane totals keep their reported slot. See `/meter` for session totals.
A coverage label such as `(1/2)`
means only one of two responses reported usable counts. `n/a` means the provider
did not report enough information; it is not zero. `Stats:--` means a
connection plugin has not sent any slot data yet.
The session name uses up to 12 graphemes, including an ellipsis for longer
names. Git shows the branch or an abbreviated detached commit. The bracketed
value is the approval policy. `Ctx` shows percent used and can include estimates;
`~ is the reference cost after cache discounts, not an invoice.
The display updates when responses arrive and resets for a new task or session.
With mouse reporting enabled, click a visible footer field without Ctrl.
Model opens `/model` (choose a model, then effort on catalog providers),
Approval opens an explicit Ask/Auto choice, and Session opens `/resume`.
Quota opens `/usage`, context and images open `/context`, and cache, cost,
requests and other accounting fields open `/meter`. Project and Git show the
workspace path and branch without running a shell. Normal busy and permission
checks still apply. Click a model or effort row, or use arrows and Enter;
Esc cancels. Selecting a model does not submit the draft.

With the quota field visible, the interactive console checks Codex allowance
after 10 completed tool calls, coalescing bursts within 60 seconds. Turn-end
refresh and manual `/usage` remain available without waiting for this threshold.

Launch with `i start --no-statusline` to hide the bottom row for one launch. Other frontends can call the
same renderer over the standard JSON worker protocol (`i --runtime statusline`):
pass a `data` object with optional `model`, `effort`, `session` and `approval`
strings and an optional `slots` array with `label`, `bps` (basis points or null),
`paired` and `responses`. The reply contains `data.output`.
Connection workers supply up to four `status_slots` in a successful completion
envelope. Each has an `id`, `label`, and optional `numerator`/`denominator` counts.
The host accumulates paired counts per task and renders them without branching
on the provider's identity.

## Opening local files

Click an image, video, audio or PDF path in the fixed terminal transcript
to launch its default app. This works for restored messages too. Use
workspace-relative paths, absolute paths or local file URLs. For spaces,
use inline code or a Markdown link, e.g. `[Preview](out/demo clip.mp4)`.
Dragging selects instead. Only regular media files resolving inside the
workspace can open. No shell commands are involved.

## Output, fallback and cleanup

Managed ChatGPT retries classified connection failures before submission.
The timer shows reconnection progress; cancel to stop. A transport failure
with **uncertain submission stops by default**, even when `network_retries`
is positive. Review usage and `/recover` before resending. The separate
`uncertain_retries` setting (0–3 per task or `"unlimited"`, default 0)
opts in to resending the current model request, not previous tools. Each resend can be billed
again and consumes a request slot. New input during an uncertain reconnect
stops replay for review. Shared, private, unattended and summary requests
do not get this replay. `network_retries: 0` disables retries. See
[network policy](network.md) for retry limits and response failures.

Local interactive sessions share a disposable 32 MiB emergency file in the
desktop cache, created only when more than 2 GiB will remain free.
At 2 GiB or less on the workspace or session volume, the next
model step gets a transient storage warning, not a new authorization. It asks
the model to verify free space and clean only its own disposable task outputs.
On disk exhaustion the host can release the reserve, retain previews instead
of full tool output, and retry an unambiguous checkpoint once. It never retries
a tool for this reason. If an editable context snapshot still cannot be saved,
the local worker keeps the current rows in memory and flags the next model
request even if the 2 GiB warning already fired. The next sync retries the
snapshot without sealing stale rows or overwriting intervening edits. This
does not make unsaved edits durable. If durable writes are still unsafe, free space manually;
an interrupted journal write requires reopening the session. Shared tasks do
not receive a local cleanup instruction.

Live and resumed assistant replies use the same Markdown styling. Terminal
selection copies displayed characters. Use `/copy` for the latest saved
assistant Markdown, `/copy 2` for the previous reply, or `/raw 2` to select
part of its source. Clipboard writing uses pbcopy, PowerShell, wl-copy or
xclip. Web and Share copy buttons use message text, not formatted HTML.

Typing or completing a command such as `/share` shows the command itself and
its subcommands immediately, without appending a space.
Use Up/Down and Tab to fill a choice. Enter on the unchanged `/share` still
creates a control link. Multi-word options like `/model test auto` also complete.

Type `@` at a word boundary to browse the current workspace one directory at
a time. Tab or Enter inserts a path, not file contents. Hidden names require
a leading dot. In the interactive console, Enter runs `!command` once in the
workspace using a local **unsandboxed** shell. The temporary viewer shows the
exit status and first 64 KiB of combined stdout/stderr. Esc stops the command
or closes the viewer. Neither the command nor its output enters the model,
shared queue or session transcript. File changes are real. Use the Down arrow
to fill `/bg run` or `/bg pty` instead for persistent or interactive jobs.

In fullscreen mode, the timing, input, and optional statusline remain fixed at
the bottom while mouse wheel or Page Up/Down scroll the output above them.
Click tools directly, or drag to copy. Esc cancels an active drag.
Page Up/Down still scrolls
locally. Submitting input returns to the latest output. Collapsing the tool
panel immediately refills the freed rows. When scrolled back, the first visible
line stays in place if there is enough output below it to fill the viewport.

`/resume`, `--session-name` and `--session` initially display up to four saved turns, then reveal older
pages when scrolling up to the loaded edge. The editor reads earlier prompts
on Up from the same session snapshot, up to 50 entries, instead of scanning
old tool results at startup. A generation-local list of user positions skips
tool rows on Up. Each press scans at most 1 MiB of indexed input records,
except that one oversized record is read whole. If the page contains only
filtered or duplicate entries, the editor keeps the draft and prompts for
another Up to continue. Down returns to the unsent draft. Transcript pages also
stop at a soft 1 MiB source budget; an oversized row or pending tool results
can exceed the budget to reach the next visible entry.
Consecutive saved calls without intervening dialogue share
one collapsed group where they ran, with calls in execution order. In fixed
composer mode current and saved groups expand in place, not beside the input.
Live terminal groups split at user input, not every model step. Step
numbers remain in call details. A late result updates the original call by ID.
Collapsed archive groups hold a range in the original generation, not a copy
of each tool result. Saved answers to questions are rendered eagerly. Other
results are checked against the indexed content hash when expanded. Click a group
or use `/tools saved NUMBER` (groups numbered from newest) to inspect the recorded
arguments and results. New structured `edit` and `write` calls save
a bounded diff; older calls without one cannot reconstruct it. Local Shell
previews compare a bounded set of paths inferred from the command before
and after execution, not a workspace snapshot. Indirect writes can be missed
and concurrent writes can appear. Set `I_NO_SHELL_DIFF=1` to disable discovery.
Click a file in the terminal's end-of-turn Δ list to review its changes.
The list counts individual edits, not the net Git diff. Automatic previews
do not enable rewind recording or send file contents to the model or Share.

Structured reads and delivered search snippets record
file hashes for checked writes. A later snippet cannot silently replace an
earlier baseline. With external reads enabled, absolute paths into the workspace
also protect relative writes. After 512 recent files, a bounded filter remembers
evictions: a possible match requires a fresh read, never an unchecked retry.
The native CLI saves these baselines at turn shutdown for ordinary saved
sessions, under the session writer lock. The adjacent `.read-versions` file
contains hashes and an eviction filter (under 66 KiB), not paths or text.
An unchanged checkpoint is not rewritten. Private and shared turns do not
load or save this file. Older sessions start tracking on their next read.
An abrupt exit can lose observations made since the last checkpoint.
This is not a lock on editors or arbitrary Shell commands.

Local Share attachments wait for the next event rather than repeatedly asking
for an event page. Keyboard input and child output wake the UI directly;
bursts of output share one pending wake. Idle local and attached consoles
check resize and signals once per second, with shorter deadlines for pending
Esc and mouse reports. The active host ticks at 250 ms. Terminals that
report focus suspend background-color queries on focus loss and query
again on return. Local Share sockets block on readiness, with one absolute
deadline per frame (2 seconds, or 17 seconds for a long-wait reply).

On Unix, run `python3 scripts/bench_console.py target/release/i --runs 7 --check`
to compare builds offline in disposable PTYs. It reports median time to first
visible output, input echo, history recall and resident memory after typing for
empty and synthetic long sessions (120 turns, 4,800 tools). Idle CPU and output
bytes are sampled on the first run only; zero CPU may be below the resolution
of `ps`. CI uses loose smoke limits (500 ms empty, 3 s long, 1 s history,
256 MiB long RSS), not timing comparisons across different machines.
Add `--stress --runs 21` for two 50,000-call sessions (500 turns and one
dense turn). The P95 fields use nearest rank. CI checks the median of three
stress samples against 5 s startup, 100 ms history recall and 256 MiB RSS.
Use `--strict --runs 31 --probes 100` on a quiet local machine to enforce
30/50/300 ms median startup limits (both 50k shapes), history P95 under
10 ms, first input P95 and pooled steady input P95 under 16 ms, and
zero idle output with CPU below 0.5%. These are not shared-runner budgets.
Each case pools all 3,100 steady probes. With probes, the PTY also walks up
and back down through the last 50 user inputs (or fewer if unavailable),
checking each echo and the restored draft. The 10 ms local gate covers
both first recall per process and pooled navigation across the ring; CI allows
50 ms for pooled navigation. The report includes the binary's
SHA-256 at launch so results can be attributed after a local upgrade.
For a long-lived PTY, run
`python3 scripts/bench_console.py target/release/i --soak 28800 --interval 60 | tee target/soak.jsonl`.
This keeps a synthetic 50,000-call session open for eight hours, exercises
history recall and restores the draft every minute. Inspect the JSON lines
for RSS trend, idle output and CPU. The final delta compares median RSS of
the first and last eighths; check the intervening samples for spikes too.
For a separate high-load check run `python3 scripts/bench_console_fleet.py target/release/i`.
It tests five simultaneous 100k-call sessions and verifies that a single oversized
500k-call transcript is rejected without changing the input file.

Run `node scripts/check_console_soak.mjs target/soak.jsonl target/release/i` to
match the recorded SHA-256 to the binary (use the installed path to check an
installation). Omit the binary only for historical trend analysis. This verifies one PID,
no gaps over 90 s, clean exit, no idle bytes and CPU below 0.5% per interval.
Review hourly RSS and peak: the check flags a median increase over 1 MiB
across the run or the final five hours. It also flags three or more rises
without a decrease across those five hourly medians. Passing is not proof of no leaks.
This tests console retention, not continuous model execution.

The input and user messages, including restored ones, share a background tinted
from the terminal palette when OSC 11 color replies are available. The console
queries it at startup and on focus return, not on an idle timer. Long messages
are shown as previews, with placeholders for saved images. This does not read image blobs, replay tools, or send model
requests. The separate live output buffer retains up to 4,096 lines or 512 KiB
and replays that buffer into the normal terminal on exit.
New console image submissions retain the positions of their numbered placeholders
on resume. Older checkpoints without positions show an image count instead.
Placement metadata is not sent to model providers, and continuation lines align
with the first line's text rather than the prompt marker.

In `/config` → Appearance, press Enter on Screen mode to cycle Auto,
Fullscreen and Inline. The change applies at the next launch. Auto uses the
alternate screen across interactive terminals, including embedded terminals
and tmux, except Zellij and limited TERM profiles (unknown, cons25, vt100,
vt52). This is a heuristic, not a guarantee of mouse support. Use
`I_FIXED_COMPOSER=0 i` (inline) or `I_FIXED_COMPOSER=1 i` (fullscreen)
for a one-launch override. Pipes and TERM=dumb stay line-based.

Inline mode prints the restored page into native scrollback. Page Up prints
the preceding page if available; use the displayed `/tools saved NUMBER`
to inspect a group. Earlier pages cannot be inserted above existing native
scrollback. The editor docks at the bottom when cursor reports are available.

On macOS, when a terminal pastes a single Apple Universal Clipboard JPEG or
PNG path as a bracketed paste, the local message editor stages the image
instead of sending the temporary path. Confirm the image marker before Enter.
This does not grant tools access outside the workspace. For terminals without
bracketed paste, use Ctrl-V to request an image directly from the clipboard.
Both paths show a temporary “Pasting image…” status before reading or converting
the image. Wait for the image marker before submitting. If the read fails, the
previous draft stays in place. Ordinary text paste does not show this status.

In fixed history mode, drag to highlight and copy displayed text on release.
Release resumes live updates automatically. Esc cancels a drag without
interrupting the task, and focus changes clear a lost mouse release. Click directly
to expand tool calls; the current turn's calls appear above
`[Turn finished]` on success. The live header counts all calls in the turn;
when it says `(last 48)`, only the latest 48 are available in that live panel.
Tool events still update the log and Share while the terminal reports focus
loss, but do not trigger individual repaints. Focus return draws current state.
A compact summary remains in scrollback after
the next task starts. Ctrl+T toggles between terminal selection and mouse
interaction (including caret placement). Scrolling outside the tool list
scrolls the history above it in fixed mode. In inline mode, use Ctrl+T for
native scrollback and Esc to return. Neither scrolling outside the list nor
a delayed terminal cursor report turns off tool clicks.
The native console waits for low disk space to clear before starting a task,
sending another model request, entering a tool batch, or saving a checkpoint.
It checks the workspace and session volumes with a 1–30 second backoff; Esc twice
cancels. The check never replays requests, tools, or a failed write.

Interactive editing requires stdin, stdout and stderr to be terminals and
`TERM` not to be `dumb`. Interactive stdout/stderr are displayed together through
stderr; redirected/piped operation keeps separate streams and line-based stdin.
The optional Markdown renderer can transform stdout even without a TTY; set
`NO_COLOR=1` or `TERM=dumb` to disable Markdown rendering. The standalone core's `Task:` prompt is still system line input,
not this optional editor.

Reader threads use bounded queues. One console loop owns drawing and preserves
the draft across backend messages. UTF-8 is decoded incrementally per stream;
backend terminal control characters are escaped rather than executed. Partial
output is visible as a clipped prefix until a newline/EOF commits it. Very long
unterminated output is broken into bounded lines. Authenticated stderr approval
markers are still handled separately; visual text alone cannot grant approval.

macOS/Linux use the system termios/ioctl APIs; Windows uses console modes and
virtual-terminal input/output (a VT-capable Windows console is required). Saved
modes are restored on normal exits, errors and handled interruption/termination.
SIGKILL, process crashes and `panic=abort` cannot run cleanup; use the terminal's
reset action if an abnormal exit leaves raw mode active. Job-control suspension,
terminal-specific glyph rendering and every terminal's resize/reflow behavior are not promised.

Local validation uses macOS arm64 pseudo-terminals with committed UTF-8 input,
not an automated OS IME candidate-window test. Linux/Windows execution is not
claimed from that result; Linux/macOS PTY checks and Windows builds/tests are
configured in CI. No paid model requests are needed:

```sh
cargo build --workspace --features bundled --locked
python3 scripts/check_console.py
```

The PTY check covers Chinese deletion/cursor positions, insertion, history,
paste without accidental submission, concurrent split UTF-8 output, inert
backend escape sequences, authenticated approval, live mode switching,
not bypassing a pending approval, resize, and terminal-mode
restoration on exit, Ctrl-C, SIGTERM and backend startup failure.
In both fixed and inline modes a local fixture streams batches of ten synthetic
tool calls with a 20 ms pause between batches. The check measures 40 draft
edits, recalls the previous input, and verifies the restored draft survives
completion without an extra submission. The edit P95 includes the PTY reader
and screen parser, not a graphical terminal's paint time.

## Switching to an installed CLI update

On Unix the interactive `i` host checks for an atomic replacement of its own
executable even while a turn is running. After the update notice, press
**Ctrl+G** once with an empty draft. Press it again to cancel a scheduled
switch. The old host completes the current turn and drains queued messages
in order. Close background terminals and stop Share before switching.
Drafts, pending approvals and attached work are not forcibly discarded.
Failure, interruption or another replacement invalidates the scheduled switch.

The console reopens the current session without replaying `--task`. For
continuous goals, only an approved next turn can cross the switch. The new
process checks the goal revision, budget and final session checkpoint before
reconstructing that turn. It never restarts an individual tool or request.
After a forced kill, reopen with `i resume ID`; inspect `/recover` before
continuing unfinished work. There is no background restart service. The
Dashboard URL and in-memory samples do not survive the process switch.
This does not download updates. Older running versions without the watcher
must be restarted manually once.
