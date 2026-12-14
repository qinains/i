# Console editing and task controls

The optional `i --runtime console` frontend (also used by `scripts/start.sh`)
owns terminal input and redraws the input area after background output.

## Session goals and local background commands

`/goal TEXT` saves one objective per workspace session and starts a normal
agent turn. Inspect with `/goal`. Esc twice or `/goal pause` interrupts the turn;
`/goal resume` explicitly starts another turn with the saved objective and
current session history, including after a restart. A new goal creates its
session checkpoint before the first request. Even if interrupted before
the first answer, select it in `/resume` and use `/goal resume` to continue.
Selecting it alone sends no request. No process is reattached.
An answer does not prove completion: use `/goal done` to confirm or
`/goal clear` to clear the objective (not prior chat). Ordinary turns do not
silently restart the goal. The same approval and per-task limits apply.

To turn an ordinary task into a goal in the local console or standalone
browser, enter `/goal current` or a direct request such as
`帮我转成/goal处理` or `把当前任务升级为 /goal`. During an ordinary turn this
saves the objective without restarting the task or interrupting a tool.
If another model request is needed, the worker appends the goal once, after
the current tool batch. If the run ends first, the goal stays saved for
explicit resume. Promotion alone never adds a request to a running task.

When idle (including after reopening a session), promotion uses the latest
eligible local task in the same conversation. If it was a question such as
`还有哪些需要改进？` and the answer includes a proposal, the objective is to
check, implement and validate that proposal under the original constraints.
This is a local heuristic, not authorization of assistant-written commands.
The discussion stays in history; assistant replies and image bytes are not
copied into the objective. For a particular recommendation, name it explicitly:
`帮我转成/goal处理：修复登录超时`.

Recognition is local, single-line and requires the literal `/goal`. It
does not interpret a bare agreement, a quoted example or a question as
an instruction. It cannot override an open goal or parse commands inside
an objective. Resolve pending work first. If the latest task is private,
shared, lacks usable text or has unknown provenance in an older native
session, specify `/goal TEXT` instead; no older task is selected automatically.
Promotion is single-turn by default. An explicit completion clause, e.g.
`帮我转成/goal处理，直到完成`, opts into at most four turns.

`/goal status` shows the objective, progress and latest stop reason when
available. `/goal edit TEXT` updates an open, unchecked goal without starting
work. This resets automatic continuation and previous progress, not the
native budget. Committed local steering during a native goal is retained in
order on pause or resume (16 constraints, 4096 bytes total). The host checks
up to 512 recent messages for the matching attempt. Unsent drafts and remote
steering are not promoted to local constraints. Shared follow-ups take
precedence over automatic continuation. See [Share controls](local-session-share.md)
for host confirmation of remote edit and resume proposals.

`/goal auto N TEXT` opts into 1–12 turns including the first. N counts
turns, not provider requests. An explicit `/goal resume` starts a fresh
allowance of N turns for an auto goal. Only a successful turn with a matching
saved prompt, nonempty tool output (excluding errors, interrupted output
and unsuccessful shell status lines), and a new final
`GOAL_PROGRESS: evidence` line can continue. This is a progress heuristic,
not independent proof of tool success. Saved call arguments, visible results
and edit diffs are hashed, ignoring call IDs, archive headers and shell duration.
Repeating a subset of previous observations, even with a new explanation,
does not advance. Neither do empty edits or status checks. Explicit resume
starts a new observation set. An `ask_user` call, explicit `report_blocker` call,
missing or conflicting markers, changed prompt, failed checkpoint, queued
work or exhausted allowance stops automatic
continuation. `GOAL_VERIFIED: evidence` ends the run for human review, never
marks it done. No automatic dispatch on startup or session selection.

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
`/goal budget 12 150000 0.75 auto 4 inspect the failing test` or
`/goal budget 6 - - verify checks.json finish the parser`. Requests are
mandatory; `-` disables either of the other limits. See `/goal` for totals.
An explicit resume renews the auto turn allowance but **not** these limits.
Clear and start a new goal only after reviewing the previous run.

The worker reserves one logical provider request before dispatch (including
summaries; transport retries are not additional logical requests). A crash
doesn't refund it. Token and USD thresholds stop the **next** request: the
last response can overshoot. Tokens include full input, including cached
tokens, plus output. USD uses configured reference rates and cache accounting,
not the account bill. A USD cap requires rates. Missing required usage or
an unsettled request blocks further spending under a token or USD cap.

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
checks, approvals and optional repair attempts, not an automatic turn loop.
Example: `{"checks":[{"kind":"file_contains","path":"result.txt","text":"expected"}]}`.
The runner receives a private copy. If the file changes, resume refuses the
new bytes. Review before clearing and creating a new goal. Each explicit
resume starts a fresh attempt. Only the most recent matching host pass
allows `/goal done`; a model claim or a previous attempt is not enough.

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
title in the sidebar or tab, the title also shows a spinner while running and
`!` alternating with a dot when waiting for a choice or approval; the terminal's
underlying attention status stays blocked until the user responds. Titles stay
static during network backoff and in VS Code, Windows, and WSL. Set
`I_NO_TITLE_ANIMATION=1` to opt out. Completion is acknowledged when the
terminal reports focus or the user types; badge appearance depends on the terminal.
Shell commands have no deadline by default; use
`i start --timeout 900` to opt into a 15-minute per-command deadline.
While a task is running, plain text or `/steer TEXT` queues a user message.
The current tool can finish, but pending steering skips the rest of its tool
batch before the next dispatch. The next model request receives completed tool
results, explicit skip results, and then the queued user messages in order.
`/queue TEXT` instead starts a separate follow-up after the current task.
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
  tool batch, not as output arrives. Keep the adjacent `.outputs` directory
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
- `i host NAME wait` waits for the current background turn to finish, or returns
  `idle` immediately. It uses local event notifications, not model requests.
  Share remembers unconfirmed submissions in this tab's session storage when
  available. Reloading checks receipts by ID; it never resubmits a draft.
- `/context show` lists the saved context projection, recent user message indexes,
  and how much text or image material is omitted. `/context undo` restores the
  previous projection once, only when it fits the configured model budget. It
  does not contact the model, replay work, or change files.
- `/fork [USER_MESSAGE_INDEX]` starts a distinct session without changing the
  source. An index is zero-based and exclusive: the identified user input and
  later messages are not copied. Only referenced archived evidence follows the
  branch; approvals and queued work never do. Both sessions share the same files.
- `/rewind list` lists recent structured text writes/edits. Preview with
  `/rewind ID` and explicitly apply with `/rewind apply ID`. The preview and
  apply check the current file against the recorded hash. Only small UTF-8
  files are covered; Shell commands, plugin effects, and folders are not rewound.
  The session can now retain previous file text; check it before sharing backups.
- Repeated session images are written once per session. Keep the adjacent
  `.blobs` directory and active journal with the checkpoint, or use the session
  backup command to create a portable copy. Old inline checkpoints still load.
- Enter submits. A terminal supporting **bracketed paste** inserts pasted newlines
  without submitting them. Multiline text or at least 1000 Unicode scalar values
  folds to `[Pasted Content #N ... chars]`; the actual task retains the full text,
  including line breaks and tabs. Unfolded tabs appear as `\t` in the editable row.
  Other pasted control characters are removed.
- In the main console, a leading `/` opens the supported-command menu with descriptions. Prefix typing filters; Up/Down selects; Tab or Enter only fills a candidate. Press Enter again with the menu closed to execute, or Escape while idle to dismiss it. Enter on `/approval` shows the current mode; choose `ask` or `auto` to change it. Pending approval commands appear only when there is a pending request. Slash characters inside prose do not open the menu.
- `/help` and the menu use the same platform-filtered `clients/web/app/commands.json` catalog as the browser. Unknown commands, multiline slash commands and invalid arguments on argumentless commands never become model tasks or steering instructions. The old raw `i` readline fallback retains Tab prefix completion, not the full popup; its help no longer advertises placeholder setup/language/session operations or a fake resume action.
- Ctrl-D on an empty draft closes input (the current task can finish); with a
  nonempty draft it deletes at the cursor. Ctrl-C aborts the current task/console.
- The interactive draft is limited to 64 KiB. Oversized pastes are rejected as a
  whole, not truncated or executed as separate commands. OS process-argument
  limits can impose a smaller submission limit, particularly on Windows.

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

`/model` and `/model list` open the same picker when the current connection
offers a model catalog. `/login` picks an enabled provider, then a model after
sign-in. Use Up/Down and Enter, type a listed number or model ID, or press Esc
to cancel. Listing models does not send an inference request.

Use `/model capabilities` or `/model history` for local evidence, and
`/model check` to refresh metadata without inference. On the official DeepSeek
Chat API, `/model test` runs up to four paid synthetic requests. Automatic
testing is off unless enabled with `/model test auto on`; turn it off with
`/model test auto off`. See [model capabilities](model-capabilities.md).

`/resume`, `/memory`, and `/tools` use the same keyboard controls.
`/tools NUMBER` still jumps directly to a recent call's details; choosing a call
never reruns it. Archived output remains under `/outputs`.

When the agent invokes `ask_user`, the task pauses for a reply. It can ask
an open question or offer 2–6 choices. Use Up/Down and Enter, a letter or
number, or combine a choice and details (`B: only in staging`). Type a custom
answer directly; `/answer TEXT` forces literal text even for `B` or a slash
command. In Web, type details before clicking an option, or submit the text
alone. In the Web reply field use Up/Down to focus an option, then a letter
or number to move to another option and Enter to confirm. Switching tabs
keeps your unsent reply in memory for that question. Esc twice in the terminal
or Web question panel stops the task. This is separate from permission prompts, and
numbered lists in ordinary assistant text are not treated as questions.
Restored conversations show saved replies alongside their questions. A question
interrupted before its answer was saved is shown as history, not an active
prompt. Reply with a new message; the old tool call is never retried.

## Sessions and status line

`/new` starts a fresh session without deleting the old one or calling a model.
`/resume` lists saved sessions for the current workspace, newest first. Use Up/Down and
Enter or type the number; Esc cancels. `/resume NAME` also accepts the original session ID.
Generated sessions take their title from the first user's task; use `/rename TITLE`
to change the display title without changing its ID or history.
Interactive terminals also receive the manually chosen title (OSC 0), including
on resume. Unnamed sessions use `i` instead of exposing the first task in the
window title. The terminal or editor may override the title.
Each new console gets a separate session unless started with `i start --session-name NAME`.
See [recovery limits](network.md#resume-an-existing-session).

The timing row sits immediately above the input, after any running status. It
keeps the previous turn's time when idle. The row below the input is ordered and
configurable; when space runs out, later fields are omitted.

```text
/statusline
/statusline top session turn tool
/statusline bottom project model cache context requests cost
/statusline bottom off
/statusline reset
```

The choices are saved in `~/.i/config/statusline.json` (or `I_CONFIG_DIR`) and
applied immediately. Use `/statusline reload` after editing that file. Pass
`default` or `off` for one row to restore its fields or hide it. `project`
shows the workspace directory name.
The ChatGPT connection plugin fills a `Cache` metric slot with cached input
tokens divided by total input tokens,
weighted across responses that report both counts. A coverage label such as `(1/2)`
means only one of two responses reported usable counts. `n/a` means the provider
did not report enough information; it is not zero. `Stats --` means a
connection plugin has not sent any slot data yet.
The display updates when responses arrive and resets for a new task or session.
Launch with `i start --no-statusline` to hide the bottom row for one launch. Other frontends can call the
same renderer over the standard JSON worker protocol (`i --runtime statusline`):
pass a `data` object with optional `model`, `effort`, `session` and `approval`
strings and an optional `slots` array with `label`, `bps` (basis points or null),
`paired` and `responses`. The reply contains `data.output`.
Connection workers supply up to four `status_slots` in a successful completion
envelope. Each has an `id`, `label`, and optional `numerator`/`denominator` counts.
The host accumulates paired counts per task and renders them without branching
on the provider's identity.

## Output, fallback and cleanup

Live and resumed assistant replies use the same Markdown styling. Terminal
selection copies displayed characters. Use `/copy` for the latest saved
assistant Markdown, `/copy 2` for the previous reply, or `/raw 2` to select
part of its source. Clipboard writing uses pbcopy, PowerShell, wl-copy or
xclip. Web and Share copy buttons use message text, not formatted HTML.

Typing or completing a command such as `/share` shows the command itself and
its subcommands immediately, without appending a space.
Use Up/Down and Tab to fill a choice. Enter on the unchanged `/share` still
creates a control link. Multi-word options like `/model effort me` also complete.

Type `@` at a word boundary to browse the current workspace one directory at
a time. Tab or Enter inserts a path, not file contents. Hidden names require
a leading dot. At the start of a line, `!command` offers local `/bg run` or
`/bg pty`. The first Enter fills the command; review it before pressing Enter
again to run an unsandboxed command. Esc dismisses suggestions.

In Zed's terminal, the timing, input, and optional statusline remain fixed at
the bottom while mouse wheel or Page Up/Down scroll the output above them.
Drag to select and copy using the terminal by default. Esc enables mouse
interaction until the next keystroke. Page Up/Down still scrolls
locally. Submitting input returns to the latest output. Collapsing the tool
panel immediately refills the freed rows. When scrolled back, the first visible
line stays in place if there is enough output below it to fill the viewport.

`/resume` initially displays the latest four saved turns, then reveals older
pages when scrolling up to the loaded edge. Consecutive saved tool calls share
one collapsed group where they ran, with calls in execution order. In fixed
composer mode current and saved groups expand in place, not beside the input.
Click a group
or use `/tools saved NUMBER` (groups numbered from newest) to inspect the recorded
arguments and results. New structured `edit` and `write` calls save
a bounded diff; older calls without one cannot reconstruct it. Shell calls do
not snapshot the workspace or produce structured diffs.

Local Share attachments wait for the next event rather than repeatedly asking
for an event page. Keyboard input and child output wake the UI directly;
bursts of output share one pending wake. Idle local and attached consoles
check resize and signals once per second, with shorter deadlines for pending
Esc and mouse reports. The active host ticks at 250 ms. Terminals that
report focus suspend background-color queries on focus loss and query
again on return. Local Share sockets block on readiness, with one absolute
deadline per frame (2 seconds, or 17 seconds for a long-wait reply).

The input and user messages, including restored ones, share a background tinted
from the terminal palette when OSC 11 color replies are available. Long messages
are shown as previews, with placeholders for saved images. This does not read image blobs, replay tools, or send model
requests. The separate live output buffer retains up to 4,096 lines or 512 KiB
and replays that buffer into the normal terminal on exit.
New console image submissions retain the positions of their numbered placeholders
on resume. Older checkpoints without positions show an image count instead.
Placement metadata is not sent to model providers, and continuation lines align
with the first line's text rather than the prompt marker.

Use `I_FIXED_COMPOSER=0 i` in Zed to keep native terminal scrollback, or
`I_FIXED_COMPOSER=1 i` to opt in on another terminal. Otherwise the input
stays at the bottom of the live screen, and terminals without cursor reports
fall back to inline input.

After Esc, the current turn's tool calls are clickable and appear above
`[task finished]` on success. A compact summary remains in scrollback after
the next task starts. Ctrl+T toggles between terminal selection and mouse
interaction (including caret placement). Scrolling outside the tool list
scrolls the history above it in fixed mode, or hands the wheel back to the
terminal in normal mode.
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
