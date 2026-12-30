#compdef i

autoload -U is-at-least

_i() {
    typeset -A opt_args
    typeset -a _arguments_options
    local ret=1

    if is-at-least 5.2; then
        _arguments_options=(-s -S -C)
    else
        _arguments_options=(-s -C)
    fi

    local context curcontext="$curcontext" state line
    _arguments "${_arguments_options[@]}" : \
'*--fleet[Durable workspace threads\: init NAME PLAN | run/status/cancel NAME | start/stop/resume/takeover NAME (detached static count/sum) | reconcile NAME \[apply|receipts\] (read-only by default) | results NAME \[AFTER\] | history NAME ID \[AFTER\] | pull/stream NAME WORKER | pool WORKER (stdin JSONL) | heartbeat/submit/expand NAME (stdin JSON) | control NAME ID EPOCH pause/resume/cancel/steer (steer\: stdin JSON) | review NAME ID EPOCH accept/retry | fork NAME ID EPOCH | patch NAME stage/check/brief/approve/clean ID EPOCH]:ACTION:_default:ACTION:_default' \
'--fleet-simulate[Run an offline synthetic fleet with 1..1000000 logical agents (no model requests)]:AGENTS:_default' \
'*--fleet-simulate-evaluated[Route offline synthetic workers by verified panel results (60+ mock requests, pattern 0 or 1; no network)]:AGENTS:_default:AGENTS:_default:AGENTS:_default' \
'*--fleet-simulate-priced[Offline synthetic fleet with a shared fixed-unit budget (no model requests)]:AGENTS:_default:AGENTS:_default:AGENTS:_default:AGENTS:_default' \
'*--fleet-simulate-limited[Offline synthetic fleet with worker (1..4) and lease (1..128) ceilings; no model requests]:AGENTS:_default:AGENTS:_default:AGENTS:_default:AGENTS:_default:AGENTS:_default:AGENTS:_default' \
'*--goal-append-document[Queue a local goal amendment with exact checkpoint and document digests; no model requests]:GOAL_JSON:_default:GOAL_JSON:_default:GOAL_JSON:_default:GOAL_JSON:_default' \
'--config[API config JSON, relative to launch directory]:CONFIG:_files' \
'(--image --session --session-name --sessions)--provider-action[Provider management JSON; no model generation; DELETE always asks]:PROVIDER_ACTION:_default' \
'(--image --provider-action --sessions)--analyze[Run a named analysis plugin without changing the saved session]:ANALYZE:_default' \
'*--analysis-role[Restrict analysis to selected roles (repeatable)]:ANALYSIS_ROLE:(user assistant tool)' \
'--api-key[API key directly (prefer over env var)]:API_KEY:_default' \
'--api-key-env[Credential environment variable name (default\: API_KEY)]:API_KEY_ENV:_default' \
'--protocol[Provider adapter selector (default\: openai; interpreted by provider worker)]:PROTOCOL:_default' \
'--plugins[Trusted plugin manifest, relative to launch directory]:PLUGINS:_files' \
'--max-tokens[Maximum generated tokens per model call]:MAX_TOKENS:_default' \
'-m+[Model (or config.model / API_MODEL)]:MODEL:_default' \
'--model[Model (or config.model / API_MODEL)]:MODEL:_default' \
'--fleet-task[Narrow fleet preferences for this task (requires user fleet.json)]:JSON:_default' \
'--agent-mode[Override this session'\''s agent mode for one task; never grants delegation]:auto|solo|parallel|fleet:_default' \
'--base-url[API base URL (or config.base_url / API_BASE_URL)]:BASE_URL:_default' \
'(--session-name)--session[Session JSON file]:SESSION:_files' \
'--session-name[Named session in WORKSPACE/.i/sessions]:SESSION_NAME:_default' \
'(--clean-disk --provider-action --analyze)--sessions[]:SESSIONS:(list show delete backup restore page search verify-history reindex-history)' \
'--history-start[Zero-based start for --sessions page or search]:HISTORY_START:_default' \
'--history-query[Literal text for --sessions search (strings and text parts only); up to 4096 records per page]:HISTORY_QUERY:_default' \
'--session-bundle[Directory for session backup or restore]:SESSION_BUNDLE:_files' \
'--cleanup-age-hours[Minimum age of stale journals in hours (at least 24)]:CLEANUP_AGE_HOURS:_default' \
'--cleanup-keep-mib[Keep up to this many MiB of eligible stale journals, oldest removed first]:CLEANUP_KEEP_MIB:_default' \
'(--sessions --clean-disk --provider-action --analyze --verify)--task-card[]:TASK_CARD:(show set clear)' \
'--task-card-file[Local JSON task card to save]:TASK_CARD_FILE:_files' \
'(--image --sessions --clean-disk --analyze --provider-action --task-card)--fork-session[]:FORK_SESSION:_files' \
'--fork-at[]:FORK_AT:_default' \
'(--image --sessions --clean-disk --fork-session --provider-action --analyze --task-card)--fork-worktree[]:FORK_WORKTREE:_default' \
'--export-to[]:EXPORT_TO:_files' \
'*--export-evidence[]:EXPORT_EVIDENCE:_default' \
'(--image --sessions --fork-session --provider-action --analyze --task-card)--session-context[]:SESSION_CONTEXT:(show undo diff diff1 diff2 diff3 diff4)' \
'(--image --sessions --fork-session --session-context --provider-action --analyze --task-card)--file-rewind[]:FILE_REWIND:(list preview apply)' \
'--rewind-id[]:REWIND_ID:_default' \
'(--sessions --clean-disk --provider-action --analyze)--verify[Run an explicitly selected JSON verification plan after the proposed final answer]:VERIFY:_files' \
'(--sessions --clean-disk --task-card --provider-action --analyze --verify --task-report --handoff-check)--handoff-dir[Export selected project context to a new directory]:HANDOFF_DIR:_files' \
'*--handoff-file[Workspace-relative file to include in a handoff (repeatable)]:HANDOFF_FILE:_files' \
'(--sessions --session --session-name --clean-disk --task-card --provider-action --analyze --verify --task-report)--handoff-check[Verify a handoff directory without importing or executing anything]:HANDOFF_CHECK:_files' \
'(--sessions --clean-disk --task-card --provider-action --analyze)--task-report[Write local task timing and usage to a new JSON file]:TASK_REPORT:_files' \
'(--task-card --sessions --clean-disk --handoff-dir --handoff-check --provider-action --analyze --verify --task-report --session --session-name --use-memory)--memory[Manage private notes for the current workspace without making model requests]:MEMORY:(add list show delete)' \
'--memory-id[Private memory ID for show or delete]:MEMORY_ID:_default' \
'--memory-title[Title for a new private memory]:MEMORY_TITLE:_default' \
'--memory-file[Local UTF-8 text file for a new private memory]:MEMORY_FILE:_files' \
'(--sessions --clean-disk --task-card --handoff-dir --handoff-check --provider-action --analyze --memory)*--use-memory[Send an explicitly selected private memory to the model for this task only (repeatable, max 4)]:USE_MEMORY:_default' \
'--max-steps[]:MAX_STEPS:_default' \
'--timeout[Shell time cap in seconds (default\: 120 unless the tool specifies a duration; 0 disables the cap)]:TIMEOUT:_default' \
'-C+[Workspace directory]:DIR:_files -/' \
'--dir[Workspace directory]:DIR:_files -/' \
'--effort[Thinking effort\: auto, none, minimal, low, medium, high, xhigh, max (model dependent)]:EFFORT:(auto none minimal low medium high xhigh max)' \
'*--image[Workspace-relative image (repeatable, max 8)]:IMAGES:_files' \
'--build-version[Print the version and installed binary build fingerprint]' \
'(--session --session-name --sessions --provider-action --analyze)--clean-disk[Preview removable workspace session storage]' \
'--orphan-images[Include verified unreferenced image blobs older than the retention period]' \
'--apply-cleanup[Ask for confirmation and remove eligible stale files]' \
'(--image --sessions --clean-disk --fork-session --fork-worktree --provider-action --analyze --task-card)--session-export[]' \
'--handoff-card[Explicitly include the selected session'\''s task card]' \
'--handoff-allow-private-card[Allow exporting a task card from a session that used private memory; review it first]' \
'--no-project-instructions[Do not load the workspace-root AGENTS.md for this task]' \
'--report-blockers[Allow the model to record local blocker categories]' \
'(--sessions --clean-disk --task-card --handoff-dir --handoff-check --provider-action --analyze --memory)--private-turn[Read existing session context but do not save this task to session history or output archives]' \
'--yolo[Default to auto approval; trusted environments ONLY]' \
'--dangerously-skip-permissions[Default to auto approval; trusted environments ONLY]' \
'--allow-unsandboxed-shell[Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies]' \
'--allow-all[Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply]' \
'-h[Print help]' \
'--help[Print help]' \
'-V[Print version]' \
'--version[Print version]' \
":: :_i_commands" \
"*::: :->i" \
&& ret=0
    case $state in
    (i)
        words=($line[1] "${words[@]}")
        (( CURRENT += 1 ))
        curcontext="${curcontext%:*:*}:i-command-$line[1]:"
        case $line[1] in
            (start)
_arguments "${_arguments_options[@]}" : \
'*--fleet[Durable workspace threads\: init NAME PLAN | run/status/cancel NAME | start/stop/resume/takeover NAME (detached static count/sum) | reconcile NAME \[apply|receipts\] (read-only by default) | results NAME \[AFTER\] | history NAME ID \[AFTER\] | pull/stream NAME WORKER | pool WORKER (stdin JSONL) | heartbeat/submit/expand NAME (stdin JSON) | control NAME ID EPOCH pause/resume/cancel/steer (steer\: stdin JSON) | review NAME ID EPOCH accept/retry | fork NAME ID EPOCH | patch NAME stage/check/brief/approve/clean ID EPOCH]:ACTION:_default:ACTION:_default' \
'--fleet-simulate[Run an offline synthetic fleet with 1..1000000 logical agents (no model requests)]:AGENTS:_default' \
'*--fleet-simulate-evaluated[Route offline synthetic workers by verified panel results (60+ mock requests, pattern 0 or 1; no network)]:AGENTS:_default:AGENTS:_default:AGENTS:_default' \
'*--fleet-simulate-priced[Offline synthetic fleet with a shared fixed-unit budget (no model requests)]:AGENTS:_default:AGENTS:_default:AGENTS:_default:AGENTS:_default' \
'*--fleet-simulate-limited[Offline synthetic fleet with worker (1..4) and lease (1..128) ceilings; no model requests]:AGENTS:_default:AGENTS:_default:AGENTS:_default:AGENTS:_default:AGENTS:_default:AGENTS:_default' \
'*--goal-append-document[Queue a local goal amendment with exact checkpoint and document digests; no model requests]:GOAL_JSON:_default:GOAL_JSON:_default:GOAL_JSON:_default:GOAL_JSON:_default' \
'--config[API config JSON, relative to launch directory]:CONFIG:_files' \
'(--task --image --session --session-name --sessions)--provider-action[Provider management JSON; no model generation; DELETE always asks]:PROVIDER_ACTION:_default' \
'(--task --image --provider-action --sessions)--analyze[Run a named analysis plugin without changing the saved session]:ANALYZE:_default' \
'*--analysis-role[Restrict analysis to selected roles (repeatable)]:ANALYSIS_ROLE:(user assistant tool)' \
'--api-key[API key directly (prefer over env var)]:API_KEY:_default' \
'--api-key-env[Credential environment variable name (default\: API_KEY)]:API_KEY_ENV:_default' \
'--protocol[Provider adapter selector (default\: openai; interpreted by provider worker)]:PROTOCOL:_default' \
'--plugins[Trusted plugin manifest, relative to launch directory]:PLUGINS:_files' \
'--max-tokens[Maximum generated tokens per model call]:MAX_TOKENS:_default' \
'-m+[Model (or config.model / API_MODEL)]:MODEL:_default' \
'--model[Model (or config.model / API_MODEL)]:MODEL:_default' \
'--fleet-task[Narrow fleet preferences for this task (requires user fleet.json)]:JSON:_default' \
'--agent-mode[Override this session'\''s agent mode for one task; never grants delegation]:auto|solo|parallel|fleet:_default' \
'--base-url[API base URL (or config.base_url / API_BASE_URL)]:BASE_URL:_default' \
'(--session-name)--session[Session JSON file]:SESSION:_files' \
'--session-name[Named session in WORKSPACE/.i/sessions]:SESSION_NAME:_default' \
'(--task --clean-disk --provider-action --analyze)--sessions[]:SESSIONS:(list show delete backup restore page search verify-history reindex-history)' \
'--history-start[Zero-based start for --sessions page or search]:HISTORY_START:_default' \
'--history-query[Literal text for --sessions search (strings and text parts only); up to 4096 records per page]:HISTORY_QUERY:_default' \
'--session-bundle[Directory for session backup or restore]:SESSION_BUNDLE:_files' \
'--cleanup-age-hours[Minimum age of stale journals in hours (at least 24)]:CLEANUP_AGE_HOURS:_default' \
'--cleanup-keep-mib[Keep up to this many MiB of eligible stale journals, oldest removed first]:CLEANUP_KEEP_MIB:_default' \
'(--task --sessions --clean-disk --provider-action --analyze --verify)--task-card[]:TASK_CARD:(show set clear)' \
'--task-card-file[Local JSON task card to save]:TASK_CARD_FILE:_files' \
'(--task --image --sessions --clean-disk --analyze --provider-action --task-card)--fork-session[]:FORK_SESSION:_files' \
'--fork-at[]:FORK_AT:_default' \
'(--task --image --sessions --clean-disk --fork-session --provider-action --analyze --task-card)--fork-worktree[]:FORK_WORKTREE:_default' \
'--export-to[]:EXPORT_TO:_files' \
'*--export-evidence[]:EXPORT_EVIDENCE:_default' \
'(--task --image --sessions --fork-session --provider-action --analyze --task-card)--session-context[]:SESSION_CONTEXT:(show undo diff diff1 diff2 diff3 diff4)' \
'(--task --image --sessions --fork-session --session-context --provider-action --analyze --task-card)--file-rewind[]:FILE_REWIND:(list preview apply)' \
'--rewind-id[]:REWIND_ID:_default' \
'(--sessions --clean-disk --provider-action --analyze)--verify[Run an explicitly selected JSON verification plan after the proposed final answer]:VERIFY:_files' \
'(--task --sessions --clean-disk --task-card --provider-action --analyze --verify --task-report --handoff-check)--handoff-dir[Export selected project context to a new directory]:HANDOFF_DIR:_files' \
'*--handoff-file[Workspace-relative file to include in a handoff (repeatable)]:HANDOFF_FILE:_files' \
'(--task --sessions --session --session-name --clean-disk --task-card --provider-action --analyze --verify --task-report)--handoff-check[Verify a handoff directory without importing or executing anything]:HANDOFF_CHECK:_files' \
'(--sessions --clean-disk --task-card --provider-action --analyze)--task-report[Write local task timing and usage to a new JSON file]:TASK_REPORT:_files' \
'(--task --task-card --sessions --clean-disk --handoff-dir --handoff-check --provider-action --analyze --verify --task-report --session --session-name --use-memory)--memory[Manage private notes for the current workspace without making model requests]:MEMORY:(add list show delete)' \
'--memory-id[Private memory ID for show or delete]:MEMORY_ID:_default' \
'--memory-title[Title for a new private memory]:MEMORY_TITLE:_default' \
'--memory-file[Local UTF-8 text file for a new private memory]:MEMORY_FILE:_files' \
'(--sessions --clean-disk --task-card --handoff-dir --handoff-check --provider-action --analyze --memory)*--use-memory[Send an explicitly selected private memory to the model for this task only (repeatable, max 4)]:USE_MEMORY:_default' \
'--max-steps[]:MAX_STEPS:_default' \
'--timeout[Shell time cap in seconds (default\: 120 unless the tool specifies a duration; 0 disables the cap)]:TIMEOUT:_default' \
'-C+[Workspace directory]:DIR:_files -/' \
'--dir[Workspace directory]:DIR:_files -/' \
'--effort[Thinking effort\: auto, none, minimal, low, medium, high, xhigh, max (model dependent)]:EFFORT:(auto none minimal low medium high xhigh max)' \
'*--image[Workspace-relative image (repeatable, max 8)]:IMAGES:_files' \
'--bin[]:PATH:_absolute_command_paths' \
'--task[]:TEXT:_default' \
'--build-version[Print the version and installed binary build fingerprint]' \
'(--task --session --session-name --sessions --provider-action --analyze)--clean-disk[Preview removable workspace session storage]' \
'--orphan-images[Include verified unreferenced image blobs older than the retention period]' \
'--apply-cleanup[Ask for confirmation and remove eligible stale files]' \
'(--task --image --sessions --clean-disk --fork-session --fork-worktree --provider-action --analyze --task-card)--session-export[]' \
'--handoff-card[Explicitly include the selected session'\''s task card]' \
'--handoff-allow-private-card[Allow exporting a task card from a session that used private memory; review it first]' \
'--no-project-instructions[Do not load the workspace-root AGENTS.md for this task]' \
'--report-blockers[Allow the model to record local blocker categories]' \
'(--sessions --clean-disk --task-card --handoff-dir --handoff-check --provider-action --analyze --memory)--private-turn[Read existing session context but do not save this task to session history or output archives]' \
'--yolo[Default to auto approval; trusted environments ONLY]' \
'--dangerously-skip-permissions[Default to auto approval; trusted environments ONLY]' \
'--allow-unsandboxed-shell[Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies]' \
'--allow-all[Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply]' \
'--ask[]' \
'--no-logo[]' \
'--no-statusline[]' \
'-h[Print help]' \
'--help[Print help]' \
'-V[Print version]' \
'--version[Print version]' \
&& ret=0
;;
(resume)
_arguments "${_arguments_options[@]}" : \
'--config[API config JSON, relative to launch directory]:CONFIG:_files' \
'-m+[Model (or config.model / API_MODEL)]:MODEL:_default' \
'--model[Model (or config.model / API_MODEL)]:MODEL:_default' \
'--timeout[Shell time cap in seconds (default\: 120 unless the tool specifies a duration; 0 disables the cap)]:TIMEOUT:_default' \
'-C+[Workspace directory]:DIR:_files -/' \
'--dir[Workspace directory]:DIR:_files -/' \
'--effort[Thinking effort\: auto, none, minimal, low, medium, high, xhigh, max (model dependent)]:EFFORT:(auto none minimal low medium high xhigh max)' \
'--ask[]' \
'--no-logo[]' \
'--no-statusline[]' \
'--allow-unsandboxed-shell[Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies]' \
'--allow-all[Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply]' \
'-h[Print help]' \
'--help[Print help]' \
'::session-id:_default' \
&& ret=0
;;
(plugins)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
":: :_i__subcmd__plugins_commands" \
"*::: :->plugins" \
&& ret=0

    case $state in
    (plugins)
        words=($line[1] "${words[@]}")
        (( CURRENT += 1 ))
        curcontext="${curcontext%:*:*}:i-plugins-command-$line[1]:"
        case $line[1] in
            (list)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
&& ret=0
;;
(install)
_arguments "${_arguments_options[@]}" : \
'--package[]:FILE:_files' \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(enable)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(disable)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(update)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(remove)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(status)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(models)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(logout)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(serve)
_arguments "${_arguments_options[@]}" : \
'--origin[]:URL:_default' \
'--port[]:PORT:_default' \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(reconnect)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
        esac
    ;;
esac
;;
(login)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::provider:(chatgpt claude)' \
&& ret=0
;;
(doctor)
_arguments "${_arguments_options[@]}" : \
'--config[]:FILE:_files' \
'--online[]' \
'-h[Print help]' \
'--help[Print help]' \
&& ret=0
;;
(install)
_arguments "${_arguments_options[@]}" : \
'--bin-dir[]:DIR:_files -/' \
'--sha256[]:HASH:_default' \
'--replace[]' \
'--add-to-path[]' \
'-h[Print help]' \
'--help[Print help]' \
&& ret=0
;;
(setup)
_arguments "${_arguments_options[@]}" : \
'--provider[]:NAME:(deepseek openai responses openai-chat anthropic claude bailian-plan ark-plan hunyuan stepfun mimo longcat inclusionai ling meta muse gemini google xai grok qwen dashscope kimi moonshot kimi-global glm zhipu zai minimax minimax-global doubao ark mistral cohere groq openrouter siliconflow ollama)' \
'--url[]:URL:_default' \
'--model[]:MODEL:_default' \
'--key-env[]:NAME:_default' \
'--context-window[]:N:_default' \
'--key-stdin[]' \
'--confirm[]' \
'--migrate-builtins[]' \
'-h[Print help]' \
'--help[Print help]' \
&& ret=0
;;
(handoff)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::action:(register register-adapter rotate-adapter send inbox accept reply adapter)' \
&& ret=0
;;
(host)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::name:_default' \
'::action:(run status wait stop)' \
&& ret=0
;;
(share)
_arguments "${_arguments_options[@]}" : \
'--persistent[]' \
'--revoke[]' \
'-h[Print help]' \
'--help[Print help]' \
'::name:_default' \
'::mode:(quick view write control)' \
&& ret=0
;;
(join)
_arguments "${_arguments_options[@]}" : \
'-h[Print help]' \
'--help[Print help]' \
'::url:_default' \
&& ret=0
;;
        esac
    ;;
esac
}

(( $+functions[_i_commands] )) ||
_i_commands() {
    local commands; commands=(
'start:Open the interactive console' \
'resume:Resume a session' \
'plugins:Manage plugins' \
'login:Connect a provider' \
'doctor:Check configuration' \
'install:Install the CLI' \
'setup:Configure a provider' \
'handoff:Manage handoffs' \
'host:Manage a session host' \
'share:Share a session' \
'join:Join a shared session' \
    )
    _describe -t commands 'i commands' commands "$@"
}
(( $+functions[_i__subcmd__doctor_commands] )) ||
_i__subcmd__doctor_commands() {
    local commands; commands=()
    _describe -t commands 'i doctor commands' commands "$@"
}
(( $+functions[_i__subcmd__handoff_commands] )) ||
_i__subcmd__handoff_commands() {
    local commands; commands=()
    _describe -t commands 'i handoff commands' commands "$@"
}
(( $+functions[_i__subcmd__host_commands] )) ||
_i__subcmd__host_commands() {
    local commands; commands=()
    _describe -t commands 'i host commands' commands "$@"
}
(( $+functions[_i__subcmd__install_commands] )) ||
_i__subcmd__install_commands() {
    local commands; commands=()
    _describe -t commands 'i install commands' commands "$@"
}
(( $+functions[_i__subcmd__join_commands] )) ||
_i__subcmd__join_commands() {
    local commands; commands=()
    _describe -t commands 'i join commands' commands "$@"
}
(( $+functions[_i__subcmd__login_commands] )) ||
_i__subcmd__login_commands() {
    local commands; commands=()
    _describe -t commands 'i login commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins_commands] )) ||
_i__subcmd__plugins_commands() {
    local commands; commands=(
'list:' \
'install:' \
'enable:' \
'disable:' \
'update:' \
'remove:' \
'status:' \
'models:' \
'logout:' \
'serve:' \
'reconnect:' \
    )
    _describe -t commands 'i plugins commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__disable_commands] )) ||
_i__subcmd__plugins__subcmd__disable_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins disable commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__enable_commands] )) ||
_i__subcmd__plugins__subcmd__enable_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins enable commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__install_commands] )) ||
_i__subcmd__plugins__subcmd__install_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins install commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__list_commands] )) ||
_i__subcmd__plugins__subcmd__list_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins list commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__logout_commands] )) ||
_i__subcmd__plugins__subcmd__logout_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins logout commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__models_commands] )) ||
_i__subcmd__plugins__subcmd__models_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins models commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__reconnect_commands] )) ||
_i__subcmd__plugins__subcmd__reconnect_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins reconnect commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__remove_commands] )) ||
_i__subcmd__plugins__subcmd__remove_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins remove commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__serve_commands] )) ||
_i__subcmd__plugins__subcmd__serve_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins serve commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__status_commands] )) ||
_i__subcmd__plugins__subcmd__status_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins status commands' commands "$@"
}
(( $+functions[_i__subcmd__plugins__subcmd__update_commands] )) ||
_i__subcmd__plugins__subcmd__update_commands() {
    local commands; commands=()
    _describe -t commands 'i plugins update commands' commands "$@"
}
(( $+functions[_i__subcmd__resume_commands] )) ||
_i__subcmd__resume_commands() {
    local commands; commands=()
    _describe -t commands 'i resume commands' commands "$@"
}
(( $+functions[_i__subcmd__setup_commands] )) ||
_i__subcmd__setup_commands() {
    local commands; commands=()
    _describe -t commands 'i setup commands' commands "$@"
}
(( $+functions[_i__subcmd__share_commands] )) ||
_i__subcmd__share_commands() {
    local commands; commands=()
    _describe -t commands 'i share commands' commands "$@"
}
(( $+functions[_i__subcmd__start_commands] )) ||
_i__subcmd__start_commands() {
    local commands; commands=()
    _describe -t commands 'i start commands' commands "$@"
}

if [ "$funcstack[1]" = "_i" ]; then
    _i "$@"
else
    compdef _i i
fi
