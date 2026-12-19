use super::*;

pub(super) async fn execute(mut args: Args, i18n: i18n::I18n) -> Result<()> {
    if let Some(path) = args
        .check_plugins
        .as_ref()
        .or(args.check_plugin_schema.as_ref())
    {
        let manifest = capabilities::resolve(Some(path))?;
        let plugins = capabilities::validate(&manifest, Some(path))?;
        // Keep /login accessible on startup even if credentials need renewal.
        if args.check_plugins.is_some() {
            i_services::check_connection(&plugins.provider)?;
        }
        println!("{}", serde_json::to_string(&manifest)?);
        return Ok(());
    }
    let root = dunce::canonicalize(&args.dir).context("open workspace")?;
    ensure!(root.is_dir(), "workspace must be a directory");
    let meter = if args.task_report.is_some() || env::var_os("I_CONSOLE_NET").is_some() {
        task_meter::Meter::enabled()
    } else {
        task_meter::Meter::default()
    };
    let workspace = Workspace {
        root,
        yes: args.yes,
        recovering_effects: false,
        interrupted: Default::default(),
        timeout: args.timeout.map(Duration::from_secs),
        io_limit: 0,
        meter: meter.clone(),
        read_versions: Default::default(),
    };
    if let Some(name) = &args.session_name {
        ensure!(valid_name(name), "invalid session name");
        args.session = Some(workspace.path(&format!(".i/sessions/{name}.json"))?);
    }
    if let Some(name) = &args.fork_worktree {
        return session_maintenance::fork_worktree(
            args.session
                .as_deref()
                .context("worktree fork requires a saved session")?,
            &workspace.root,
            name,
        );
    }
    if args.session_export {
        return session_maintenance::export(
            args.session
                .as_deref()
                .context("export requires a saved session")?,
            &workspace.root,
            args.export_to.as_deref(),
            &args.export_evidence,
        );
    }
    if let Some(destination) = &args.fork_session {
        return session_maintenance::fork(
            args.session
                .as_deref()
                .context("fork requires a saved session")?,
            destination,
            args.fork_at,
            &workspace.root,
        );
    }
    if let Some(action) = args.session_context.as_deref().filter(|a| *a != "undo") {
        return session_maintenance::context_view(
            args.session
                .as_deref()
                .context("context requires a saved session")?,
            action,
            &workspace.root,
            |_, _| Ok(()),
        );
    }
    if let Some(action) = &args.file_rewind {
        return session_maintenance::file_rewind(
            args.session
                .as_deref()
                .context("rewind requires a saved session")?,
            action,
            args.rewind_id.as_deref(),
            &workspace.root,
            execution::local_external_access(args.allow_all),
        )
        .await;
    }
    if let Some(action) = &args.sessions {
        return manage_sessions(
            action,
            args.session.as_deref(),
            args.session_bundle.as_deref(),
            &workspace,
        );
    }
    if args.clean_disk {
        return session_maintenance::clean(
            &workspace,
            args.apply_cleanup,
            args.cleanup_age_hours,
            args.cleanup_keep_mib,
            args.orphan_images,
        );
    }
    if let Some(action) = &args.task_card {
        return task_card::command(
            action,
            args.session.as_deref(),
            args.task_card_file.as_deref(),
            &workspace.root,
        );
    }
    if let Some(destination) = &args.handoff_dir {
        let card = if args.handoff_card {
            Some(
                args.session
                    .as_deref()
                    .context("--handoff-card requires --session or --session-name")?,
            )
        } else {
            None
        };
        return interoperable_context::export(
            &workspace,
            destination,
            &args.handoff_file,
            card,
            args.handoff_allow_private_card,
        );
    }
    if let Some(directory) = &args.handoff_check {
        return interoperable_context::check(directory);
    }
    if let Some(action) = &args.memory {
        return personal_memory::command(
            action,
            &workspace.root,
            args.memory_id.as_deref(),
            args.memory_title.as_deref(),
            args.memory_file.as_deref(),
        );
    }
    runner::run(args, workspace, i18n).await
}
