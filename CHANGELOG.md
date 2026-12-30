# Changelog

## Unreleased

## 0.1.6

- Show what was kept after a context fold in `/debug`, including manual folds
  and expansions. Previews do not add entries.
- Refuse to fork or restore a session over a leftover `.context` directory so
  an unpublished draft stays separate from the new session.
- Stop publishing remote questions when Share is interrupted or shutting down.
- Update bundled SQLite via `libsqlite3-sys` 0.39.1 without changing the
  session index format.
- Run dependent Fleet tasks within concurrency and cost limits. Auto keeps
  optional paid work local when a single lane cannot overlap it, without
  skipping required independent reviews. Task reports include an anonymous
  attempt ID to detect duplicate inputs in cost comparisons.
- Keep questions and their answers together in the terminal and browser.
  Queue follow-ups while independent work continues, and check for changed
  instructions before acting on pending approvals.

- Keep recognized failed test commands pending across terminal goal turns
  until the same check passes. Notify on completion or pause rather than
  each intermediate automatic turn.

- Detect repeated edit cycles across goal turns, request a revised plan and
  pause on continued oscillation. Summarize usage, host checks and model
  review separately at completion.

- Highlight eligible or in-progress tasks in the goal menu and distinguish
  verification, reconnection and rate-limit waits in the terminal timer.

- Browser goals now use committed tool updates, shared dependency and completion
  checks, and continuous execution. Reloading never dispatches more work.

- Add opt-in tool-free completion review (`I_GOAL_REVIEW=1`) and extended
  connection recovery (`I_GOAL_RECONNECT=1`) for local terminal goals.

- Keep queued turns alive under disk pressure and recover failed console and
  Share writes safely.
- Default debug requests to formatted JSON, with clearer typed values and
  previews for Markdown, multiline strings, and JSON-encoded strings.
- Save final replies before displaying them, and report when saving could not
  be confirmed.
- Let the model draft a session goal from conversational `/goal` requests that
  do not match a built-in phrase. An explicit local request to start it now
  creates and starts the goal; otherwise the terminal previews it for review.
- Continue new terminal goals while work advances until checklist completion.
  Persist model-reported milestones, blockers and active goal time. Show a goal
  timer with completed/total between session and turn. Use `/goal` for actions.
- Replace terminal goal markers and manual completion with committed native
  goal tool updates. Checked goals still require a matching host pass.
- Track prerequisite IDs across goal turns. Show which tasks are waiting,
  continue independent work and pause when nothing is ready.
- Refine the interactive terminal welcome logo.

## 0.1.5 - Release candidate

- Add per-field user, project and session settings, including model, reasoning
  effort, compaction, prompt improvement, resource caps and tool restrictions.
- Localize terminal timers and improve keyboard navigation, draft editing,
  tool inspection, session recovery and upgrade handoff.
- Separate editable working context from the original session journal,
  with reversible history folds and incremental persistence.
- Replace `/dashboard` with `/debug` for local request and response inspection.
  Use `/debug record` for an opt-in JSONL trace including sensitive model and
  tool content. Update connection helpers for final wire payloads.
- Add clearer recovery prompts for interrupted requests whose submission
  status is unknown, model-managed compaction, cache diagnostics, shell
  change previews and conflict-aware undo.
- Support explicit cross-workspace file edits in local `--allow-all` mode.

- Add durable task handoffs with acceptance and result receipts, plus a native
  adapter interface and a read-only Codex reference adapter.

- Use the Cordis runtime for typed services, component lifecycles, and shutdown
  across native and browser clients.
- Retain the native login helpers, browser pairing, verified plugin catalog,
  and published native download links on the Cordis line.
- Browser: do not reuse deleted connection IDs, revoke preview script approval
  when switching workspaces, and redact custom header values from request errors.
- Move plugin management to the browser workbench top bar and list installed
  plugins first. Both new and existing plugin links open the dedicated panel.
- Keep website buttons readable in dark mode and improve keyboard focus in
  the workbench. Translate the bundled prompt manager action.
- Extend 17-language coverage across the website, workbench, PWA manifest, and
  CORS Helper. Keep the chosen language when switching model connections.
- Load language packs, plugin validation, downloads, and licenses on demand.
  Show plugin download progress and request persistent storage on install.
- Rename the browser extension to lninl helper without changing its permissions.
- Preview HTML with inline import maps. Download version-pinned modules from
  jsDelivr or UNPKG on approval and reuse the saved copies offline.
- Smoke-test the GitHub Pages artifact before deployment, including WASM
  content type and checksums for the CORS Helper downloads.

## 0.1.4 - 2026-11-18

- Recover from transient browser save failures and export unsent drafts, queued
  messages, and attachments locally without exporting connection settings.
- Protect native sessions against competing writers. Recover interrupted tool
  batches consistently in native and browser clients without replaying tools.
- Keep the browser responsive when loading very long messages: show a bounded
  preview and offer the original text for download.
- Make native state replacement resilient to temporary Windows file contention
  without deleting the previous state file.

- Accept response-scoped ChatGPT metadata events without treating them as output
  items; retain response identity, completed-item and tool argument validation.
- Manage native connection plugins and sign in through `i` and `/plugins` rather
  than separate helper commands; keep failed or cancelled setup from replacing
  the working connection.
- Change user-level proxy defaults and per-purpose overrides with `/proxy`, and
  change the active model and thinking effort with `/model`.
- Preserve the selected account when reconnecting a custom configuration, and
  accept legacy generated search registrations without weakening custom plugin
  name checks.
- Decode completed ChatGPT Responses SSE and JSON even when the response omits
  its content type. Reject incomplete outputs without executing pending tools or
  retrying automatically, and expose credential-free failure diagnostics.
- Update browser pairing instructions to use the unified `i plugins serve`
  command. Provider credentials remain in the local native helper.

## 0.1.3 - 2026-10-27

- Add optional ChatGPT and Claude Console connection helpers for native use and
  explicit browser pairing, with local credentials, cancellation and logout.
  Claude OAuth avoids manual API-key entry but uses Console API billing, not
  Pro/Max allowances. Real-account OAuth and paid inference remain unverified;
  automated authorization tests use isolated local fixtures.
- Require confirmation before Claude reauthorization can change the workspace
  receiving existing conversation history, even when the profile ID is unchanged.
- Add explicit, scoped conversation analysis and reflection without granting
  plugins access to connection credentials or changing model history.
- Replace repository Python scripts and fixtures with Rust tools, preserve both
  Unix archive formats, and include third-party notices in connection packages.
- Update ZIP handling and add release gates for secret scanning, dependency
  audits, browser storage/crash regression tests and offline native verification.
- Preserve restored draft and queued image bytes when WebKit replaces saved
  snapshots. Bound image recovery memory and isolate unreadable sessions without
  overwriting their stored records or blocking healthy conversations.
- Build portable Windows MSVC packages with static CRT, and reject executable
  verification failures even when the process starts successfully.
- Separate plugin source links from accessible download-and-inspect buttons;
  preserve installation and permission confirmation. Fix active-tab renaming
  and make browser test fixtures handle Firefox clipboard and pointer behavior.

### Other improvements

- Add a PR-managed community plugin catalog, public plugin directory and
  digest-verified downloads. Inspection, installation and workspace permission
  approval remain separate actions; catalog publishing needs no app release.
- Mirror dropdown arrows and gutters in Arabic layouts; audit website and
  workspace controls across themes and improve compact disclosure hit areas.
  Give the website language selector consistent inset arrows and label space.
- Keep filled website buttons readable in light and dark themes, including
  navigation, hover and keyboard-focus states; check their contrast in browsers.
- Align the website, browser workspace and native locale registry across 17
  languages, with complete UI catalogs, build-time key/placeholder validation,
  Arabic RTL layout, region-aware defaults and persistent language selection.
  Bundle native setup translations so they work outside the source directory.
- Refine multilingual homepage copy, clarify local storage versus model API
  requests, and preserve language preferences when switching model connections.
- Make app updates wait up to 30 seconds for saved, idle pages; distinguish busy,
  unresponsive and save-failed pages, reject late acknowledgements, and retain
  the shorter safety lease when updating older app pages. Localize update status
  in all UI languages and show actionable notices on mobile.
- Use the input's monospace font for slash-command labels, and hide the update
  action when there is no waiting version after first installation.
- Replace the optional Node relay with a standalone `i-relay` executable, retaining
  protocol-native JSON/SSE, authentication, public DNS pinning, quotas, disconnect
  cancellation and inactivity deadlines. Caddy serves static assets separately.
- Lead homepage and repository introductions with user tasks and quick start;
  keep implementation details in developer references. Add a themed, multilingual
  Product Hunt link card without third-party image requests.
- Use checksum-locked crates.io globset 0.4.20 instead of a local feature patch;
  retain upstream notices without shipping a separate source copy.
- Add a three-step connection guide with official API-key links and URL/model
  examples. Explain model billing, CORS and mismatched region/plan credentials.
- Make the fullscreen preview exit control draggable with pointer capture,
  viewport bounds, mobile touch support and keyboard movement.
- Highlight local-storage, model-request, plugin, preview and browser-extension
  security boundaries on the multilingual homepage and in the security policy.
- Fullscreen browser previews fill the viewport without workspace borders,
  padding or toolbar rows. A floating exit control restores the previous layout;
  host-page Escape also exits. Preview sandbox permissions remain unchanged.

## 0.1.2

- Interactive native startup offers optional user-local installation and PATH
  setup once, then continues into configuration and the session. Declining is
  remembered; interrupted or failed installation can be retried. Noninteractive
  and explicit-config launches do not prompt. Existing executables still require
  replacement confirmation; personal configuration and sessions are preserved.

## 0.1.1

- Browser OPFS exclusive transactions serialize their own concurrent operations;
  cancellation drains active I/O and rejects queued operations. Failed new writes
  clean up uncommitted placeholders without deleting previously committed files.
- File trees refresh after tool results, before the next model response finishes.
- Browser and optional Relay model requests use a 30-minute inactivity deadline,
  renewed by response data, instead of a three-minute total duration cap.
- API and Relay credentials have separate non-submitting HTML form owners.
- A default Rust/WASM prompt-manager plugin supports workspace-local system
  prompt editing. AI changes require confirmation even in auto mode, and apply
  on the next task. It has no workspace-file or API-configuration access.
- Native release verification accepts Windows ZIP as well as tar archives,
  rejects unsafe ZIP members, and checks the actual packaged version.

Native archives record their host architecture in BUILD.json; they are not
universal binaries. macOS archives are not Developer-ID signed or notarized.
Browser-extension ZIPs are unpacked/source distributions, not store-signed
installers. No model credentials are included.

The earlier v0.1.0 tag is retained unchanged. Its Windows archive verification
failed before publication; 0.1.1 is the corrected release.
