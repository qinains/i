# Print an optspec for argparse to handle cmd's options that are independent of any subcommand.
function __fish_i_global_optspecs
    string join \n build-version fleet= fleet-simulate= fleet-simulate-evaluated= fleet-simulate-priced= fleet-simulate-limited= goal-append-document= config= provider-action= analyze= analysis-role= api-key= api-key-env= protocol= plugins= max-tokens= m/model= fleet-task= agent-mode= base-url= session= session-name= sessions= history-start= history-query= session-bundle= clean-disk orphan-images apply-cleanup cleanup-age-hours= cleanup-keep-mib= task-card= task-card-file= fork-session= fork-at= fork-worktree= session-export export-to= export-evidence= session-context= file-rewind= rewind-id= verify= handoff-dir= handoff-file= handoff-card handoff-allow-private-card handoff-check= no-project-instructions task-report= report-blockers memory= memory-id= memory-title= memory-file= use-memory= private-turn yolo allow-unsandboxed-shell allow-all max-steps= timeout= C/dir= effort= image= h/help V/version
end

function __fish_i_needs_command
    # Figure out if the current invocation already has a command.
    set -l cmd (commandline -opc)
    set -e cmd[1]
    argparse -s (__fish_i_global_optspecs) -- $cmd 2>/dev/null
    or return
    if set -q argv[1]
        # Also print the command, so this can be used to figure out what it is.
        echo $argv[1]
        return 1
    end
    return 0
end

function __fish_i_using_subcommand
    set -l cmd (__fish_i_needs_command)
    test -z "$cmd"
    and return 1
    contains -- $cmd[1] $argv
end

complete -c i -n "__fish_i_needs_command" -l fleet -d 'Durable workspace threads: init NAME PLAN | run/status/cancel NAME | start/stop/resume/takeover NAME (detached static count/sum) | reconcile NAME [apply|receipts] (read-only by default) | results NAME [AFTER] | history NAME ID [AFTER] | pull/stream NAME WORKER | pool WORKER (stdin JSONL) | heartbeat/submit/expand NAME (stdin JSON) | control NAME ID EPOCH pause/resume/cancel/steer (steer: stdin JSON) | review NAME ID EPOCH accept/retry | fork NAME ID EPOCH | patch NAME stage/check/brief/approve/clean ID EPOCH' -r
complete -c i -n "__fish_i_needs_command" -l fleet-simulate -d 'Run an offline synthetic fleet with 1..1000000 logical agents (no model requests)' -r
complete -c i -n "__fish_i_needs_command" -l fleet-simulate-evaluated -d 'Route offline synthetic workers by verified panel results (60+ mock requests, pattern 0 or 1; no network)' -r
complete -c i -n "__fish_i_needs_command" -l fleet-simulate-priced -d 'Offline synthetic fleet with a shared fixed-unit budget (no model requests)' -r
complete -c i -n "__fish_i_needs_command" -l fleet-simulate-limited -d 'Offline synthetic fleet with worker (1..4) and lease (1..128) ceilings; no model requests' -r
complete -c i -n "__fish_i_needs_command" -l goal-append-document -d 'Queue a local goal amendment with exact checkpoint and document digests; no model requests' -r
complete -c i -n "__fish_i_needs_command" -l config -d 'API config JSON, relative to launch directory' -r -F
complete -c i -n "__fish_i_needs_command" -l provider-action -d 'Provider management JSON; no model generation; DELETE always asks' -r
complete -c i -n "__fish_i_needs_command" -l analyze -d 'Run a named analysis plugin without changing the saved session' -r
complete -c i -n "__fish_i_needs_command" -l analysis-role -d 'Restrict analysis to selected roles (repeatable)' -r -f -a "user\t''
assistant\t''
tool\t''"
complete -c i -n "__fish_i_needs_command" -l api-key -d 'API key directly (prefer over env var)' -r
complete -c i -n "__fish_i_needs_command" -l api-key-env -d 'Credential environment variable name (default: API_KEY)' -r
complete -c i -n "__fish_i_needs_command" -l protocol -d 'Provider adapter selector (default: openai; interpreted by provider worker)' -r
complete -c i -n "__fish_i_needs_command" -l plugins -d 'Trusted plugin manifest, relative to launch directory' -r -F
complete -c i -n "__fish_i_needs_command" -l max-tokens -d 'Maximum generated tokens per model call' -r
complete -c i -n "__fish_i_needs_command" -s m -l model -d 'Model (or config.model / API_MODEL)' -r
complete -c i -n "__fish_i_needs_command" -l fleet-task -d 'Narrow fleet preferences for this task (requires user fleet.json)' -r
complete -c i -n "__fish_i_needs_command" -l agent-mode -d 'Override this session\'s agent mode for one task; never grants delegation' -r
complete -c i -n "__fish_i_needs_command" -l base-url -d 'API base URL (or config.base_url / API_BASE_URL)' -r
complete -c i -n "__fish_i_needs_command" -l session -d 'Session JSON file' -r -F
complete -c i -n "__fish_i_needs_command" -l session-name -d 'Named session in WORKSPACE/.i/sessions' -r
complete -c i -n "__fish_i_needs_command" -l sessions -r -f -a "list\t''
show\t''
delete\t''
backup\t''
restore\t''
page\t''
search\t''
verify-history\t''
reindex-history\t''"
complete -c i -n "__fish_i_needs_command" -l history-start -d 'Zero-based start for --sessions page or search' -r
complete -c i -n "__fish_i_needs_command" -l history-query -d 'Literal text for --sessions search (strings and text parts only); up to 4096 records per page' -r
complete -c i -n "__fish_i_needs_command" -l session-bundle -d 'Directory for session backup or restore' -r -F
complete -c i -n "__fish_i_needs_command" -l cleanup-age-hours -d 'Minimum age of stale journals in hours (at least 24)' -r
complete -c i -n "__fish_i_needs_command" -l cleanup-keep-mib -d 'Keep up to this many MiB of eligible stale journals, oldest removed first' -r
complete -c i -n "__fish_i_needs_command" -l task-card -r -f -a "show\t''
set\t''
clear\t''"
complete -c i -n "__fish_i_needs_command" -l task-card-file -d 'Local JSON task card to save' -r -F
complete -c i -n "__fish_i_needs_command" -l fork-session -r -F
complete -c i -n "__fish_i_needs_command" -l fork-at -r
complete -c i -n "__fish_i_needs_command" -l fork-worktree -r
complete -c i -n "__fish_i_needs_command" -l export-to -r -F
complete -c i -n "__fish_i_needs_command" -l export-evidence -r
complete -c i -n "__fish_i_needs_command" -l session-context -r -f -a "show\t''
undo\t''
diff\t''
diff1\t''
diff2\t''
diff3\t''
diff4\t''"
complete -c i -n "__fish_i_needs_command" -l file-rewind -r -f -a "list\t''
preview\t''
apply\t''"
complete -c i -n "__fish_i_needs_command" -l rewind-id -r
complete -c i -n "__fish_i_needs_command" -l verify -d 'Run an explicitly selected JSON verification plan after the proposed final answer' -r -F
complete -c i -n "__fish_i_needs_command" -l handoff-dir -d 'Export selected project context to a new directory' -r -F
complete -c i -n "__fish_i_needs_command" -l handoff-file -d 'Workspace-relative file to include in a handoff (repeatable)' -r -F
complete -c i -n "__fish_i_needs_command" -l handoff-check -d 'Verify a handoff directory without importing or executing anything' -r -F
complete -c i -n "__fish_i_needs_command" -l task-report -d 'Write local task timing and usage to a new JSON file' -r -F
complete -c i -n "__fish_i_needs_command" -l memory -d 'Manage private notes for the current workspace without making model requests' -r -f -a "add\t''
list\t''
show\t''
delete\t''"
complete -c i -n "__fish_i_needs_command" -l memory-id -d 'Private memory ID for show or delete' -r
complete -c i -n "__fish_i_needs_command" -l memory-title -d 'Title for a new private memory' -r
complete -c i -n "__fish_i_needs_command" -l memory-file -d 'Local UTF-8 text file for a new private memory' -r -F
complete -c i -n "__fish_i_needs_command" -l use-memory -d 'Send an explicitly selected private memory to the model for this task only (repeatable, max 4)' -r
complete -c i -n "__fish_i_needs_command" -l max-steps -r
complete -c i -n "__fish_i_needs_command" -l timeout -d 'Shell time cap in seconds (default: 120 unless the tool specifies a duration; 0 disables the cap)' -r
complete -c i -n "__fish_i_needs_command" -s C -l dir -d 'Workspace directory' -r -f -a "(__fish_complete_directories)"
complete -c i -n "__fish_i_needs_command" -l effort -d 'Thinking effort: auto, none, minimal, low, medium, high, xhigh, max (model dependent)' -r -f -a "auto\t''
none\t''
minimal\t''
low\t''
medium\t''
high\t''
xhigh\t''
max\t''"
complete -c i -n "__fish_i_needs_command" -l image -d 'Workspace-relative image (repeatable, max 8)' -r -F
complete -c i -n "__fish_i_needs_command" -l build-version -d 'Print the version and installed binary build fingerprint'
complete -c i -n "__fish_i_needs_command" -l clean-disk -d 'Preview removable workspace session storage'
complete -c i -n "__fish_i_needs_command" -l orphan-images -d 'Include verified unreferenced image blobs older than the retention period'
complete -c i -n "__fish_i_needs_command" -l apply-cleanup -d 'Ask for confirmation and remove eligible stale files'
complete -c i -n "__fish_i_needs_command" -l session-export
complete -c i -n "__fish_i_needs_command" -l handoff-card -d 'Explicitly include the selected session\'s task card'
complete -c i -n "__fish_i_needs_command" -l handoff-allow-private-card -d 'Allow exporting a task card from a session that used private memory; review it first'
complete -c i -n "__fish_i_needs_command" -l no-project-instructions -d 'Do not load the workspace-root AGENTS.md for this task'
complete -c i -n "__fish_i_needs_command" -l report-blockers -d 'Allow the model to record local blocker categories'
complete -c i -n "__fish_i_needs_command" -l private-turn -d 'Read existing session context but do not save this task to session history or output archives'
complete -c i -n "__fish_i_needs_command" -l yolo -l dangerously-skip-permissions -d 'Default to auto approval; trusted environments ONLY'
complete -c i -n "__fish_i_needs_command" -l allow-unsandboxed-shell -d 'Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies'
complete -c i -n "__fish_i_needs_command" -l allow-all -d 'Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply'
complete -c i -n "__fish_i_needs_command" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_needs_command" -s V -l version -d 'Print version'
complete -c i -n "__fish_i_needs_command" -f -a "start" -d 'Open the interactive console'
complete -c i -n "__fish_i_needs_command" -f -a "resume" -d 'Resume a session'
complete -c i -n "__fish_i_needs_command" -f -a "plugins" -d 'Manage plugins'
complete -c i -n "__fish_i_needs_command" -f -a "login" -d 'Connect a provider'
complete -c i -n "__fish_i_needs_command" -f -a "doctor" -d 'Check configuration'
complete -c i -n "__fish_i_needs_command" -f -a "install" -d 'Install the CLI'
complete -c i -n "__fish_i_needs_command" -f -a "setup" -d 'Configure a provider'
complete -c i -n "__fish_i_needs_command" -f -a "handoff" -d 'Manage handoffs'
complete -c i -n "__fish_i_needs_command" -f -a "host" -d 'Manage a session host'
complete -c i -n "__fish_i_needs_command" -f -a "share" -d 'Share a session'
complete -c i -n "__fish_i_needs_command" -f -a "join" -d 'Join a shared session'
complete -c i -n "__fish_i_using_subcommand start" -l fleet -d 'Durable workspace threads: init NAME PLAN | run/status/cancel NAME | start/stop/resume/takeover NAME (detached static count/sum) | reconcile NAME [apply|receipts] (read-only by default) | results NAME [AFTER] | history NAME ID [AFTER] | pull/stream NAME WORKER | pool WORKER (stdin JSONL) | heartbeat/submit/expand NAME (stdin JSON) | control NAME ID EPOCH pause/resume/cancel/steer (steer: stdin JSON) | review NAME ID EPOCH accept/retry | fork NAME ID EPOCH | patch NAME stage/check/brief/approve/clean ID EPOCH' -r
complete -c i -n "__fish_i_using_subcommand start" -l fleet-simulate -d 'Run an offline synthetic fleet with 1..1000000 logical agents (no model requests)' -r
complete -c i -n "__fish_i_using_subcommand start" -l fleet-simulate-evaluated -d 'Route offline synthetic workers by verified panel results (60+ mock requests, pattern 0 or 1; no network)' -r
complete -c i -n "__fish_i_using_subcommand start" -l fleet-simulate-priced -d 'Offline synthetic fleet with a shared fixed-unit budget (no model requests)' -r
complete -c i -n "__fish_i_using_subcommand start" -l fleet-simulate-limited -d 'Offline synthetic fleet with worker (1..4) and lease (1..128) ceilings; no model requests' -r
complete -c i -n "__fish_i_using_subcommand start" -l goal-append-document -d 'Queue a local goal amendment with exact checkpoint and document digests; no model requests' -r
complete -c i -n "__fish_i_using_subcommand start" -l config -d 'API config JSON, relative to launch directory' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l provider-action -d 'Provider management JSON; no model generation; DELETE always asks' -r
complete -c i -n "__fish_i_using_subcommand start" -l analyze -d 'Run a named analysis plugin without changing the saved session' -r
complete -c i -n "__fish_i_using_subcommand start" -l analysis-role -d 'Restrict analysis to selected roles (repeatable)' -r -f -a "user\t''
assistant\t''
tool\t''"
complete -c i -n "__fish_i_using_subcommand start" -l api-key -d 'API key directly (prefer over env var)' -r
complete -c i -n "__fish_i_using_subcommand start" -l api-key-env -d 'Credential environment variable name (default: API_KEY)' -r
complete -c i -n "__fish_i_using_subcommand start" -l protocol -d 'Provider adapter selector (default: openai; interpreted by provider worker)' -r
complete -c i -n "__fish_i_using_subcommand start" -l plugins -d 'Trusted plugin manifest, relative to launch directory' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l max-tokens -d 'Maximum generated tokens per model call' -r
complete -c i -n "__fish_i_using_subcommand start" -s m -l model -d 'Model (or config.model / API_MODEL)' -r
complete -c i -n "__fish_i_using_subcommand start" -l fleet-task -d 'Narrow fleet preferences for this task (requires user fleet.json)' -r
complete -c i -n "__fish_i_using_subcommand start" -l agent-mode -d 'Override this session\'s agent mode for one task; never grants delegation' -r
complete -c i -n "__fish_i_using_subcommand start" -l base-url -d 'API base URL (or config.base_url / API_BASE_URL)' -r
complete -c i -n "__fish_i_using_subcommand start" -l session -d 'Session JSON file' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l session-name -d 'Named session in WORKSPACE/.i/sessions' -r
complete -c i -n "__fish_i_using_subcommand start" -l sessions -r -f -a "list\t''
show\t''
delete\t''
backup\t''
restore\t''
page\t''
search\t''
verify-history\t''
reindex-history\t''"
complete -c i -n "__fish_i_using_subcommand start" -l history-start -d 'Zero-based start for --sessions page or search' -r
complete -c i -n "__fish_i_using_subcommand start" -l history-query -d 'Literal text for --sessions search (strings and text parts only); up to 4096 records per page' -r
complete -c i -n "__fish_i_using_subcommand start" -l session-bundle -d 'Directory for session backup or restore' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l cleanup-age-hours -d 'Minimum age of stale journals in hours (at least 24)' -r
complete -c i -n "__fish_i_using_subcommand start" -l cleanup-keep-mib -d 'Keep up to this many MiB of eligible stale journals, oldest removed first' -r
complete -c i -n "__fish_i_using_subcommand start" -l task-card -r -f -a "show\t''
set\t''
clear\t''"
complete -c i -n "__fish_i_using_subcommand start" -l task-card-file -d 'Local JSON task card to save' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l fork-session -r -F
complete -c i -n "__fish_i_using_subcommand start" -l fork-at -r
complete -c i -n "__fish_i_using_subcommand start" -l fork-worktree -r
complete -c i -n "__fish_i_using_subcommand start" -l export-to -r -F
complete -c i -n "__fish_i_using_subcommand start" -l export-evidence -r
complete -c i -n "__fish_i_using_subcommand start" -l session-context -r -f -a "show\t''
undo\t''
diff\t''
diff1\t''
diff2\t''
diff3\t''
diff4\t''"
complete -c i -n "__fish_i_using_subcommand start" -l file-rewind -r -f -a "list\t''
preview\t''
apply\t''"
complete -c i -n "__fish_i_using_subcommand start" -l rewind-id -r
complete -c i -n "__fish_i_using_subcommand start" -l verify -d 'Run an explicitly selected JSON verification plan after the proposed final answer' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l handoff-dir -d 'Export selected project context to a new directory' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l handoff-file -d 'Workspace-relative file to include in a handoff (repeatable)' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l handoff-check -d 'Verify a handoff directory without importing or executing anything' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l task-report -d 'Write local task timing and usage to a new JSON file' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l memory -d 'Manage private notes for the current workspace without making model requests' -r -f -a "add\t''
list\t''
show\t''
delete\t''"
complete -c i -n "__fish_i_using_subcommand start" -l memory-id -d 'Private memory ID for show or delete' -r
complete -c i -n "__fish_i_using_subcommand start" -l memory-title -d 'Title for a new private memory' -r
complete -c i -n "__fish_i_using_subcommand start" -l memory-file -d 'Local UTF-8 text file for a new private memory' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l use-memory -d 'Send an explicitly selected private memory to the model for this task only (repeatable, max 4)' -r
complete -c i -n "__fish_i_using_subcommand start" -l max-steps -r
complete -c i -n "__fish_i_using_subcommand start" -l timeout -d 'Shell time cap in seconds (default: 120 unless the tool specifies a duration; 0 disables the cap)' -r
complete -c i -n "__fish_i_using_subcommand start" -s C -l dir -d 'Workspace directory' -r -f -a "(__fish_complete_directories)"
complete -c i -n "__fish_i_using_subcommand start" -l effort -d 'Thinking effort: auto, none, minimal, low, medium, high, xhigh, max (model dependent)' -r -f -a "auto\t''
none\t''
minimal\t''
low\t''
medium\t''
high\t''
xhigh\t''
max\t''"
complete -c i -n "__fish_i_using_subcommand start" -l image -d 'Workspace-relative image (repeatable, max 8)' -r -F
complete -c i -n "__fish_i_using_subcommand start" -l bin -r -F
complete -c i -n "__fish_i_using_subcommand start" -l task -r
complete -c i -n "__fish_i_using_subcommand start" -l build-version -d 'Print the version and installed binary build fingerprint'
complete -c i -n "__fish_i_using_subcommand start" -l clean-disk -d 'Preview removable workspace session storage'
complete -c i -n "__fish_i_using_subcommand start" -l orphan-images -d 'Include verified unreferenced image blobs older than the retention period'
complete -c i -n "__fish_i_using_subcommand start" -l apply-cleanup -d 'Ask for confirmation and remove eligible stale files'
complete -c i -n "__fish_i_using_subcommand start" -l session-export
complete -c i -n "__fish_i_using_subcommand start" -l handoff-card -d 'Explicitly include the selected session\'s task card'
complete -c i -n "__fish_i_using_subcommand start" -l handoff-allow-private-card -d 'Allow exporting a task card from a session that used private memory; review it first'
complete -c i -n "__fish_i_using_subcommand start" -l no-project-instructions -d 'Do not load the workspace-root AGENTS.md for this task'
complete -c i -n "__fish_i_using_subcommand start" -l report-blockers -d 'Allow the model to record local blocker categories'
complete -c i -n "__fish_i_using_subcommand start" -l private-turn -d 'Read existing session context but do not save this task to session history or output archives'
complete -c i -n "__fish_i_using_subcommand start" -l yolo -l dangerously-skip-permissions -d 'Default to auto approval; trusted environments ONLY'
complete -c i -n "__fish_i_using_subcommand start" -l allow-unsandboxed-shell -d 'Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies'
complete -c i -n "__fish_i_using_subcommand start" -l allow-all -d 'Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply'
complete -c i -n "__fish_i_using_subcommand start" -l ask
complete -c i -n "__fish_i_using_subcommand start" -l no-logo
complete -c i -n "__fish_i_using_subcommand start" -l no-statusline
complete -c i -n "__fish_i_using_subcommand start" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand start" -s V -l version -d 'Print version'
complete -c i -n "__fish_i_using_subcommand resume" -l config -d 'API config JSON, relative to launch directory' -r -F
complete -c i -n "__fish_i_using_subcommand resume" -s m -l model -d 'Model (or config.model / API_MODEL)' -r
complete -c i -n "__fish_i_using_subcommand resume" -l timeout -d 'Shell time cap in seconds (default: 120 unless the tool specifies a duration; 0 disables the cap)' -r
complete -c i -n "__fish_i_using_subcommand resume" -s C -l dir -d 'Workspace directory' -r -f -a "(__fish_complete_directories)"
complete -c i -n "__fish_i_using_subcommand resume" -l effort -d 'Thinking effort: auto, none, minimal, low, medium, high, xhigh, max (model dependent)' -r -f -a "auto\t''
none\t''
minimal\t''
low\t''
medium\t''
high\t''
xhigh\t''
max\t''"
complete -c i -n "__fish_i_using_subcommand resume" -l ask
complete -c i -n "__fish_i_using_subcommand resume" -l no-logo
complete -c i -n "__fish_i_using_subcommand resume" -l no-statusline
complete -c i -n "__fish_i_using_subcommand resume" -l allow-unsandboxed-shell -d 'Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies'
complete -c i -n "__fish_i_using_subcommand resume" -l allow-all -d 'Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply'
complete -c i -n "__fish_i_using_subcommand resume" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "list"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "install"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "enable"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "disable"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "update"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "remove"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "status"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "models"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "logout"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "serve"
complete -c i -n "__fish_i_using_subcommand plugins; and not __fish_seen_subcommand_from list install enable disable update remove status models logout serve reconnect" -f -a "reconnect"
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from list" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from install" -l package -r -F
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from install" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from enable" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from disable" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from update" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from remove" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from status" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from models" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from logout" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from serve" -l origin -r
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from serve" -l port -r
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from serve" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand plugins; and __fish_seen_subcommand_from reconnect" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand login" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand doctor" -l config -r -F
complete -c i -n "__fish_i_using_subcommand doctor" -l online
complete -c i -n "__fish_i_using_subcommand doctor" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand install" -l bin-dir -r -f -a "(__fish_complete_directories)"
complete -c i -n "__fish_i_using_subcommand install" -l sha256 -r
complete -c i -n "__fish_i_using_subcommand install" -l replace
complete -c i -n "__fish_i_using_subcommand install" -l add-to-path
complete -c i -n "__fish_i_using_subcommand install" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand setup" -l provider -r -f -a "deepseek\t''
openai\t''
responses\t''
openai-chat\t''
anthropic\t''
claude\t''
bailian-plan\t''
ark-plan\t''
hunyuan\t''
stepfun\t''
mimo\t''
longcat\t''
inclusionai\t''
ling\t''
meta\t''
muse\t''
gemini\t''
google\t''
xai\t''
grok\t''
qwen\t''
dashscope\t''
kimi\t''
moonshot\t''
kimi-global\t''
glm\t''
zhipu\t''
zai\t''
minimax\t''
minimax-global\t''
doubao\t''
ark\t''
mistral\t''
cohere\t''
groq\t''
openrouter\t''
siliconflow\t''
ollama\t''"
complete -c i -n "__fish_i_using_subcommand setup" -l url -r
complete -c i -n "__fish_i_using_subcommand setup" -l model -r
complete -c i -n "__fish_i_using_subcommand setup" -l key-env -r
complete -c i -n "__fish_i_using_subcommand setup" -l context-window -r
complete -c i -n "__fish_i_using_subcommand setup" -l key-stdin
complete -c i -n "__fish_i_using_subcommand setup" -l confirm
complete -c i -n "__fish_i_using_subcommand setup" -l migrate-builtins
complete -c i -n "__fish_i_using_subcommand setup" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand handoff" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand host" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand share" -l persistent
complete -c i -n "__fish_i_using_subcommand share" -l revoke
complete -c i -n "__fish_i_using_subcommand share" -s h -l help -d 'Print help'
complete -c i -n "__fish_i_using_subcommand join" -s h -l help -d 'Print help'
