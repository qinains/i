# Share: one executor, multiple clients

In a writable browser session or the standalone web app, the camera button
opens a live preview on the **current device** (HTTPS or localhost, camera
permission required). No microphone is requested. Choose a snapshot or a
2x2 sheet of the latest four samples (one per second, in reading order).
Only that image is attached to the draft; review it before sending. Closing
the preview, hiding the tab or taking a picture stops capture. There is no
remote camera control, continuous model submission or video over signaling.

Attached local clients and control clients (browser or CLI) can
inspect a saved checkpoint with `/goal status` and `/context show`.
These queries do not submit a task or claim the approval lease. The host
checks access before and after the read. Private turns, view and write
links cannot inspect this metadata. Goal state includes open/done,
running/blocked, progress count, whether checks are configured, auto turn
and budget totals, **not** the objective, evidence, blocker text, goal
revision digest or plan. Context statistics count saved messages, summary cut
and folded records, not tokens. No message bodies or summaries are returned
by these queries. Counts refer to the committed checkpoint, not a pending
model request. Start, clear, context undo and grant changes remain host actions;
unsupported commands aren't submitted as chat by these clients.

Use `/goal` first. Where available, it offers one of these actions for
the inspected checkpoint (single use, two-minute expiry):

- `/goal pause` interrupts only the inspected active goal turn.
- `/goal edit TEXT` (one line, up to 1024 UTF-8 bytes) or `/goal resume`
  proposes a change to an **idle foreground** host. The request itself cannot
  run the model or alter the saved objective. Read the entire quoted proposal
  on the host: `/goal accept ID` authorizes that operation **as a local action**
  under local permissions, not as a restricted remote task. Use `/goal reject ID`
  to discard it. Only the host console can decide; unattended hosts do not
  accept proposals.

Up to eight proposals are held in memory in arrival order, separate from
the durable task queue. Each expires after two minutes. Rejecting one reveals
the next. Accepting one invalidates competing proposals. Changes to the goal
are checked again at acceptance. Starting another turn, changing foreground
sharing or restarting the host clears the pending requests. Delivery is not
automatically retried; check the host if the result is unknown.

Unix hosts can explicitly expose **one** local background job
to control browsers. After starting a control bridge, use
`/bg share 1 read` for the last 16 KiB, or `/bg share 1 input` for a running
PTY. Input can execute commands as the host user, without another prompt.
Only grant it for a trusted job and trusted controllers. Use `/bg share off`
to revoke; changing foreground bridges clears the grant. It is not persisted.
The Terminal panel refreshes while open and visible. When the job and hash
of the masked output match, the bridge returns only metadata, not another
copy of the log. It still checks the live grant on every refresh. Each input ticket
is consumed once, not replayed after disconnect. A queued line cannot be
recalled. Terminal output masking is best effort. View and write links
and private turns cannot use this channel.

For a detached owner, use `i host demo bg pty 'your command'` after starting
the host. This runs an **unsandboxed local command**, not a model task.
Use `i host demo bg list`, `i host demo bg tail 1`, `i host demo bg send 1 hello`,
or `i host demo bg stop 1` from separate CLI processes. Local attached clients
can also use `/bg`. A running job prevents idle host expiry. Explicit host
shutdown stops tracked jobs; a host crash does not relaunch them.
Only the local owner can manage jobs. A detached grant (`i host demo bg share 1 input`
or `read`) applies to all control browsers, including subsequent bridges
until `i host demo bg share off` or host exit. Closing a tab is not revocation.

Use a bundled Unix build. In a workspace, run `i host demo` to start an independent
background console. Check it with `i host demo status`, attach with
`i start --session-name demo` or `/resume demo` (once saved), detach with
`/leave` and stop after the current turn with `i host demo stop`. An idle
background host exits after five minutes without clients or a bridge. It is
not an OS service: there is no automatic restart or boot registration.
Unattended approval prompts are denied. A normal interactive console can
also own the session; closing that console stops its local endpoint.
On orderly shutdown, a caught-up local terminal waiting for events receives
an explicit host-closed acknowledgement and detaches normally. A socket
failure without that acknowledgement is a disconnect, not proof of a clean
shutdown. Check session history before resending input.

The console holds an exclusive temporary file lock for each launched turn.
The bundled runner checks it alongside normal cancellation, including every
250 ms while awaiting a model response. If the host is killed, the OS releases
the lock. The runner then cancels its local wait rather than continuing
unattended. Detaching a guest does not release this lock. This cannot undo a
remote request or guarantee that a tool already in progress has stopped.
Inspect `/recover` before deciding whether to submit anything again.

Local clients use private Unix sockets under the same OS account. Plain
text during a run steers at a safe boundary, `/queue TEXT` submits a follow-up.
The host owns tool permissions. It journals submissions before acknowledging
them. If a local console loses the acknowledgement, it looks up the original
ID rather than submitting again. An unresolved lookup restores the draft;
check the host before resending as it may already be running.

The console claims pending steering for the active turn in FIFO order,
appends the batch to the runner inbox in one atomic replacement, then records
the applied receipts together. Each input remains a separate user message.
Reads and saves without changes do not rewrite the inbox. Share reserves checkpoint space for terminal receipt status and completion
keys before accepting new submissions. After an interrupted append, only
a lease holder may repair the tail. Claimed work is not replayed.
The inbox and
journal are separate files, not a single transaction.

At 128 entries the host compacts completed and interrupted submissions,
retaining up to 1024 recent IDs, input digests and receipts for deduplication.
Within that window an authorized exact retry returns the existing receipt
without waking the console, even if the original model is no longer listed.
Changing text, model or attachment under the same ID is rejected. New IDs
are subject to the current host's permissions and model list.
If all 128 entries are active, new submissions are refused. Claimed work,
stale steering and pending background inputs are not automatically replayed
on restart. The Unix console also interrupts queued follow-ups on rebind:
the new owner may have different permissions.

### Storage and upgrades

The private Share directory contains `submissions.json`. Despite the historical
filename this is now a versioned journal, **not** the session transcript.
Only the `i-share-v1` checkpoint and incremental records are supported.
An unsupported file stops startup; it is never converted or overwritten.
Use a new session, or stop the host and archive the old queue separately
after checking for unresolved work. A fresh queue has no previous deduplication
receipts. Do not resubmit work without checking its outcome.

An ordinary claim, delivery change or turn counter update appends only the
changed fields. The host syncs the record before acknowledging it. Entries
share immutable input buffers in memory. Retirement of old entries, 256
accumulated changes or the 8 MiB write threshold triggers a fresh checkpoint
on the next applicable write. A checkpoint that cannot fit is rejected.
The reader checks the SHA-256 chain and record order. Only an unterminated
tail after a valid checkpoint is discarded. A corrupt complete record stops
opening the queue; an uncertain append prevents further commits until reopen.
Checksums detect damage, not hostile rewriting or loss of a whole suffix.

### Interaction contract

Both CLI attachments and the Web bridge observe the same ordered events:
start, user text, output bytes/end, tool, question, receipt, notice and finish.
The bridge decodes output and sends structured completion status and receipts
alongside human-readable notices. Local IPC v3 requires an explicit access
scope and a tagged interaction (`kind`). Each ordinary guest submission must
carry its own UUID. Reconnecting guests query pending IDs rather than replaying
them. A history page is not a live action.

Web history uses the same newest-first dialogue traversal as terminal resume,
without building the terminal editor history or grouping every saved tool.
On first access the host validates the full checkpoint and journal, then
formats only the requested pages. Each client owns its opaque `before` token;
the host pins up to three read-only versions for ten minutes of inactivity.
It indexes source byte ranges with fingerprints, not parsed message trees or
temporary cache files. Snapshot and journal are scanned separately (64 MiB
each, up to 1,000,000 indexed messages); a page seeks and verifies its spans.
Old tokens return `history_expired`, never an offset into another conversation.
The writer stores one UUID per appended message range (new seed on suffix
replacement); entry ordinal and event kind distinguish tool calls and results.
This metadata never enters model messages. The browser uses provisional live
events until the committed history is available. After a successful turn or
stream gap the browser follows snapshot cursors for its last saved
message ID and replaces only the live suffix. Without overlap it rebuilds
from those pages. A late initial history page is inserted before live events.
If the connection drops during catch-up, the browser keeps the displayed
anchor but discards the pending pages and restarts at the newest checkpoint.
Live pages split near 32 events or 128 Ki characters
between tool batches. Two of eight local connection slots are reserved
against long polls. The index is never used for execution or crash recovery.

The first original image read verifies the full blob and records digests of
192 KiB chunks. Later reads seek and verify individual chunks. Image I/O and
thumbnail decoding run outside the history lock. Serve the full Share asset
set listed in `plugins/share/viewer.json`, including transport and replay.
The viewer revalidates static files by content ETag. This does not cache
conversation data. Image reads are coalesced by hash and resolution in a
page-local LRU (32 blobs, 8 MiB total), cleared when the guest resets.

Each page contains up to 32 events with a 128 KiB target. A call and result
stay together even if the pair alone exceeds the byte target. Entries are
oldest first within the page. Send `next` as `before`, or stop at null.
The browser virtualizes saved pages and completed operator turns.

Private turns publish neither start nor finish. Ordinary task output and
questions are shared; do not put secrets in them.

The status snapshot includes the event cursor, visible active turn and pending
question under one lock. Clients render subsequent question events directly;
on a stream gap they fetch a fresh snapshot. Each event is stored once.
Authorized observers share its immutable payload until transport encoding.
Restricted readers get only a tool name or no event, and the cursor advances
even over hidden results.

`i host NAME wait` waits for the public turn active when the command starts.
It does not fetch output pages, so a verbose tool cannot evict the completion
it is waiting for. The host retains the last 128 public exit statuses in memory,
not across restarts. An unavailable turn is an error, never a successful exit.

The authenticated local owner can narrow each bridge request to the link
mode. The bridge sets this restriction, not the peer. The host strips tool
arguments and results for view links before sending the event page,
while still advancing its cursor. Write also permits history, tools, images, model selection, submission and interruption, but no approvals. Control adds approvals
with an explicit control invitation, but only the local owner may stop the host itself.
Update the host, bridge and clients together; no protocol downgrade is offered.

### Recovery of a missing completion receipt

For a non-private shared follow-up, the host commits the turn number,
applied receipt and a fresh completion key in one journal record before
passing the key to the task runner. The runner can
record that key alongside the session meter after a successful run and clean
shutdown. This is separate from the client-generated submission ID.
Non-private local turns also get a key so steering can be reconciled.
Each steering claim stores the turn key before inbox delivery. Its inbox
marker is derived from that key and the submission ID. Recovery needs both
the completed key and the marker on a saved user message, even if the host
stopped before recording the applied receipt. Text alone never suffices.

If the host exits before publishing the final receipt, the next console bind
can reconcile an applied follow-up against the last committed key in that
session. Only an exact match yields completed status 0. Missing or unreadable
state, absent or unmatched keys and unresolved steering
remain interrupted. No recovery path here dispatches a model or tool again.
This narrows the acknowledgement gap; it does not guarantee exactly-once
execution of external side effects. Normal live receipts still use child exit status.

## Decisions

A detached host can pause at a built-in `ask_user` call. Attached terminals
and `i join` clients can reply with `/answer B: details` or `/answer TEXT`.
The shared browser has a separate answer panel; the normal message box
still queues follow-ups. A newly connected client gets the current question,
not the history. View links can see a question but cannot answer it.
Only the first valid answer for the current question ID wins. An unanswered
question stays pending while clients reconnect. Stopping the host closes the
question; restarting does not rerun it. An interactive owner answers locally.

Answers are model inputs, not approvals. The host still denies unattended
approval prompts. Never put secrets in a question or reply.

## Optional network plugin (Node 22+ host, Rust relay)

From the repository root:

```sh
npm ci --prefix plugins/share --ignore-scripts
cargo build --release --locked --manifest-path plugins/share/relay/Cargo.toml --target-dir plugins/share/relay/target
export I_SHARE_PLUGIN="$PWD/plugins/share/main.mjs"
(cd plugins/share && exec relay/target/release/i-share-relay)
```

The relay serves the viewer and WebSocket signaling on 127.0.0.1:7466
(PORT overrides it). For other devices, put this behind a trusted HTTPS
reverse proxy at `/s/` on a
trusted site, forwarding WebSocket upgrades under `/r/` and allowing long connections.
Update saved viewer URLs to `/s/` and regenerate old invitations.
The CLI command remains `/share`.
Preserve the `mqtt` WebSocket subprotocol on `/r/mqtt`. This is independent
of the optional model HTTP proxy in `server/relay.mjs`.
All applications on the same origin share a browser trust boundary.
Set access and rate
limits on the proxy. The default loopback URL is only for local testing.
In a separate shell export the same absolute I_SHARE_PLUGIN path (or
install the plugin directory under the app config directory as share/)
and set I_SHARE_URL to that origin before starting i. Example:

```sh
export I_SHARE_URL=https://i.lninl.com/s/
# Optional for NAT discovery: export I_SHARE_STUN=stun:stun.example.org:3478
i host demo
i share demo view
```

### Share presence and RTC negotiation

The i Share relay has its own MQTT 3.1.1 signaling endpoint. There is no
global account directory in Share. The isolation unit is an invitation room
owned by the local host, not a model account, a display name or a Relay
account. Local Unix sockets, the device roster, the project picker, the
host approval gate and read/write/control permissions are unchanged.

* `/r/<room>/host` and `/r/<room>/guest` still establish membership,
  pair devices, and control lifetime. On the guest path, the host must
  accept the device and verify a fresh encrypted challenge response before
  enabling its signaling grant. The public relay never determines tool
  permissions. The guest sees only the host via its own ephemeral peer ID;
  hosts see approved, online peers in that room only (at most eight).
* The relay advertises support in `ready`. A live control socket requests a
  20-second, one-use CONNECT password, bound to that socket and Origin.
  Only its hash is held on the server. The browser and Node clients use
  `wss://<share-origin>/r/mqtt` (plain WS only for local development).
  No broker account, cookie, invitation key, project name or model token is
  sent in the topic or URL. Do not log frames. The private endpoint accepts
  only clean sessions, one exact subscription and non-retained QoS 0:
  `i-share/v1/<random-room-scope>/<random-client-id>/{up,down}`.
  Room replacement and reconnect rotate the scope and client ID respectively.
* PINGREQ every 20 seconds, 60-second presence lease, explicit disconnect
  or data socket close removes membership immediately. Loss of the MQTT
  connection alone preserves a usable terminal. Clients retry with jittered
  exponential backoff (30 s cap), request a fresh grant and resync the
  current online set. Neither broker nor client queues offline submissions.
* Only presence, resync and encrypted offer/answer/ICE frames enter the
  side channel. The paired key authenticates an independent RTC sequence
  and direction. A missing acknowledgement after 800 ms sends the same
  sealed RTC frame over the original WebSocket; duplicates are ignored.
  A missing MQTT route during setup uses the legacy encrypted negotiation.
  Commands, terminal output, history, approvals, attachments and model
  credentials never use MQTT. Data remains on the encrypted DataChannel or
  the existing encrypted WebSocket fallback. Network details distinguish
  signaling from the active data route.

No MQTT port outside the existing HTTPS origin is needed. Use an isolated
Share release and the existing rollback procedure; do not reuse Relay
services or credentials. `I_SHARE_MQTT=0` on the relay disables advertisement
and the endpoint. Either older peer can still negotiate without MQTT.
The default `I_SHARE_SOCKET_LIMIT=512` bounds data sockets and separately
MQTT sockets, with half as many rooms. Size the service and proxy for **two**
sockets per connected client plus headroom before increasing this setting.
The unit template sets both descriptor limits to 1048576. On the target Linux
host, use `bash plugins/share/deploy/render-unit.sh` to print the unit with
both limits set to that host's current `/proc/sys/fs/nr_open`. Review it before
installation. This does not raise the host global limit or change proxy limits.
The 256 MiB memory ceiling and socket limits remain separate; measure traffic
and slow-reader load before increasing them. Single-process
in-memory routing requires room affinity, including MQTT upgrades; do not
add independent replicas behind a round-robin proxy.

Offline verification (local processes, synthetic room IDs, no accounts):

```sh
cargo test --release --locked --manifest-path plugins/share/relay/Cargo.toml
npm --prefix plugins/share test
node plugins/share/deploy/check-mqtt-scale.mjs 1000 --realtime
bash plugins/share/deploy/test.sh
```

The scale fixture raises its own loopback limit, runs three 20-second
heartbeat cycles, and checks delivery and isolation in two-device rooms.
It measures neither public TLS throughput nor terminal/ICE media capacity.

With the official HTTPS origin, the bridge probes UDP 3478 once at startup
without delaying the link. A matching STUN binding response enables that
server for subsequent handshakes. While on relay, heartbeats refresh this
shared hint after 15, 30, 60 and then 120 seconds on failure or five minutes
on success. A changed hint triggers fresh negotiation without reconnecting
the relay. No periodic UDP checks run with no guests or only direct guests.
Set `I_SHARE_STUN=off` to skip discovery or supply an explicit
list of up to four comma-separated URLs to override the probe, e.g.
`I_SHARE_STUN=stun:a.example.org:3478,stun:b.example.org:3478`.
The preferred server rotates on ICE retries. Only configure trusted servers:
both peers may contact them. Custom origins do not contact the official STUN host by default.

For self-hosted discovery, install both `plugins/share/deploy/i-share-stun*.service`
units under /etc/systemd/system and i-share-stun.nft under /etc. These units
are separate from the HTTPS relay and target coturn 4.19.2 (CLI and DTLS off
by default). Verify flags and UDP 3478 from outside the host. The dedicated
nftables table limits incoming discovery traffic to 100 packets/s, burst 200.
To roll back, run `systemctl disable --now i-share-stun` and remove the
corresponding cloud UDP rule.
Use an address reachable directly over UDP, not an HTTP-only proxy. The
host passes the configured STUN URL to guests. No TURN relay is required.

To remember the HTTPS viewer base, store the origin or its `/s/` URL
(e.g. `https://i.lninl.com/s/`) in `~/.i/config/share-origin` or
`$I_CONFIG_DIR/share-origin`. `I_SHARE_URL` overrides this file. Without
either setting the host uses the loopback relay. Guests use the origin of
the invitation. The domain hosts the viewer and signaling, not a public
session directory. Only share the complete link with intended participants.

In the owning Unix console, use `/share` for full Control or `/share view` for
read-only live output. Both issue a fresh random link without a pairing prompt.
Anyone with the Control URL can see history and tools, submit and interrupt
tasks, and approve actions. Web guests including viewers confirm a display
name the first time they enter a workspace. The last confirmed name is the
default for new projects; edit the current project's name in the header.
Names are stored in this browser under an opaque workspace identifier,
independent of rotating invitation URLs. Without browser storage they last
only for the current page. The terminal prints `[Share] Ada joined` on
announcement and suppresses rapid duplicate announcements. Names are
self-reported labels, not authentication or model input. The link lasts up to seven
days, only while this bridge runs. Restarting, replacing or stopping it
(`/share stop`) disconnects guests and invalidates the URL. No old invitation
is upgraded. Stopping does not undo queued tasks or restore auto.

Local text joins the FIFO; use `/steer TEXT` for in-turn changes. Control
normally forces ask. With `--allow-all` the local mode is retained. In auto,
local submissions and new foreground Control submissions skip tool prompts.
Share sandbox, denials, budgets and recovery checks still apply. Detached
hosts and recovered submissions never inherit this grant. Switching to ask,
revoking or replacing the bridge clears it. Review queued work before
switching back to `/approval auto`.


In the Control browser, **Allow once** approves one gate. **Allow tools for
this task** also lets this page approve subsequent visible tool gates for
the same turn after the host accepts the first decision. This includes
commands and file changes; it is not limited to the first tool or path.
Each decision still requires a new host gate and an audit record. Hidden
sensitive commands, other confirmation types and questions are not approved
by this option. Use **Revoke** to stop future automatic approvals; this does
not cancel decisions already sent. The choice is kept only in the page,
never in storage or an invitation. Losing contact for eight seconds,
disconnecting, or changing turns clears it. Write and View cannot approve.

The standalone command `i share NAME quick` remains a separate seven-day
Write invitation with no pairing or approvals. Revoke it with
`i share NAME quick --revoke`. It is not the interactive Control link.


Use `/share device NAME` for up to two separate one-hour links with the same
rights as the primary. Each link binds to the first browser profile or CLI
key the owner explicitly approves, not the first visitor. That key can
reconnect until expiry. Other keys cannot join even after untrust; revoke
and recreate the link to change devices. `/share devices` shows connection counts per link and
the last eight count changes in memory, plus trusted fingerprints on active links.
`/share revoke NAME` stops just that secondary.
Stopping, restarting or switching the primary also invalidates secondaries.
Device-specific links and standalone non-quick links require pairing.
Compare the 20 hex characters displayed on the intended guest device over a
trusted channel, then type `/share trust CODE` into the owning console (or
standalone bridge stdin) within 90 seconds. Never trust a code from chat or
tool output. `/share untrust CODE` disconnects that device on the active link;
use `/share revoke` to invalidate the entire invitation if the fingerprint is lost.
Bare fingerprints are not commands. Persistent grants are published after
the roster has been written and synced. Each new connection checks the
saved roster again. Untrust disconnects the matching peer first, then marks
one existing roster slot invalid and syncs it without allocating a replacement
file. The next grant compacts those slots. Storage can still reject the write;
if revocation cannot be confirmed the bridge stops. In that case revoke the
invitation before restarting. A disconnected peer's pending request cannot
dispatch after waiting for the model catalog. Work already submitted is
not cancelled by disconnecting a peer.
Each paired invitation remembers up to 32 public key fingerprints. Browser keys are
non-exportable P-256 keys in IndexedDB; CLI keys live in the private
`$I_CONFIG_DIR/share-keys` directory. The host generates a fresh ECDH key per
connection and uses HKDF with the invitation secret before sending the
challenge. Update the host plugin, CLI and web assets together. Old guests
cannot open paired rooms. A temporary bridge only remembers approvals until it exits.
The Share bridge masks common token, password and invitation patterns in
projected history and events. This is best effort, not a secret boundary:
images, split output, local logs and arbitrary formats can still carry secrets.
Sensitive approvals are withheld rather than showing an incomplete action.
The bridge accepts a decision only from a connection offered that gate.

The bridge appends device trust changes, submissions, answers, approval
decisions and interrupts to `share-audit.jsonl` in the session's private
Share directory. Each line contains timestamp, event UUID, device fingerprint,
mode, action and outcome only. A request without a terminal record has an
unknown outcome: check host state rather than retrying. This is a local audit
trail, not tamper-proof storage or a record of every read. New mutations stop
if the initial record cannot be written; revocation disconnects first. Stop the
bridges and archive the file privately before it reaches 16 MiB (mode 0600).

Native workspace tools on claimed queue tasks hide dotfiles and common key
and credential filenames, reject symlinks and special files, and reject
multi-link regular files on Unix. This includes ZIP inputs and tool image
reads, not explicitly submitted images. These name and metadata checks
are not an OS sandbox and cannot prevent concurrent filesystem races.

Claimed queue tasks run Shell, command verification and external tool
workers with a cleared environment (fixed PATH and locale), no network
and a read-only snapshot. Shell starts with no project files by default.
On Unix, start the host with e.g. `I_SHARE_SANDBOX_FILES=README.md:src/main.rs`
to stage specific regular files relative to the workspace for each command
(up to 128 files, 16 MiB total). There is no write-back. Use native file
tools for persistent edits. External tools get a separate snapshot with
only their first relative script argument, e.g. `["/bin/sh","worker.sh"]`.
Use system interpreters; local runtimes, dependencies and build commands
that need writes may not work. The host checks approval before execution.
Control cannot approve a locally started non-queue command.

macOS uses `/usr/bin/sandbox-exec` and the system loader profile; Linux
uses `/usr/bin/bwrap` with private namespaces. Missing executables, rejected
profiles or unavailable namespaces do not cause an unrestricted retry.
Only macOS was exercised locally. Other platforms reject shared process
execution. These are not limits on CPU, memory or output content. Native
tools, local tasks, host policy hooks and model providers are outside this
process sandbox. Trust those host components and the operators who can
approve workspace changes. Do not execute unreviewed changes locally.

The encrypted hello advertises a protocol range; the guest selects the highest
common version. Device pairing requires wire version 2. Missing fields,
version 1 bearer guests and incompatible ranges cannot start application
traffic. The permission name remains `write`.

`/share stop` disconnects the bridge without removing invitations;
`/share revoke` stops it and removes all saved links for this session.
Switching sessions or exiting stops the interactive bridge. Already accepted
work is not undone. In contrast, standalone `i share demo` defaults to
temporary view; standalone write/control require a detached host. Open the
printed link in a browser or run `i join` with the plugin on another Unix
machine and paste it at the prompt. With write or control access, enter
`/history` for the latest saved messages or `/history older` to page back.
These commands never submit a task. An interrupted read resumes from the
latest saved page on reconnect, not a cursor into an outdated snapshot.
After a live gap, both guests search saved pages backwards for
the last known message ID and display the missing suffix oldest first.
The CLI needs an initial `/history` read to establish an anchor; without it
the first gap fetches the latest page. Live output may overlap saved text.
Relays advertising `peerClose` let the host release one failed guest socket
without tearing down the room. The guest reconnects using its replay cursor;
other browser and CLI connections keep their streams. With an older relay
the host does not send this extension.
`i join URL` also works but exposes
the link to process listings and shell history.

The shared-domain example in `plugins/share/deploy/` runs the standalone Rust
Tokio/Axum service on loopback port 7467. Its narrow MQTT 3.1.1 codec is
internal; no Aedes, external broker or database is needed. Caddy routes
`/s/*` and `/r/*` there and serves the remaining
paths from the GitHub Pages origin. Keep the Pages custom domain configured;
check that the upstream still serves this host after each Pages deployment.
When changing viewer origins, revoke persistent links on the old host and
issue new ones. Never forward invitation fragments to another origin.

- The project menu supports search and pinned invitations. Write and
  control guests can select a model for queued messages. The host checks
  the ID against its catalog and applies it to that task only. The browser
  remembers the choice per invite in this tab. The bridge caches the list
  for one minute. For API hosts without a managed catalog, start with
  `I_SHARE_MODELS=model-a,model-b i host demo` to offer additional IDs.
  This setting replaces catalog discovery; the host default remains available.
- Standalone CLI links expire after one hour by default. To reuse an invitation run
  `i share demo write --persistent`. The bridge stores a mode-specific
  secret in the private session directory and reuses it on restart.
  Restart the host first if necessary. Neither process runs at boot.
  Use `i share demo write --revoke` to remove that secret. A persistent
  bridge watches the invitation directory and verifies the file before
  authorizing a device and when a peer becomes active. It also checks
  every second with connected guests or if watching is unavailable.
  With no guests and a working watcher, the fallback interval is 15 seconds
  in case a filesystem notification is lost. Ctrl-C alone stops the bridge but
  does not rotate a persistent invitation. Never commit or copy the secrets.
- Use separate browser tabs for simultaneous sessions. The project menu
  stores encrypted invitations and plaintext display preferences in tab session
  storage. A non-exportable AES-GCM key in IndexedDB protects the URL, bound to
  the viewer path and project ID. This does not protect against scripts running
  on the same origin. If storage is unavailable, opening a direct link uses an
  in-memory device key; expect to pair again after reloading. Changing
  projects reloads the client, not the host. Refresh reconnects using
  a random project ID in history.state, not the invitation itself. The viewer accepts only the current origin and path, without credentials or query. Removing a project does not revoke access.
  Language and theme preferences are shared across tabs on that origin.
- Up to eight guests per link. Treat the invitation fragment as confidential
  even though guests also need device approval.
  A write link allows spending model quota and asking about existing
  session data. Stopping a link does not undo already accepted work.
- Each task claimed from the shared queue, including recovered tasks and
  local submissions through that queue, defaults to 48 logical model requests.
  Override with `"share_limits":{"max_requests":24,"max_estimated_usd":1.5}`
  in the host API config. The stricter of these and `resources` always wins.
  Summaries count. Cost limits are optional, require configured
  `resources.rates` for the model, and stop the **next** request when the
  estimate reaches the threshold or pricing is incomplete. This is not a
  hard billing limit or a network attempt limit.
- To also cap a saved session across shared tasks and restarts, set
  `"share_limits":{"max_requests":24,"session_max_requests":120,"session_max_estimated_usd":5.0}`.
  Both session limits are optional. While either is enabled the host writes
  a locked, atomically replaced `<session>.share-budget` sidecar, not chat
  history. Direct local turns and periods with both settings off are not
  counted. Keep settings consistent across hosts. A new session has its own
  ledger. This is not a workspace-wide or account-wide quota.
- The host reserves one logical request before dispatch (including summaries),
  outside the transport retry loop. A valid response adds its cache-weighted
  reference cost once. The request crossing the threshold can overshoot it.
  If a process stops between reservation and settlement, or pricing is
  missing, the request remains counted. With a session USD limit, further
  shared requests are refused while `priced < requests`. Review the ledger
  and provider usage locally before continuing in a new session. A missing
  ledger starts at zero; protect the state directory from modification.
- The browser starts encrypted relay forwarding in parallel with WebRTC.
  CLI guests give WebRTC up to 12 seconds first. A working direct channel
  takes priority. Both paths use AES-GCM; the relay is still needed for
  signaling and lifetime control. Direct peers and compatible relay peers
  measure encrypted round-trip time every 15 seconds (at least 45 seconds
  between healthy probes on a hidden page, subject to browser throttling). A stalled probe
  triggers reconnect after 35 seconds at the next check. On relay, retry
  direct negotiation after 5, 15, 30, 60, 120 and 240 seconds, then every
  five minutes. Skip overlapping gathers. Browser online and network change
  events wake retries or check the current direct path before reconnecting.
  Trickle-capable peers exchange encrypted candidates while gathering.
  Candidates are scoped to a negotiation round and queued until the remote
  description is installed. Older peers keep the gathered SDP path.
  A one-hour browser hint (share.route) records the route, coarse network
  type when available, timestamp and setup duration. A recent direct path
  requests one pooled ICE candidate set. Keys, IP addresses, SDP and ports
  are not part of this hint. ICE runs again on every new connection.
  Ordered relay markers fence the switch; no submission is retried.
  Peers may learn network addresses. The relay operator serves the browser
  code and must be trusted. This is not authenticated per-person access.
- For a trusted browser operator, run `i share demo control` against a
  detached host or use `/share` in the owning console. This separate link grants access to the saved conversation
  (paged previews), tool arguments/results and recorded diffs. For visible
  saved user attachments, click once to fetch a bounded 160 px PNG preview,
  again to fetch the original in chunks. No image bytes are fetched when
  listing history. Only previously listed references in a retained version
  qualify; the host checks the session and blob digest. View does not grant image reads. The browser
  can send one PNG/JPEG/WebP per queued message (resized locally to PNG,
  up to 360,000 base64 characters), stop the current turn and approve or
  deny one shared operation at a time. This can authorize real workspace edits.
  Treat the link like access to your computer. A prompt expires in two
  minutes or after eight seconds without a browser heartbeat. Approval
  changes trigger an immediate operator refresh; a separate 3.5 s heartbeat
  maintains liveness. Write guests have no approval lease: their status
  check slows to once per minute when idle and returns to 3.5 s on a
  turn-start event. Returning to the tab refreshes status immediately.
  View and disconnected guests have no status timer. Transport keepalives
  are independent. Only control links receive the live turn meter (elapsed
  time, model cache ratio, request and pricing coverage, reference cost and
  last usage). The first
  decision wins. Stopping a task cannot roll back earlier effects.
- View only: live text, tool names and task status only. No history download, raw
  tool arguments/results, image transfer, slash commands, approvals or
  local control RPC. Private-memory turns suppress text and tool events.
  Other prompts and model outputs may themselves contain sensitive data.
  Remote text always queues a separate follow-up. Delivery order is
  assigned at the host, not by client clocks. On disconnect clients retry
  with backoff (up to eight retries for the CLI guest, ongoing for
  browser guests) and request missed output from a bounded buffer.
  The bridge retains at most 128 packets and 512 KiB, and at most
  128 reconnect tickets. A fresh ticket starts at the current head.
  A continuing guest acknowledges only consumed sequence numbers, skips
  duplicates, and gets a gap notice when the retained suffix is insufficient.
  Questions are refreshed separately. Tickets are not access grants.
  Inputs are not replayed. During catch-up, CLI and browser clients include the
  last saved message ID. The bridge checks it within each already authorized,
  redacted checkpoint page and returns only newer rows on a match. Missing
  anchors rebuild from the authorized snapshot. Both guests deduplicate
  overlapping message IDs and reject cursor cycles. Write and control viewers refresh saved history on a gap,
  deferring replacement during an active turn. Unsaved output lost outside
  the replay buffer cannot be reconstructed. Check progress before resubmitting anything.
- Test: build `cargo build --release --features bundled --bin i`, install
  web Playwright and Chromium, then run `npm test --prefix plugins/share`.
  Uses a temporary workspace, loopback relay and a fake model endpoint.


## Network diagnostics and release checks

New pasted images over 1024 px on their longest edge target 75% of each
dimension without a fixed long-edge cap. Share sends PNG and may shrink further to
fit 360,000 base64 characters. Shift-click Attach to request original
dimensions instead (oversize attachments fail). Terminal Ctrl-V can opt
out with `I_CLIPBOARD_ORIGINAL=1`. Existing history is not recompressed.

Click the connection label for route, RTT when available, ICE diagnostics,
reconnects and cumulative message bytes. Relay includes signaling, even
on direct connections. Counts exclude WebSocket/TLS/IP headers and network
retransmissions. Savings measure plaintext codec reduction, not billing.
Seeing `srflx` indicates a mapped candidate, **not** a working direct path.
UDP 3478 alone cannot guarantee connectivity between arbitrary NATs.

The host batches adjacent live output for up to 50 ms or 4096 JS code units;
non-output events flush the batch. Approved state changes still trigger
refreshes. Unchanged ordinary control snapshots can acknowledge a revision;
gates and scoped approval renewals use full checks, not cached approvals.
Saved-history anchors and live cursors resume independently. Neither resends
guest commands. Past the bounded replay window clients can see a gap.

Version 2 negotiates relay binary frames only when both peers and the relay
support them. The 52-byte routing header carries peer ID, sequence and IV.
AES-GCM still binds the room, peer, direction, path and sequence. Compression
is **before** encryption, not WebSocket deflate. Each eligible host output or
history frame of at least 1 KiB gets an independent gzip stream only if it
saves over 32 bytes. Never combine approval, challenge or input with that
dictionary. Compressed sizes can still reveal information about content.
Images use reversible base64 packing. Decoding is bounded to 45,000 bytes
per frame. Old peers use JSON; a failed binary startup can retry in text
mode. Neither the relay nor the traffic panel needs access to plaintext.

Run `npm test --prefix plugins/share` with `I_SHARE_TEST_BINARY` set and
repeat with `I_SHARE_TEST_BROWSER=webkit`. Run
`bash plugins/share/deploy/test.sh` for activation and rollback faults.
For independent loopback or SSH-forwarded test relays only, pipe
`node plugins/share/deploy/network-test.mjs host PORT binary` into
`node plugins/share/deploy/network-test.mjs guest PORT binary` (use each
endpoint's local port). Do not log the pipe. Repeat with `json`, `slow`
and `ice`; only the last uses RTC and optionally a host-provided
`I_SHARE_TEST_STUN`. The fixture has no workspace or command dispatcher.
It checks 96 ordered synthetic outputs; slow mode delays consumption and
forces two disconnects. Check the reported route separately from delivery.

2026-12-13 release check (Mac guest, Linux host, separate forwarded relay,
synthetic data only): all four modes delivered 96 ordered messages each.
The final ICE run upgraded in 2.316 s with 4,860 relay payload bytes;
earlier trials stayed on relay despite both endpoints obtaining srflx.
One forced reconnect with repetitive text used 550,206 bytes in JSON
mode vs 24,611 with binary + gzip. This is not a typical savings estimate.
Two disconnects and a 20–60 ms receiver delay used 35,897 relay bytes.
Chromium passed 27 tests and WebKit 26. The release probe checks exact
asset bytes plus text and binary round trips and peer closure. For manual
rollback restore the previous release symlink under the deployment lock,
restart the relay and run that release's health probe. Restore the saved
local plugin directory with the bridge stopped, then restart Share.

## Automated Share releases

`.github/workflows/share.yml` verifies Share changes on PRs. Deployment is
restricted to main pushes affecting Share or the workflow, or manual dispatch
on main, after verification and the `share-production` environment gate.
It does not publish Pages, replace the local CLI or migrate a running host.

`plugins/share/viewer.json` lists public viewer files only. The relay,
release packer (`bash plugins/share/deploy/archive.sh`), and health probe
use that same list. Do not list host-only modules or deployment files.
The browser tests start the relay from a clean extraction of this archive,
not the checkout. The probe runs from the release root, beside the manifest.

One-time operator setup (not performed by the workflow):

1. Configure the HTTPS reverse proxy for /s/ and /r/ including WebSocket
   upgrades. Preserve the public Host header. Browser Origin must match that
   HTTPS host; HTTP is accepted only for loopback development. Native clients
   may omit Origin. Neither Origin nor room ID replaces invitation authentication.
2. On Linux install Bash, GNU coreutils, tar and flock. Node 22 is only
   needed on the build/test host; both the relay and health probe are Rust.
   Prepare a dedicated release tree
   under /opt/i-share with a writable releases/ directory and web pointing
   to a known-good release via a relative symlink (e.g. releases/base).
   Migrate an existing real web directory only in a planned maintenance
   window, preserving its contents. The installer refuses a non-symlink.
   Build the archive for the target OS, CPU and libc. The new service starts
   /opt/i-share/web/i-share-relay as a separate unprivileged user. Keep
   private host files outside the tree. Both candidate and rollback releases
   must include the Rust executable and serve /s/.
   Enable new CLI links only after /s/ is served.
3. Give share-deploy write access to this release tree only. Install
   `plugins/share/deploy/activate.sh` as a root-owned forced SSH command
   outside the tree, with key restrictions (no forwarding or PTY). Permit
   passwordless sudo only for the exact restart of i-share-web.service.
   Provision the dedicated private key as SHARE_KEY and the independently
   verified i.lninl.com SSH host key line as SHARE_KNOWN_HOSTS in the
   protected environment. Restrict deployments to reviewed main revisions.
4. CI checks module syntax before packaging. The activator serializes
   releases and stages the archive. Missing listed files fail before the switch, cleaning only the
   new staging directory. Install the updated forced command separately;
   uploading a release does not update that script. The activator atomically
   replaces the web symlink. After restart it checks every viewer asset
   against the staged bytes and performs a random-room WebSocket round trip.
   A failed restart or probe restores the preceding pointer and restarts it.
   Rollback runs the previous release's own health probe against the same
   public address. During migration from the Node probe, the candidate's
   native probe checks the previous release against its own manifest.
   Exit 2 indicates rollback failed or cannot be verified;
   inspect the service and previous release.
   A machine crash or SIGKILL requires manual verification. Retain the last
   known-good release when pruning older builds. Test locally using
   `bash plugins/share/deploy/test.sh` after installing Share dependencies:
   the simulated service manager stops and reaps each real loopback relay
   and starts the next from the active release on the same port. The test
   checks distinct candidate bytes, forces a mismatch and verifies the old
   assets and WebSocket round trip after rollback. It does not exercise
   SSH, systemd or the public reverse proxy.
