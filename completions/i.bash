_i() {
    local i cur prev opts cmd
    COMPREPLY=()
    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
        cur="$2"
    else
        cur="${COMP_WORDS[COMP_CWORD]}"
    fi
    prev="$3"
    cmd=""
    opts=""

    for i in "${COMP_WORDS[@]:0:COMP_CWORD}"
    do
        case "${cmd},${i}" in
            ",$1")
                cmd="i"
                ;;
            i,doctor)
                cmd="i__subcmd__doctor"
                ;;
            i,handoff)
                cmd="i__subcmd__handoff"
                ;;
            i,host)
                cmd="i__subcmd__host"
                ;;
            i,install)
                cmd="i__subcmd__install"
                ;;
            i,join)
                cmd="i__subcmd__join"
                ;;
            i,login)
                cmd="i__subcmd__login"
                ;;
            i,plugins)
                cmd="i__subcmd__plugins"
                ;;
            i,resume)
                cmd="i__subcmd__resume"
                ;;
            i,setup)
                cmd="i__subcmd__setup"
                ;;
            i,share)
                cmd="i__subcmd__share"
                ;;
            i,start)
                cmd="i__subcmd__start"
                ;;
            i__subcmd__plugins,disable)
                cmd="i__subcmd__plugins__subcmd__disable"
                ;;
            i__subcmd__plugins,enable)
                cmd="i__subcmd__plugins__subcmd__enable"
                ;;
            i__subcmd__plugins,install)
                cmd="i__subcmd__plugins__subcmd__install"
                ;;
            i__subcmd__plugins,list)
                cmd="i__subcmd__plugins__subcmd__list"
                ;;
            i__subcmd__plugins,logout)
                cmd="i__subcmd__plugins__subcmd__logout"
                ;;
            i__subcmd__plugins,models)
                cmd="i__subcmd__plugins__subcmd__models"
                ;;
            i__subcmd__plugins,reconnect)
                cmd="i__subcmd__plugins__subcmd__reconnect"
                ;;
            i__subcmd__plugins,remove)
                cmd="i__subcmd__plugins__subcmd__remove"
                ;;
            i__subcmd__plugins,serve)
                cmd="i__subcmd__plugins__subcmd__serve"
                ;;
            i__subcmd__plugins,status)
                cmd="i__subcmd__plugins__subcmd__status"
                ;;
            i__subcmd__plugins,update)
                cmd="i__subcmd__plugins__subcmd__update"
                ;;
            *)
                ;;
        esac
    done

    case "${cmd}" in
        i)
            opts="-m -C -h -V --build-version --fleet --fleet-simulate --fleet-simulate-evaluated --fleet-simulate-priced --fleet-simulate-limited --goal-append-document --config --provider-action --analyze --analysis-role --api-key --api-key-env --protocol --plugins --max-tokens --model --fleet-task --agent-mode --base-url --session --session-name --sessions --history-start --history-query --session-bundle --clean-disk --orphan-images --apply-cleanup --cleanup-age-hours --cleanup-keep-mib --task-card --task-card-file --fork-session --fork-at --fork-worktree --session-export --export-to --export-evidence --session-context --file-rewind --rewind-id --verify --handoff-dir --handoff-file --handoff-card --handoff-allow-private-card --handoff-check --no-project-instructions --task-report --report-blockers --memory --memory-id --memory-title --memory-file --use-memory --private-turn --dangerously-skip-permissions --yolo --allow-unsandboxed-shell --allow-all --max-steps --timeout --dir --effort --image --help --version start resume plugins login doctor install setup handoff host share join"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 1 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --fleet)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-simulate)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-simulate-evaluated)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-simulate-priced)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-simulate-limited)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --goal-append-document)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --config)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --provider-action)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --analyze)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --analysis-role)
                    COMPREPLY=($(compgen -W "user assistant tool" -- "${cur}"))
                    return 0
                    ;;
                --api-key)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --api-key-env)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --protocol)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --plugins)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --max-tokens)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --model)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                -m)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-task)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --agent-mode)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --base-url)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --session)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --session-name)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --sessions)
                    COMPREPLY=($(compgen -W "list show delete backup restore page search verify-history reindex-history" -- "${cur}"))
                    return 0
                    ;;
                --history-start)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --history-query)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --session-bundle)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --cleanup-age-hours)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --cleanup-keep-mib)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --task-card)
                    COMPREPLY=($(compgen -W "show set clear" -- "${cur}"))
                    return 0
                    ;;
                --task-card-file)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fork-session)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fork-at)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fork-worktree)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --export-to)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --export-evidence)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --session-context)
                    COMPREPLY=($(compgen -W "show undo diff diff1 diff2 diff3 diff4" -- "${cur}"))
                    return 0
                    ;;
                --file-rewind)
                    COMPREPLY=($(compgen -W "list preview apply" -- "${cur}"))
                    return 0
                    ;;
                --rewind-id)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --verify)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --handoff-dir)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --handoff-file)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --handoff-check)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --task-report)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --memory)
                    COMPREPLY=($(compgen -W "add list show delete" -- "${cur}"))
                    return 0
                    ;;
                --memory-id)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --memory-title)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --memory-file)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --use-memory)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --max-steps)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --timeout)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --dir)
                    COMPREPLY=()
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o plusdirs
                    fi
                    return 0
                    ;;
                -C)
                    COMPREPLY=()
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o plusdirs
                    fi
                    return 0
                    ;;
                --effort)
                    COMPREPLY=($(compgen -W "auto none minimal low medium high xhigh max" -- "${cur}"))
                    return 0
                    ;;
                --image)
                    local oldifs
                    if [ -n "${IFS+x}" ]; then
                        oldifs="$IFS"
                    fi
                    IFS=$'\n'
                    COMPREPLY=($(compgen -f "${cur}"))
                    if [ -n "${oldifs+x}" ]; then
                        IFS="$oldifs"
                    fi
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o filenames
                    fi
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__doctor)
            opts="-h --online --config --help"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --config)
                    local oldifs
                    if [ -n "${IFS+x}" ]; then
                        oldifs="$IFS"
                    fi
                    IFS=$'\n'
                    COMPREPLY=($(compgen -f "${cur}"))
                    if [ -n "${oldifs+x}" ]; then
                        IFS="$oldifs"
                    fi
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o filenames
                    fi
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__handoff)
            opts="-h --help register register-adapter rotate-adapter send inbox accept reply adapter"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__host)
            opts="-h --help run status wait stop"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__install)
            opts="-h --bin-dir --replace --add-to-path --sha256 --help"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --bin-dir)
                    COMPREPLY=()
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o plusdirs
                    fi
                    return 0
                    ;;
                --sha256)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__join)
            opts="-h --help"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__login)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins)
            opts="-h --help list install enable disable update remove status models logout serve reconnect"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__disable)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__enable)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__install)
            opts="-h --package --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --package)
                    local oldifs
                    if [ -n "${IFS+x}" ]; then
                        oldifs="$IFS"
                    fi
                    IFS=$'\n'
                    COMPREPLY=($(compgen -f "${cur}"))
                    if [ -n "${oldifs+x}" ]; then
                        IFS="$oldifs"
                    fi
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o filenames
                    fi
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__list)
            opts="-h --help"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__logout)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__models)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__reconnect)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__remove)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__serve)
            opts="-h --origin --port --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --origin)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --port)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__status)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__plugins__subcmd__update)
            opts="-h --help chatgpt claude"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 3 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__resume)
            opts="-m -C -h --ask --no-logo --no-statusline --config --model --allow-unsandboxed-shell --allow-all --timeout --dir --effort --help"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --config)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --model)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                -m)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --timeout)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --dir)
                    COMPREPLY=()
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o plusdirs
                    fi
                    return 0
                    ;;
                -C)
                    COMPREPLY=()
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o plusdirs
                    fi
                    return 0
                    ;;
                --effort)
                    COMPREPLY=($(compgen -W "auto none minimal low medium high xhigh max" -- "${cur}"))
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__setup)
            opts="-h --provider --url --model --key-env --key-stdin --context-window --confirm --migrate-builtins --help"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --provider)
                    COMPREPLY=($(compgen -W "deepseek openai responses openai-chat anthropic claude bailian-plan ark-plan hunyuan stepfun mimo longcat inclusionai ling meta muse gemini google xai grok qwen dashscope kimi moonshot kimi-global glm zhipu zai minimax minimax-global doubao ark mistral cohere groq openrouter siliconflow ollama" -- "${cur}"))
                    return 0
                    ;;
                --url)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --model)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --key-env)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --context-window)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__share)
            opts="-h --persistent --revoke --help quick view write control"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
        i__subcmd__start)
            opts="-m -C -h -V --build-version --fleet --fleet-simulate --fleet-simulate-evaluated --fleet-simulate-priced --fleet-simulate-limited --goal-append-document --config --provider-action --analyze --analysis-role --api-key --api-key-env --protocol --plugins --max-tokens --model --fleet-task --agent-mode --base-url --session --session-name --sessions --history-start --history-query --session-bundle --clean-disk --orphan-images --apply-cleanup --cleanup-age-hours --cleanup-keep-mib --task-card --task-card-file --fork-session --fork-at --fork-worktree --session-export --export-to --export-evidence --session-context --file-rewind --rewind-id --verify --handoff-dir --handoff-file --handoff-card --handoff-allow-private-card --handoff-check --no-project-instructions --task-report --report-blockers --memory --memory-id --memory-title --memory-file --use-memory --private-turn --dangerously-skip-permissions --yolo --allow-unsandboxed-shell --allow-all --max-steps --timeout --dir --effort --image --ask --no-logo --no-statusline --bin --task --help --version"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 2 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --fleet)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-simulate)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-simulate-evaluated)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-simulate-priced)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-simulate-limited)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --goal-append-document)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --config)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --provider-action)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --analyze)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --analysis-role)
                    COMPREPLY=($(compgen -W "user assistant tool" -- "${cur}"))
                    return 0
                    ;;
                --api-key)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --api-key-env)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --protocol)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --plugins)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --max-tokens)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --model)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                -m)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fleet-task)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --agent-mode)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --base-url)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --session)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --session-name)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --sessions)
                    COMPREPLY=($(compgen -W "list show delete backup restore page search verify-history reindex-history" -- "${cur}"))
                    return 0
                    ;;
                --history-start)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --history-query)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --session-bundle)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --cleanup-age-hours)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --cleanup-keep-mib)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --task-card)
                    COMPREPLY=($(compgen -W "show set clear" -- "${cur}"))
                    return 0
                    ;;
                --task-card-file)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fork-session)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fork-at)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --fork-worktree)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --export-to)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --export-evidence)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --session-context)
                    COMPREPLY=($(compgen -W "show undo diff diff1 diff2 diff3 diff4" -- "${cur}"))
                    return 0
                    ;;
                --file-rewind)
                    COMPREPLY=($(compgen -W "list preview apply" -- "${cur}"))
                    return 0
                    ;;
                --rewind-id)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --verify)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --handoff-dir)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --handoff-file)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --handoff-check)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --task-report)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --memory)
                    COMPREPLY=($(compgen -W "add list show delete" -- "${cur}"))
                    return 0
                    ;;
                --memory-id)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --memory-title)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --memory-file)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --use-memory)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --max-steps)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --timeout)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --dir)
                    COMPREPLY=()
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o plusdirs
                    fi
                    return 0
                    ;;
                -C)
                    COMPREPLY=()
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o plusdirs
                    fi
                    return 0
                    ;;
                --effort)
                    COMPREPLY=($(compgen -W "auto none minimal low medium high xhigh max" -- "${cur}"))
                    return 0
                    ;;
                --image)
                    local oldifs
                    if [ -n "${IFS+x}" ]; then
                        oldifs="$IFS"
                    fi
                    IFS=$'\n'
                    COMPREPLY=($(compgen -f "${cur}"))
                    if [ -n "${oldifs+x}" ]; then
                        IFS="$oldifs"
                    fi
                    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
                        compopt -o filenames
                    fi
                    return 0
                    ;;
                --bin)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                --task)
                    COMPREPLY=($(compgen -f "${cur}"))
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
    esac
}

if [[ "${BASH_VERSINFO[0]}" -eq 4 && "${BASH_VERSINFO[1]}" -ge 4 || "${BASH_VERSINFO[0]}" -gt 4 ]]; then
    complete -F _i -o nosort -o bashdefault -o default i
else
    complete -F _i -o bashdefault -o default i
fi
