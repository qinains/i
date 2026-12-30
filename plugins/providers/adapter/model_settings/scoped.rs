//! Strict, field-level preferences. Never merge arbitrary project JSON into a
//! provider configuration: roots may come from untrusted repositories.
use super::super::model_caps;
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    User,
    Project,
    Session,
}
use Level::*;
#[cfg(test)]
mod tests;
pub const MODEL: &[&str] = &["model", "effort"];
pub const CACHE: &[&str] = &["anthropic_cache_ttl", "anthropic_cache_refresh"];
pub const COMPACT: &[&str] = &[
    "enabled",
    "summary_model",
    "threshold_tokens",
    "reserve_tokens",
    "keep_recent_tokens",
];
pub const LIMITS: &[&str] = &["max_requests", "max_estimated_usd"];
pub const TOOLS: &[&str] = &["shell", "write", "edit", "read", "search", "view_image"];
// Suggestions only when the provider has not published any choices.
const FALLBACK_EFFORTS: &[&str] = &[
    "auto", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

fn valid(key: &str, v: &Value) -> bool {
    match key {
        "anthropic_cache_ttl" => v == "5m" || v == "1h",
        "enabled" | "anthropic_cache_refresh" => v.is_boolean(),
        "model" => v
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)),
        "effort" => v.as_str().is_some_and(model_caps::valid_effort),
        "summary_model" => v.as_str().is_some_and(|s| {
            i_context_budget::compaction::Policy {
                summary_model: Some(s.into()),
                ..Default::default()
            }
            .valid()
        }),
        "max_requests" => v.as_u64().is_some_and(|n| (1..=1_000_000).contains(&n)),
        "max_estimated_usd" => v.as_f64().is_some_and(|n| n.is_finite() && n > 0.0),
        k if COMPACT.contains(&k) => v.as_u64().is_some_and(|n| (1..=1_000_000_000).contains(&n)),
        k if TOOLS.contains(&k) => v == "deny" || v == "ask",
        _ => false,
    }
}

fn read(path: &Path) -> Result<Value> {
    ensure!(
        !path.is_symlink() && !path.parent().unwrap().is_symlink(),
        "Invalid preference path"
    );
    if !path.try_exists()? {
        return Ok(json!({}));
    }
    let data: Value = serde_json::from_slice(&state::read_bounded(path, 16384)?)?;
    for (key, value) in data.as_object().context("Expected preferences object")? {
        ensure!(
            !CACHE.contains(&key.as_str()) && valid(key, value),
            "Invalid scoped preference in {}",
            path.display()
        );
    }
    Ok(data)
}

fn session_file(dir: &Path, session: &Path) -> Result<PathBuf> {
    let id = Sha256::digest(std::path::absolute(session)?.as_os_str().as_encoded_bytes());
    Ok(dir.join("session-settings").join(format!("{id:x}.json")))
}

fn session_model_file(
    dir: &Path,
    session: &Path,
    config: &Value,
    flags: &[String],
) -> Result<PathBuf> {
    let (protocol, url) = model_caps::endpoint(config, flags);
    preference(dir, session, &config["provider"], &protocol, &url)
}

#[derive(Default)]
pub struct Layers {
    user: Value,
    project: Value,
    session: Value,
    cli: Value,
    model_key: String,
}

impl Layers {
    pub fn load(
        root: &Path,
        dir: Option<&Path>,
        session: Option<&Path>,
        config: &Value,
        flags: &[String],
    ) -> Result<Self> {
        let project = read(&root.join(".i/settings.json"))?;
        let mut local = json!({});
        if let (Some(dir), Some(session)) = (dir, session) {
            local = read(&session_file(dir, session)?)?;
            ensure!(
                MODEL.iter().all(|k| local.get(*k).is_none()),
                "Model settings must be provider scoped"
            );
            let saved = read(&session_model_file(dir, session, config, flags)?)?;
            for key in MODEL {
                if let Some(v) = saved.get(*key) {
                    local[*key] = v.clone();
                }
            }
        }
        let (model, effort, _) = selected(config, &[]);
        let mut user = json!({});
        for key in CACHE {
            if let Some(v) = config.get(*key) {
                user[*key] = v.clone();
            }
        }
        if !model.is_empty() {
            user["model"] = json!(model);
        }
        if effort != "auto" {
            user["effort"] = json!(effort);
        }
        let cli = json!({"model":option(flags,"--model").or_else(||option(flags,"-m")), "effort":option(flags,"--effort")});
        let mut layers = Self {
            user,
            project,
            session: local,
            cli,
            ..Default::default()
        };
        let model = option(flags, "--model")
            .or_else(|| option(flags, "-m"))
            .or_else(|| {
                layers
                    .resolve("model", Session)
                    .and_then(|(_, v)| v.as_str().map(str::to_owned))
            })
            .unwrap_or_default();
        let protocol = model_caps::endpoint(config, flags).0;
        let policy = &config["budget"]["compaction"];
        layers.model_key = format!("{protocol}/{model}");
        let custom = &policy["model_overrides"][&layers.model_key];
        for key in COMPACT {
            if let Some(v) = custom
                .get(*key)
                .filter(|v| !v.is_null())
                .or_else(|| policy.get(*key))
            {
                layers.user[*key] = v.clone();
            }
        }
        for key in LIMITS {
            layers.user[*key] = config["resources"][*key].clone();
        }
        for (field, mode) in [("require_confirmation", "ask"), ("deny", "deny")] {
            for rule in config["tool_policy"][field]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(name) = rule["tool"].as_str().filter(|n| TOOLS.contains(n))
                    && rule.get("when").is_none_or(|v| v == &json!({}))
                {
                    layers.user[name] = json!(mode);
                }
            }
        }
        Ok(layers)
    }

    pub fn argument(&self, key: &str) -> Option<&Value> {
        self.cli.get(key).filter(|v| !v.is_null())
    }

    pub fn get(&self, level: Level, key: &str) -> Option<&Value> {
        let data = match level {
            User => &self.user,
            Project => &self.project,
            Session => &self.session,
        };
        data.get(key).filter(|v| !v.is_null())
    }

    pub fn resolve(&self, key: &str, level: Level) -> Option<(Level, &Value)> {
        let mut best: Option<(Level, &Value)> = None;
        for scope in [User, Project, Session] {
            if let Some(v) = self.get(scope, key)
                && best.is_none_or(|(_, old)| {
                    if LIMITS.contains(&key) {
                        v.as_f64() < old.as_f64()
                    } else if TOOLS.contains(&key) {
                        old != "deny" && v == "deny"
                    } else {
                        true
                    }
                })
            {
                best = Some((scope, v));
            }
            if scope == level {
                break;
            }
        }
        best
    }

    pub fn apply(&self, config: &mut Value, flags: &[String], use_model: bool) -> Result<()> {
        let overlay = |key| {
            self.resolve(key, Session)
                .filter(|(l, _)| *l != User)
                .map(|(_, v)| v)
        };
        let model = overlay("model")
            .filter(|_| use_model)
            .and_then(Value::as_str);
        if model.is_some() || overlay("effort").is_some() {
            let protocol = model_caps::endpoint(config, flags).0;
            bind_config_budget(config);
            config["protocol"] = json!(protocol);
            let effort = self
                .resolve("effort", Session)
                .and_then(|(_, v)| v.as_str());
            edit(config, model, effort)?;
            if model_caps::direct_chat(config, flags) {
                config["extra_body"]
                    .as_object_mut()
                    .unwrap()
                    .remove("thinking");
            }
        }
        for key in COMPACT {
            if let Some(v) = overlay(key) {
                let budget = &mut config["budget"];
                ensure!(budget.is_null() || budget.is_object(), "Invalid budget");
                let policy = &mut budget["compaction"];
                ensure!(
                    policy.is_null() || policy.is_object(),
                    "Invalid compaction policy"
                );
                policy[*key] = v.clone();
                if let Some(map) = policy
                    .get_mut("model_overrides")
                    .and_then(Value::as_object_mut)
                {
                    for row in map.values_mut().filter_map(Value::as_object_mut) {
                        row.remove(*key);
                    }
                }
            }
        }
        for key in LIMITS {
            if let Some(v) = overlay(key) {
                let resources = &mut config["resources"];
                ensure!(
                    resources.is_null() || resources.is_object(),
                    "Invalid resources"
                );
                resources[*key] = v.clone();
            }
        }
        for name in TOOLS {
            if let Some(mode) = overlay(name) {
                let field = if mode == "deny" {
                    "deny"
                } else {
                    "require_confirmation"
                };
                let policy = &mut config["tool_policy"];
                ensure!(
                    policy.is_null() || policy.is_object(),
                    "Invalid tool policy"
                );
                let rules = &mut policy[field];
                if rules.is_null() {
                    *rules = json!([]);
                }
                rules
                    .as_array_mut()
                    .context("Invalid tool policy")?
                    .push(json!({"tool":name}));
            }
        }
        Ok(())
    }
}

pub fn workspace(flags: &[String]) -> Result<PathBuf> {
    let path = option(flags, "-C")
        .or_else(|| option(flags, "--dir"))
        .unwrap_or_else(|| ".".into());
    Ok(fs::canonicalize(path)?)
}

pub struct Store<'a> {
    pub paths: &'a AppPaths,
    pub flags: &'a [String],
    pub root: &'a Path,
    pub session: &'a Path,
}
impl Store<'_> {
    pub fn choices(&self, layers: &Layers, level: Level, key: &str) -> Result<Vec<Value>> {
        let config = base(self.paths, self.flags)?;
        let model = layers
            .argument("model")
            .or_else(|| layers.resolve("model", level).map(|(_, v)| v))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut values: Vec<Value> = match key {
            "anthropic_cache_ttl" => vec![json!("5m"), json!("1h")],
            "enabled" | "anthropic_cache_refresh" => vec![json!(false), json!(true)],
            "model" | "summary_model" => {
                let mut ids = model_caps::prompt_models(self.paths, &config, self.flags);
                if ids.is_empty() && config["provider"]["managed_connection"] == "chatgpt" {
                    ids.extend(["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-luna"].map(String::from));
                }
                let (protocol, url) = model_caps::endpoint(&config, self.flags);
                let connection = budget_connection(&config["provider"], &protocol, &url);
                for map in [
                    &config["budget"]["models"],
                    &config["budget"]["connections"][connection],
                    &config["resources"]["rates"],
                ] {
                    if let Some(map) = map.as_object() {
                        ids.extend(map.keys().cloned());
                    }
                }
                for scope in [User, Project, Session] {
                    for field in ["model", key] {
                        if let Some(s) = layers.get(scope, field).and_then(Value::as_str) {
                            ids.push(s.to_owned());
                        }
                    }
                }
                ids.sort();
                ids.dedup();
                ids.into_iter().map(Value::String).collect()
            }
            "effort" => {
                let facts = model_caps::for_config(&config, self.flags, &[model.into()])?;
                let protocol = model_caps::endpoint(&config, self.flags).0;
                effort_choices(&facts[model], &protocol, FALLBACK_EFFORTS)
                    .into_iter()
                    .map(Value::from)
                    .collect()
            }
            "threshold_tokens" => vec![8192, 16384, 32768, 65536, 100000, 150000, 200000, 300000]
                .into_iter()
                .map(Value::from)
                .collect(),
            "reserve_tokens" | "keep_recent_tokens" => {
                vec![2048, 4096, 8192, 16384, 20000, 32768, 65536]
                    .into_iter()
                    .map(Value::from)
                    .collect()
            }
            "max_requests" => vec![1, 5, 10, 20, 50, 100, 200, 500, 1000]
                .into_iter()
                .map(Value::from)
                .collect(),
            "max_estimated_usd" if config["resources"]["rates"][model].is_object() => {
                vec![0.1, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0]
                    .into_iter()
                    .map(Value::from)
                    .collect()
            }
            k if TOOLS.contains(&k) => vec![json!("ask"), json!("deny")],
            _ => vec![],
        };
        if let Some(v) = layers.get(level, key)
            && !values.contains(v)
        {
            values.insert(0, v.clone());
        }
        let outer = match level {
            Session => layers.resolve(key, Project),
            Project => layers.resolve(key, User),
            User => None,
        };
        values.retain(|v| {
            valid(key, v)
                && outer.is_none_or(|(_, parent)| {
                    if LIMITS.contains(&key) {
                        v.as_f64() <= parent.as_f64()
                    } else {
                        !TOOLS.contains(&key) || parent != "deny" || v == "deny"
                    }
                })
        });
        Ok(values)
    }
    pub fn layers(&self) -> Result<Layers> {
        Layers::load(
            self.root,
            Some(&self.paths.config_dir),
            Some(self.session),
            &base(self.paths, self.flags)?,
            self.flags,
        )
    }
    pub fn set(&self, level: Level, key: &str, choice: Option<Value>) -> Result<()> {
        ensure!(
            (!CACHE.contains(&key) || level == User)
                && [MODEL, COMPACT, LIMITS, TOOLS, CACHE]
                    .iter()
                    .any(|keys| keys.contains(&key))
                && choice.as_ref().is_none_or(|v| valid(key, v)),
            "Invalid preference"
        );
        if key == "effort"
            && let Some(effort) = choice.as_ref().and_then(Value::as_str)
        {
            let layers = self.layers()?;
            let model = layers
                .argument("model")
                .or_else(|| layers.resolve("model", level).map(|(_, v)| v))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let config = base(self.paths, self.flags)?;
            let facts = model_caps::for_config(&config, self.flags, &[model.into()])?;
            let protocol = model_caps::endpoint(&config, self.flags).0;
            edit(&mut json!({"protocol":protocol}), None, Some(effort))?;
            model_caps::check(&facts[model], Some(effort), false, true)?;
        }
        let dir = &self.paths.config_dir;
        let path = match level {
            User => file(self.paths, self.flags),
            Project => self.root.join(".i/settings.json"),
            Session if MODEL.contains(&key) => session_model_file(
                dir,
                self.session,
                &base(self.paths, self.flags)?,
                self.flags,
            )?,
            Session => session_file(dir, self.session)?,
        };
        let parent = path.parent().context("Missing settings directory")?;
        ensure!(
            !path.is_symlink() && !parent.is_symlink(),
            "Invalid preference path"
        );
        if choice.is_none() && !path.try_exists()? {
            return Ok(());
        }
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
        let lock = path.with_extension("lock");
        ensure!(lock != path, "Settings conflict with lock path");
        let _guard = state::Lock::acquire(&lock)?;
        let mut data = if level == User {
            base(self.paths, self.flags)?
        } else {
            read(&path)?
        };
        if let Some(v) = &choice
            && (LIMITS.contains(&key) || TOOLS.contains(&key))
        {
            let layers = self.layers()?;
            let outer = match level {
                Session => layers.resolve(key, Project),
                Project => layers.resolve(key, User),
                User => None,
            };
            if let Some((_, bound)) = outer {
                ensure!(
                    if LIMITS.contains(&key) {
                        v.as_f64() <= bound.as_f64()
                    } else {
                        bound != "deny" || v == "deny"
                    },
                    "Cannot relax inherited restriction"
                );
            }
        }
        if level == User {
            let overrides = if COMPACT.contains(&key) && key != "summary_model" {
                let model_key = self.layers()?.model_key;
                data.pointer_mut("/budget/compaction/model_overrides")
                    .and_then(|map| map.get_mut(&model_key))
                    .and_then(Value::as_object_mut)
                    .filter(|fields| fields.contains_key(key))
            } else {
                None
            };
            if let Some(fields) = overrides {
                if let Some(v) = choice {
                    fields.insert(key.into(), v);
                } else {
                    fields.remove(key);
                }
            } else {
                update_user(&mut data, key, choice)?;
            }
        } else if let Some(v) = choice {
            data[key] = v;
        } else {
            data.as_object_mut().unwrap().remove(key);
        }
        if level != User && data == json!({}) {
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
            return Ok(());
        }
        ensure!(
            serde_json::to_vec_pretty(&data)?.len()
                <= if level == User { 1_000_000 } else { 16384 },
            "Preferences too large"
        );
        state::atomic(&path, &data)
    }
}

fn update_user(data: &mut Value, key: &str, choice: Option<Value>) -> Result<()> {
    if CACHE.contains(&key) {
        if let Some(v) = choice {
            data[key] = v;
        } else {
            data.as_object_mut()
                .context("invalid configuration")?
                .remove(key);
        }
    } else if key == "model" {
        bind_config_budget(data);
        if let Some(v) = choice {
            data["model"] = v;
        } else {
            data.as_object_mut().unwrap().remove(key);
        }
    } else if key == "effort" {
        edit(data, None, choice.as_ref().and_then(Value::as_str))?;
        if model_caps::direct_chat(data, &[]) {
            data["extra_body"]
                .as_object_mut()
                .unwrap()
                .remove("thinking");
        }
    } else if TOOLS.contains(&key) {
        let policy = &mut data["tool_policy"];
        ensure!(
            policy.is_null() || policy.is_object(),
            "Invalid tool policy"
        );
        for (field, mode) in [("require_confirmation", "ask"), ("deny", "deny")] {
            if let Some(rules) = policy.get_mut(field) {
                rules
                    .as_array_mut()
                    .context("Invalid tool rules")?
                    .retain(|r| {
                        !(r["tool"] == key && r.get("when").is_none_or(|v| v == &json!({})))
                    });
            }
            if choice.as_ref().is_some_and(|v| v == mode) {
                if policy[field].is_null() {
                    policy[field] = json!([]);
                }
                policy[field]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"tool":key}));
            }
        }
        if policy.is_null() {
            data.as_object_mut().unwrap().remove("tool_policy");
        }
    } else {
        let group = if LIMITS.contains(&key) {
            "resources"
        } else {
            "budget"
        };
        let block = &mut data[group];
        ensure!(block.is_null() || block.is_object(), "Invalid settings");
        let fields = if group == "budget" {
            &mut block["compaction"]
        } else {
            &mut *block
        };
        ensure!(fields.is_null() || fields.is_object(), "Invalid policy");
        if let Some(v) = choice {
            fields[key] = v;
        } else {
            if let Some(fields) = fields.as_object_mut() {
                fields.remove(key);
            }
            if group == "budget" && (fields.is_null() || fields == &json!({})) {
                block.as_object_mut().unwrap().remove("compaction");
            }
            if block.is_null() || block == &json!({}) {
                data.as_object_mut().unwrap().remove(group);
            }
        }
    }
    Ok(())
}
