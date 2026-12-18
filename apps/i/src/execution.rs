use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

// Re-read at dispatch: the owner can revoke a Control grant during a hook.
fn console_requires_ask(allow_all: bool) -> bool {
    let path = env::var_os("I_CONSOLE_APPROVAL_MODE_FILE").map(std::path::PathBuf::from);
    i_services::approval::requires_ask(
        path.as_deref(),
        env::var_os("I_CONSOLE_SHARED_TASK").as_deref(),
        allow_all,
    )
}

pub(super) fn shell_program() -> &'static str {
    if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }
}
pub(super) struct ToolLifecycle<'a> {
    pub(super) load_output: &'a (dyn Fn(&str, usize) -> Result<String> + Sync),
    pub(super) waiting: &'a (dyn Fn() -> Result<()> + Sync),
    pub(super) executing: &'a (dyn Fn() -> Result<()> + Sync),
    pub(super) cancelled: &'a (dyn Fn() -> bool + Sync),
    pub(super) record: Option<&'a (dyn Fn(i::workspace::rewind::FileChange) -> Result<()> + Sync)>,
}

impl Workspace {
    pub(super) fn image(&self, name: &str) -> Result<Value> {
        let path = self.path(name)?;
        ensure!(path.metadata()?.is_file(), "expected an image file");
        let mut bytes = Vec::new();
        fs::File::open(path)
            .context("open image")?
            .take(8 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 8 * 1024 * 1024, "image exceeds 8 MiB");
        let mime = image_mime(&bytes)?;
        Ok(json!({"type":"image_url", "image_url":{
            "url":format!("data:{mime};base64,{}", STANDARD.encode(&bytes))}}))
    }
    pub(super) fn path(&self, name: &str) -> Result<PathBuf> {
        let relative = Path::new(name);
        let valid = !name.is_empty()
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        ensure!(valid, "path must be relative and cannot contain '..'");
        let candidate = self.root.join(relative);
        // Resolve each existing ancestor, including symlinks, before allowing new files.
        let mut ancestor = candidate.as_path();
        loop {
            match fs::symlink_metadata(ancestor) {
                Ok(_) => break,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    ancestor = ancestor.parent().context("no existing parent")?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        let resolved = dunce::canonicalize(ancestor).context("resolve path")?;
        ensure!(resolved.starts_with(&self.root), "path escapes workspace");
        Ok(candidate)
    }
    pub(super) fn approve(&self, description: &str, ask: bool) -> Result<()> {
        if ask {
            let _span = self.meter.span("approval_wait");
            eprintln!("\n{description}");
            if env::var_os("I_CONSOLE_GATE").is_some() && description.len() <= 16384 {
                console_phase(i::agent::lifecycle::Phase::ApprovalRequested);
                console_frame(&format!(":gate:{}", serde_json::to_string(description)?));
            }
            ensure!(
                prompt("Allow? [y/N] ")?.eq_ignore_ascii_case("y"),
                blockers::Kind::ApprovalDenied
            );
        }
        Ok(())
    }
    pub(super) fn authorize_tool(
        &self,
        name: &str,
        args: &Value,
        plugins: &Plugins,
        plugin: Option<&Value>,
        read_only: bool,
        waiting: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<()> {
        ensure!(args.is_object(), "tool arguments must be an object");
        ensure!(
            !plugins.tool_policy.denies(name, args),
            blockers::Kind::PolicyDenied
        );
        let shell_opt_in = name == "shell" && plugin.is_none() && plugins.allow_unsandboxed_shell;
        let mandatory = (if shell_opt_in {
            plugins
                .tool_policy
                .explicitly_requires_confirmation(name, args)
        } else {
            plugins.tool_policy.requires_confirmation(name, args)
        }) || plugin.is_some_and(|plugin| plugin["risk"] == "high");
        if plugin.is_some() && matches!(name, "browser_verify" | "mac_verify") {
            ensure!(!share_sandbox::shared(), "UI verification is local only");
        }
        let decision = if self.yes || read_only || shell_opt_in {
            "allow"
        } else {
            "ask"
        };
        let event =
            json!({"name":name,"arguments":args,"external":plugin.is_some(),"decision":decision});
        let gate = plugins.emit("tool_approval", event)?;
        let decision = field(&gate, "decision")?;
        if decision == "deny" {
            bail!(blockers::Kind::ApprovalDenied);
        }
        ensure!(
            matches!(decision, "allow" | "ask"),
            "approval denied or invalid: {decision}"
        );
        let boundary = if share_sandbox::shared() && (name == "shell" || plugin.is_some()) {
            "isolated, read-only snapshot, no network"
        } else {
            "not sandboxed"
        };
        let description =
            format!("TOOL {name} ({boundary})\nArguments: {args}\nPlugin: {plugin:?}");
        // A newly generated call may repeat an effect lost between execution
        // and journal commit, even if its ID or arguments have changed.
        let ask = if self.recovering_effects || console_requires_ask(plugins.allow_all) {
            !read_only || plugin.is_some() || mandatory || decision == "ask"
        } else {
            ((decision == "ask" || mandatory) && !plugins.allow_all)
                || plugins
                    .tool_policy
                    .explicitly_requires_confirmation(name, args)
        };
        if ask {
            waiting()?;
        }
        self.approve(&description, ask)
    }
    #[cfg(test)]
    pub(super) async fn tool(
        &self,
        name: &str,
        args: &Value,
        plugins: &Plugins,
        slots: usize,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Value> {
        self.dispatch_tool(
            name,
            args,
            plugins,
            slots,
            ToolLifecycle {
                load_output: &|_, _| bail!("no retained outputs"),
                waiting: &|| Ok(()),
                executing: &|| Ok(()),
                cancelled,
                record: None,
            },
        )
        .await
    }
    // The destination and each source are separately subject to host policy.
    fn bind_inputs(
        &self,
        name: &str,
        args: &Value,
        plugins: &Plugins,
        plugin: Option<&Value>,
        lifecycle: &ToolLifecycle<'_>,
    ) -> Result<serde_json::Map<String, Value>> {
        let ToolLifecycle {
            load_output,
            waiting,
            cancelled,
            ..
        } = *lifecycle;
        let inputs = if name == "shell" && args.get("output_ids").is_some() {
            ensure!(
                plugins.shell_output_inputs,
                "shell output inputs are disabled"
            );
            let ids = args["output_ids"]
                .as_array()
                .filter(|ids| !ids.is_empty())
                .context("expected output_ids array")?;
            Some(ids.iter().collect::<Vec<_>>())
        } else if plugin.is_some_and(|p| p["archive_inputs"] == true) {
            let mut ids = Vec::new();
            if let Some(files) = args["files"].as_array() {
                ensure!(
                    files.len() <= 8 && !share_sandbox::shared(),
                    "input binding unavailable"
                );
                for file in files {
                    if let Some(path) = file.get("path") {
                        ensure!(!cancelled(), "cancelled");
                        let read = json!({"path":path,"files":[{"path":path}],"destination":name});
                        self.authorize_tool("read", &read, plugins, None, true, waiting)?;
                    }
                    if let Some(id) = file.get("output_id") {
                        ids.push(id);
                    }
                }
            }
            Some(ids)
        } else {
            None
        };
        let mut bound = serde_json::Map::new();
        if let Some(ids) = inputs.filter(|ids| !ids.is_empty()) {
            ensure!(
                ids.len() <= 4 && plugins.output_paging && !share_sandbox::shared(),
                "output inputs unavailable or too many IDs"
            );
            let mut remaining = 8 * 1024 * 1024;
            for value in ids {
                let id = value
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 128)
                    .context("invalid output ID")?;
                if bound.contains_key(id) {
                    continue;
                }
                ensure!(!cancelled(), "cancelled");
                self.authorize_tool(
                    lean::OUTPUT_PAGE_TOOL,
                    &json!({"id":id,"complete":true,"destination":name}),
                    plugins,
                    None,
                    true,
                    waiting,
                )?;
                ensure!(!cancelled(), "cancelled");
                let text = load_output(id, remaining)?;
                ensure!(!cancelled(), "cancelled");
                remaining = remaining
                    .checked_sub(text.len())
                    .context("output inputs exceed 8 MiB")?;
                bound.insert(id.to_owned(), Value::String(text));
            }
        }
        Ok(bound)
    }

    pub(super) async fn dispatch_tool(
        &self,
        name: &str,
        args: &Value,
        plugins: &Plugins,
        slots: usize,
        lifecycle: ToolLifecycle<'_>,
    ) -> Result<Value> {
        let ToolLifecycle {
            waiting,
            executing,
            cancelled,
            record,
            ..
        } = lifecycle;
        ensure!(!cancelled(), "cancelled");
        ensure!(args.is_object(), "tool arguments must be an object");
        let shell_limit = if name == "shell" {
            Some(shell_call_timeout(args, self.timeout)?)
        } else {
            None
        };
        let plugin = plugins.tools.iter().find(|p| p["name"] == name);
        let native = tools()
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == name);
        ensure!(plugin.is_some() || native, "unknown tool: {name}");
        let files = i::platform::native::NativeFs::new(self.root.clone())?;
        let files = if env::var_os("I_CONSOLE_SHARED_TASK").is_some() {
            files.restricted()
        } else {
            files
        };
        let original = if name == "edit" {
            Some(read_text(&files.path(Path::new(field(args, "path")?))?)?)
        } else {
            None
        };
        self.authorize_tool(
            name,
            args,
            plugins,
            plugin,
            matches!(name, "read" | "view_image" | "list" | "glob" | "search"),
            waiting,
        )?;
        ensure!(!cancelled(), "cancelled");
        console_frame(&format!(":tool-name:{name}"));
        let _timing = ConsoleToolTiming(Instant::now());
        let bound = self.bind_inputs(name, args, plugins, plugin, &lifecycle)?;
        ensure!(!cancelled(), "cancelled");
        if let Some(plugin) = plugin {
            executing()?;
            let mut data = json!({"name":name,"arguments":args});
            if !bound.is_empty() {
                data["inputs"] = Value::Object(bound);
            }
            ensure!(!cancelled(), "cancelled");
            return plugins.call_with_cancel(plugin, "tool", data, Some(cancelled));
        }
        let files = if plugins.allow_all
            && matches!(name, "read" | "list" | "search" | "glob" | "view_image")
            && !self.recovering_effects
            && !share_sandbox::shared()
            && !console_requires_ask(true)
        {
            files.with_external_reads()
        } else {
            files
        };
        let mut shared = i::workspace::Workspace::new(
            files,
            i::workspace::Limits {
                file_bytes: 2_000_000,
                write_bytes: usize::MAX,
                output_bytes: self.io_limit,
            },
        );
        shared.exclude_downloads = true;
        shared.read_versions = self.read_versions.clone();
        if name == "download" {
            let request: i::workspace::archive::DownloadRequest =
                serde_json::from_value(args.clone())?;
            let archive = shared.archive(&request).await?;
            let relative = format!(".i/downloads/{}", archive.filename);
            if let Some(paths) = &request.paths {
                for source in paths {
                    let source = i::workspace::path::validate(source, false)?;
                    ensure!(
                        !Path::new(&relative).starts_with(source),
                        "archive output overlaps selected source"
                    );
                }
            }
            // Only the host-generated ZIP destination can use the private output directory.
            let output = i::platform::native::NativeFs::new(self.root.clone())?;
            let target = output.archive_target(Path::new(&relative))?;
            let overwrite =
                target.exists() && (!plugins.allow_all || console_requires_ask(plugins.allow_all));
            if overwrite {
                waiting()?;
            }
            self.approve(&format!("OVERWRITE {}", target.display()), overwrite)?;
            ensure!(!cancelled(), "cancelled");
            executing()?;
            output.write_archive(Path::new(&relative), &archive.bytes)?;
            return Ok(
                json!({"output":format!("Saved ZIP: {} ({} entries)", target.display(), archive.entries)}),
            );
        }
        if matches!(
            name,
            "read" | "write" | "edit" | "view_image" | "list" | "glob" | "search"
        ) {
            if name == "view_image" {
                ensure!(
                    plugins.vision,
                    "image tool unavailable for this model; check /model capabilities"
                );
                ensure!(slots > 0, "at most 8 images per tool batch");
                shared.limits.file_bytes = 8 * 1024 * 1024;
            }
            if let Some(original) = original {
                ensure!(
                    read_text(&shared.fs.path(Path::new(field(args, "path")?))?)? == original,
                    "file changed during approval; retry"
                );
            }
            executing()?;
            return if let Some(record) = record {
                shared
                    .execute_recorded(
                        name,
                        args,
                        Some(|change| std::future::ready(record(change))),
                    )
                    .await
            } else {
                shared.execute(name, args).await
            };
        }
        ensure!(name == "shell", "unknown tool: {name}");
        let stdin = if bound.is_empty() {
            Stdio::null()
        } else {
            // An anonymous file cannot block a command that never drains stdin.
            use std::io::Seek;
            let mut file = tempfile::tempfile()?;
            serde_json::to_writer(&mut file, &bound)?;
            file.rewind()?;
            Stdio::from(file)
        };
        ensure!(!cancelled(), "cancelled");
        executing()?;
        let (output, timed_out) = self.shell_with_stdin(
            field(args, "command")?,
            shell_limit.context("missing shell timeout policy")?,
            cancelled,
            stdin,
        )?;
        Ok(json!({"output":output,"_i_shell_timed_out":timed_out}))
    }
    #[cfg(test)]
    pub(super) fn shell(
        &self,
        command: &str,
        limit: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<(String, bool)> {
        self.shell_with_stdin(command, limit, cancelled, Stdio::null())
    }

    fn shell_with_stdin(
        &self,
        command: &str,
        limit: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
        stdin: Stdio,
    ) -> Result<(String, bool)> {
        let (mut cmd, _snapshot) = share_sandbox::command(&self.root, shell_program())?;
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // cmd /S removes the outer quotes. CRT escaping would corrupt inner quotes.
            cmd.args(["/D", "/S", "/C"])
                .raw_arg(format!("\"{command}\""));
        }
        #[cfg(not(windows))]
        cmd.arg("-c").arg(command);
        cmd.env_remove("I_APPROVAL_TOKEN")
            .env_remove("I_CONSOLE_CANCEL_FILE")
            .env_remove("I_CONSOLE_OWNER_LEASE")
            .env_remove(i_session::steering::INBOX_ENV)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        ensure!(!cancelled(), "cancelled");
        let mut child = cmd.group_spawn().context("start shell")?;
        let activity = Arc::new(AtomicBool::new(false));
        let stdout = drain(
            child.inner().stdout.take().context("missing stdout")?,
            self.io_limit,
            activity.clone(),
        );
        let stderr = drain(
            child.inner().stderr.take().context("missing stderr")?,
            self.io_limit,
            activity.clone(),
        );
        let started = Instant::now();
        console_frame(&format!(":shell:{}", limit.as_secs()));
        let outcome = wait_process(child, started, limit, cancelled, &activity);
        let elapsed = started.elapsed();
        console_frame(":shell-done");
        let (status, timed_out, cancelled) = outcome?;
        let hint = if timed_out {
            "\nShell timed out. Do not retry blindly. Check partial output and side effects, then diagnose the blocked step separately. For known long builds set timeout_seconds within the host cap."
        } else {
            ""
        };
        // Detached descendants can retain pipes; never block forever joining reader threads.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !(stdout.is_finished() && stderr.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        Ok((
            format!(
                "status: {status}; timed_out: {timed_out}; cancelled: {cancelled}; elapsed: {:.1}s; timeout: {}{hint}\nstdout:\n{}\nstderr:\n{}",
                elapsed.as_secs_f64(),
                if limit.is_zero() {
                    "none".into()
                } else {
                    format!("{}s", limit.as_secs_f64())
                },
                collected(stdout, self.io_limit),
                collected(stderr, self.io_limit)
            ),
            timed_out,
        ))
    }
}

pub(super) fn shell_call_timeout(args: &Value, host: Option<Duration>) -> Result<Duration> {
    let Some(timeout) = args.get("timeout_seconds") else {
        return Ok(host.unwrap_or(Duration::from_secs(120)));
    };
    let seconds = timeout
        .as_u64()
        .filter(|value| (1..=86_400).contains(value))
        .context("shell timeout_seconds must be an integer in 1..=86400")?;
    let requested = Duration::from_secs(seconds);
    Ok(host
        .filter(|cap| !cap.is_zero())
        .map_or(requested, |cap| cap.min(requested)))
}
pub(super) fn wait_process(
    mut child: GroupChild,
    start: Instant,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
    activity: &AtomicBool,
) -> Result<(ExitStatus, bool, bool)> {
    let mut last_output = start;
    let mut quiet = false;
    loop {
        if let Some(status) = child.try_wait()? {
            let _ = child.kill();
            return Ok((status, false, false));
        }
        let was_cancelled = cancelled();
        let timed_out = !was_cancelled && !limit.is_zero() && start.elapsed() >= limit;
        if was_cancelled || timed_out {
            let _ = child.kill();
            return Ok((child.wait()?, timed_out, was_cancelled));
        }
        if activity.swap(false, Ordering::Relaxed) {
            last_output = Instant::now();
        }
        let silent = last_output.elapsed() >= Duration::from_secs(30);
        if silent != quiet {
            quiet = silent;
            console_frame(if quiet {
                ":shell-quiet"
            } else {
                ":shell-active"
            });
        }
        thread::sleep(Duration::from_millis(10));
    }
}
pub(super) fn drain(
    mut reader: impl Read + Send + 'static,
    limit: usize,
    activity: Arc<AtomicBool>,
) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0; 8192];
        while let n @ 1.. = reader.read(&mut buffer)? {
            activity.store(true, Ordering::Relaxed);
            let retain = n.min((limit + 1).saturating_sub(kept.len()));
            kept.extend_from_slice(&buffer[..retain]);
        }
        Ok(kept)
    })
}
pub(super) fn collected(handle: thread::JoinHandle<io::Result<Vec<u8>>>, limit: usize) -> String {
    if !handle.is_finished() {
        return "[output unavailable: pipe still open]".into();
    }
    match handle.join() {
        Ok(Ok(bytes)) => clip(&String::from_utf8_lossy(&bytes), limit),
        _ => "[failed to capture output]".into(),
    }
}
