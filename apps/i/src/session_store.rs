use super::*;

impl Api {
    pub(super) fn snapshot_folds(&self) -> Value {
        let mut snapshot = self
            .turn
            .archive_folds
            .get()
            .cloned()
            .unwrap_or_else(|| self.turn.lean_run.lock().unwrap().fold_snapshot());
        // A remote editor never changes the local owner's future working view.
        if self.plugins.virtual_context
            && let Some(map) = snapshot.as_object_mut()
        {
            map.remove("working_edit");
        }
        snapshot
    }

    pub(super) fn save(&self, path: Option<&Path>, history: &mut Vec<Value>) -> Result<()> {
        if self.turn.private_turn {
            return Ok(());
        }
        let next = self.prepare_save(path, history)?;
        self.commit_save(path, &next)?;
        *history = next;
        Ok(())
    }

    pub(super) fn prepare_save(
        &self,
        path: Option<&Path>,
        history: &[Value],
    ) -> Result<Vec<Value>> {
        if !self.plugins.handles("before_save") {
            return checked_history(Value::Array(history.to_vec()));
        }
        let mut data = self
            .plugins
            .emit("before_save", json!({"messages":history,"path":path}))?;
        checked_history(data["messages"].take())
    }

    pub(super) fn commit_save(&self, path: Option<&Path>, history: &[Value]) -> Result<()> {
        self.write_checkpoint(path, history)?;
        self.plugins.after_save(path, history)
    }

    pub(super) fn write_checkpoint(&self, path: Option<&Path>, history: &[Value]) -> Result<()> {
        let folds = self.snapshot_folds();
        self.with_session_writer(path, |writer| {
            let result = writer.commit(history, &folds);
            if result.as_ref().is_err_and(storage_wait::full) {
                self.turn
                    .disk_failure
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                if storage_wait::release() && !writer.requires_reopen() {
                    return writer.commit(history, &folds);
                }
            }
            result
        })
    }

    pub(super) fn with_session_writer(
        &self,
        path: Option<&Path>,
        f: impl FnOnce(&mut i_session::session_log::Writer) -> Result<()>,
    ) -> Result<()> {
        let Some(_) = path else { return Ok(()) };
        let _span = self.turn.meter.span("storage");
        let mut writer = self.session_writer.lock().unwrap();
        f(writer
            .as_mut()
            .context("session writer was not initialized")?)
    }

    pub(super) fn tool_checkpoint(
        &self,
        path: Option<&Path>,
        id: &str,
        status: &str,
        result: Option<&Value>,
    ) -> Result<()> {
        self.with_session_writer(path, |writer| writer.tool(id, status, result))
    }
}
pub(super) fn manage_sessions(
    action: &str,
    path: Option<&Path>,
    bundle: Option<&Path>,
    ws: &Workspace,
) -> Result<()> {
    if matches!(action, "backup" | "restore") {
        let path = path.context("backup/restore requires --session or --session-name")?;
        let bundle = bundle.context("backup/restore requires --session-bundle")?;
        return if action == "backup" {
            session_maintenance::backup(path, bundle, &ws.root)
        } else {
            session_maintenance::restore(path, bundle, &ws.root)
        };
    }
    ensure!(
        bundle.is_none(),
        "--session-bundle is only for backup/restore"
    );
    if action == "list" {
        ensure!(path.is_none(), "list does not take a session name or path");
        let dir = ws.path(".i/sessions")?;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_file() && entry.path().extension().is_some_and(|s| s == "json")
            {
                files.push((entry.file_name(), entry.metadata()?.len()));
            }
        }
        files.sort();
        for (name, bytes) in files {
            println!("{}\t{bytes} bytes", name.to_string_lossy());
        }
    } else {
        let path = path.context("show/delete requires --session-name or --session")?;
        ensure!(path.is_file(), "session file not found: {}", path.display());
        if action == "show" {
            serde_json::to_writer_pretty(
                io::stdout().lock(),
                &load_session(Some(path), &ws.root)?,
            )?;
        } else {
            let session = session_lock::SessionLock::acquire(path)?;
            ws.approve(
                &format!("DELETE session {}", session.path().display()),
                !ws.yes,
            )?;
            fs::remove_file(session.path())?;
            i_session::session_log::remove_log(session.path())?;
            i_session::output_archive::remove(session.path())?;
            i_session::session_images::remove(session.path())?;
        }
    }
    Ok(())
}
pub(super) fn load_session(path: Option<&Path>, root: &Path) -> Result<Vec<Value>> {
    Ok(load_session_checkpoint(path, root)?.0)
}
pub(super) fn load_session_checkpoint(
    path: Option<&Path>,
    root: &Path,
) -> Result<(Vec<Value>, Value)> {
    if let Some(path) = path
        && path.try_exists()?
    {
        return recovered_session(&i_session::session_log::read(path)?, root);
    }
    Ok((
        vec![
            json!({"role":"system","content":format!("{}\nWorkspace: {}", i::agent::LEAN_PROMPT, root.display())}),
        ],
        Value::Null,
    ))
}
pub(super) fn recovered_session(session: &Value, root: &Path) -> Result<(Vec<Value>, Value)> {
    ensure!(session["version"] == 1, "unsupported session version");
    ensure!(
        i_session::session_log::belongs_to(session, root),
        "session workspace mismatch"
    );
    let messages = session["messages"]
        .as_array()
        .context("missing session messages")?;
    if messages.is_empty() && session["journal"].is_null() {
        return load_session_checkpoint(None, root);
    }
    let history = i::agent::recovery::recover(
        messages,
        session.get("journal").filter(|journal| !journal.is_null()),
    )?;
    Ok((history, session["context_folds"].clone()))
}
pub(super) fn save_session(path: Option<&Path>, root: &Path, messages: &[Value]) -> Result<()> {
    save_session_state(path, root, messages, None, &Value::Null)
}
pub(super) fn save_session_state(
    path: Option<&Path>,
    root: &Path,
    messages: &[Value],
    journal: Option<&Value>,
    folds: &Value,
) -> Result<()> {
    if let Some(path) = path {
        const LIMIT: u64 = 64 * 1024 * 1024;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        let mut state = json!({"version":1,"workspace":root,"messages":messages});
        if let Some(journal) = journal {
            state["journal"] = journal.clone();
        }
        if folds.as_object().is_some_and(|folds| !folds.is_empty()) {
            state["context_folds"] = folds.clone();
        }
        serde_json::to_writer(&mut file, &state)?;
        let bytes = file.as_file().metadata()?.len();
        ensure!(
            bytes <= LIMIT,
            "session checkpoint exceeds 64 MiB; previous checkpoint retained. Start a new session."
        );
        let warn = bytes >= LIMIT * 4 / 5
            && fs::metadata(path).map_or(true, |meta| meta.len() < LIMIT * 4 / 5);
        file.as_file().sync_all()?;
        file.persist(path).context("commit session")?;
        if warn {
            eprintln!(
                "[session checkpoint reached 80% of 64 MiB; consider starting a new session]"
            );
        }
    }
    Ok(())
}
