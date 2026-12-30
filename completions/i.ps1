
using namespace System.Management.Automation
using namespace System.Management.Automation.Language

Register-ArgumentCompleter -Native -CommandName 'i' -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)

    $commandElements = $commandAst.CommandElements
    $command = @(
        'i'
        for ($i = 1; $i -lt $commandElements.Count; $i++) {
            $element = $commandElements[$i]
            if ($element -isnot [StringConstantExpressionAst] -or
                $element.StringConstantType -ne [StringConstantType]::BareWord -or
                $element.Value.StartsWith('-') -or
                $element.Value -eq $wordToComplete) {
                break
        }
        $element.Value
    }) -join ';'

    $completions = @(switch ($command) {
        'i' {
            [CompletionResult]::new('--fleet', '--fleet', [CompletionResultType]::ParameterName, 'Durable workspace threads: init NAME PLAN | run/status/cancel NAME | start/stop/resume/takeover NAME (detached static count/sum) | reconcile NAME [apply|receipts] (read-only by default) | results NAME [AFTER] | history NAME ID [AFTER] | pull/stream NAME WORKER | pool WORKER (stdin JSONL) | heartbeat/submit/expand NAME (stdin JSON) | control NAME ID EPOCH pause/resume/cancel/steer (steer: stdin JSON) | review NAME ID EPOCH accept/retry | fork NAME ID EPOCH | patch NAME stage/check/brief/approve/clean ID EPOCH')
            [CompletionResult]::new('--fleet-simulate', '--fleet-simulate', [CompletionResultType]::ParameterName, 'Run an offline synthetic fleet with 1..1000000 logical agents (no model requests)')
            [CompletionResult]::new('--fleet-simulate-evaluated', '--fleet-simulate-evaluated', [CompletionResultType]::ParameterName, 'Route offline synthetic workers by verified panel results (60+ mock requests, pattern 0 or 1; no network)')
            [CompletionResult]::new('--fleet-simulate-priced', '--fleet-simulate-priced', [CompletionResultType]::ParameterName, 'Offline synthetic fleet with a shared fixed-unit budget (no model requests)')
            [CompletionResult]::new('--fleet-simulate-limited', '--fleet-simulate-limited', [CompletionResultType]::ParameterName, 'Offline synthetic fleet with worker (1..4) and lease (1..128) ceilings; no model requests')
            [CompletionResult]::new('--goal-append-document', '--goal-append-document', [CompletionResultType]::ParameterName, 'Queue a local goal amendment with exact checkpoint and document digests; no model requests')
            [CompletionResult]::new('--config', '--config', [CompletionResultType]::ParameterName, 'API config JSON, relative to launch directory')
            [CompletionResult]::new('--provider-action', '--provider-action', [CompletionResultType]::ParameterName, 'Provider management JSON; no model generation; DELETE always asks')
            [CompletionResult]::new('--analyze', '--analyze', [CompletionResultType]::ParameterName, 'Run a named analysis plugin without changing the saved session')
            [CompletionResult]::new('--analysis-role', '--analysis-role', [CompletionResultType]::ParameterName, 'Restrict analysis to selected roles (repeatable)')
            [CompletionResult]::new('--api-key', '--api-key', [CompletionResultType]::ParameterName, 'API key directly (prefer over env var)')
            [CompletionResult]::new('--api-key-env', '--api-key-env', [CompletionResultType]::ParameterName, 'Credential environment variable name (default: API_KEY)')
            [CompletionResult]::new('--protocol', '--protocol', [CompletionResultType]::ParameterName, 'Provider adapter selector (default: openai; interpreted by provider worker)')
            [CompletionResult]::new('--plugins', '--plugins', [CompletionResultType]::ParameterName, 'Trusted plugin manifest, relative to launch directory')
            [CompletionResult]::new('--max-tokens', '--max-tokens', [CompletionResultType]::ParameterName, 'Maximum generated tokens per model call')
            [CompletionResult]::new('-m', '-m', [CompletionResultType]::ParameterName, 'Model (or config.model / API_MODEL)')
            [CompletionResult]::new('--model', '--model', [CompletionResultType]::ParameterName, 'Model (or config.model / API_MODEL)')
            [CompletionResult]::new('--fleet-task', '--fleet-task', [CompletionResultType]::ParameterName, 'Narrow fleet preferences for this task (requires user fleet.json)')
            [CompletionResult]::new('--agent-mode', '--agent-mode', [CompletionResultType]::ParameterName, 'Override this session''s agent mode for one task; never grants delegation')
            [CompletionResult]::new('--base-url', '--base-url', [CompletionResultType]::ParameterName, 'API base URL (or config.base_url / API_BASE_URL)')
            [CompletionResult]::new('--session', '--session', [CompletionResultType]::ParameterName, 'Session JSON file')
            [CompletionResult]::new('--session-name', '--session-name', [CompletionResultType]::ParameterName, 'Named session in WORKSPACE/.i/sessions')
            [CompletionResult]::new('--sessions', '--sessions', [CompletionResultType]::ParameterName, 'sessions')
            [CompletionResult]::new('--history-start', '--history-start', [CompletionResultType]::ParameterName, 'Zero-based start for --sessions page or search')
            [CompletionResult]::new('--history-query', '--history-query', [CompletionResultType]::ParameterName, 'Literal text for --sessions search (strings and text parts only); up to 4096 records per page')
            [CompletionResult]::new('--session-bundle', '--session-bundle', [CompletionResultType]::ParameterName, 'Directory for session backup or restore')
            [CompletionResult]::new('--cleanup-age-hours', '--cleanup-age-hours', [CompletionResultType]::ParameterName, 'Minimum age of stale journals in hours (at least 24)')
            [CompletionResult]::new('--cleanup-keep-mib', '--cleanup-keep-mib', [CompletionResultType]::ParameterName, 'Keep up to this many MiB of eligible stale journals, oldest removed first')
            [CompletionResult]::new('--task-card', '--task-card', [CompletionResultType]::ParameterName, 'task-card')
            [CompletionResult]::new('--task-card-file', '--task-card-file', [CompletionResultType]::ParameterName, 'Local JSON task card to save')
            [CompletionResult]::new('--fork-session', '--fork-session', [CompletionResultType]::ParameterName, 'fork-session')
            [CompletionResult]::new('--fork-at', '--fork-at', [CompletionResultType]::ParameterName, 'fork-at')
            [CompletionResult]::new('--fork-worktree', '--fork-worktree', [CompletionResultType]::ParameterName, 'fork-worktree')
            [CompletionResult]::new('--export-to', '--export-to', [CompletionResultType]::ParameterName, 'export-to')
            [CompletionResult]::new('--export-evidence', '--export-evidence', [CompletionResultType]::ParameterName, 'export-evidence')
            [CompletionResult]::new('--session-context', '--session-context', [CompletionResultType]::ParameterName, 'session-context')
            [CompletionResult]::new('--file-rewind', '--file-rewind', [CompletionResultType]::ParameterName, 'file-rewind')
            [CompletionResult]::new('--rewind-id', '--rewind-id', [CompletionResultType]::ParameterName, 'rewind-id')
            [CompletionResult]::new('--verify', '--verify', [CompletionResultType]::ParameterName, 'Run an explicitly selected JSON verification plan after the proposed final answer')
            [CompletionResult]::new('--handoff-dir', '--handoff-dir', [CompletionResultType]::ParameterName, 'Export selected project context to a new directory')
            [CompletionResult]::new('--handoff-file', '--handoff-file', [CompletionResultType]::ParameterName, 'Workspace-relative file to include in a handoff (repeatable)')
            [CompletionResult]::new('--handoff-check', '--handoff-check', [CompletionResultType]::ParameterName, 'Verify a handoff directory without importing or executing anything')
            [CompletionResult]::new('--task-report', '--task-report', [CompletionResultType]::ParameterName, 'Write local task timing and usage to a new JSON file')
            [CompletionResult]::new('--memory', '--memory', [CompletionResultType]::ParameterName, 'Manage private notes for the current workspace without making model requests')
            [CompletionResult]::new('--memory-id', '--memory-id', [CompletionResultType]::ParameterName, 'Private memory ID for show or delete')
            [CompletionResult]::new('--memory-title', '--memory-title', [CompletionResultType]::ParameterName, 'Title for a new private memory')
            [CompletionResult]::new('--memory-file', '--memory-file', [CompletionResultType]::ParameterName, 'Local UTF-8 text file for a new private memory')
            [CompletionResult]::new('--use-memory', '--use-memory', [CompletionResultType]::ParameterName, 'Send an explicitly selected private memory to the model for this task only (repeatable, max 4)')
            [CompletionResult]::new('--max-steps', '--max-steps', [CompletionResultType]::ParameterName, 'max-steps')
            [CompletionResult]::new('--timeout', '--timeout', [CompletionResultType]::ParameterName, 'Shell time cap in seconds (default: 120 unless the tool specifies a duration; 0 disables the cap)')
            [CompletionResult]::new('-C', '-C ', [CompletionResultType]::ParameterName, 'Workspace directory')
            [CompletionResult]::new('--dir', '--dir', [CompletionResultType]::ParameterName, 'Workspace directory')
            [CompletionResult]::new('--effort', '--effort', [CompletionResultType]::ParameterName, 'Thinking effort: auto, none, minimal, low, medium, high, xhigh, max (model dependent)')
            [CompletionResult]::new('--image', '--image', [CompletionResultType]::ParameterName, 'Workspace-relative image (repeatable, max 8)')
            [CompletionResult]::new('--build-version', '--build-version', [CompletionResultType]::ParameterName, 'Print the version and installed binary build fingerprint')
            [CompletionResult]::new('--clean-disk', '--clean-disk', [CompletionResultType]::ParameterName, 'Preview removable workspace session storage')
            [CompletionResult]::new('--orphan-images', '--orphan-images', [CompletionResultType]::ParameterName, 'Include verified unreferenced image blobs older than the retention period')
            [CompletionResult]::new('--apply-cleanup', '--apply-cleanup', [CompletionResultType]::ParameterName, 'Ask for confirmation and remove eligible stale files')
            [CompletionResult]::new('--session-export', '--session-export', [CompletionResultType]::ParameterName, 'session-export')
            [CompletionResult]::new('--handoff-card', '--handoff-card', [CompletionResultType]::ParameterName, 'Explicitly include the selected session''s task card')
            [CompletionResult]::new('--handoff-allow-private-card', '--handoff-allow-private-card', [CompletionResultType]::ParameterName, 'Allow exporting a task card from a session that used private memory; review it first')
            [CompletionResult]::new('--no-project-instructions', '--no-project-instructions', [CompletionResultType]::ParameterName, 'Do not load the workspace-root AGENTS.md for this task')
            [CompletionResult]::new('--report-blockers', '--report-blockers', [CompletionResultType]::ParameterName, 'Allow the model to record local blocker categories')
            [CompletionResult]::new('--private-turn', '--private-turn', [CompletionResultType]::ParameterName, 'Read existing session context but do not save this task to session history or output archives')
            [CompletionResult]::new('--yolo', '--yolo', [CompletionResultType]::ParameterName, 'Default to auto approval; trusted environments ONLY')
            [CompletionResult]::new('--dangerously-skip-permissions', '--dangerously-skip-permissions', [CompletionResultType]::ParameterName, 'Default to auto approval; trusted environments ONLY')
            [CompletionResult]::new('--allow-unsandboxed-shell', '--allow-unsandboxed-shell', [CompletionResultType]::ParameterName, 'Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies')
            [CompletionResult]::new('--allow-all', '--allow-all', [CompletionResultType]::ParameterName, 'Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('-V', '-V ', [CompletionResultType]::ParameterName, 'Print version')
            [CompletionResult]::new('--version', '--version', [CompletionResultType]::ParameterName, 'Print version')
            [CompletionResult]::new('start', 'start', [CompletionResultType]::ParameterValue, 'Open the interactive console')
            [CompletionResult]::new('resume', 'resume', [CompletionResultType]::ParameterValue, 'Resume a session')
            [CompletionResult]::new('plugins', 'plugins', [CompletionResultType]::ParameterValue, 'Manage plugins')
            [CompletionResult]::new('login', 'login', [CompletionResultType]::ParameterValue, 'Connect a provider')
            [CompletionResult]::new('doctor', 'doctor', [CompletionResultType]::ParameterValue, 'Check configuration')
            [CompletionResult]::new('install', 'install', [CompletionResultType]::ParameterValue, 'Install the CLI')
            [CompletionResult]::new('setup', 'setup', [CompletionResultType]::ParameterValue, 'Configure a provider')
            [CompletionResult]::new('handoff', 'handoff', [CompletionResultType]::ParameterValue, 'Manage handoffs')
            [CompletionResult]::new('host', 'host', [CompletionResultType]::ParameterValue, 'Manage a session host')
            [CompletionResult]::new('share', 'share', [CompletionResultType]::ParameterValue, 'Share a session')
            [CompletionResult]::new('join', 'join', [CompletionResultType]::ParameterValue, 'Join a shared session')
            break
        }
        'i;start' {
            [CompletionResult]::new('--fleet', '--fleet', [CompletionResultType]::ParameterName, 'Durable workspace threads: init NAME PLAN | run/status/cancel NAME | start/stop/resume/takeover NAME (detached static count/sum) | reconcile NAME [apply|receipts] (read-only by default) | results NAME [AFTER] | history NAME ID [AFTER] | pull/stream NAME WORKER | pool WORKER (stdin JSONL) | heartbeat/submit/expand NAME (stdin JSON) | control NAME ID EPOCH pause/resume/cancel/steer (steer: stdin JSON) | review NAME ID EPOCH accept/retry | fork NAME ID EPOCH | patch NAME stage/check/brief/approve/clean ID EPOCH')
            [CompletionResult]::new('--fleet-simulate', '--fleet-simulate', [CompletionResultType]::ParameterName, 'Run an offline synthetic fleet with 1..1000000 logical agents (no model requests)')
            [CompletionResult]::new('--fleet-simulate-evaluated', '--fleet-simulate-evaluated', [CompletionResultType]::ParameterName, 'Route offline synthetic workers by verified panel results (60+ mock requests, pattern 0 or 1; no network)')
            [CompletionResult]::new('--fleet-simulate-priced', '--fleet-simulate-priced', [CompletionResultType]::ParameterName, 'Offline synthetic fleet with a shared fixed-unit budget (no model requests)')
            [CompletionResult]::new('--fleet-simulate-limited', '--fleet-simulate-limited', [CompletionResultType]::ParameterName, 'Offline synthetic fleet with worker (1..4) and lease (1..128) ceilings; no model requests')
            [CompletionResult]::new('--goal-append-document', '--goal-append-document', [CompletionResultType]::ParameterName, 'Queue a local goal amendment with exact checkpoint and document digests; no model requests')
            [CompletionResult]::new('--config', '--config', [CompletionResultType]::ParameterName, 'API config JSON, relative to launch directory')
            [CompletionResult]::new('--provider-action', '--provider-action', [CompletionResultType]::ParameterName, 'Provider management JSON; no model generation; DELETE always asks')
            [CompletionResult]::new('--analyze', '--analyze', [CompletionResultType]::ParameterName, 'Run a named analysis plugin without changing the saved session')
            [CompletionResult]::new('--analysis-role', '--analysis-role', [CompletionResultType]::ParameterName, 'Restrict analysis to selected roles (repeatable)')
            [CompletionResult]::new('--api-key', '--api-key', [CompletionResultType]::ParameterName, 'API key directly (prefer over env var)')
            [CompletionResult]::new('--api-key-env', '--api-key-env', [CompletionResultType]::ParameterName, 'Credential environment variable name (default: API_KEY)')
            [CompletionResult]::new('--protocol', '--protocol', [CompletionResultType]::ParameterName, 'Provider adapter selector (default: openai; interpreted by provider worker)')
            [CompletionResult]::new('--plugins', '--plugins', [CompletionResultType]::ParameterName, 'Trusted plugin manifest, relative to launch directory')
            [CompletionResult]::new('--max-tokens', '--max-tokens', [CompletionResultType]::ParameterName, 'Maximum generated tokens per model call')
            [CompletionResult]::new('-m', '-m', [CompletionResultType]::ParameterName, 'Model (or config.model / API_MODEL)')
            [CompletionResult]::new('--model', '--model', [CompletionResultType]::ParameterName, 'Model (or config.model / API_MODEL)')
            [CompletionResult]::new('--fleet-task', '--fleet-task', [CompletionResultType]::ParameterName, 'Narrow fleet preferences for this task (requires user fleet.json)')
            [CompletionResult]::new('--agent-mode', '--agent-mode', [CompletionResultType]::ParameterName, 'Override this session''s agent mode for one task; never grants delegation')
            [CompletionResult]::new('--base-url', '--base-url', [CompletionResultType]::ParameterName, 'API base URL (or config.base_url / API_BASE_URL)')
            [CompletionResult]::new('--session', '--session', [CompletionResultType]::ParameterName, 'Session JSON file')
            [CompletionResult]::new('--session-name', '--session-name', [CompletionResultType]::ParameterName, 'Named session in WORKSPACE/.i/sessions')
            [CompletionResult]::new('--sessions', '--sessions', [CompletionResultType]::ParameterName, 'sessions')
            [CompletionResult]::new('--history-start', '--history-start', [CompletionResultType]::ParameterName, 'Zero-based start for --sessions page or search')
            [CompletionResult]::new('--history-query', '--history-query', [CompletionResultType]::ParameterName, 'Literal text for --sessions search (strings and text parts only); up to 4096 records per page')
            [CompletionResult]::new('--session-bundle', '--session-bundle', [CompletionResultType]::ParameterName, 'Directory for session backup or restore')
            [CompletionResult]::new('--cleanup-age-hours', '--cleanup-age-hours', [CompletionResultType]::ParameterName, 'Minimum age of stale journals in hours (at least 24)')
            [CompletionResult]::new('--cleanup-keep-mib', '--cleanup-keep-mib', [CompletionResultType]::ParameterName, 'Keep up to this many MiB of eligible stale journals, oldest removed first')
            [CompletionResult]::new('--task-card', '--task-card', [CompletionResultType]::ParameterName, 'task-card')
            [CompletionResult]::new('--task-card-file', '--task-card-file', [CompletionResultType]::ParameterName, 'Local JSON task card to save')
            [CompletionResult]::new('--fork-session', '--fork-session', [CompletionResultType]::ParameterName, 'fork-session')
            [CompletionResult]::new('--fork-at', '--fork-at', [CompletionResultType]::ParameterName, 'fork-at')
            [CompletionResult]::new('--fork-worktree', '--fork-worktree', [CompletionResultType]::ParameterName, 'fork-worktree')
            [CompletionResult]::new('--export-to', '--export-to', [CompletionResultType]::ParameterName, 'export-to')
            [CompletionResult]::new('--export-evidence', '--export-evidence', [CompletionResultType]::ParameterName, 'export-evidence')
            [CompletionResult]::new('--session-context', '--session-context', [CompletionResultType]::ParameterName, 'session-context')
            [CompletionResult]::new('--file-rewind', '--file-rewind', [CompletionResultType]::ParameterName, 'file-rewind')
            [CompletionResult]::new('--rewind-id', '--rewind-id', [CompletionResultType]::ParameterName, 'rewind-id')
            [CompletionResult]::new('--verify', '--verify', [CompletionResultType]::ParameterName, 'Run an explicitly selected JSON verification plan after the proposed final answer')
            [CompletionResult]::new('--handoff-dir', '--handoff-dir', [CompletionResultType]::ParameterName, 'Export selected project context to a new directory')
            [CompletionResult]::new('--handoff-file', '--handoff-file', [CompletionResultType]::ParameterName, 'Workspace-relative file to include in a handoff (repeatable)')
            [CompletionResult]::new('--handoff-check', '--handoff-check', [CompletionResultType]::ParameterName, 'Verify a handoff directory without importing or executing anything')
            [CompletionResult]::new('--task-report', '--task-report', [CompletionResultType]::ParameterName, 'Write local task timing and usage to a new JSON file')
            [CompletionResult]::new('--memory', '--memory', [CompletionResultType]::ParameterName, 'Manage private notes for the current workspace without making model requests')
            [CompletionResult]::new('--memory-id', '--memory-id', [CompletionResultType]::ParameterName, 'Private memory ID for show or delete')
            [CompletionResult]::new('--memory-title', '--memory-title', [CompletionResultType]::ParameterName, 'Title for a new private memory')
            [CompletionResult]::new('--memory-file', '--memory-file', [CompletionResultType]::ParameterName, 'Local UTF-8 text file for a new private memory')
            [CompletionResult]::new('--use-memory', '--use-memory', [CompletionResultType]::ParameterName, 'Send an explicitly selected private memory to the model for this task only (repeatable, max 4)')
            [CompletionResult]::new('--max-steps', '--max-steps', [CompletionResultType]::ParameterName, 'max-steps')
            [CompletionResult]::new('--timeout', '--timeout', [CompletionResultType]::ParameterName, 'Shell time cap in seconds (default: 120 unless the tool specifies a duration; 0 disables the cap)')
            [CompletionResult]::new('-C', '-C ', [CompletionResultType]::ParameterName, 'Workspace directory')
            [CompletionResult]::new('--dir', '--dir', [CompletionResultType]::ParameterName, 'Workspace directory')
            [CompletionResult]::new('--effort', '--effort', [CompletionResultType]::ParameterName, 'Thinking effort: auto, none, minimal, low, medium, high, xhigh, max (model dependent)')
            [CompletionResult]::new('--image', '--image', [CompletionResultType]::ParameterName, 'Workspace-relative image (repeatable, max 8)')
            [CompletionResult]::new('--bin', '--bin', [CompletionResultType]::ParameterName, 'bin')
            [CompletionResult]::new('--task', '--task', [CompletionResultType]::ParameterName, 'task')
            [CompletionResult]::new('--build-version', '--build-version', [CompletionResultType]::ParameterName, 'Print the version and installed binary build fingerprint')
            [CompletionResult]::new('--clean-disk', '--clean-disk', [CompletionResultType]::ParameterName, 'Preview removable workspace session storage')
            [CompletionResult]::new('--orphan-images', '--orphan-images', [CompletionResultType]::ParameterName, 'Include verified unreferenced image blobs older than the retention period')
            [CompletionResult]::new('--apply-cleanup', '--apply-cleanup', [CompletionResultType]::ParameterName, 'Ask for confirmation and remove eligible stale files')
            [CompletionResult]::new('--session-export', '--session-export', [CompletionResultType]::ParameterName, 'session-export')
            [CompletionResult]::new('--handoff-card', '--handoff-card', [CompletionResultType]::ParameterName, 'Explicitly include the selected session''s task card')
            [CompletionResult]::new('--handoff-allow-private-card', '--handoff-allow-private-card', [CompletionResultType]::ParameterName, 'Allow exporting a task card from a session that used private memory; review it first')
            [CompletionResult]::new('--no-project-instructions', '--no-project-instructions', [CompletionResultType]::ParameterName, 'Do not load the workspace-root AGENTS.md for this task')
            [CompletionResult]::new('--report-blockers', '--report-blockers', [CompletionResultType]::ParameterName, 'Allow the model to record local blocker categories')
            [CompletionResult]::new('--private-turn', '--private-turn', [CompletionResultType]::ParameterName, 'Read existing session context but do not save this task to session history or output archives')
            [CompletionResult]::new('--yolo', '--yolo', [CompletionResultType]::ParameterName, 'Default to auto approval; trusted environments ONLY')
            [CompletionResult]::new('--dangerously-skip-permissions', '--dangerously-skip-permissions', [CompletionResultType]::ParameterName, 'Default to auto approval; trusted environments ONLY')
            [CompletionResult]::new('--allow-unsandboxed-shell', '--allow-unsandboxed-shell', [CompletionResultType]::ParameterName, 'Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies')
            [CompletionResult]::new('--allow-all', '--allow-all', [CompletionResultType]::ParameterName, 'Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply')
            [CompletionResult]::new('--ask', '--ask', [CompletionResultType]::ParameterName, 'ask')
            [CompletionResult]::new('--no-logo', '--no-logo', [CompletionResultType]::ParameterName, 'no-logo')
            [CompletionResult]::new('--no-statusline', '--no-statusline', [CompletionResultType]::ParameterName, 'no-statusline')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('-V', '-V ', [CompletionResultType]::ParameterName, 'Print version')
            [CompletionResult]::new('--version', '--version', [CompletionResultType]::ParameterName, 'Print version')
            break
        }
        'i;resume' {
            [CompletionResult]::new('--config', '--config', [CompletionResultType]::ParameterName, 'API config JSON, relative to launch directory')
            [CompletionResult]::new('-m', '-m', [CompletionResultType]::ParameterName, 'Model (or config.model / API_MODEL)')
            [CompletionResult]::new('--model', '--model', [CompletionResultType]::ParameterName, 'Model (or config.model / API_MODEL)')
            [CompletionResult]::new('--timeout', '--timeout', [CompletionResultType]::ParameterName, 'Shell time cap in seconds (default: 120 unless the tool specifies a duration; 0 disables the cap)')
            [CompletionResult]::new('-C', '-C ', [CompletionResultType]::ParameterName, 'Workspace directory')
            [CompletionResult]::new('--dir', '--dir', [CompletionResultType]::ParameterName, 'Workspace directory')
            [CompletionResult]::new('--effort', '--effort', [CompletionResultType]::ParameterName, 'Thinking effort: auto, none, minimal, low, medium, high, xhigh, max (model dependent)')
            [CompletionResult]::new('--ask', '--ask', [CompletionResultType]::ParameterName, 'ask')
            [CompletionResult]::new('--no-logo', '--no-logo', [CompletionResultType]::ParameterName, 'no-logo')
            [CompletionResult]::new('--no-statusline', '--no-statusline', [CompletionResultType]::ParameterName, 'no-statusline')
            [CompletionResult]::new('--allow-unsandboxed-shell', '--allow-unsandboxed-shell', [CompletionResultType]::ParameterName, 'Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies')
            [CompletionResult]::new('--allow-all', '--allow-all', [CompletionResultType]::ParameterName, 'Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('list', 'list', [CompletionResultType]::ParameterValue, 'list')
            [CompletionResult]::new('install', 'install', [CompletionResultType]::ParameterValue, 'install')
            [CompletionResult]::new('enable', 'enable', [CompletionResultType]::ParameterValue, 'enable')
            [CompletionResult]::new('disable', 'disable', [CompletionResultType]::ParameterValue, 'disable')
            [CompletionResult]::new('update', 'update', [CompletionResultType]::ParameterValue, 'update')
            [CompletionResult]::new('remove', 'remove', [CompletionResultType]::ParameterValue, 'remove')
            [CompletionResult]::new('status', 'status', [CompletionResultType]::ParameterValue, 'status')
            [CompletionResult]::new('models', 'models', [CompletionResultType]::ParameterValue, 'models')
            [CompletionResult]::new('logout', 'logout', [CompletionResultType]::ParameterValue, 'logout')
            [CompletionResult]::new('serve', 'serve', [CompletionResultType]::ParameterValue, 'serve')
            [CompletionResult]::new('reconnect', 'reconnect', [CompletionResultType]::ParameterValue, 'reconnect')
            break
        }
        'i;plugins;list' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;install' {
            [CompletionResult]::new('--package', '--package', [CompletionResultType]::ParameterName, 'package')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;enable' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;disable' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;update' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;remove' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;status' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;models' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;logout' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;serve' {
            [CompletionResult]::new('--origin', '--origin', [CompletionResultType]::ParameterName, 'origin')
            [CompletionResult]::new('--port', '--port', [CompletionResultType]::ParameterName, 'port')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;plugins;reconnect' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;login' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;doctor' {
            [CompletionResult]::new('--config', '--config', [CompletionResultType]::ParameterName, 'config')
            [CompletionResult]::new('--online', '--online', [CompletionResultType]::ParameterName, 'online')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;install' {
            [CompletionResult]::new('--bin-dir', '--bin-dir', [CompletionResultType]::ParameterName, 'bin-dir')
            [CompletionResult]::new('--sha256', '--sha256', [CompletionResultType]::ParameterName, 'sha256')
            [CompletionResult]::new('--replace', '--replace', [CompletionResultType]::ParameterName, 'replace')
            [CompletionResult]::new('--add-to-path', '--add-to-path', [CompletionResultType]::ParameterName, 'add-to-path')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;setup' {
            [CompletionResult]::new('--provider', '--provider', [CompletionResultType]::ParameterName, 'provider')
            [CompletionResult]::new('--url', '--url', [CompletionResultType]::ParameterName, 'url')
            [CompletionResult]::new('--model', '--model', [CompletionResultType]::ParameterName, 'model')
            [CompletionResult]::new('--key-env', '--key-env', [CompletionResultType]::ParameterName, 'key-env')
            [CompletionResult]::new('--context-window', '--context-window', [CompletionResultType]::ParameterName, 'context-window')
            [CompletionResult]::new('--key-stdin', '--key-stdin', [CompletionResultType]::ParameterName, 'key-stdin')
            [CompletionResult]::new('--confirm', '--confirm', [CompletionResultType]::ParameterName, 'confirm')
            [CompletionResult]::new('--migrate-builtins', '--migrate-builtins', [CompletionResultType]::ParameterName, 'migrate-builtins')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;handoff' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;host' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;share' {
            [CompletionResult]::new('--persistent', '--persistent', [CompletionResultType]::ParameterName, 'persistent')
            [CompletionResult]::new('--revoke', '--revoke', [CompletionResultType]::ParameterName, 'revoke')
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
        'i;join' {
            [CompletionResult]::new('-h', '-h', [CompletionResultType]::ParameterName, 'Print help')
            [CompletionResult]::new('--help', '--help', [CompletionResultType]::ParameterName, 'Print help')
            break
        }
    })

    $completions.Where{ $_.CompletionText -like "$wordToComplete*" } |
        Sort-Object -Property ListItemText
}
