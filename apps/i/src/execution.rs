use super::*;
use i::platform::FileSystem as _;
use i_protocol::approval::{self as scoped_approval, Decision, Reply};
use i_protocol::harness::HarnessEvent;
use std::sync::atomic::{AtomicBool, Ordering};
mod shell_preview;

fn scoped_decision(id: u64, line: &str) -> Decision {
    match serde_json::from_str::<Reply>(line) {
        Ok(reply) if reply.id == id => reply.decision,
        _ => Decision::Deny,
    }
}

#[test]
fn scoped_approval_rejects_replayed_legacy_or_malformed_replies() {
    for decision in [Decision::Allow, Decision::Deny, Decision::Superseded] {
        let line = serde_json::to_string(&Reply { id: 7, decision }).unwrap();
        assert_eq!(scoped_decision(7, &line), decision);
        assert_eq!(scoped_decision(8, &line), Decision::Deny);
    }
    for line in [
        "",
        "y",
        "approve",
        r#"{"id":7,"decision":"allow","extra":1}"#,
    ] {
        assert_eq!(scoped_decision(7, line), Decision::Deny);
    }
}

// New call IDs and display-only descriptions are not evidence of a new effect.
// Keep only identities, not another copy of file contents or shell arguments.
#[derive(Default)]
pub(super) struct InterruptedEffects(std::collections::HashSet<[u8; 32]>);

impl InterruptedEffects {
    fn key(name: &str, args: &Value) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        match name {
            "write" | "edit" => {
                hash.update(b"file\0");
                let path = Path::new(args["path"].as_str().unwrap_or_default());
                for part in path.components() {
                    if let std::path::Component::Normal(component) = part {
                        hash.update(component.as_encoded_bytes());
                        hash.update([0]);
                    }
                }
            }
            "shell" => {
                hash.update(b"command\0");
                hash.update(args["command"].as_str().unwrap_or_default().trim());
            }
            _ => {
                hash.update(b"other\0");
                hash.update(name);
                hash.update([0]);
                hash.update(args.to_string());
            }
        }
        hash.finalize().into()
    }

    pub(super) fn from_journal(journal: &Value) -> Result<Self> {
        let mut effects = Self::default();
        for call in i::agent::history::tool_calls(&journal["assistant"])? {
            let status = journal["calls"]
                .as_array()
                .and_then(|rows| rows.iter().find(|r| r["id"] == call["id"]))
                .and_then(|row| row["status"].as_str());
            if matches!(status, Some("executing" | "started" | "finished")) {
                let function = &call["function"];
                let args = serde_json::from_str(field(function, "arguments")?)?;
                effects.0.insert(Self::key(field(function, "name")?, &args));
            }
        }
        Ok(effects)
    }

    fn repeated(&self, name: &str, args: &Value) -> bool {
        !self.0.is_empty() && self.0.contains(&Self::key(name, args))
    }
}

#[test]
fn interruption_identifies_repeated_effects_even_with_new_ids() -> Result<()> {
    let rows = [
        ("edit", json!({"path":"note","edits":[]}), "executing"),
        (
            "shell",
            json!({"command":"generate","timeout_seconds":10}),
            "finished",
        ),
        ("write", json!({"path":"draft"}), "waiting_approval"),
    ];
    let journal = json!({
        "assistant":{"role":"assistant","tool_calls":rows.iter().enumerate().map(|(i,(name,args,_))|
            json!({"type":"function","id":i.to_string(),"function":{"name":name,"arguments":args.to_string()}})
        ).collect::<Vec<_>>()},
        "calls":rows.iter().enumerate().map(|(i,(_,_,status))|
            json!({"id":i.to_string(),"status":status})
        ).collect::<Vec<_>>()
    });
    let guard = InterruptedEffects::from_journal(&journal)?;
    assert!(guard.repeated("write", &json!({"path":"./note","content":"new"})));
    assert!(guard.repeated(
        "shell",
        &json!({"command":"generate","description":"retry"})
    ));
    assert!(!guard.repeated("shell", &json!({"command":"inspect"})));
    assert!(!guard.repeated("write", &json!({"path":"draft"})));
    Ok(())
}

// Re-read at dispatch: the owner can revoke a Control grant during a hook.
pub(super) fn local_external_access(allow_all: bool) -> bool {
    allow_all
        && !share_sandbox::shared()
        && env::var_os("I_CONSOLE_SHARED_TASK").is_none()
        && !console_requires_ask(true)
}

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
/// The immutable post-hook arguments stay borrowed until admission. No
/// serialized grant, cloneable handle or second copy of file contents.
#[must_use]
pub(super) struct ActionPermit<'a> {
    name: &'a str,
    args: &'a Value,
}

impl ActionPermit<'_> {
    pub(super) fn enter(
        self,
        name: &str,
        args: &Value,
        start: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        ensure!(
            self.name == name && std::ptr::eq(self.args, args),
            blockers::Kind::PolicyDenied
        );
        start()
    }
}

#[test]
fn permit_rejects_rebinding_before_effect_and_propagates_final_denial() -> Result<()> {
    let args = json!({"path":"approved","text":"old"});
    let issue = || ActionPermit {
        name: "write",
        args: &args,
    };
    let calls = std::cell::Cell::new(0);
    let write = || {
        calls.set(calls.get() + 1);
        Ok(())
    };
    assert!(issue().enter("edit", &args, write).is_err());
    assert!(
        issue()
            .enter("write", &json!({"path":"other","text":"old"}), write)
            .is_err()
    );
    assert!(issue().enter("write", &args.clone(), write).is_err());
    assert!(
        issue()
            .enter("write", &args, || bail!("cancelled"))
            .is_err()
    );
    assert_eq!(calls.get(), 0);
    issue().enter("write", &args, write)?;
    assert_eq!(calls.get(), 1);
    Ok(())
}

pub(super) struct ToolLifecycle<'a, F> {
    pub(super) api: Option<&'a Api>,
    pub(super) parallel_read: bool,
    pub(super) load_output: &'a (dyn Fn(&str, usize) -> Result<String> + Sync),
    pub(super) waiting: &'a (dyn Fn() -> Result<()> + Sync),
    pub(super) executing: F,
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
    fn approve_tool(&self, description: &str, ask: bool) -> Result<()> {
        if !ask
            || env::var(scoped_approval::CHANNEL).as_deref() != Ok("1")
            || !interactive_question()
            || !storage_wait::local()
            || share_sandbox::shared()
        {
            return self.approve(description, ask);
        }
        // The authenticated worker pipe scopes this sequence to one turn. An
        // approval for an earlier call can never release the next prompt.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let id =
            u64::from(std::process::id()) << 32 | u64::from(NEXT.fetch_add(1, Ordering::Relaxed));
        let tag = format!("approval-{id}");
        let record = |kind| i_session::steering::record_current(kind, Some(&tag), None);
        record(HarnessEvent::ApprovalRequested)?;
        let _span = self.meter.span("approval_wait");
        eprintln!("\n{description}");
        console_phase(i::agent::lifecycle::Phase::ApprovalRequested);
        console_frame(&format!("{}{id}", scoped_approval::FRAME));
        match scoped_decision(id, &read_prompt("Allow? [y/N] ")?) {
            Decision::Allow => record(HarnessEvent::ApprovalGranted),
            Decision::Deny => {
                record(HarnessEvent::ApprovalDenied).context(blockers::Kind::ApprovalDenied)?;
                bail!(blockers::Kind::ApprovalDenied)
            }
            Decision::Superseded => {
                record(HarnessEvent::ApprovalSuperseded)?;
                bail!(i::agent::RefreshInput)
            }
        }
    }
    pub(super) fn authorize_tool<'a>(
        &self,
        name: &'a str,
        args: &'a Value,
        plugins: &Plugins,
        plugin: Option<&Value>,
        read_only: bool,
        waiting: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<ActionPermit<'a>> {
        self.check_tool(name, args, plugins, plugin, read_only, waiting)?;
        Ok(ActionPermit { name, args })
    }

    // Supplemental policy checks (e.g. bound inputs) do not mint execution rights.
    pub(super) fn check_tool(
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
        let file_confirmation = if plugin.is_none()
            && matches!(name, "write" | "edit")
            && local_external_access(plugins.allow_all)
            && !self.recovering_effects
        {
            let fs = i::platform::native::NativeFs::new(self.root.clone())?.with_external_writes();
            let path = fs.resolve_path(field(args, "path")?, false)?;
            let full = self.root.join(&path);
            plugins
                .tool_policy
                .file_aliases(name, args, &[&path, &full])?
        } else {
            false
        };
        let mandatory = (if shell_opt_in {
            plugins
                .tool_policy
                .explicitly_requires_confirmation(name, args)
        } else {
            plugins.tool_policy.requires_confirmation(name, args)
        }) || file_confirmation
            || plugin.is_some_and(|plugin| plugin["risk"] == "high");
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
        let repeated = (!read_only || plugin.is_some()) && self.interrupted.repeated(name, args);
        let warning = if repeated {
            "Potential repeat of an interrupted batch. Check the previous outcome first.\n"
        } else {
            ""
        };
        let description =
            format!("{warning}TOOL {name} ({boundary})\nArguments: {args}\nPlugin: {plugin:?}");
        // A newly generated call may repeat an effect lost between execution
        // and journal commit, even if its ID or arguments have changed.
        let ask = if repeated || self.recovering_effects || console_requires_ask(plugins.allow_all)
        {
            !read_only || plugin.is_some() || mandatory || decision == "ask"
        } else {
            ((decision == "ask" || mandatory) && !plugins.allow_all)
                || file_confirmation
                || plugins
                    .tool_policy
                    .explicitly_requires_confirmation(name, args)
        };
        if ask {
            waiting()?;
        }
        self.approve_tool(&description, ask)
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
                api: None,
                parallel_read: false,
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
        lifecycle: &ToolLifecycle<'_, impl FnOnce() -> Result<()>>,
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
                        self.check_tool("read", &read, plugins, None, true, waiting)?;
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
                self.check_tool(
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
        lifecycle: ToolLifecycle<'_, impl FnOnce() -> Result<()> + Send + Sync>,
    ) -> Result<Value> {
        let ToolLifecycle {
            waiting,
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
        } else if plugin.is_none()
            && matches!(name, "write" | "edit")
            && !self.recovering_effects
            && local_external_access(plugins.allow_all)
        {
            files.with_external_writes()
        } else {
            files
        };
        let target = if plugin.is_none() && matches!(name, "write" | "edit") {
            Some(files.mutation_target(&files.resolve_path(field(args, "path")?, false)?)?)
        } else {
            None
        };
        let original = if name == "edit"
            && let Some(target) = &target
        {
            Some(read_text(target)?)
        } else {
            None
        };
        let permit = self.authorize_tool(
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
        let executing = || permit.enter(name, args, lifecycle.executing);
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
            let replace = target.try_exists()?;
            let ask = replace && (!plugins.allow_all || console_requires_ask(plugins.allow_all));
            if ask {
                waiting()?;
            }
            self.approve_tool(&format!("OVERWRITE {}", target.display()), ask)?;
            ensure!(!cancelled(), "cancelled");
            executing()?;
            ensure!(!cancelled(), "cancelled");
            if replace {
                output.write_archive(Path::new(&relative), &archive.bytes)?;
            } else {
                // A first save must not replace a file created after the approval check.
                output
                    .write_checked(Path::new(&relative), None, &archive.bytes)
                    .await?;
            }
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
            if let Some(target) = target {
                if !target.starts_with(&self.root) {
                    ensure!(
                        local_external_access(plugins.allow_all),
                        "external write requires local --allow-all in auto mode"
                    );
                }
                ensure!(
                    shared
                        .fs
                        .mutation_target(&shared.fs.resolve_path(field(args, "path")?, false)?)?
                        == target,
                    "file target changed during approval"
                );
                if let Some(original) = original {
                    ensure!(
                        read_text(&target)? == original,
                        "file changed during approval; retry"
                    );
                }
            }
            executing()?;
            if name == "read" && lifecycle.parallel_read {
                // NativeFs uses blocking file I/O. Only move the already authorized
                // read off this task; hooks, journal transitions and writes stay serial.
                let args = args.clone();
                return tokio::task::spawn_blocking(move || {
                    tokio::runtime::Handle::current().block_on(shared.execute("read", &args))
                })
                .await?;
            }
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
        let local = !self.recovering_effects
            && !share_sandbox::shared()
            && env::var_os("I_CONSOLE_SHARED_TASK").is_none()
            && lifecycle
                .api
                .is_some_and(|api| !api.turn.private_turn && api.turn.private_context.is_none());
        let snapshots = if local && record.is_some() {
            shell_snapshots(&self.root).await?
        } else {
            Vec::new()
        };
        let preview = if local
            && console_tools_enabled()
            && !lifecycle
                .api
                .is_some_and(|api| api.plugins.handles("after_tool"))
            && env::var_os("I_NO_SHELL_DIFF").is_none()
        {
            shell_preview::Capture::start(&self.root, field(args, "command")?, &snapshots).await
        } else {
            None
        };
        ensure!(!cancelled(), "cancelled");
        executing()?;
        let run = || {
            self.shell_with_stdin(
                field(args, "command")?,
                shell_limit.context("missing shell timeout policy")?,
                cancelled,
                stdin,
                local
                    && console_tools_enabled()
                    && !lifecycle
                        .api
                        .is_some_and(|api| api.plugins.handles("after_tool")),
            )
        };
        let result = match lifecycle.api {
            Some(api) => api.during_command(run),
            None => run(),
        };
        // A cancelled or failed process may already have modified its files.
        if let Some(record) = record {
            for (path, before) in snapshots {
                if let Err(e) = save_shell_change(&self.root, &path, before, record).await {
                    eprintln!("[Shell rewind unavailable: {e}]");
                }
            }
        }
        let (output, receipt) = result?;
        let diff = match preview {
            Some(capture) => capture.finish().await,
            None => Value::Null,
        };
        Ok(json!({"output":output,"_i_shell_receipt":receipt,"_i_diff":diff}))
    }
    #[cfg(test)]
    pub(super) fn shell(
        &self,
        command: &str,
        limit: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<(String, bool)> {
        self.shell_with_stdin(command, limit, cancelled, Stdio::null(), false)
            .map(|(output, receipt)| (output, receipt.timed_out))
    }

    fn shell_with_stdin(
        &self,
        command: &str,
        limit: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
        stdin: Stdio,
        live: bool,
    ) -> Result<(String, i_protocol::goal_progress::ShellReceipt)> {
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
        cmd.stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        ensure!(!cancelled(), "cancelled");
        let mut child = cmd.group_spawn().context("start shell")?;
        let activity = Arc::new(AtomicBool::new(false));
        let preview = live.then(|| Arc::new(Mutex::new(Vec::new())));
        let stdout = drain_live(
            child.inner().stdout.take().context("missing stdout")?,
            self.io_limit,
            activity.clone(),
            preview.clone(),
        );
        let stderr = drain_live(
            child.inner().stderr.take().context("missing stderr")?,
            self.io_limit,
            activity.clone(),
            preview.clone(),
        );
        let started = Instant::now();
        console_frame(&format!(":shell:{}", limit.as_secs()));
        let tick = std::cell::Cell::new(started);
        let poll = || {
            if let Some(preview) = &preview
                && tick.get().elapsed() >= Duration::from_millis(300)
            {
                tick.set(Instant::now());
                let bytes = std::mem::take(&mut *preview.lock().unwrap());
                if !bytes.is_empty() {
                    console_frame(&format!(
                        ":tool-view:{}",
                        json!({"type":"shell_preview","delta":String::from_utf8_lossy(&bytes)})
                    ));
                }
            }
            cancelled()
        };
        let outcome = wait_process(child, started, limit, &poll, &activity);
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
            i_protocol::goal_progress::ShellReceipt::new(
                command,
                status.code(),
                timed_out,
                cancelled,
            ),
        ))
    }
}

// Explicit owner-selected files only. Do not infer access from shell text.
async fn shell_snapshots(root: &Path) -> Result<Vec<(String, Option<String>)>> {
    let Ok(paths) = env::var("I_SHELL_REWIND_PATHS") else {
        return Ok(Vec::new());
    };
    let paths: std::collections::BTreeSet<String> =
        serde_json::from_str(&paths).context("I_SHELL_REWIND_PATHS expects a JSON array")?;
    ensure!(paths.len() <= 8, "at most eight shell rewind files");
    let files = i::platform::native::NativeFs::new(root.to_owned())?.restricted();
    let mut snapshots = Vec::new();
    for path in paths {
        files.archive_target(Path::new(&path))?;
        let before = i::workspace::rewind::read(&files, Path::new(&path)).await?;
        snapshots.push((path, before));
    }
    Ok(snapshots)
}

async fn save_shell_change(
    root: &Path,
    path: &str,
    before: Option<String>,
    record: &(dyn Fn(i::workspace::rewind::FileChange) -> Result<()> + Sync),
) -> Result<()> {
    let files = i::platform::native::NativeFs::new(root.to_owned())?.restricted();
    files.archive_target(Path::new(path))?;
    let after = i::workspace::rewind::read(&files, Path::new(path)).await?;
    if let Some(change) = i::workspace::rewind::FileChange::snapshot(path, before, after.as_deref())
    {
        record(change)?;
    }
    Ok(())
}

#[tokio::test]
async fn search_protects_delivered_files_without_silently_refreshing_a_baseline() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = i::workspace::Workspace::new(
        i::platform::native::NativeFs::new(temp.path().to_owned())?,
        i::workspace::Limits::browser(),
    );
    let path = temp.path().join("first.txt");
    let other = temp.path().join("second.txt");
    std::fs::write(&path, "visible\nold")?;
    std::fs::write(&other, "visible\nother")?;
    let search = json!({"pattern":"visible","limit":1});
    workspace.execute("search", &search).await?;
    std::fs::write(&path, "visible\neditor")?;
    workspace.execute("search", &search).await?;
    let write = json!({"path":"first.txt","content":"new"});
    let err = workspace.execute("write", &write).await.unwrap_err();
    assert!(err.to_string().contains("changed since last read"), "{err}");
    assert_eq!(std::fs::read_to_string(&path)?, "visible\neditor");
    workspace
        .execute("read", &json!({"files":[{"path":"first.txt"}]}))
        .await?;
    workspace.execute("write", &write).await?;
    workspace
        .execute("search", &json!({"pattern":"visible","mode":"files"}))
        .await?;
    std::fs::write(&other, "changed")?;
    workspace
        .execute("write", &json!({"path":"second.txt","content":"new"}))
        .await?;
    Ok(())
}

#[tokio::test]
async fn external_mutation_checks_aliases_and_does_not_extend_archives() -> Result<()> {
    use i::platform::native::NativeFs;
    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let project = root.join("project");
    std::fs::create_dir(&project)?;
    let note = root.join("note");
    std::fs::write(&note, "before")?;
    let ws = i::workspace::Workspace::new(
        NativeFs::new(project.clone())?.with_external_writes(),
        i::workspace::Limits::browser(),
    );
    ws.execute("read", &json!({"files":[{"path":"../note"}]}))
        .await?;
    std::fs::write(&note, "manual")?;
    let edit = json!({"path":note,"edits":[{"old":"manual","new":"approved"}]});
    assert!(
        ws.execute("edit", &edit)
            .await
            .unwrap_err()
            .to_string()
            .contains("changed since last read")
    );
    ws.execute("read", &json!({"files":[{"path":note}]}))
        .await?;
    let result = ws.execute("edit", &edit).await?;
    assert_eq!(result["_i_diff"]["added"], 1);
    assert_eq!(std::fs::read_to_string(&note)?, "approved");
    assert!(ws.fs.archive_target(&note).is_err());
    assert!(
        NativeFs::new(project.clone())?
            .restricted()
            .with_external_writes()
            .resolve_path("../note", false)
            .is_err()
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&root, root.join("linked"))?;
        assert!(
            ws.execute("write", &json!({"path":"../linked/note","content":"bad"}))
                .await
                .is_err()
        );
        std::fs::hard_link(&note, root.join("hard"))?;
        assert!(
            ws.execute("write", &json!({"path":"../hard","content":"bad"}))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&note)?, "approved");
    }
    Ok(())
}

#[tokio::test]
async fn absolute_reads_protect_relative_writes_even_after_cache_eviction() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = dunce::canonicalize(temp.path())?;
    let path = root.join("note.txt");
    let workspace = i::workspace::Workspace::new(
        i::platform::native::NativeFs::new(root.clone())?.with_external_reads(),
        i::workspace::Limits::browser(),
    );
    std::fs::write(&path, "before")?;
    let read = json!({"files":[{"path":path}]});
    let write = json!({"path":"./note.txt","content":"new"});
    workspace.execute("read", &read).await?;
    let checkpoint = workspace.read_versions.checkpoint(&root);
    assert!(!checkpoint.is_empty());
    assert!(!checkpoint.windows(8).any(|s| s == b"note.txt"));
    let workspace = i::workspace::Workspace::new(
        i::platform::native::NativeFs::new(root.clone())?.with_external_reads(),
        i::workspace::Limits::browser(),
    );
    workspace
        .read_versions
        .restore_checkpoint(&root, &checkpoint)?;
    std::fs::write(&path, "editor")?;
    assert!(
        workspace
            .execute("write", &write)
            .await
            .unwrap_err()
            .to_string()
            .contains("changed since last read")
    );
    for batch in 0..32 {
        let mut files = Vec::new();
        for i in 0..16 {
            let name = format!("file-{batch}-{i}");
            std::fs::write(root.join(&name), "x")?;
            files.push(json!({"path":name}));
        }
        workspace.execute("read", &json!({"files":files})).await?;
    }
    let mut full = workspace.read_versions.checkpoint(&root);
    assert!(full.len() <= 66 * 1024);
    let workspace = i::workspace::Workspace::new(
        i::platform::native::NativeFs::new(root.clone())?.with_external_reads(),
        i::workspace::Limits::browser(),
    );
    assert!(
        workspace
            .read_versions
            .restore_checkpoint(&root.join("other"), &full)
            .is_err()
    );
    full[45] ^= 1;
    assert!(
        workspace
            .read_versions
            .restore_checkpoint(&root, &full)
            .is_err()
    );
    full[45] ^= 1;
    workspace.read_versions.restore_checkpoint(&root, &full)?;
    let err = workspace.execute("write", &write).await.unwrap_err();
    assert!(err.to_string().contains("baseline expired"), "{err}");
    assert_eq!(std::fs::read_to_string(&path)?, "editor");
    workspace.execute("read", &read).await?;
    workspace.execute("write", &write).await?;
    assert_eq!(std::fs::read_to_string(&path)?, "new");
    assert!(
        workspace
            .execute("write", &json!({"path":path,"content":"no"}))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn checked_mutations_guard_reads_and_commit_races() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let path = root.join("note.txt");
    let workspace = i::workspace::Workspace::new(
        i::platform::native::NativeFs::new(root)?,
        i::workspace::Limits::browser(),
    );
    std::fs::write(&path, "original")?;
    let read = json!({"files":[{"path":"note.txt"}]});
    let write = json!({"path":"note.txt","content":"new"});
    let edit = json!({"path":"note.txt","edits":[{"old":"original","new":"updated"}]});
    workspace.execute("read", &read).await?;
    std::fs::write(&path, "original plus editor changes")?;
    workspace
        .execute(
            "read",
            &json!({"files":[{"path":"note.txt","start_line":99}]}),
        )
        .await?;
    for (name, args) in [("write", &write), ("edit", &edit)] {
        let err = workspace.execute(name, args).await.unwrap_err();
        assert!(err.to_string().contains("changed since last read"), "{err}");
    }
    workspace.execute("read", &read).await?;
    workspace.execute("edit", &edit).await?;
    assert_eq!(
        std::fs::read_to_string(&path)?,
        "updated plus editor changes"
    );
    let race =
        |_| std::future::ready(std::fs::write(&path, "external").map_err(anyhow::Error::from));
    assert!(
        workspace
            .execute_recorded("write", &write, Some(race))
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&path)?, "external");
    std::fs::remove_file(&path)?;
    assert!(workspace.execute("write", &write).await.is_err());
    assert!(!path.exists());
    let create = json!({"path":"other.txt","content":"new"});
    let other = temp.path().join("other.txt");
    let race =
        |_| std::future::ready(std::fs::write(&other, "manual").map_err(anyhow::Error::from));
    assert!(
        workspace
            .execute_recorded("write", &create, Some(race))
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(other)?, "manual");
    Ok(())
}

#[tokio::test]
async fn shell_rewind_refuses_intervening_edits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let path = root.join("note.txt");
    std::fs::write(&path, "after")?;
    let captured = std::sync::Mutex::new(None);
    save_shell_change(&root, "note.txt", Some("before".to_owned()), &|change| {
        *captured.lock().unwrap() = Some(change);
        Ok(())
    })
    .await?;
    let change = captured.into_inner().unwrap().unwrap();
    let files = i::platform::native::NativeFs::new(root)?.restricted();
    std::fs::write(&path, "manual")?;
    assert!(change.apply(&files, true).await.is_err());
    assert_eq!(std::fs::read_to_string(&path)?, "manual");
    std::fs::write(&path, "after")?;
    change.apply(&files, true).await?;
    assert_eq!(std::fs::read_to_string(&path)?, "before");
    let deleted =
        i::workspace::rewind::FileChange::snapshot("note.txt", Some("saved".into()), None).unwrap();
    assert!(deleted.apply(&files, true).await.is_err());
    std::fs::remove_file(&path)?;
    assert!(
        deleted
            .apply(&files, false)
            .await?
            .starts_with("--- /dev/null")
    );
    assert!(!path.exists());
    deleted.apply(&files, true).await?;
    assert_eq!(std::fs::read_to_string(path)?, "saved");
    Ok(())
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
    reader: impl Read + Send + 'static,
    limit: usize,
    activity: Arc<AtomicBool>,
) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    drain_live(reader, limit, activity, None)
}
fn drain_live(
    mut reader: impl Read + Send + 'static,
    limit: usize,
    activity: Arc<AtomicBool>,
    preview: Option<Arc<Mutex<Vec<u8>>>>,
) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0; 8192];
        while let n @ 1.. = reader.read(&mut buffer)? {
            activity.store(true, Ordering::Relaxed);
            if let Some(preview) = &preview {
                let mut tail = preview.lock().unwrap();
                if tail.len() + n > 4096 {
                    tail.clear();
                }
                tail.extend_from_slice(&buffer[n.saturating_sub(4096)..n]);
            }
            let retain = n.min((limit + 1).saturating_sub(kept.len()));
            kept.extend_from_slice(&buffer[..retain]);
        }
        Ok(kept)
    })
}
#[test]
fn output_capture_bounds_preview_separately_and_never_joins_an_open_pipe() -> Result<()> {
    let activity = Arc::new(AtomicBool::new(false));
    let preview = Arc::new(Mutex::new(Vec::new()));
    let mut bytes = vec![b'x'; 8192];
    bytes.extend_from_slice(&[b'y'; 4096]);
    let reader = drain_live(
        io::Cursor::new(bytes),
        5,
        activity.clone(),
        Some(preview.clone()),
    );
    // One byte beyond the limit signals truncation. The preview is the latest output.
    assert_eq!(reader.join().unwrap()?, b"xxxxxx");
    assert!(activity.load(Ordering::Relaxed));
    assert_eq!(preview.lock().unwrap().as_slice(), &[b'y'; 4096]);

    let (release, wait) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let pipe = thread::spawn(move || {
        let _ = wait.recv_timeout(Duration::from_secs(5));
        let _ = done.send(());
        Ok(b"late".to_vec())
    });
    assert_eq!(collected(pipe, 5), "[output unavailable: pipe still open]");
    release.send(())?;
    finished.recv_timeout(Duration::from_secs(5))?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn quiet_process_activity_then_cancellation_wins_over_timeout() -> Result<()> {
    let child = Command::new("/bin/sleep").arg("10").group_spawn()?;
    let activity = AtomicBool::new(false);
    let polls = std::cell::Cell::new(0);
    let cancel = || {
        polls.set(polls.get() + 1);
        if polls.get() == 2 {
            activity.store(true, Ordering::Relaxed);
        }
        polls.get() >= 3
    };
    // Enter the quiet state without sleeping for 30 seconds; the next poll wakes it.
    let start = Instant::now() - Duration::from_secs(31);
    let (status, timeout, cancelled) =
        wait_process(child, start, Duration::ZERO, &cancel, &activity)?;
    assert!(!status.success());
    assert!(!timeout);
    assert!(cancelled);
    assert_eq!(polls.get(), 3);
    assert!(!activity.load(Ordering::Relaxed));
    Ok(())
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
