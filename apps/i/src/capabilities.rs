use super::*;
mod modules;
type WorkerSlot = Arc<Mutex<Option<Worker>>>;

pub(super) fn extended_file_tool(function: &Value) -> bool {
    matches!(
        function["name"].as_str(),
        Some("write" | "search" | "download")
    )
}

pub(super) struct Plugins {
    initial: std::sync::OnceLock<Value>,
    expanded: std::sync::OnceLock<Value>,
    pub(super) read_hints: bool,
    pub(super) defer_file_tools: bool,
    file_tools_loaded: std::sync::atomic::AtomicBool,
    pub(super) output_paging: bool,
    pub(super) report_blockers: bool,
    pub(super) allow_unsandboxed_shell: bool,
    pub(super) allow_all: bool,
    pub(super) tool_policy: i::agent::policy::ToolPolicy,
    pub(super) provider: Value,
    workers: Mutex<HashMap<String, WorkerSlot>>,
    pub(super) io_limit: usize,
    pub(super) tools: Vec<Value>,
    pub(super) definitions: Vec<Value>,
    pub(super) budget_tools: Vec<Value>,
    hooks: Vec<Value>,
    pub(super) analyses: Vec<Value>,
    pub(super) dir: PathBuf,
    pub(super) root: PathBuf,
}

impl Plugins {
    #[cfg(test)]
    pub(super) fn worker_count(&self) -> usize {
        self.workers
            .lock()
            .unwrap()
            .values()
            .filter(|slot| slot.lock().unwrap().is_some())
            .count()
    }

    pub(super) fn harness_tool(&self, name: &str) -> bool {
        if name == lean::OUTPUT_PAGE_TOOL {
            self.output_paging
        } else if name == blockers::TOOL {
            self.report_blockers
        } else {
            lean::is_query(name)
        }
    }

    pub(super) fn enable_file_tools(&self) {
        self.file_tools_loaded
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    // One immutable schema per disclosure stage, scoped to this plugin set.
    pub(super) fn builtins(&self) -> &Value {
        let deferred = self.defer_file_tools
            && !self
                .file_tools_loaded
                .load(std::sync::atomic::Ordering::Relaxed);
        let cache = if deferred {
            &self.initial
        } else {
            &self.expanded
        };
        cache.get_or_init(|| {
                let mut schemas = tools().as_array().unwrap().clone();
                schemas.extend(lean::schemas().into_iter().filter(|tool| {
                    self.harness_tool(tool["function"]["name"].as_str().unwrap_or_default())
                }));
                if self.report_blockers {
                    schemas.push(blockers::schema());
                }
                if interactive_question() {
                    schemas.push(i::agent::question::schema());
                }
                if i_services::terminal::enabled() {
                    schemas.push(i_services::terminal::schema());
                }
                if self.defer_file_tools {
                    // Discovery appends definitions without changing the existing prefix.
                    schemas.sort_by_key(|s| extended_file_tool(&s["function"]));
                    if deferred {
                        schemas.retain(|s| !extended_file_tool(&s["function"]));
                    }
                    for schema in &mut schemas {
                        let f = &mut schema["function"];
                        if f["name"] == "runtime_status" {
                            f["parameters"]["properties"]["file_tools"] = json!({"type":"boolean","description":"Set true to enable write, search and download."});
                        }
                    }
                }
                json!(schemas)
            })
    }

    pub(super) fn call(&self, entry: &Value, event: &str, data: Value) -> Result<Value> {
        let dir = dunce::canonicalize(self.dir.join(entry["cwd"].as_str().unwrap_or("")))?;
        let isolated = event == "tool" && share_sandbox::shared();
        let key = json!([
            entry["module"],
            entry["module_version"],
            entry["exec"],
            dir,
            isolated
        ])
        .to_string();
        let slot = self
            .workers
            .lock()
            .map_err(|_| anyhow::anyhow!("worker registry lock poisoned"))?
            .entry(key)
            .or_default()
            .clone();
        // A slow worker must not hold the registry lock across process I/O.
        let mut worker = slot
            .lock()
            .map_err(|_| anyhow::anyhow!("plugin worker lock poisoned"))?;
        if worker.is_none() {
            *worker = Some(if isolated {
                Worker::isolated_tool(&entry["exec"], &dir, self.io_limit)?
            } else {
                Worker::start(&entry["exec"], &dir, self.io_limit)?
            });
        }
        let result = worker.as_mut().unwrap().call(
            json!({"event":event,"workspace":self.root,"data":data}),
            Duration::from_secs(15),
        );
        if result.is_err() {
            *worker = None;
        } // Never replay a failed operation.
        result
    }
    pub(super) fn event_hooks<'a>(&'a self, event: &'a str) -> impl Iterator<Item = &'a Value> {
        self.hooks.iter().filter(move |hook| {
            hook["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e == event || e == "*")
        })
    }
    pub(super) fn handles(&self, event: &str) -> bool {
        self.event_hooks(event).next().is_some()
    }
    pub(super) fn emit(&self, event: &str, mut data: Value) -> Result<Value> {
        for hook in self.event_hooks(event) {
            data = self
                .call(hook, event, data)
                .with_context(|| format!("plugin event {event}"))?;
            if event == "tool_approval" {
                match data["decision"].as_str() {
                    Some("deny") => break,
                    Some("ask" | "allow") => {}
                    _ => bail!("approval denied or invalid decision"),
                }
            }
        }
        Ok(data)
    }
}
#[test]
fn disclosure_is_scoped_and_preserves_the_initial_prefix() {
    let mut first = load_plugins(None).unwrap();
    let mut second = load_plugins(None).unwrap();
    first.defer_file_tools = true;
    second.defer_file_tools = true;
    let initial = first.builtins().as_array().unwrap();
    first.enable_file_tools();
    let full = first.builtins().as_array().unwrap();
    assert!(full.len() > initial.len());
    assert!(full.starts_with(initial));
    assert_eq!(second.builtins().as_array().unwrap(), initial);
}

#[test]
fn hooks_reject_ambiguous_subscriptions_before_launch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugins.json");
    for events in [
        json!([""]),
        json!(["*", "before_tool"]),
        json!(["before_tool", "before_tool"]),
    ] {
        std::fs::write(
            &path,
            json!({"tools":[],"hooks":[{"events":events,"exec":["fake"]}]}).to_string(),
        )
        .unwrap();
        assert!(load_plugins(Some(&path)).is_err());
    }
}

pub(super) fn load_plugins(path: Option<&Path>) -> Result<Plugins> {
    validate(&resolve(path)?, path)
}

pub(super) fn resolve(path: Option<&Path>) -> Result<Value> {
    let manifest = match path {
        Some(p) => serde_json::from_str(&read_text(p)?)?,
        None => json!({"tools":[]}),
    };
    let mut manifest = native_bundle::resolve_manifest(manifest)?;
    modules::expand(
        &mut manifest,
        path.and_then(Path::parent).unwrap_or(Path::new(".")),
    )?;
    if let Some(obj) = manifest.as_object_mut() {
        obj.remove("modules");
    }
    Ok(manifest)
}

fn validate_worker(entry: &Value, kind: &str) -> Result<()> {
    let argv = entry["exec"].as_array().context("exec must be an array")?;
    ensure!(
        argv.first()
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            && argv
                .iter()
                .all(|arg| arg.as_str().is_some_and(|s| !s.contains('\0'))),
        "invalid {kind} exec"
    );
    Ok(())
}

pub(super) fn validate(manifest: &Value, path: Option<&Path>) -> Result<Plugins> {
    if let Some(provider) = manifest.get("provider") {
        validate_worker(provider, "provider")?;
    }
    ensure!(
        manifest.get("builtin_profile").is_none(),
        "portable builtins require bundled i"
    );
    ensure!(
        manifest.get("harness").is_none_or(|value| value == "lean"),
        "only the lean harness is supported"
    );
    ensure!(
        manifest.get("read_hints").is_none_or(Value::is_boolean),
        "read_hints must be a boolean"
    );
    ensure!(
        manifest.get("output_paging").is_none_or(Value::is_boolean),
        "output_paging must be a boolean"
    );
    ensure!(
        manifest
            .get("defer_file_tools")
            .is_none_or(Value::is_boolean),
        "defer_file_tools must be a boolean"
    );
    let plugins = manifest["tools"]
        .as_array()
        .context("manifest needs tools array")?;
    let hooks = manifest
        .get("hooks")
        .unwrap_or(&json!([]))
        .as_array()
        .context("invalid hooks")?
        .clone();
    ensure!(hooks.len() <= 32, "at most 32 hooks");
    for hook in &hooks {
        ensure!(
            hook["events"].as_array().is_some_and(|e| !e.is_empty()
                && e.iter()
                    .all(|v| v.as_str().is_some_and(|s| s == "*" || valid_name(s)))
                && e.iter().collect::<std::collections::HashSet<_>>().len() == e.len()
                && (e.len() == 1 || !e.iter().any(|v| v == "*"))),
            "invalid hook events"
        );
        validate_worker(hook, "hook")?;
    }
    ensure!(plugins.len() <= 32, "at most 32 plugins");
    let mut names: Vec<String> = tools()
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
        .collect();
    for plugin in plugins {
        let name = field(plugin, "name")?;
        ensure!(valid_name(name), "invalid plugin name");
        ensure!(
            !names.iter().any(|n| n == name)
                && !lean::is_query(name)
                && name != i::agent::question::TOOL
                && name != i_services::terminal::TOOL,
            "duplicate or reserved plugin name: {name}"
        );
        names.push(name.into());
        ensure!(
            !field(plugin, "description")?.trim().is_empty(),
            "empty plugin description"
        );
        validate_worker(plugin, "tool")?;
        ensure!(
            plugin["parameters"]["type"] == "object",
            "plugin parameters must be an object schema"
        );
        ensure!(
            plugin
                .get("risk")
                .is_none_or(|risk| matches!(risk.as_str(), Some("normal" | "high"))),
            "tool risk must be normal or high"
        );
    }
    let executable = env::current_exe()?;
    let exec = json!([executable, "--runtime", "provider"]);
    let definitions: Vec<_> = plugins.iter().map(tool_definition).collect();
    let budget_tools = definitions
        .iter()
        .map(|p| json!({"type":"function","function":p}))
        .collect();
    Ok(Plugins {
        definitions,
        budget_tools,
        initial: Default::default(),
        expanded: Default::default(),
        read_hints: manifest["read_hints"] != false,
        defer_file_tools: manifest["defer_file_tools"] == true,
        file_tools_loaded: Default::default(),
        output_paging: manifest["output_paging"].as_bool().unwrap_or(true),
        report_blockers: false,
        allow_unsandboxed_shell: false,
        allow_all: false,
        tool_policy: Default::default(),
        provider: manifest
            .get("provider")
            .cloned()
            .unwrap_or(json!({"exec":exec})),
        workers: Mutex::default(),
        io_limit: 1024 * 1024,
        tools: plugins.clone(),
        hooks,
        analyses: analysis_native::entries(manifest)?,
        dir: path
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .into(),
        root: env::current_dir()?,
    })
}
fn tool_definition(f: &Value) -> Value {
    json!({"name":f["name"],"description":f["description"],"parameters":f["parameters"]})
}
pub(super) fn tools() -> &'static Value {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| {
        serde_json::from_str(include_str!("../../../plugins/tools/tools.json"))
            .expect("valid built-in tool schemas")
    })
}
