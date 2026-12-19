# Working context: behavior and verification

Reference: FreeHand 3a712af, `src/freehand/runtime/agent.py` (edit
accounting, API errors and rollback), `providers.py` (message formats)
and `compaction.py`. See [console](console.md) for the file and tool APIs.

All turns enter `i_agent` via `apps/i/src/application/native.rs` or
`clients/web/src/runtime/turn.rs`. Loading a working view is not a request
to run its tool calls. The execution log, not the view, owns recovery.

| Entry | Working view | Offline regression |
|---|---|---|
| Saved CLI, console and resume | Session file sidecar, accepted view plus the new tail | `freehand_working_file_keeps_tool_tail_and_does_not_replace_archive`, `console_accepts_steering_during_tools_and_queues_followups` |
| Unsaved CLI and sandboxed Share | Indexed virtual edits for the turn; no owner's file path | `freehand_virtual_edit_works_without_a_session_file_and_never_replays_calls` |
| Web agent | Virtual edits; checkpoint accepted state in IndexedDB | `lean-harness.spec.mjs`, `working-history.spec.mjs` |
| Child CLI process | Same native entry, subject to its own session and permissions; no separate child context engine | Native tests above, not a separate delegation test |
| Native private and personal-memory turns | No editable file or virtual editor | `private_turn_reads_saved_context_but_keeps_input_reply_and_tools_out_of_the_session` |

The shared contract is rollback of **unaccepted edits**, retaining new
results and notifying the model. Test with `cargo test --features bundled,packaging --test agent freehand_`
and the browser suite's “virtual working history” cases. These use local
fixtures. Check the actual requests (original, edited, restored), not
just the final reply. A local rejection needs no network round trip.
An explicit history rejection permits one changed request when retry
policy and budget allow it. No rollback based solely on a network failure,
partial output, authentication, effort or tool-schema errors. This is
deliberately narrower than FreeHand's blanket HTTP 400 rollback.
Provider errors are described without injecting raw response bodies.
The direct HTTP, worker IPC and browser paths all produce the same
typed diagnostic. The worker also sends the old category for older hosts.
The `worker_round_trip_retains_only_safe_structural_details` test checks
what actually crosses IPC. The CLI and browser edit fixtures check the
next model request, including absence of a private sentinel.

An over-budget request is distinct from invalid history: on an explicit
provider overflow with a pending edit the host attempts a bounded summary
before rollback. The summary and local fallback use the edited prefix,
not removed evidence. The hard local fit check still rejects an oversized
edit without spending a request. Explicit refusals discard mixed tool
responses before execution; see `freehand_refusal_discards_mixed_tool_response`
and the browser refusal fixture.

For long turns the shared planner can split at a completed tool batch.
Older turns and the first part of the current task are summarized
independently, retaining the current request and the recent tail. This
needs budget for both analysis requests and continuation. A partial plan
is not committed. Virtual edits and overlapping earlier summaries can
prevent a split. See `split_summary` and the browser split-summary fixture.

`i_context_budget::rejection::Recovery` decides whether to stop, compact,
compact a pending edit before rollback, or repair. The native and browser
hosts implement the actual IO and check their own retry budgets. A virtual
edit accepts native message rows but stores references and assistant notes,
not arbitrary filesystem data. Unlike unrestricted file editing it cannot
create a user or change an executed tool result. Use references for opaque
provider fields. Browser file disclosure is tested via the real WASM
request body, including a session switch. Share uses the native host,
not the browser agent, even when controlled from a browser.

Unlike a long-lived FreeHand agent, the terminal launcher starts a fresh
native process per task (`clients/terminal/src/console/process.rs`).
That process opens the session under its writer lock, so the next task
reads accepted state from disk. Focused, idle consoles check snapshot and
journal stamps every two seconds and refresh the transcript after writer
release. Browser tabs use a per-turn Web Lock to distinguish live tasks
from abandoned journals. BroadcastChannel sends only the id and revision;
clean peers re-read IndexedDB, never executing a received message. Dirty
peers retain drafts and revision conflicts fail closed. Without those APIs
there is no live synchronization guarantee; use one tab. Neither platform
merges writers. IndexedDB is not a mirror of the native filesystem.

On focus, tabs compare stored revisions and retry skipped notifications
after local edits settle. Inactive paged sessions update metadata only.
A tab that opens during another tab's turn waits on the Web Lock, then
reads the latest checkpoint. An abandoned run becomes interrupted, not
restarted. A changed connection or approval mode requires explicit reload.
Native publication checks the observed digest again after staging the
replacement. Editors outside the session lock can still race the final
rename; this is not a filesystem compare-and-swap.

If only one request remains and input already exceeds the window, the
host can use bounded local excerpts instead of consuming the last slot
on a summary. Truncated summaries are discarded. The replacement must
fit and reduce the input estimate. This cannot fix a current request
that by itself exceeds the window. Cancellation, disabled compaction and
private context are not invitations to fall back.

For crash and I/O checks run the native `transcript` unit tests,
`cargo test --features bundled,packaging --bin i measure_sealed_working_resume -- --ignored --nocapture`
and `cargo test -p i-session --lib state::snapshot -- --nocapture`.
The resume test measures warm opens with a small accepted view, not
arbitrary cold history reads. The snapshot test measures bytes written
by the application, not SSD writes. Browser checkpoints still serialize
resident state; a lookup may read the entire detached evidence group.
The costs are not constant for all operations or filesystems.

On a successful copy-on-write clone, the native snapshot updater
compares 64 KiB blocks and rewrites only the changed span of each
block plus the new tail. The sparse-edit regression changes three
separate bytes and appends 64 bytes in each of 32 updates to a 1 MiB
fixture (2,144 bytes of application writes after initialization).
Without cloning, large accepted checkpoints switch to immutable SHA-256
pages (64 KiB) and an atomically replaced index. The first conversion is
a full write. Subsequent saves reuse identical pages, including repeated
chunks; insertions that shift boundaries can still change many pages.
The editable transcript stays ordinary JSON and still needs a full atomic
replacement without cloning. Run the native `no_clone_sparse_edits_and_recovery`
test to exercise the page format even on clone-capable filesystems.

Browser tool discovery appends deferred file definitions after the
existing tool prefix. Check `lean-harness.spec.mjs` for prefix stability
and reset on a new session. A stable prefix is not a cache guarantee.
Use `node scripts/test_dashboard_filter.mjs` to check the distinction
between reported input changes, local prefix observations and cache
reads. The terminal groups consecutive calls across steps, splitting
at user input. The archive uses visible dialogue, not replayed events.
During a turn, interim prose remains visible. Completed work can fold progress
into the next call without hiding questions or user boundaries. History page
limits, live selections and explicit disclosure choices take priority over grouping.
Pending structured edits show proposed replacements marked [preview]. Only
successful edit/write results provide the actual file diff with line numbers.
Counts refer to retained preview hunks, not a Git diff of arbitrary shell work.
