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
        if !self.plugins.handles("before_save") {
            i::agent::history::validate_history(history)?;
            return self.commit_save(path, history);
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
        let next = checked_history(data["messages"].take())?;
        if let Some(tail) = history.last().filter(|m| !m["_i_reply_state"].is_null()) {
            ensure!(
                next.last() == Some(tail),
                "before_save changed final reply or fence"
            );
        }
        Ok(next)
    }

    pub(super) fn commit_save(&self, path: Option<&Path>, history: &[Value]) -> Result<()> {
        self.plugins.prepare_steering(history)?;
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
            i_services::fleet::mode::Preference::session_deleted(session.path())?;
            i_session::session_log::remove_log(session.path())?;
            i_session::output_archive::remove(session.path())?;
            i_session::session_images::remove(session.path())?;
            i_session::session_log::remove_segments(session.path())?;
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
        i_session::session_log::segment_snapshot(path, &mut state)?;
        serde_json::to_writer(&mut file, &state)?;
        persist_checkpoint(file, path, i_session::session_log::SNAPSHOT_MAX as u64)?;
    }
    Ok(())
}

// Return true only on the first crossing of the soft limit after a successful commit.
fn persist_checkpoint(file: tempfile::NamedTempFile, path: &Path, limit: u64) -> Result<bool> {
    let bytes = file.as_file().metadata()?.len();
    ensure!(
        bytes <= limit,
        "session checkpoint exceeds 128 MiB; previous checkpoint retained. Start a new session."
    );
    let threshold = limit * 4 / 5;
    let warn = bytes >= threshold && fs::metadata(path).map_or(true, |meta| meta.len() < threshold);
    file.as_file().sync_all()?;
    file.persist(path).context("commit session")?;
    if warn {
        eprintln!("[session checkpoint reached 80% of 128 MiB; consider starting a new session]");
    }
    Ok(warn)
}

#[test]
fn saved_checkpoint_keeps_folds_but_never_turns_a_pending_call_into_consent() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = dunce::canonicalize(tmp.path())?;
    let path = root.join("cache/turn.json");
    let (mut messages, _) = load_session_checkpoint(None, &root)?;
    messages.push(json!({"role":"user","content":"waiting"}));
    let journal = json!({
        "assistant":{"role":"assistant","content":null,"tool_calls":[
            {"id":"a","type":"function","function":{"name":"write","arguments":"{}"}}]},
        "calls":[{"id":"a","status":"waiting_approval"}]
    });
    let folds = json!({"image_folds":{"1:0":"summary"}});
    save_session_state(None, &root, &messages, Some(&journal), &folds)?;
    assert!(!path.parent().unwrap().exists());
    save_session_state(Some(&path), &root, &messages, Some(&journal), &folds)?;
    let bytes = fs::read(&path)?;
    let (recovered, projection) = load_session_checkpoint(Some(&path), &root)?;
    assert_eq!(projection, folds);
    assert_eq!(&recovered[..2], &messages);
    assert_eq!(recovered[2], journal["assistant"]);
    assert_eq!(recovered[3]["tool_call_id"], "a");
    assert!(
        recovered[3]["content"]
            .as_str()
            .unwrap()
            .contains("waiting for approval; not executed")
    );
    assert_eq!(recovered.len(), 4);
    assert!(load_session_checkpoint(Some(&path), path.parent().unwrap()).is_err());
    assert_eq!(fs::read(&path)?, bytes);
    save_session_state(Some(&path), &root, &messages, None, &json!({}))?;
    let saved = i_session::session_log::read(&path)?;
    assert!(saved.get("context_folds").is_none());
    assert!(saved.get("journal").is_none());
    assert_eq!(
        load_session_checkpoint(Some(&path), &root)?,
        (messages, Value::Null)
    );
    Ok(())
}

#[test]
fn empty_history_with_pending_work_is_not_a_fresh_session() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let mut state = json!({"version":1,"workspace":root,"messages":[]});
    assert_eq!(
        recovered_session(&state, root)?,
        load_session_checkpoint(None, root)?
    );
    state["journal"] = json!({"calls":[{"id":"a","status":"executing"}]});
    let before = state.clone();
    assert!(recovered_session(&state, root).is_err());
    assert_eq!(state, before);
    Ok(())
}

#[test]
fn checkpoint_limit_preserves_the_last_saved_bytes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("checkpoint");
    let commit = |bytes: &[u8]| {
        let mut file = tempfile::NamedTempFile::new_in(root.path())?;
        file.write_all(bytes)?;
        persist_checkpoint(file, &path, 10)
    };
    assert!(!commit(b"1234567")?);
    assert!(commit(b"12345678")?);
    assert!(!commit(b"1234567890")?);
    assert!(commit(b"abcdefghijk").is_err());
    assert_eq!(fs::read(&path)?, b"1234567890");
    assert_eq!(fs::read_dir(root.path())?.count(), 1);
    Ok(())
}
