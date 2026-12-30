use super::*;

/// Byte positions follow the newline-separated dialogue text. Never search
/// across part boundaries or include non-text metadata in the excerpt.
fn history_hit<'a>(content: &'a serde_json::Value, query: &str) -> Option<(usize, &'a str)> {
    if let Some(text) = content.as_str() {
        let byte = text.find(query)?;
        return Some((byte, &text[byte..]));
    }
    let mut offset = 0;
    for part in content.as_array()? {
        if matches!(
            part["type"].as_str(),
            Some("text" | "input_text" | "output_text")
        ) && let Some(text) = part["text"].as_str()
            && !text.is_empty()
        {
            if let Some(byte) = text.find(query) {
                return Some((offset + byte, &text[byte..]));
            }
            offset += text.len() + 1;
        }
    }
    None
}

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
        ensure!(
            args.history_start.is_none() || matches!(action.as_str(), "page" | "search"),
            "--history-start requires --sessions page or search"
        );
        let query = args.history_query.as_deref();
        ensure!(
            query.is_some() == (action == "search")
                && query.is_none_or(|q| !q.trim().is_empty() && q.len() <= 1024),
            "--sessions search requires --history-query TEXT (1..1024 bytes)"
        );
        if matches!(
            action.as_str(),
            "page" | "search" | "verify-history" | "reindex-history"
        ) {
            let start = args.history_start.unwrap_or(0);
            let mut cursor = start;
            let mut hits = 0;
            ensure!(args.session_bundle.is_none(), "unexpected session bundle");
            let path = args.session.as_deref().context("session required")?;
            let lock = session_lock::SessionLock::acquire(path)?;
            if action == "reindex-history" {
                let blocks =
                    i_session::session_log::rebuild_positions(lock.path(), &workspace.root)?;
                eprintln!("[history: indexed {blocks} distinct sealed blocks]");
                return Ok(());
            }
            let page = action == "page";
            let mut out = std::io::stdout().lock();
            let total = i_session::session_log::visit_history_until(
                lock.path(),
                &workspace.root,
                args.history_start.unwrap_or(0),
                if page {
                    50
                } else if query.is_some() {
                    4096
                } else {
                    usize::MAX
                },
                |index, row| {
                    if let Some(q) = query {
                        cursor = index + 1;
                        if let Some((byte, matched)) = history_hit(&row["content"], q) {
                            let role = row["role"]
                                .as_str()
                                .filter(|r| r.len() <= 32)
                                .unwrap_or("unknown");
                            let excerpt: String = matched.chars().take(128).collect();
                            serde_json::to_writer(&mut out, &(index, role, byte, excerpt))?;
                            std::io::Write::write_all(&mut out, b"\n")?;
                            hits += 1;
                        }
                    } else if page {
                        serde_json::to_writer(&mut out, &(index, row))?;
                        std::io::Write::write_all(&mut out, b"\n")?;
                    }
                    Ok(hits < 50)
                },
            )?;
            if page {
                cursor = start.saturating_add(50);
            }
            if (page || query.is_some()) && cursor < total {
                eprintln!("[more history: --history-start {cursor}]");
            }
            eprintln!("[history: {total} messages]");
            return Ok(());
        }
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
