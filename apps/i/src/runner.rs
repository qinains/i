use super::*;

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
    let mut config = load_config(args.config.as_deref())?;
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
    let model = if args.provider_action.is_some() {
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
            args.analyze.is_none(),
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
    let turn = TurnState::new(
        &config,
        &model,
        args.session.as_deref(),
        private_context,
        args.private_turn,
        meter.clone(),
        cancel_file.clone(),
    )?;
    let api = Arc::new(Api {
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
    let (mut messages, folds, card) =
        if let Some(path) = session_path.filter(|_| args.analyze.is_none() && !args.private_turn) {
            let writer = i_session::session_log::Writer::open(path, &workspace.root)?;
            workspace.recovering_effects = !writer.state()["journal"].is_null();
            let (messages, folds) = recovered_session(writer.state(), &workspace.root)?;
            let card = task_card::TaskCard::parse(&writer.state()["task_card"])?;
            *api.session_writer.lock().unwrap() = Some(writer);
            (messages, folds, card)
        } else if let Some(path) = session_path.filter(|path| args.private_turn && path.is_file()) {
            let state = i_session::session_log::read(path)?;
            workspace.recovering_effects = !state["journal"].is_null();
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
        run.restore_folds(&messages, folds);
        run.output_preview_bytes = api.plugins.output_preview_bytes;
        if !api.plugins.read_hints {
            run.set_advisor(None);
        }
    }
    if api.plugins.defer_file_tools && disclosed_file_tools(&messages) {
        api.plugins.enable_file_tools();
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
    if !args.private_turn {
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
    if workspace.recovering_effects {
        eprintln!(
            "[interrupted tool batch recovered; inspect results before repeating actions. Changes require fresh approval this turn]"
        );
    }
    let shell_approval = if share_sandbox::shared() {
        "Shared task: the host applies approval policy. Shell and external tools run offline in read-only snapshots, empty by default. Use native file tools for workspace access."
    } else if workspace.recovering_effects {
        "Shell is not sandboxed. Interrupted batch: inspect outcomes first. Changes, shell and external tools require fresh approval."
    } else if args.allow_all {
        "Shell is not sandboxed. Tool prompts are pre-approved in auto mode; denials still apply."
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
    }
    if let Some(markers) = markers {
        message[i_session::image_markers::FIELD] = markers;
    }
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
    let application = i::application::AgentApplication::new(api.clone(), Arc::new(workspace))?;
    let start = messages.len();
    let started = std::time::Instant::now();
    let mut conversation = application.attach_conversation(messages)?;
    let mut host = NativeHost {
        disk_workspace,
        session: session_path,
        i18n: &i18n,
        saved: Vec::new(),
        cancel_file,
        archived_result: false,
        pending_archive: Vec::new(),
        output_limit: usize::MAX,
        archive: i_session::output_archive::Batch::new(),
        verifier,
        meter: meter.clone(),
        first_turn: true,
        preflight_done: false,
    };
    let result = application
        .run(&mut host, &mut conversation, args.max_steps)
        .await;
    let timing = args.task_report.as_ref().map(|_| meter.snapshot());
    let report = application.shutdown().await;
    let result = api.finish_turn(
        result,
        report,
        session_path,
        args.completion_key.as_deref(),
        args.task_report.as_deref(),
        timing,
    );
    if let Some(scope) = catalog_scope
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
            result.is_ok(),
            started.elapsed().as_millis() as u64,
        );
    }
    result
}
