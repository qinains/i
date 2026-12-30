use super::*;

// Held under the existing session lock; never checkpoint private or Share reads.
struct ReadCheckpoint {
    path: PathBuf,
    versions: i::workspace::ReadVersions,
    before: Vec<u8>,
}

impl ReadCheckpoint {
    fn open(session: &Path, workspace: &Workspace) -> Result<Self> {
        let mut name = session.as_os_str().to_owned();
        name.push(".read-versions");
        let path = PathBuf::from(name);
        let versions = workspace.read_versions.clone();
        let before = if session.is_file() && path.try_exists()? {
            ensure!(!path.is_symlink(), "invalid read checkpoint path");
            let bytes = i_session::state::read_bounded(&path, 66 * 1024)?;
            versions.restore_checkpoint(&workspace.root, &bytes)
                .with_context(|| format!("invalid read baseline {}; preserve it for review before starting a fresh session", path.display()))?;
            bytes
        } else {
            Vec::new()
        };
        Ok(Self {
            path,
            versions,
            before,
        })
    }

    fn save(self, root: &Path) -> Result<()> {
        let bytes = self.versions.checkpoint(root);
        if bytes != self.before {
            i_session::state::replace_snapshot(&self.path, &bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[tokio::test]
async fn saved_baseline_blocks_next_turn_and_skips_unchanged_writes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let session = root.join("session.json");
    std::fs::write(&session, "{}")?;
    let mut ws = Workspace {
        root: root.clone(),
        yes: true,
        recovering_effects: false,
        interrupted: Default::default(),
        timeout: None,
        io_limit: 24000,
        meter: Default::default(),
        read_versions: Default::default(),
    };
    let mut tools = i::workspace::Workspace::new(
        i::platform::native::NativeFs::new(root.clone())?,
        i::workspace::Limits::browser(),
    );
    let first = ReadCheckpoint::open(&session, &ws)?;
    let path = first.path.clone();
    tools.read_versions = ws.read_versions.clone();
    std::fs::write(root.join("note"), "original")?;
    tools
        .execute("read", &json!({"files":[{"path":"note"}]}))
        .await?;
    first.save(&root)?;
    let original = std::fs::metadata(&path)?;
    assert!(original.len() < 256);
    std::fs::write(root.join("note"), "external")?;
    for _ in 0..32 {
        ws.read_versions = Default::default();
        let next = ReadCheckpoint::open(&session, &ws)?;
        tools.read_versions = ws.read_versions.clone();
        let failed = tools
            .execute("write", &json!({"path":"note","content":"overwrite"}))
            .await
            .unwrap_err();
        assert!(failed.to_string().contains("changed since last read"));
        next.save(&root)?;
        let current = std::fs::metadata(&path)?;
        assert_eq!(current.modified()?, original.modified()?);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(current.ino(), original.ino());
        }
    }
    assert_eq!(std::fs::read_to_string(root.join("note"))?, "external");
    Ok(())
}

pub(super) async fn run(mut args: Args, mut workspace: Workspace, i18n: i18n::I18n) -> Result<()> {
    let meter = workspace.meter.clone();
    let private_context = personal_memory::context(&workspace.root, &args.use_memory)?;
    if let Some(path) = &args.task_report {
        ensure!(
            session_maintenance::absent(path)?,
            "task report must be written to a new file"
        );
        ensure!(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .is_dir(),
            "task report parent directory does not exist"
        );
    }
    let verifier = args
        .verify
        .as_deref()
        .map(|path| verification::Verification::load(path, &workspace))
        .transpose()?;
    args.config = args.config.or_else(|| {
        config_dir()
            .map(|dir| dir.join("config.json"))
            .filter(|p| p.is_file())
    });
    let mut fleet_manual = args.model.is_some();
    // Freeze the effective preferences for this turn, not each model request.
    let mut config = load_config_with(args.config.as_deref(), |value| {
        if args.provider_action.is_none() && args.improve_draft.is_none() {
            let mut flags = Vec::new();
            for (key, opt) in [
                ("protocol", &args.protocol),
                ("base-url", &args.base_url),
                ("model", &args.model),
            ] {
                if let Some(v) = opt {
                    flags.push(format!("--{key}={v}"));
                }
            }
            let layers = i_services::model_settings::scoped::Layers::load(
                &workspace.root,
                config_dir().as_deref(),
                args.session.as_deref(),
                value,
                &flags,
            )?;
            use i_services::model_settings::scoped::Level;
            fleet_manual |= layers.get(Level::Session, "model").is_some()
                || layers.get(Level::Project, "model").is_some();
            layers.apply(value, &flags, args.model.is_none())?;
        }
        Ok(())
    })?;
    if args.improve_draft.is_some() {
        ensure!(
            !share_sandbox::shared(),
            "draft editing requires a local connection"
        );
        config.extra_body.clear();
    }
    workspace.io_limit = config.io_limit_bytes.unwrap_or(1024 * 1024);
    ensure!(
        (1..=48 * 1024 * 1024).contains(&workspace.io_limit),
        "io_limit_bytes must be 1..48 MiB"
    );
    let parent = args
        .config
        .as_deref()
        .and_then(Path::parent)
        .unwrap_or(Path::new("."));
    let plugin_path = args
        .plugins
        .or_else(|| config.plugins.as_ref().map(|p| parent.join(p)));
    let path = plugin_path.as_deref();
    let mut plugins = validate_for_turn(&capabilities::resolve(path)?, path, args.private_turn)?;
    plugins.virtual_context = !args.private_turn
        && private_context.is_none()
        && (args.session.is_none() || share_sandbox::shared())
        && env::var("I_FREEHAND").as_deref() != Ok("0");
    let profile = env::var("I_TOOL_PROFILE").unwrap_or_default();
    ensure!(
        matches!(profile.as_str(), "" | "minimal" | "full"),
        "I_TOOL_PROFILE must be minimal or full"
    );
    plugins.minimal = !share_sandbox::shared()
        && !plugins.definitions.iter().any(|d| d["name"] == "tools")
        && (profile == "minimal"
            || (profile.is_empty()
                && (console_tools_enabled()
                    || (path.is_none() && !args.report_blockers && !interactive_question()))));
    if share_sandbox::shared() && path.is_none() {
        plugins.defer_file_tools = true;
    }
    if plugins.minimal || (profile == "full" && !share_sandbox::shared()) {
        plugins.defer_file_tools = false;
        if !plugins.minimal {
            plugins.show_all_plugins();
        }
    }
    plugins.report_blockers = args.report_blockers;
    plugins.allow_all = args.allow_all;
    plugins.allow_unsandboxed_shell = args.allow_unsandboxed_shell || args.allow_all;
    config.tool_policy.validate()?;
    plugins.tool_policy = config.tool_policy.clone();
    plugins.root = workspace.root.clone();
    plugins.io_limit = workspace.io_limit;
    if let Some(mut provider) = config.provider.clone() {
        ensure!(
            provider.is_object() && provider.get("cwd").is_none_or(Value::is_string),
            "invalid provider binding"
        );
        provider["cwd"] = json!(dunce::canonicalize(
            parent.join(provider["cwd"].as_str().unwrap_or("."))
        )?);
        plugins.provider = provider;
    }
    i_services::check_connection(&plugins.provider)?;
    if let Some(completion) = plugins.provider.get("completion") {
        ensure!(
            completion == "plugin",
            "unsupported connection plugin contract"
        );
        ensure!(
            args.provider_action.is_none()
                && !config.provider_operations
                && !config.provider_cleanup,
            "connection plugins do not expose provider management operations"
        );
    }
    let protocol = args
        .protocol
        .or(config.protocol.clone())
        .unwrap_or_else(|| "openai".into());
    let max_tokens = args.max_tokens.or(config.max_tokens).unwrap_or(8192);
    ensure!(max_tokens > 0, "max-tokens must be positive");
    let mut model = if args.provider_action.is_some() {
        args.model
            .or(config.model.clone())
            .or_else(|| env::var("API_MODEL").ok())
            .unwrap_or_default()
    } else {
        setting(args.model.or(config.model.clone()), "API_MODEL")?
    };
    let url = setting(args.base_url.or(config.base_url.clone()), "API_BASE_URL")?;
    let budget_connection = i_services::budget_connection(&plugins.provider, &protocol, &url);
    let environment_url = env::var("API_BASE_URL").ok();
    let configured_connection = i_services::budget_connection(
        &plugins.provider,
        config.protocol.as_deref().unwrap_or("openai"),
        config
            .base_url
            .as_deref()
            .or(environment_url.as_deref())
            .unwrap_or(&url),
    );
    let configured_model = config.model.clone().or_else(|| env::var("API_MODEL").ok());
    i_services::bind_legacy_budget(
        &mut config.budget,
        &configured_connection,
        configured_model.as_deref().unwrap_or(&model),
    );
    let key_env = args
        .api_key_env
        .or(config.api_key_env.clone())
        .unwrap_or_else(|| "API_KEY".into());
    let key = args
        .api_key
        .or(config.api_key.clone())
        .unwrap_or_else(|| env::var(&key_env).unwrap_or_default());
    let key = if plugins.provider["completion"] == "plugin" {
        String::new()
    } else {
        native_bundle::deployment_key(&key_env, key)?
    };
    let catalog_scope = i_services::model_caps::scope(&plugins.provider, &protocol, &url, &key);
    let discover_budget = config.budget.is_null();
    if let Some(level) = args.effort.as_deref() {
        let mut settings = json!({"protocol":protocol,"extra_body":config.extra_body});
        i_services::model_settings::edit(&mut settings, None, Some(level))?;
        config.extra_body = serde_json::from_value(settings["extra_body"].take())?;
    }
    let mut pending_pin = None;
    let (model_facts, profile_effort) = if args.provider_action.is_none() {
        i_services::model_caps::apply_chat_thinking(
            &plugins.provider,
            &protocol,
            &url,
            &mut config.extra_body,
        );
        let extra = &config.extra_body;
        let effort = extra
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .or_else(|| extra.get("reasoning")?["effort"].as_str())
            .or_else(|| extra.get("output_config")?["effort"].as_str());
        let mode = if extra
            .get("thinking")
            .is_some_and(|t| t["type"] == "disabled")
        {
            "none"
        } else {
            effort
                .filter(|e| !matches!(*e, "" | "default"))
                .unwrap_or("auto")
        };
        if !args.private_turn
            && !share_sandbox::shared()
            && args.analyze.is_none()
            && args.improve_draft.is_none()
        {
            let provider = plugins.provider["managed_connection"].as_str().unwrap_or(
                if protocol == "openrouter" {
                    "openrouter"
                } else {
                    "deepseek"
                },
            );
            let (pin, grant) = fleet::TurnRoute {
                root: &workspace.root,
                session: args.session.as_deref(),
                task: args.fleet_task.as_deref(),
                scope: catalog_scope.as_deref(),
                provider,
                effort: mode,
                manual: fleet_manual,
                vision: !args.images.is_empty(),
                output: max_tokens,
            }
            .select(&mut model, &mut config.resources)?;
            pending_pin = pin;
            if private_context.is_none()
                && env::var_os("I_CONSOLE_SHARED_TASK").is_none()
                && !config.provider_operations
                && !plugins.uses_responses_hook()
                // Fleet quotes cover one output per request, including the parent.
                && ["n", "best_of"].iter().all(|key| extra.get(*key).is_none_or(|v| v == 1))
                && config.resources.fleet_quote(&model, 1, 1).is_some()
            {
                plugins.delegate = grant;
            }
        } else {
            ensure!(
                args.fleet_task.is_none(),
                "fleet overrides are unavailable for this turn"
            );
        }
        let facts = i_services::model_caps::resolve(
            &mut config.budget,
            &budget_connection,
            &model,
            catalog_scope.as_deref(),
            mode,
        )?;
        i_services::model_caps::check(
            &facts,
            effort,
            !args.images.is_empty(),
            args.analyze.is_none() && args.improve_draft.is_none(),
        )?;
        (facts, mode.to_owned())
    } else {
        (Value::Null, "auto".into())
    };
    if !config.budget.is_null() && !plugins.handles("context_budget") {
        if path.is_none() {
            plugins.bind_default_budget()?;
        } else if discover_budget {
            // A custom manifest may intentionally omit the budget worker.
            config.budget = Value::Null;
        }
    }
    plugins.vision =
        model_facts["supports_vision"] != false && model_facts["offer_image_tool"] != false;
    let max_tokens = model_facts["max_output_tokens"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .map_or(max_tokens, |limit| limit.min(max_tokens));
    let proxy = if config.proxy.is_none() && plugins.provider["completion"] != "plugin" {
        i_services::model_proxy()?
    } else {
        None
    };
    let client = net::client(config.proxy.as_deref().or(proxy.as_deref()))?;
    let cancel_file = env::var_os("I_CONSOLE_CANCEL_FILE").map(PathBuf::from);
    let mut turn = TurnState::new(
        &config,
        &model,
        args.session.as_deref(),
        private_context,
        args.private_turn,
        meter.clone(),
        cancel_file.clone(),
    )?;
    if turn.context_strategy.is_none() && !args.private_turn {
        match i_services::model_settings::project_strategy(&workspace.root) {
            Ok(strategy) => turn.context_strategy = strategy,
            Err(_) => eprintln!("[Ignoring invalid .i/context.json; using user settings]"),
        }
    }
    if plugins.delegate.is_some() {
        plugins.evidence = fleet::evidence::Cache::new(workspace.read_versions.clone());
    }
    let api = Arc::new(Api {
        catalog_scope: catalog_scope.clone(),
        model_facts,
        client,
        url,
        key,
        protocol,
        model: model.clone(),
        budget_connection,
        max_tokens,
        managed_budget_epoch: plugins
            .managed_context()
            .then(i_services::managed_budget_epoch),
        config,
        session_writer: Mutex::new(None),
        plugins,
        connection_worker: Arc::default(),
        turn,
    });
    if let Some(mode) = args.improve_draft {
        return api.improve_draft(&mode).await;
    }
    if args.session_context.as_deref() == Some("undo") {
        return session_maintenance::context_view(
            args.session
                .as_deref()
                .context("context requires a saved session")?,
            "undo",
            &workspace.root,
            |history, folds| {
                let mut run = lean::Run::new();
                run.restore_folds(history, folds.clone());
                let budget = api.budget(&run.project(history), 0, false)?;
                ensure!(
                    budget["capacity"].is_u64() && budget["fits"] == true,
                    "previous context does not fit or the model window is unknown"
                );
                Ok(())
            },
        );
    }
    if let Some(action) = args.provider_action {
        let action: Value = serde_json::from_str(&action)?;
        ensure!(action.is_object(), "provider action must be an object");
        let result = api
            .prepare(&[], false, Some((&action, &workspace)), api.max_tokens)
            .await?;
        serde_json::to_writer_pretty(
            io::stdout().lock(),
            result
                .get("result")
                .context("missing provider action result")?,
        )?;
        return Ok(());
    }
    if args.analyze.is_none() {
        if args.session.is_some() && !args.private_turn {
            storage_wait::prepare();
        }
        storage_wait::wait(
            &workspace.root,
            args.session.as_deref().filter(|_| !args.private_turn),
            cancel_file.as_deref(),
        )
        .await?;
    }
    let session = args
        .session
        .as_deref()
        .map(session_lock::SessionLock::acquire)
        .transpose()?;
    let session_path = session.as_ref().map(session_lock::SessionLock::path);
    if let (Some(session), Some(report)) = (session_path, args.task_report.as_deref()) {
        let parent = report
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let expected_report = dunce::canonicalize(parent)?
            .join(report.file_name().context("task report needs a filename")?);
        ensure!(
            session != expected_report,
            "task report must not replace the session file"
        );
    }
    let editable = env::var("I_FREEHAND").as_deref() != Ok("0")
        && !args.private_turn
        && api.turn.private_context.is_none()
        && !share_sandbox::shared()
        && env::var_os("I_CONSOLE_SHARED_TASK").is_none()
        && !api.plugins.needs_inline_history();
    let mut resumed = None;
    let (mut messages, folds, card) = if let Some(path) =
        session_path.filter(|_| args.analyze.is_none() && !args.private_turn)
    {
        let writer = if editable
            && let Some((work, writer)) = transcript::Transcript::resume(path, &workspace.root)
        {
            resumed = Some(work);
            writer
        } else if api.plugins.needs_inline_history() {
            i_session::session_log::Writer::open(path, &workspace.root)?
        } else {
            i_session::session_log::Writer::open_for_turn(path, &workspace.root)?
        };
        workspace.recovering_effects = !writer.state()["journal"].is_null();
        let (messages, folds) = recovered_session(writer.state(), &workspace.root)?;
        if workspace.recovering_effects {
            workspace.interrupted =
                execution::InterruptedEffects::from_journal(&writer.state()["journal"])?;
        }
        let card = task_card::TaskCard::parse(&writer.state()["task_card"])?;
        *api.session_writer.lock().unwrap() = Some(writer);
        (messages, folds, card)
    } else if let Some(path) = session_path.filter(|path| args.private_turn && path.is_file()) {
        let state = i_session::session_log::read(path)?;
        workspace.recovering_effects = !state["journal"].is_null();
        if workspace.recovering_effects {
            workspace.interrupted = execution::InterruptedEffects::from_journal(&state["journal"])?;
        }
        let (messages, folds) = recovered_session(&state, &workspace.root)?;
        (
            messages,
            folds,
            task_card::TaskCard::parse(&state["task_card"])?,
        )
    } else {
        let (messages, folds) = load_session_checkpoint(session_path, &workspace.root)?;
        (messages, folds, None)
    };
    let session_path = session_path.filter(|_| !args.private_turn);
    {
        let mut run = api.turn.lean_run.lock().unwrap();
        if let Some(writer) = api.session_writer.lock().unwrap().as_ref() {
            run.restore_session_folds(&messages, folds, |history| writer.outgoing(history))?;
        } else {
            run.restore_folds(&messages, folds);
        }
        run.output_preview_bytes = api.plugins.output_preview_bytes;
        run.model_managed_context = api.compaction_settings()?.strategy
            == Some(i_context_budget::compaction::Strategy::ModelManaged);
        if !api.plugins.read_hints {
            run.set_advisor(None);
        }
    }
    let disclosure_history = resumed
        .as_ref()
        .map_or(messages.as_slice(), |work| work.rows());
    if api.plugins.defer_file_tools && disclosed_file_tools(disclosure_history) {
        api.plugins.enable_file_tools();
    }
    if api.plugins.minimal {
        api.plugins.restore_tools(disclosure_history);
    }
    if let Some(name) = args.analyze {
        ensure!(
            session_path.is_some(),
            "Analysis requires --session or --session-name"
        );
        println!(
            "{}",
            api.analyze(&name, &messages, &args.analysis_role).await?
        );
        return Ok(());
    }
    if !args.private_turn && api.plugins.handles("session_load") {
        messages = checked_history(
            api.plugins
                .emit("session_load", json!({"messages":messages}))?["messages"]
                .take(),
        )?;
    }
    if messages
        .iter()
        .rev()
        .find_map(|message| message["_i_verification_status"].as_str())
        == Some("pending")
    {
        eprintln!(
            "[previous verification did not finish; checks will not be replayed automatically]"
        );
    }
    let configured = api
        .plugins
        .emit("system_prompt", json!({"prompt":i::agent::LEAN_PROMPT}))?;
    // Keep journal reconciliation intact. Only new calls from an explicitly
    // pre-approved local console may use its live policy after an interruption.
    if workspace.recovering_effects
        && args.allow_all
        && !share_sandbox::shared()
        && env::var_os("I_CONSOLE_APPROVAL_MODE_FILE").is_some()
    {
        eprintln!(
            "[interrupted tool batch recovered; inspect results before repeating actions. No automatic replay; new calls use the live console policy]"
        );
        workspace.recovering_effects = false;
    } else if workspace.recovering_effects {
        eprintln!(
            "[interrupted tool batch recovered; inspect results before repeating actions. Changes require fresh approval this turn]"
        );
    }
    let shell_approval = if share_sandbox::shared() {
        "Shared task: the host applies approval policy. Shell and external tools run offline in read-only snapshots, empty by default. Use native file tools for workspace access."
    } else if workspace.recovering_effects {
        "Shell is not sandboxed. Interrupted batch: inspect outcomes first. Changes, shell and external tools require fresh approval."
    } else if args.allow_all {
        "Shell is not sandboxed. In local auto mode, prompts are pre-approved and read, list, glob, search, view_image, write and edit accept absolute paths or ../ outside the workspace. Read before editing; use explicit paths, not links. Denials still apply."
    } else if args.allow_unsandboxed_shell {
        "Shell is not sandboxed; default confirmation is disabled for this launch, but policy can still require approval or deny a call."
    } else {
        "Shell is not sandboxed and requires per-call approval."
    };
    let mut system = format!(
        "{}\nExecution: native; OS={}; Shell={}; {shell_approval}\nWorkspace: {}",
        field(&configured, "prompt")?,
        env::consts::OS,
        shell_program(),
        workspace.root.display()
    );
    if api.plugins.minimal {
        system.push_str("\nUse tools with names to load missing functions before calling them. Loaded functions stay available. Prefer dedicated tools over shell.");
    }
    let task = if args.task.is_empty() {
        let prompt_text = i18n.t("prompt.task");
        let private = args.private_turn;
        tokio::task::spawn_blocking(move || readline::read_input(&prompt_text, private)).await??
    } else {
        args.task.join(" ")
    };
    ensure!(
        !task.trim().is_empty() || !args.images.is_empty(),
        i18n.t("error.task_empty")
    );
    use i_services::fleet::mode::Preference;
    let mode = match args.agent_mode {
        Some(mode) => mode,
        None if api.plugins.delegate.is_some() => Preference::load(session_path)?,
        None => Preference::Auto,
    };
    let plan = if api.plugins.delegate.is_some() {
        fleet::execution::Plan::start(
            mode,
            &task,
            &workspace.root,
            session_path,
            goal_tools_enabled(),
        )?
    } else {
        fleet::execution::Plan::local(mode)
    };
    if api.plugins.delegate.is_some() && plan.may_delegate() {
        system.push_str("\nfleet_delegate: independent tasks only; share minimal non-sensitive data. If authorized, review=true for one complex/risky diff. Advice cannot authorize, verify or finish Goals. Never repeat uncertain work.");
        if mode == Preference::Parallel {
            system.push_str(" Use at most one batch this turn.");
        }
    }
    *api.plugins.execution.lock().unwrap() = plan;
    if let Some(hint) = api
        .turn
        .task_usage
        .lock()
        .unwrap()
        .limit_hint(args.max_steps)
    {
        system.push('\n');
        system.push_str(&hint);
    }
    if !args.no_project_instructions {
        match interoperable_context::root_instructions(&workspace.root) {
            Ok(Some(instructions)) => system.push_str(&instructions),
            Ok(None) => {}
            Err(error) => eprintln!("[project instructions skipped: {error:#}]"),
        }
    }
    if let Some(card) = card {
        system.push_str(&card.context_text()?);
    }
    if let Some(plan) = &verifier {
        system.push_str(&plan.context_text()?);
    }
    messages[0]["content"] = json!(system);
    meter.reset_clock();
    ensure!(args.images.len() <= 8, i18n.t("error.images_too_many"));
    let images = args
        .images
        .iter()
        .map(|path| workspace.image(path))
        .collect::<Result<Vec<_>>>()?;
    let content = content_with_images(&task, &json!(images));
    let content = if args.private_turn {
        eprintln!("[private turn: session and output archives will not be updated]");
        content
    } else {
        api.plugins.emit("user_input", json!({"content":content}))?["content"].take()
    };
    let markers = console_image_markers(&task, &images, &content);
    let mut message = json!({"role": "user", "content": content});
    // A later local /goal current must not replay a restricted turn as a normal task.
    if share_sandbox::shared() {
        message["_i_shared_input"] = json!(true);
    }
    if api.turn.private_context.is_some() {
        message["_i_private_context_used"] = json!(true);
    } else if !share_sandbox::shared() && !args.private_turn {
        message["_i_local_input"] = json!(true);
        i_session::steering::stamp_current(&mut message)?;
    }
    // A cancel channel alone does not grant promotion. Bind eligibility to the
    // original local input, not to the last row after steering or compaction.
    let goal_notice = cancel_file
        .as_ref()
        .filter(|_| {
            message["_i_local_input"] == true
                && env::var_os("I_APPROVAL_TOKEN").is_some()
                && !goal_tools_enabled()
                && i_protocol::goal_input::task_text(&task).is_some()
        })
        .map(|path| path.with_extension("goal"));
    if let Some(markers) = markers {
        message[i_session::image_markers::FIELD] = markers;
    }
    if let Some(writer) = api.session_writer.lock().unwrap().as_mut() {
        writer.capture_images(&mut message)?;
    }
    let transcript = if let Some(path) = session_path
        && editable
    {
        let mut run = api.turn.lean_run.lock().unwrap();
        let mut work = match resumed {
            Some(work) => work,
            None => transcript::Transcript::open(path, &messages, || {
                run.project_for_storage(&messages).into_owned()
            })?,
        };
        work.set_format(api.working_format());
        *api.turn.working_instruction.lock().unwrap() = Some(work.instruction());
        if work.detached() {
            let _ = api.turn.archive_folds.set(run.fold_snapshot());
            run.restore_folds(work.rows(), Value::Null);
        }
        Some(work)
    } else {
        None
    };
    messages.push(message);
    eprintln!(
        "{}",
        i18n.tf(
            "status.workspace",
            &[&workspace.root.display().to_string(), &model]
        )
    );
    if workspace.yes {
        eprintln!("{}", i18n.t("status.warning_auto_approve"));
    }
    let disk_workspace = workspace.root.clone();
    let read_checkpoint = session_path
        .filter(|_| {
            api.turn.private_context.is_none()
                && !share_sandbox::shared()
                && env::var_os("I_CONSOLE_SHARED_TASK").is_none()
        })
        .map(|path| ReadCheckpoint::open(path, &workspace))
        .transpose()?;
    let application = i::application::AgentApplication::new(api.clone(), Arc::new(workspace))?;
    let start = messages.len();
    let observation = i_services::model_evaluation::TurnId::from_host(
        env::var(i_session::steering::TURN_ENV).ok().as_deref(),
    );
    let started = std::time::Instant::now();
    let mut conversation = application.attach_conversation(messages)?;
    let mut host = NativeHost {
        background: fleet::delegate::Background::new(api.clone()),
        transcript,
        disk_workspace,
        session: session_path,
        i18n: &i18n,
        saved_len: 0,
        query_history: Vec::new(),
        cancel_file,
        goal_notice,
        pending_outputs: Default::default(),
        pending_archive: Vec::new(),
        pending_questions: Vec::new(),
        pending_response: Vec::new(),
        overrides: api
            .plugins
            .tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .filter(|name| i::agent::question::can_run_while_deciding(name))
            .map(str::to_owned)
            .collect(),
        output_limit: usize::MAX,
        archive: i_session::output_archive::Batch::new(),
        verifier,
        meter: meter.clone(),
        first_turn: true,
        preflight_done: false,
        disk_warned: false,
    };
    if let Some(pin) = pending_pin {
        pin.commit(session.as_ref().context("missing fleet session lock")?)?;
    }
    let result = application
        .run(&mut host, &mut conversation, args.max_steps)
        .await;
    host.background.drain().await;
    let timing = args.task_report.as_ref().map(|_| meter.snapshot());
    let report = application.shutdown().await;
    let baseline_result = read_checkpoint
        .map(|c| c.save(&host.disk_workspace))
        .transpose();
    let result = api.finish_turn(
        result,
        report,
        session_path,
        args.completion_key.as_deref(),
        args.task_report.as_deref(),
        timing,
    );
    if let Some(scope) = catalog_scope
        && let Some(turn) = observation
        && !args.private_turn
        && api.turn.private_context.is_none()
        && !share_sandbox::shared()
        && args.task_report.is_none()
        && i_services::model_caps::scope(&api.plugins.provider, &api.protocol, &api.url, &api.key)
            .as_ref()
            == Some(&scope)
    {
        let usage = api.turn.task_usage.lock().unwrap().snapshot();
        let _ = i_services::model_evaluation::observe(
            &scope,
            &model,
            (
                api.model_facts["catalog_generation"].as_str(),
                &profile_effort,
            ),
            conversation.history().get(start..).unwrap_or_default(),
            &usage,
            i_services::model_evaluation::Outcome {
                turn,
                checks: host
                    .verifier
                    .as_ref()
                    .map_or(&[], |v| v.outcomes.as_slice()),
                end: match &result {
                    Ok(()) => i_services::model_evaluation::TurnEnd::Completed,
                    Err(error)
                        if matches!(
                            blockers::terminal(error),
                            blockers::Kind::VerificationFailed
                        ) =>
                    {
                        i_services::model_evaluation::TurnEnd::VerificationFailed
                    }
                    Err(error) => i_services::model_evaluation::TurnEnd::Interrupted(
                        fleet::route::incident(error),
                    ),
                },
                elapsed_ms: started.elapsed().as_millis() as u64,
            },
        );
    }
    result?;
    baseline_result.context("save file read checkpoint; do not replay completed tools")?;
    Ok(())
}
