use super::*;

fn summary(facts: &Value) -> String {
    let mut fields = Vec::new();
    if let Some(name) = facts["name"].as_str() {
        fields.push(name.to_owned());
    }
    for (field, label) in [
        ("context_window", "window"),
        ("max_output_tokens", "max output"),
    ] {
        if let Some(n) = facts[field].as_u64() {
            fields.push(format!("{label} {n}"));
        }
    }
    for key in ["prompt", "completion", "input_cache_read"] {
        if let Some(rate) = facts["usd_per_million"][key].as_f64() {
            fields.push(format!("{key} ${rate}/1M"));
        }
    }
    for (field, label) in [
        ("supports_vision", "images"),
        ("supports_video", "video"),
        ("supports_file", "files"),
        ("supports_tools", "tools"),
    ] {
        fields.push(format!(
            "{label} {}",
            match facts[field].as_bool() {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            }
        ));
    }
    if let Some(levels) = facts["supported_reasoning_efforts"].as_array() {
        fields.push(format!(
            "effort {}",
            levels
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("/")
        ));
    }
    if let Some(level) = facts["default_reasoning_effort"].as_str() {
        fields.push(format!("default {level}"));
    }
    let anthropic = &facts["api_capabilities"]["anthropic_messages"];
    if let Some(mode) = anthropic["tool_update"].as_str() {
        fields.push(format!("Anthropic tool update: {mode}"));
    }
    if let Some(mode) = anthropic["system_prompt_update"].as_str() {
        fields.push(format!("Anthropic system update: {mode}"));
    }
    fields.join(" · ")
}

pub(super) struct Target {
    pub(super) model: String,
    pub(super) effort: String,
    scope: String,
    provider: String,
    file: PathBuf,
    catalog: Value,
}

impl Target {
    fn new(paths: &AppPaths, backend: &[String]) -> Result<Self> {
        let config = model_settings::current(paths, backend)?;
        let (model, selected, _) = model_settings::selected(&config, backend);
        let effort = if selected == "default" {
            "auto".into()
        } else {
            selected
        };
        ensure!(model_caps::valid_effort(&effort), "invalid model effort");
        ensure!(
            !model.is_empty() && model.len() <= 256 && !model.chars().any(char::is_control),
            "select a model first"
        );
        let scope = model_caps::config_scope(&config, backend).context(
            "no supported model profile; use a signed-in managed provider, OpenRouter or official DeepSeek Chat API",
        )?;
        // config_scope already checked the exact managed or official endpoint.
        let provider = config["provider"]["managed_connection"]
            .as_str()
            .unwrap_or_else(|| {
                if model_caps::direct_chat(&config, backend) {
                    "deepseek"
                } else {
                    "openrouter"
                }
            })
            .to_owned();
        let file = path(paths, &scope, &model)?;
        let catalog = model_caps::report(paths, &scope, &model);
        Ok(Self {
            model,
            effort,
            scope,
            provider,
            file,
            catalog,
        })
    }

    fn evidence(&self) -> Value {
        let mut facts = self.catalog["facts"].clone();
        facts["generation"] = self.catalog["generation"].clone();
        facts
    }

    fn describe(&self, history: bool) -> Result<String> {
        let data = load(&self.file)?;
        let evidence_key = self.evidence();
        let facts = &evidence_key;
        let age = |stamp: u64| match now().saturating_sub(stamp) {
            n if n >= DAY => format!("{}d ago", n / DAY),
            n if n >= 3600 => format!("{}h ago", n / 3600),
            n if n >= 60 => format!("{}m ago", n / 60),
            _ => "just now".into(),
        };
        let fresh = self.catalog["fresh"] == true;
        let mut lines = vec![format!(
            "Model profile: {} · effort {} · catalog {} · automatic tests {}",
            self.model,
            self.effort,
            if fresh {
                "fresh"
            } else {
                "missing or stale; /model check"
            },
            if data.enabled(&self.effort) {
                "on (up to 4 requests / 30 days)"
            } else if data.automatic {
                "paused (different effort)"
            } else {
                "off"
            }
        )];
        if history {
            let profile = crate::fleet::policy::Model::catalog(
                &self.provider,
                &self.scope,
                &self.model,
                &self.effort,
                &self.catalog,
            );
            let turns = data.routing_turns(&profile, now(), None);
            let evidence = activity::Evidence::from_rows(turns.clone());
            lines.push(format!("Fleet · {} · generation {} · checked tasks {}/{} (60d, all work, duplicate turn IDs excluded) · no automatic grants from catalog", profile.provider, profile.generation.get(..8).unwrap_or("unknown"),evidence.passed,evidence.checked));
            if profile.fresh {
                lines.push(format!("Fleet profile key: {}", profile.key));
                let mut groups = BTreeMap::new();
                for row in turns.filter(|a| a.work != Work::Unknown) {
                    groups.entry(row.work).or_insert_with(Vec::new).push(row);
                }
                for (work, rows) in groups {
                    let checks = activity::Evidence::from_rows(rows.iter().copied());
                    let ratings = Ratings::from_rows(rows.into_iter());
                    let cap = ratings.cap().map_or_else(
                        || format!("pending (need {} more)", Ratings::MIN - ratings.total),
                        |v| format!("{:.1}%", 100. * v),
                    );
                    lines.push(format!("Routing {work:?} · checks {}/{} · negative {}/{} · feedback cap {cap} (model only; all candidates required)",checks.passed,checks.checked,ratings.negative,ratings.total));
                }
            }
        }
        if data.enabled(&self.effort) {
            let remaining = data.next_test.saturating_sub(now());
            lines.push(if remaining == 0 {
                "Next test: due on interactive use with a fresh catalog entry".into()
            } else {
                let hours = remaining.div_ceil(3600);
                format!(
                    "Next test: in about {}d {}h on interactive use",
                    hours / 24,
                    hours % 24
                )
            });
        }
        let rows = self.catalog["history"]
            .as_array()
            .context("missing catalog history")?;
        if rows.is_empty() {
            lines.push("No catalog facts for this model.".into())
        }
        for row in rows.iter().take(if history { 4 } else { 1 }) {
            lines.push(format!(
                "Catalog {}: {}",
                age(row["checked_at"].as_u64().unwrap_or_default()),
                summary(&row["facts"])
            ));
        }
        if self.catalog["changed"] == true {
            lines.push(
                "Metadata changed under the same ID. Older test results may not apply.".into(),
            );
        }
        let drift = data.drift(facts, now(), &self.effort);
        if fresh && !drift.is_empty() {
            lines.push(format!(
                "Repeated behavior change ({}; not proof of a model upgrade): {}",
                self.effort,
                drift.join(", ")
            ));
        }
        if fresh && data.hide_image_tool(facts, now(), &self.effort) {
            lines.push("Image tool: two explicit rejections; hidden only for this effort unless configured.".into())
        }
        let mut visible = data
            .tests
            .iter()
            .rev()
            .filter(|s| history || s.effort == self.effort)
            .peekable();
        if visible.peek().is_none() {
            lines.push(
                "No synthetic results. /model test: managed ChatGPT/Claude or official DeepSeek, up to 4 paid requests."
                    .into(),
            )
        }
        for test in visible.take(if history { 8 } else { 1 }) {
            let counts = |n: Option<u64>| n.map_or_else(|| "?".to_string(), |n| n.to_string());
            let obsolete =
                !fresh || test.effort != self.effort || !test.current(&signature(facts), now());
            let evidence = test
                .outcomes
                .iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
                .join(" ");
            lines.push(format!(
                "Test {}{} (effort {}): {} requests ({} API/transport errors), input/cached/output {}/{}/{} · {evidence}",
                age(test.at),
                if obsolete { " (historical)" } else { "" },
                test.effort,
                test.requests,
                test.failures,
                counts(test.input),
                counts(test.cached),
                counts(test.output)
            ));
        }
        let current = (
            self.catalog["generation"].as_str(),
            Some(self.effort.as_str()),
        );
        let mut generations = vec![current];
        if history {
            for entry in data.activity.iter().rev() {
                let key = (entry.generation.as_deref(), entry.effort.as_deref());
                if !generations.contains(&key) {
                    generations.push(key);
                }
            }
        }
        for generation in generations {
            let rows = data
                .activity
                .iter()
                .filter(|row| (row.generation.as_deref(), row.effort.as_deref()) == generation)
                .collect::<Vec<_>>();
            if generation != current {
                lines.push(format!(
                    "Historical profile ({} · effort {})",
                    generation
                        .0
                        .map_or("unversioned", |s| s.get(..8).unwrap_or("unknown")),
                    generation.1.unwrap_or("unrecorded")
                ));
            }
            lines.push(activity::describe(&rows));
            lines.extend(activity::shifts(&rows));
            if history {
                lines.extend(activity::breakdown(&rows));
                for row in rows.iter().rev() {
                    if let Some(id) = row.turn {
                        let feedback = row
                            .feedback
                            .map_or_else(|| "-".into(), |f| format!("{f:?}"));
                        lines.push(format!(
                            "  turn {id} · {} · {:?} · host {} · feedback {feedback}",
                            age(row.at),
                            row.work,
                            match row.checked {
                                Some(true) => "passed",
                                Some(false) => "failed",
                                None => "unchecked",
                            }
                        ));
                    }
                }
            }
        }
        Ok(lines.join("\n"))
    }
}

fn routing(config: &Value) -> Result<Option<String>> {
    let setting = match config["proxy"].as_str() {
        Some(s) => Some(s.to_owned()),
        None => crate::model_proxy()?,
    };
    let route = setting.or_else(|| {
        [
            "https_proxy",
            "HTTPS_PROXY",
            "all_proxy",
            "ALL_PROXY",
            "http_proxy",
            "HTTP_PROXY",
        ]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    });
    let Some(route) = route.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    Ok(Some(probe::proxy_url(&route)?.to_string()))
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Maintain,
    Check,
    Test,
    Roundtrip,
}

pub(crate) struct Job {
    task: Option<thread::JoinHandle<Result<Option<String>>>>,
    cancel: Arc<AtomicBool>,
    probing: Arc<AtomicBool>,
    automatic: bool,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        // Never detach a paid probe at console exit. Catalog-only checks
        // have a bounded timeout and don't need to block the UI.
        if self.probing.load(Ordering::SeqCst)
            && let Some(task) = self.task.take()
        {
            let _ = task.join();
        }
    }
}

impl Job {
    fn start(paths: &AppPaths, backend: &[String], action: Action, target: Target) -> Result<Self> {
        let paths = paths.clone();
        let backend = backend.to_vec();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let probing = Arc::new(AtomicBool::new(false));
        let running = probing.clone();
        let task = thread::Builder::new()
            .name("model-check".into())
            .spawn(move || execute(&paths, &backend, action, target, &flag, &running))?;
        Ok(Self {
            task: Some(task),
            cancel,
            probing,
            automatic: action == Action::Maintain,
        })
    }
    pub(crate) fn manual(&self) -> bool {
        !self.automatic
    }
    pub(crate) fn poll(slot: &mut Option<Self>) -> Result<Option<String>> {
        if !slot
            .as_ref()
            .and_then(|j| j.task.as_ref())
            .is_some_and(thread::JoinHandle::is_finished)
        {
            return Ok(None);
        }
        let mut job = slot.take().unwrap();
        let result = job
            .task
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| anyhow::bail!("model check stopped"));
        if job.automatic && result.is_err() {
            return Ok(job.probing.load(Ordering::Acquire).then(||
                "Scheduled model test unavailable; no automatic replay. Use /model history or /model test.".into()
            ));
        }
        result
    }
}

fn check_probe_policy(
    config: &Value,
    caps: &Value,
    effort: &str,
    roundtrip: bool,
    images: bool,
) -> Result<()> {
    model_caps::check(caps, Some(effort), images, true)?;
    let mut settings = json!({});
    if let Some(protocol) = config.get("protocol") {
        settings["protocol"] = protocol.clone();
    }
    model_settings::edit(&mut settings, None, Some(effort))?;
    let resources = &config["resources"];
    let requests = if roundtrip {
        2
    } else if images {
        4
    } else {
        3
    };
    ensure!(
        resources.is_null() || resources.is_object(),
        "invalid resource policy; no test sent"
    );
    ensure!(
        resources["max_requests"].is_null()
            || resources["max_requests"]
                .as_u64()
                .is_some_and(|n| n >= requests),
        "synthetic suite requires up to {requests} requests; configured limit too low"
    );
    ensure!(
        resources["max_estimated_usd"].is_null(),
        "probe cost cannot be bounded with a configured USD ceiling; no test sent"
    );
    Ok(())
}

fn execute(
    paths: &AppPaths,
    backend: &[String],
    action: Action,
    mut target: Target,
    cancel: &AtomicBool,
    probing: &AtomicBool,
) -> Result<Option<String>> {
    let auto = action == Action::Maintain;
    let active = || !cancel.load(Ordering::SeqCst);
    if action == Action::Check || target.catalog["fresh"] != true {
        if auto && !update(&target.file, |data| Ok(data.reserve(now(), false)))? {
            return Ok(None);
        }
        if !active() {
            return Ok(None);
        }
        model_caps::refresh(paths, backend)?;
        let new = Target::new(paths, backend)?;
        ensure!(
            new.file == target.file && new.effort == target.effort,
            "connection changed; run /model check again"
        );
        target = new;
        if action == Action::Check {
            return target.describe(false).map(Some);
        }
    }
    if !active() {
        return Ok(None);
    }
    if auto {
        let data = load(&target.file)?;
        if !data.enabled(&target.effort) || now() < data.next_test {
            return Ok((target.catalog["changed"] == true).then(|| {
                format!(
                    "Model catalog changed: {} · /model capabilities",
                    target.model
                )
            }));
        }
    }
    let config = model_settings::current(paths, backend)?;
    ensure!(
        target.catalog["fresh"] == true && !target.catalog["history"][0].is_null(),
        "no fresh catalog entry for the selected model; no test sent"
    );
    let direct = transport(paths, &config, backend)?;
    let (model, selected, _) = model_settings::selected(&config, backend);
    let effort = if selected == "default" {
        "auto"
    } else {
        selected.as_str()
    };
    ensure!(
        model_caps::config_scope(&config, backend).as_ref() == Some(&target.scope)
            && model == target.model
            && effort == target.effort,
        "model connection changed; no test sent"
    );
    let facts = target.evidence();
    let roundtrip = action == Action::Roundtrip;
    let images = !roundtrip && facts["supports_vision"] == true;
    let caps = model_caps::for_config(&config, backend, std::slice::from_ref(&target.model))?;
    check_probe_policy(&config, &caps[&target.model], effort, roundtrip, images)?;
    if auto
        && !update(&target.file, |data| {
            Ok(data.enabled(&target.effort) && data.reserve(now(), true))
        })?
    {
        return Ok(None);
    }
    probing.store(true, Ordering::SeqCst);
    if !active() {
        return Ok(None);
    }
    let flag = if roundtrip {
        Some("--roundtrip")
    } else {
        images.then_some("--images")
    };
    let sample = if let Some((key, proxy)) = direct {
        let report = probe::run(
            &target.model,
            &key,
            &target.effort,
            flag,
            cancel,
            proxy.as_deref(),
        )?;
        ensure!(
            report["capabilities"].get("roundtrip").is_some() == roundtrip,
            "unexpected model test type"
        );
        let mut sample = Sample::parse(&report, &target.model, images, &facts)?;
        sample.effort = target.effort.clone();
        sample
    } else {
        managed::run(
            paths,
            &config["provider"],
            &target,
            &facts,
            roundtrip,
            cancel,
            || {
                Target::new(paths, backend).is_ok_and(|t| {
                    t.file == target.file && t.effort == target.effort && t.evidence() == facts
                })
            },
        )?
    };
    if !active() {
        return Ok(None);
    }
    let current = Target::new(paths, backend)?;
    ensure!(
        current.file == target.file
            && current.effort == target.effort
            && current.evidence() == facts,
        "model or catalog changed during the test; discarded results (requests may still be billed)"
    );
    update(&target.file, |data| {
        if !roundtrip {
            data.next_test = now().saturating_add(PERIOD);
        }
        data.tests.push(sample);
        if data.tests.len() > 8 {
            data.tests.remove(0);
        }
        Ok(())
    })?;
    if auto {
        return Ok(Some(format!(
            "Scheduled model test finished: {} · /model history",
            target.model
        )));
    }
    target.describe(false).map(Some)
}

#[test]
fn probes_respect_configured_caps_before_reserving_the_interval() {
    let two = json!({"resources":{"max_requests":2}});
    let normal = json!({});
    assert!(check_probe_policy(&two, &normal, "auto", true, false).is_ok());
    assert!(check_probe_policy(&two, &normal, "auto", false, false).is_err());
    assert!(
        check_probe_policy(
            &json!({"resources":{"max_estimated_usd":1.0}}),
            &normal,
            "auto",
            false,
            false
        )
        .is_err()
    );
    assert!(
        check_probe_policy(
            &normal,
            &json!({"supports_tools":false}),
            "auto",
            true,
            false
        )
        .is_err()
    );
    assert!(
        check_probe_policy(
            &normal,
            &json!({"supports_vision":false}),
            "auto",
            false,
            true
        )
        .is_err()
    );
    assert!(
        check_probe_policy(
            &normal,
            &json!({"supported_reasoning_efforts":["low"]}),
            "high",
            true,
            false
        )
        .is_err()
    );
    assert!(check_probe_policy(&normal, &normal, "invalid effort", true, false).is_err());
    assert!(check_probe_policy(&normal, &normal, "persistent-v2", true, false).is_ok());
}

// Called at interactive boundaries only. No timer, no model request by default.
pub(crate) fn maintain(paths: &AppPaths, backend: &[String]) -> Option<Job> {
    let target = Target::new(paths, backend).ok()?;
    let data = load(&target.file).ok()?;
    let due = if target.catalog["fresh"] == true {
        data.enabled(&target.effort)
            && now() >= data.next_test
            && !target.catalog["history"][0].is_null()
    } else {
        now() >= data.next_check
    };
    due.then(|| Job::start(paths, backend, Action::Maintain, target).ok())
        .flatten()
}

fn transport(
    paths: &AppPaths,
    config: &Value,
    backend: &[String],
) -> Result<Option<(String, Option<String>)>> {
    if config["provider"]["managed_connection"].is_string() {
        managed::validate(paths, config)?;
        Ok(None)
    } else {
        Ok(Some((
            model_caps::deepseek_key(config, backend)?,
            routing(config)?,
        )))
    }
}

pub(crate) fn command(
    slot: &mut Option<Job>,
    paths: &AppPaths,
    backend: &[String],
    args: &[&str],
) -> Result<Option<String>> {
    let target = Target::new(paths, backend)?;
    let action = match args {
        ["capabilities"] | ["history"] => return target.describe(args[0] == "history").map(Some),
        ["feedback", id, label] => return activity::feedback(&target.file, id, label).map(Some),
        ["feedback", ..] => {
            anyhow::bail!("/model feedback TURN_ID good|bad|wrong|incomplete|slow|expensive|clear")
        }
        ["check"] => Action::Check,
        ["test"] | ["test", "tools"] | ["test", "auto", "on" | "off"] => {
            let config = model_settings::current(paths, backend)?;
            if args.len() == 3 {
                let enabled = args[2] == "on";
                if enabled {
                    transport(paths, &config, backend)?;
                }
                update(&target.file, |data| {
                    data.automatic = enabled;
                    data.automatic_effort = enabled.then(|| target.effort.clone());
                    Ok(())
                })?;
                if !enabled {
                    *slot = None;
                }
                let message = if enabled {
                    "Automatic synthetic tests on for this profile: up to 4 paid requests per 30 days, on interactive use."
                } else {
                    "Automatic synthetic tests off for this profile."
                };
                return Ok(Some(message.into()));
            }
            transport(paths, &config, backend)?;
            if args.len() == 2 {
                Action::Roundtrip
            } else {
                Action::Test
            }
        }
        _ => {
            anyhow::bail!("Use /model capabilities | check | test [tools | auto on|off] | history")
        }
    };
    *slot = None;
    *slot = Some(Job::start(paths, backend, action, target)?);
    Ok(Some(
        if action==Action::Roundtrip{
            "Testing synthetic tool roundtrip (up to 2 paid requests; /cancel stops remaining probes)."
        }else if action == Action::Test {
            "Testing synthetic fixtures (up to 4 paid requests; /cancel stops remaining probes)."
        } else {
            "Checking provider catalog (no inference)."
        }
        .into(),
    ))
}

#[test]
fn probe_policy_requires_the_full_suite_budget_and_rejects_malformed_limits() {
    for (roundtrip, images, needed) in [(true, false, 2), (false, false, 3), (false, true, 4)] {
        let allowed = |resources| {
            check_probe_policy(
                &json!({"protocol":"deepseek","resources":resources}),
                &json!({}),
                "auto",
                roundtrip,
                images,
            )
            .is_ok()
        };
        assert!(allowed(json!({"max_requests":needed})));
        for invalid in [
            json!(false),
            json!({"max_requests":needed-1}),
            json!({"max_requests":"4"}),
            json!({"max_requests":needed,"max_estimated_usd":0}),
        ] {
            assert!(!allowed(invalid));
        }
    }
}

#[test]
fn cancelled_catalog_checks_and_denied_probes_never_charge_the_paid_interval() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths {
        config_dir: tmp.path().join("config"),
        cache_dir: tmp.path().join("cache"),
        data_dir: tmp.path().join("data"),
        runtime_dir: tmp.path().join("runtime"),
    };
    // Public catalog identity, unsupported by the paid probe transport.
    let backend = [
        "--model",
        "fixture",
        "--protocol",
        "openrouter",
        "--base-url",
        "https://openrouter.ai/api/v1",
        "--effort",
        "default",
    ]
    .map(str::to_owned);
    let target = || Target::new(&paths, &backend);
    let file = target()?.file;
    let cancel = AtomicBool::new(true);
    let probing = AtomicBool::new(false);
    let run = |action, t| execute(&paths, &backend, action, t, &cancel, &probing);
    assert!(run(Action::Check, target()?)?.is_none());
    assert!(!file.exists());
    assert!(run(Action::Maintain, target()?)?.is_none());
    let reserved = load(&file)?.next_check;
    assert!(reserved > now());
    assert!(run(Action::Maintain, target()?)?.is_none());
    assert_eq!(load(&file)?.next_check, reserved);
    let fresh = |changed: bool| -> Result<Target> {
        let mut t = target()?;
        t.catalog = json!({"fresh":true,"history":[],"changed":changed});
        Ok(t)
    };
    assert!(run(Action::Test, fresh(false)?)?.is_none());
    cancel.store(false, Ordering::SeqCst);
    assert!(run(Action::Maintain, fresh(false)?)?.is_none());
    assert!(
        run(Action::Maintain, fresh(true)?)?
            .unwrap()
            .contains("fixture")
    );
    assert!(
        run(Action::Test, fresh(false)?)
            .unwrap_err()
            .to_string()
            .contains("no fresh catalog")
    );
    let before = fs::read(&file)?;
    let mut slot = None;
    for args in [
        &["test", "auto", "on"][..],
        &["test", "tools"],
        &["feedback", "id"],
    ] {
        assert!(command(&mut slot, &paths, &backend, args).is_err());
        assert!(slot.is_none());
    }
    assert!(!probing.load(Ordering::SeqCst));
    assert_eq!(fs::read(&file)?, before);
    let ledger = load(&file)?;
    assert!(!ledger.automatic && ledger.tests.is_empty());
    assert_eq!(ledger.next_test, 0);
    Ok(())
}

#[test]
fn history_separates_other_efforts_and_expired_catalog_evidence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let facts = json!({"name":"fixture","supports_vision":true,"supports_tools":false,
        "supported_reasoning_efforts":["low","high"],"default_reasoning_effort":"low",
        "usd_per_million":{"prompt":0.25},"api_capabilities":{"anthropic_messages":{
            "tool_update":"addition-only","system_prompt_update":"in-history"}}});
    let mut t = Target {
        model: "fixture".into(),
        provider: "openrouter".into(),
        scope: "local".into(),
        effort: "low".into(),
        file: tmp.path().join("ledger"),
        catalog: json!({"generation":"a".repeat(64),"fresh":true,"facts":facts,"changed":true,
            "history":[{"checked_at":now()-7200,"facts":facts}]}),
    };
    update(&t.file, |ledger| {
        ledger.automatic = true;
        ledger.automatic_effort = Some("low".into());
        for (effort, result) in [
            ("low", "pass"),
            ("low", "pass"),
            ("low", "fail"),
            ("low", "fail"),
            ("high", "pass"),
        ] {
            ledger.tests.push(Sample {
                at: now() - 120,
                effort: effort.into(),
                fingerprint: signature(&t.evidence()),
                requests: 1,
                failures: 0,
                input: Some(12),
                cached: None,
                output: Some(4),
                outcomes: BTreeMap::from([("tools".into(), result.into())]),
            });
        }
        Ok(())
    })?;
    let before = fs::read(&t.file)?;
    let latest = t.describe(false)?;
    for field in [
        "Next test: due",
        "tools: pass -> fail",
        "12/?/4",
        "prompt $0.25/1M",
        "effort low/high",
        "default low",
        "addition-only",
        "in-history",
    ] {
        assert!(latest.contains(field), "{field}");
    }
    assert!(!latest.contains("(historical)"));
    assert_eq!(t.describe(true)?.matches("(historical)").count(), 1);
    t.catalog["generation"] = json!("b".repeat(64));
    let changed = t.describe(true)?;
    assert_eq!(changed.matches("(historical)").count(), 5);
    assert!(!changed.contains("tools: pass -> fail"));
    t.effort = "high".into();
    assert!(t.describe(false)?.contains("paused (different effort)"));
    assert_eq!(fs::read(&t.file)?, before);
    Ok(())
}

#[test]
fn polling_a_failed_background_probe_reports_once_without_replaying() -> Result<()> {
    for (automatic, paid) in [(true, false), (true, true), (false, true)] {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut slot = Some(Job {
            task: Some(thread::spawn(|| anyhow::bail!("fixture failure"))),
            automatic,
            cancel: cancel.clone(),
            probing: Arc::new(AtomicBool::new(paid)),
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let result = loop {
            let result = Job::poll(&mut slot);
            if slot.is_none() {
                break result;
            }
            assert!(result?.is_none() && std::time::Instant::now() < deadline);
            thread::yield_now();
        };
        if !automatic {
            assert_eq!(result.unwrap_err().to_string(), "fixture failure");
        } else if paid {
            assert!(result?.unwrap().contains("no automatic replay"));
        } else {
            assert!(result?.is_none());
        }
        assert!(cancel.load(Ordering::SeqCst));
        assert!(Job::poll(&mut slot)?.is_none());
    }
    Ok(())
}
