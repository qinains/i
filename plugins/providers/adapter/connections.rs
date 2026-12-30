//! Native connection management. No credentials enter the plugin selection file.
use super::{option, paths::AppPaths, state};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

mod installer;
use installer::*;
mod accounts;
use accounts::*;
pub use accounts::{active_chatgpt_email, budget_identity, check_connection, diagnose};
mod cli;
pub use cli::run_cli;
mod models;
mod rates;
pub(crate) use models::managed_catalog;
pub(crate) use models::model_ids;
pub use models::share_models;
use models::*;
#[cfg(test)]
mod tests;

const IDS: [&str; 2] = ["chatgpt", "claude"];
const LIMIT: usize = 64 * 1024 * 1024;
fn valid(id: &str) -> Result<()> {
    ensure!(IDS.contains(&id), "Choose chatgpt or claude");
    Ok(())
}
fn title(id: &str) -> &str {
    if id == "claude" {
        "Claude Console API (not Pro/Max)"
    } else {
        "ChatGPT"
    }
}
fn executable(id: &str) -> String {
    format!("i-{id}-plugin{}", std::env::consts::EXE_SUFFIX)
}
fn target() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("macos", "x86_64") => Ok("x86_64-apple-darwin"),
        ("linux", "aarch64") => Ok("aarch64-unknown-linux-gnu"),
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-gnu"),
        ("windows", "aarch64") => Ok("aarch64-pc-windows-msvc"),
        ("windows", "x86_64") => Ok("x86_64-pc-windows-msvc"),
        _ => {
            bail!("No verified connection package for this platform; build the helpers from source")
        }
    }
}
fn selection(paths: &AppPaths) -> Result<Value> {
    let file = paths.config_dir.join("native-plugins.json");
    let value = if file.try_exists()? {
        serde_json::from_slice(&state::read_bounded(&file, 256_000)?)?
    } else {
        json!({})
    };
    ensure!(value.is_object(), "Invalid native plugin selection");
    Ok(value)
}
fn save_selection(paths: &AppPaths, action: impl FnOnce(&mut Value) -> Result<()>) -> Result<()> {
    fs::create_dir_all(&paths.config_dir)?;
    let _guard = state::Lock::acquire(&paths.config_dir.join("native-plugins.lock"))?;
    let mut value = selection(paths)?;
    action(&mut value)?;
    state::atomic(&paths.config_dir.join("native-plugins.json"), &value)
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn checked_exe(paths: &AppPaths, id: &str, enabled: bool) -> Result<PathBuf> {
    valid(id)?;
    let value = selection(paths)?;
    let record = &value[id];
    let relative = record["executable"]
        .as_str()
        .context("Plugin is not installed; use /plugins install NAME")?;
    ensure!(
        !enabled || record["enabled"] == true,
        "Plugin is disabled; use /plugins enable {id}"
    );
    let exe = state::inside(&paths.data_dir, Path::new(relative))?;
    ensure!(!exe.is_symlink(), "Plugin executable cannot be a symlink");
    ensure!(
        hash(&state::read_bounded(&exe, LIMIT)?) == record["sha256"].as_str().unwrap_or(""),
        "Plugin integrity check failed; reinstall it"
    );
    // Package manifests use '/', but saved worker bindings use native paths.
    Ok(exe.components().collect())
}
#[derive(Debug)]
pub struct InvalidNativePluginRecord;

impl std::fmt::Display for InvalidNativePluginRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Invalid native plugin record")
    }
}

fn enable(paths: &AppPaths, id: &str, enabled: bool) -> Result<()> {
    valid(id)?;
    if enabled {
        checked_exe(paths, id, false)?;
    }
    save_selection(paths, |value| {
        let record = value
            .get_mut(id)
            .context("Plugin is not installed; use /plugins install NAME")?
            .as_object_mut()
            .context(InvalidNativePluginRecord)?;
        record.insert("enabled".into(), json!(enabled));
        Ok(())
    })
}
enum Pending {
    SwitchModel(Vec<String>, String),
    SwitchEffort(String, Vec<String>),
    LocalConfirm(String, PathBuf),
    Plugin,
    Login(Vec<(usize, &'static str)>),
    Confirm(String),
    Remove(String),
    Model(String, Vec<String>, tempfile::TempDir),
}
pub struct ConnectionPicker {
    pub heading: String,
    pub options: Vec<(String, String)>,
    pub selected: usize,
}
#[derive(Default)]
pub struct Menu {
    catalog_scope: Option<(String, Vec<String>)>,
    pending: Option<Pending>,
    job: Option<super::connection_job::Job>,
    installation: Option<super::installation::Job>,
    evaluation: Option<super::model_evaluation::Job>,
}
impl Menu {
    pub fn maintain(&mut self, paths: &AppPaths, backend: &[String]) {
        if self.evaluation.is_none() && !self.working() && !self.awaits_choice() {
            self.evaluation = super::model_evaluation::maintain(paths, backend);
        }
    }
    pub fn picker(
        &self,
        paths: &AppPaths,
        backend: &[String],
        zh: bool,
    ) -> Option<ConnectionPicker> {
        let (models, provider, switching) = match self.pending.as_ref()? {
            Pending::SwitchModel(models, provider) => (models, provider, true),
            Pending::SwitchEffort(model, levels) => {
                return Some(ConnectionPicker {
                    heading: format!("Choose thinking effort for {model}"),
                    options: levels
                        .iter()
                        .map(|level| {
                            (
                                if level == "auto" {
                                    "auto — provider default".into()
                                } else {
                                    level.clone()
                                },
                                level.clone(),
                            )
                        })
                        .collect(),
                    selected: 0,
                });
            }
            Pending::Model(provider, models, _) => (models, provider, false),
            Pending::Login(entries) => {
                return Some(ConnectionPicker {
                    heading: "Choose a login provider".into(),
                    options: entries
                        .iter()
                        .map(|(number, id)| {
                            (format!("{number}  {}", title(id)), number.to_string())
                        })
                        .collect(),
                    selected: 0,
                });
            }
            _ => return None,
        };
        if models.is_empty() {
            return None;
        }
        let current = switching
            .then(|| super::model_settings::current(paths, backend).ok())
            .flatten();
        let selected_model = current
            .as_ref()
            .map(|cfg| super::model_settings::selected(cfg, backend).0);
        let active = selected_model.as_deref();
        let prior = current.as_ref().and_then(|cfg| {
            let scope = super::model_caps::config_scope(cfg, backend)?;
            let key = super::model_caps::meter_key(&scope, active?);
            let path = super::option(backend, "--session")?;
            super::session_meter::Totals::read(Path::new(&path))?.main_input(&key)
        });
        let caps = current
            .as_ref()
            .and_then(|cfg| super::model_caps::for_config(cfg, backend, models).ok())
            .unwrap_or_default();
        let selected = active
            .and_then(|id| models.iter().position(|model| model == id))
            .unwrap_or(0);
        let mut heading = if switching {
            "Choose a model, or type its number or ID.".to_owned()
        } else {
            "Signed in. Choose a model, or type its number or ID.".to_owned()
        };
        let rates = rates::Snapshot::read(paths);
        if provider == "chatgpt" {
            heading.push_str(&format!(
                "\n{}\nRate snapshot ({}): {CHATGPT_RATES}",
                model_pricing_note(),
                rates.label()
            ));
        }
        Some(ConnectionPicker {
            heading,
            options: model_rows(provider, models, &rates)
                .into_iter()
                .enumerate()
                .map(|(index, mut label)| {
                    if let Some(window) = caps[&models[index]]["context_window"].as_u64() {
                        label.push_str(&format!(" · {window} ctx"));
                        if active == Some(models[index].as_str())
                            && let Some(p) =
                                prior.and_then(|n| super::session_meter::preview(n, window))
                        {
                            let title = if zh {
                                "上次输入占比"
                            } else {
                                "Last request input"
                            };
                            label.push_str(&format!(" · {title} {p}%"));
                        } else {
                            label.push_str(" · —");
                        }
                    }
                    if active == Some(models[index].as_str()) {
                        label.push_str(if zh { "  (当前)" } else { "  (current)" });
                    }
                    (label, (index + 1).to_string())
                })
                .collect(),
            selected,
        })
    }

    pub fn awaits_choice(&self) -> bool {
        self.pending.is_some()
    }

    pub fn loading_models(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.phase == "models" && job.directory.is_none())
    }

    pub fn switching_model(&self) -> bool {
        self.loading_models()
            || matches!(
                self.pending,
                Some(Pending::SwitchModel(..) | Pending::SwitchEffort(..))
            )
    }

    pub fn cancel_model_switch(&mut self) {
        if self.switching_model() {
            self.job = None;
            self.catalog_scope = None;
            self.pending = None;
        }
    }

    pub fn working(&self) -> bool {
        self.job.is_some()
            || self.installation.is_some()
            || self.evaluation.as_ref().is_some_and(|job| job.manual())
    }
    pub fn poll(&mut self, paths: &AppPaths) -> Result<Option<String>> {
        if let Some(output) = super::model_evaluation::Job::poll(&mut self.evaluation)? {
            return Ok(Some(output));
        }
        if let Some(installation) = &self.installation {
            return match installation.poll() {
                Some(super::installation::Event::Progress(message)) => Ok(Some(message)),
                Some(super::installation::Event::Finished(result)) => {
                    let id = self.installation.take().unwrap().id.clone();
                    result?;
                    Ok(Some(format!(
                        "Installed {} (disabled). Enable with /plugins enable {id}",
                        title(&id)
                    )))
                }
                None => Ok(None),
            };
        }
        let Some(job) = self.job.as_mut() else {
            return Ok(None);
        };
        let result = job.poll();
        let value = match result {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(None),
            Err(error) => {
                if self.job.as_ref().is_some_and(|job| job.phase == "models") {
                    let mut job = self.job.take().unwrap();
                    if let Some(directory) = job.directory.take() {
                        self.pending = Some(Pending::Model(job.id.clone(), vec![], directory));
                        return Ok(Some(format!(
                            "Model catalog unavailable: {error:#}. Select a model by entering its ID manually, or /cancel to preserve your current connection."
                        )));
                    }
                    return Ok(Some(format!(
                        "Model catalog unavailable: {error:#}. Current connection and model unchanged. Use /model MODEL_ID to save a model without fetching the catalog. This does not restore authorization."
                    )));
                }
                self.job = None;
                return Err(error);
            }
        };
        let mut job = self.job.take().unwrap();
        if job.phase == "models"
            && let Some((scope, flags)) = self.catalog_scope.take()
        {
            let current = if let Some(dir) = &job.directory {
                login_scope(paths, &job.id, dir.path())
            } else {
                let config = super::model_settings::current(paths, &flags)?;
                super::model_caps::config_scope(&config, &flags)
            };
            ensure!(
                current.as_ref() == Some(&scope),
                "model account changed; refresh the catalog"
            );
            let _ = super::model_caps::remember(paths, &scope, &value);
        }
        if job.phase == "models" && job.directory.is_none() {
            let models = model_ids(&value);
            let list = model_list(&job.id, &models, &rates::Snapshot::read(paths));
            self.pending = Some(Pending::SwitchModel(models, job.id.clone()));
            return Ok(Some(format!(
                "Choose a model number or type its ID; /cancel preserves settings.\n{list}"
            )));
        }
        let directory = job.directory.take().unwrap();
        if job.phase == "login" {
            ensure!(
                value["signed_in"] == true,
                "Plugin did not confirm successful login; current connection preserved"
            );
            self.catalog_scope =
                login_scope(paths, &job.id, directory.path()).map(|scope| (scope, Vec::new()));
            self.job = Some(super::connection_job::Job::start(
                paths,
                job.id.clone(),
                "models",
                directory,
                None,
            )?);
            return Ok(Some(
                "Signed in; loading available models… /cancel cancels.".into(),
            ));
        }
        let models = model_ids(&value);
        let list = model_list(&job.id, &models, &rates::Snapshot::read(paths));
        self.pending = Some(Pending::Model(job.id.clone(), models, directory));
        Ok(Some(format!(
            "Signed in. Select a model number or enter its ID (no model request is sent):\n{list}\n/cancel preserves your current connection."
        )))
    }
    pub fn handle(
        &mut self,
        line: &str,
        paths: &AppPaths,
        backend: &mut Vec<String>,
        busy: bool,
    ) -> Result<Option<String>> {
        if let Some(message) = super::proxy::handle(line, paths)? {
            return Ok(Some(message));
        }
        let args: Vec<_> = line.split_whitespace().collect();
        if line.trim() == "/cancel" && self.switching_model() {
            self.cancel_model_switch();
            return Ok(Some("[Model selection cancelled]".into()));
        }
        if self.evaluation.as_ref().is_some_and(|job| job.manual()) {
            match line.trim() {
                "/cancel" | "/exit" => {
                    self.evaluation = None;
                    return Ok((line.trim() == "/cancel").then(|| {
                        "[model check cancelled; previously sent requests may complete]".into()
                    }));
                }
                "/help" => return Ok(None),
                _ => return Ok(Some("[checking model; /cancel stops waiting]".into())),
            }
        }
        if self.installation.is_some() {
            match line.trim() {
                "/cancel" => {
                    let job = self.installation.take().unwrap();
                    let cancelled = job.cancel();
                    return Ok(Some(if cancelled {
                        "[plugin installation cancelled; no late download will be installed]".into()
                    } else {
                        format!(
                            "Installed {} (disabled); installation already completed.",
                            title(&job.id)
                        )
                    }));
                }
                "/exit" => {
                    self.installation = None;
                    return Ok(None);
                }
                "/help" => return Ok(None),
                _ => {
                    return Ok(Some(
                        "[plugin installation in progress; /cancel cancels]".into(),
                    ));
                }
            }
        }
        if self.job.is_some() {
            match line.trim() {
                "/cancel" => {
                    self.job = None;
                    return Ok(Some("[login cancelled; pending local credentials discarded; current connection preserved. Remote app registration may remain in provider settings.]".into()));
                }
                "/exit" => {
                    self.job = None;
                    return Ok(None);
                }
                "/help" => return Ok(None),
                _ => {
                    return Ok(Some(
                        "[waiting for provider login/model directory; /cancel cancels]".into(),
                    ));
                }
            }
        }
        let own = matches!(
            args.first().copied(),
            Some("/plugins" | "/login" | "/cancel" | "/model")
        );
        if !own && (self.pending.is_none() || line.starts_with('/')) {
            self.pending = None;
            return Ok(None);
        }
        if busy {
            self.pending = None;
            return Ok(Some(
                "[finish or stop the current task before managing plugins/connections]".into(),
            ));
        }
        if line == "/cancel" {
            self.pending = None;
            return Ok(Some("[plugin operation cancelled]".into()));
        }
        if own {
            self.pending = None;
        }
        if args.first() == Some(&"/model") {
            if matches!(
                args.get(1),
                Some(&("capabilities" | "check" | "test" | "history" | "feedback"))
            ) {
                return super::model_evaluation::command(
                    &mut self.evaluation,
                    paths,
                    backend,
                    &args[1..],
                );
            }
            if matches!(args.as_slice(), [_] | [_, "refresh"]) {
                let status = super::model_settings::status(paths, backend)?;
                let config = super::model_settings::current(paths, backend)?;
                if let Some(id) = config["provider"]["managed_connection"]
                    .as_str()
                    .filter(|id| IDS.contains(id))
                {
                    check_connection(paths, &config["provider"])?;
                    let scope = super::model_caps::config_scope(&config, backend);
                    if id == "chatgpt" {
                        rates::refresh(paths);
                    }
                    if args.len() == 1
                        && let Some(models) = scope
                            .as_deref()
                            .and_then(|key| super::model_caps::visible_models(paths, key))
                    {
                        let list = model_list(id, &models, &rates::Snapshot::read(paths));
                        self.pending = Some(Pending::SwitchModel(models, id.to_owned()));
                        return Ok(Some(format!(
                            "{status}\nChoose a model number or type its ID. Cached · /model refresh to reload\n{list}"
                        )));
                    }
                    let data = PathBuf::from(
                        config["provider"]["exec"][2]
                            .as_str()
                            .context("Invalid managed credential directory")?,
                    );
                    self.catalog_scope = scope.map(|scope| {
                        let flags = ["--config", "--base-url", "--protocol"]
                            .into_iter()
                            .filter_map(|flag| option(backend, flag).map(|v| format!("{flag}={v}")))
                            .collect();
                        (scope, flags)
                    });
                    self.job = Some(super::connection_job::Job::catalog(
                        paths,
                        id.to_owned(),
                        data,
                    )?);
                    return Ok(Some(format!(
                        "{status}\nLoading provider model catalog… /cancel cancels."
                    )));
                }
                return Ok(Some(format!(
                    "{status}\nEnter /model MODEL to switch. This API connection has no native catalog plugin."
                )));
            }
            return super::model_settings::command(&args, paths, backend).map(Some);
        }
        if let Some(Pending::Model(_, models, _)) = &self.pending {
            if !models.is_empty()
                && line
                    .trim()
                    .parse::<usize>()
                    .is_ok_and(|n| n == 0 || n > models.len())
            {
                return Ok(Some(
                    "[model number out of range; select a listed number, enter a model ID, or /cancel]".into(),
                ));
            }
            if line.trim().is_empty() || line.len() > 256 || line.chars().any(char::is_control) {
                return Ok(Some("[invalid model ID; try again or /cancel]".into()));
            }
        }
        let selected = match self.pending.take() {
            Some(Pending::Remove(id)) => {
                if !matches!(line.trim(), "y" | "Y" | "yes") {
                    return Ok(Some("[plugin removal cancelled]".into()));
                }
                save_selection(paths, |v| {
                    v.as_object_mut().unwrap().remove(&id);
                    Ok(())
                })?;
                return Ok(Some(format!(
                    "Removed {} from enabled/installed selection. Saved credentials and old package files were retained; use i plugins logout {id} before removal to revoke a session.",
                    title(&id)
                )));
            }
            Some(Pending::SwitchModel(models, provider)) => {
                let input = line.trim();
                let model = if let Ok(n) = input.parse::<usize>() {
                    if let Some(model) = n.checked_sub(1).and_then(|n| models.get(n)) {
                        model.clone()
                    } else {
                        self.pending = Some(Pending::SwitchModel(models, provider));
                        return Ok(Some(
                            "[model number out of range; try again or /cancel]".into(),
                        ));
                    }
                } else {
                    input.to_owned()
                };
                let config = super::model_settings::current(paths, backend)?;
                let facts =
                    super::model_caps::for_config(&config, backend, std::slice::from_ref(&model))?;
                let protocol = super::model_caps::endpoint(&config, backend).0;
                let levels = super::model_settings::effort_choices(&facts[&model], &protocol, &[]);
                let prompt = format!(
                    "Choose thinking effort for {model}: {}. /cancel preserves settings.",
                    levels.join(", ")
                );
                self.pending = Some(Pending::SwitchEffort(model, levels));
                return Ok(Some(prompt));
            }
            Some(Pending::SwitchEffort(model, levels)) => {
                let effort = line.trim();
                if !levels.iter().any(|level| level == effort) {
                    self.pending = Some(Pending::SwitchEffort(model, levels));
                    return Ok(Some("Choose a listed thinking effort or /cancel.".into()));
                }
                return super::model_settings::change(paths, backend, Some(&model), Some(effort))
                    .map(Some);
            }
            Some(Pending::LocalConfirm(id, file)) => {
                if !matches!(line.trim(), "y" | "Y" | "yes") {
                    return Ok(Some("[plugin installation cancelled]".into()));
                }
                let paths = paths.clone();
                let plugin = id.clone();
                self.installation = Some(super::installation::Job::start(id, move |progress| {
                    install_local(&paths, &plugin, &file, progress)
                })?);
                return Ok(Some(
                    "Checking local plugin package… /cancel cancels.".into(),
                ));
            }
            Some(Pending::Confirm(id)) => {
                if !matches!(line.trim(), "y" | "Y" | "yes") {
                    return Ok(Some("[plugin installation cancelled]".into()));
                }
                let paths = paths.clone();
                let plugin = id.clone();
                self.installation = Some(super::installation::Job::start(id, move |progress| {
                    install(&paths, &plugin, progress)
                })?);
                return Ok(Some("Starting plugin installation… /cancel cancels. Network connection timeout: 10 seconds; each download: at most 120 seconds.".into()));
            }
            Some(Pending::Model(id, models, directory)) => {
                let model = line
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| models.get(n))
                    .map(String::as_str)
                    .unwrap_or(line.trim());
                activate(paths, backend, &id, model, Some(directory.path()))?;
                let _ = directory.keep();
                return Ok(Some(format!(
                    "Connected {} / {model}. Configuration saved; ready for your next task.",
                    title(&id)
                )));
            }
            Some(Pending::Plugin) => Some((false, line.trim().to_owned())),
            Some(Pending::Login(_)) => Some((true, line.trim().to_owned())),
            None => None,
        };
        if line == "/plugins" || line == "/plugins list" {
            let values = selection(paths)?;
            self.pending = Some(Pending::Plugin);
            let mut text = String::from(
                "Native login plugins (optional; separate from workspace WASM tools):\n",
            );
            for (n, id) in IDS.iter().enumerate() {
                text.push_str(&format!(
                    "{}  {}  [{}]\n",
                    n + 1,
                    title(id),
                    if values[*id]["enabled"] == true {
                        "enabled"
                    } else if values.get(*id).is_some() {
                        "installed, disabled"
                    } else {
                        "not installed"
                    }
                ));
            }
            text.push_str("Choose 1/2, or /plugins install chatgpt | /plugins enable chatgpt | /plugins disable chatgpt.\nWASM tool plugins: https://i.lninl.com/app/ -> Plugins. /cancel cancels.");
            return Ok(Some(text));
        }
        let mut login_id = None;
        let mut reauthorize = None;
        if let Some((login, choice)) = selected {
            let id = match choice.as_str() {
                "1" => "chatgpt",
                "2" => "claude",
                other => other,
            };
            valid(id)?;
            if login {
                login_id = Some(id.to_owned());
            } else if selection(paths)?.get(id).is_some() {
                return enable_selected(paths, backend, id).map(Some);
            } else {
                self.pending = Some(Pending::Confirm(id.into()));
                return Ok(Some(format!(
                    "Install {}? Downloads official native code running with your user permissions; credentials stay outside workspaces/WASM plugins. [y/N]",
                    title(id)
                )));
            }
        } else if args.first() == Some(&"/plugins") {
            match args.as_slice() {
                [_, "install" | "update", id] => {
                    valid(id)?;
                    self.pending = Some(Pending::Confirm((*id).into()));
                    return Ok(Some(format!(
                        "Install {}? Downloads official native code running with your user permissions; credentials stay outside workspaces/WASM plugins. [y/N]",
                        title(id)
                    )));
                }
                [_, "enable", id] | [_, "disable", id] => {
                    valid(id)?;
                    if args[1] == "enable" {
                        return enable_selected(paths, backend, id).map(Some);
                    }
                    enable(paths, id, false)?;
                    return Ok(Some(format!("{} {}", title(id), args[1])));
                }
                [_, "reconnect", id] => {
                    valid(id)?;
                    reconnect(paths, backend, id)?;
                    return Ok(Some(format!(
                        "Reconnected {} to the verified installed helper; saved account, model and settings preserved. No login or model request was sent.",
                        title(id)
                    )));
                }
                [_, "remove", id] => {
                    valid(id)?;
                    self.pending = Some(Pending::Remove((*id).into()));
                    return Ok(Some(format!(
                        "Remove {}? Managed connections will stop working. Credentials and old package files are retained; run /plugins logout {id} first to revoke your session. [y/N]",
                        title(id)
                    )));
                }
                [_, action @ ("status" | "models" | "logout"), id] => {
                    valid(id)?;
                    return Ok(Some(serde_json::to_string_pretty(&helper(
                        paths, backend, id, action,
                    )?)?));
                }
                [_, "use", id, account] => {
                    valid(id)?;
                    ensure!(
                        !account.is_empty()
                            && account.len() <= 256
                            && !account.chars().any(char::is_control),
                        "Invalid account ID"
                    );
                    return Ok(Some(serde_json::to_string_pretty(&helper_args(
                        paths,
                        backend,
                        id,
                        &["use", account],
                    )?)?));
                }
                [_, "logout", id, "--account", account] => {
                    valid(id)?;
                    return Ok(Some(serde_json::to_string_pretty(&helper_args(
                        paths,
                        backend,
                        id,
                        &["logout", "--account", account],
                    )?)?));
                }
                _ => bail!(
                    "Usage: /plugins [list|install|enable|disable|update|remove|status|models|logout chatgpt|claude]"
                ),
            }
        } else if args.first() == Some(&"/login") {
            match args.as_slice() {
                [_] => {
                    let values = selection(paths)?;
                    let entries: Vec<_> = IDS
                        .iter()
                        .enumerate()
                        .filter(|(_, id)| values[**id]["enabled"] == true)
                        .map(|(n, id)| (n + 1, *id))
                        .collect();
                    if entries.is_empty() {
                        return Ok(Some("No enabled login plugins. Use /plugins to install and enable ChatGPT or Claude Console API.".into()));
                    }
                    let message = format!(
                        "Choose a login plugin (1/2 or name):\n{}\n/cancel cancels.",
                        entries
                            .iter()
                            .map(|(n, id)| format!("{n}  {}", title(id)))
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                    self.pending = Some(Pending::Login(entries));
                    return Ok(Some(message));
                }
                [_, id] => {
                    valid(id)?;
                    login_id = Some((*id).into());
                }
                [_, id, "--account", account] => {
                    valid(id)?;
                    ensure!(
                        !account.is_empty()
                            && account.len() <= 256
                            && !account.chars().any(char::is_control),
                        "Invalid account ID"
                    );
                    login_id = Some((*id).into());
                    reauthorize = Some(*account);
                }
                _ => bail!("Usage: /login [chatgpt|claude] [--account ID]"),
            }
        }
        if let Some(id) = login_id {
            checked_exe(paths, &id, true)?;
            let base = state::inside(
                &paths.data_dir,
                Path::new(&format!("connections/accounts/{id}")),
            )?;
            fs::create_dir_all(&base)?;
            let directory = tempfile::tempdir_in(base)?;
            if let Some(account) = reauthorize {
                stage_registration(paths, backend, &id, account, directory.path())?;
            } else if id == "chatgpt" {
                stage_new_registration(paths, backend, directory.path())?;
            }
            self.job = Some(super::connection_job::Job::start(
                paths,
                id,
                "login",
                directory,
                reauthorize,
            )?);
            return Ok(Some(format!(
                "Waiting for {} login in your system browser… /cancel cancels.",
                title(self.job.as_ref().unwrap().id.as_str())
            )));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;

    fn isolated_paths(root: &Path) -> Result<AppPaths> {
        let paths = AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            runtime_dir: root.join("runtime"),
        };
        fs::create_dir_all(&paths.config_dir)?;
        fs::create_dir_all(&paths.data_dir)?;
        Ok(paths)
    }

    fn install_fixture(paths: &AppPaths, content: &[u8], enabled: bool) -> Result<PathBuf> {
        let file = paths.data_dir.join("fixture");
        fs::write(&file, content)?;
        save_selection(paths, |v| {
            v["claude"] = json!({"enabled":enabled,"executable":"fixture","sha256":hash(content)});
            Ok(())
        })?;
        Ok(file)
    }

    #[test]
    fn plugin_consent_rechecks_installed_bytes_and_preserves_files_on_removal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = isolated_paths(dir.path())?;
        let mut menu = Menu::default();
        let mut input = |line: &str| -> Result<String> {
            menu.handle(line, &paths, &mut vec![], false)?
                .context("unhandled choice")
        };
        assert!(input("/login")?.contains("No enabled"));
        assert!(input("/plugins list")?.contains("not installed"));
        assert!(input("1")?.contains("Install ChatGPT?"));
        assert!(input("no")?.contains("cancelled"));
        assert_eq!(selection(&paths)?, json!({}));
        let file = install_fixture(&paths, b"offline", false)?;
        assert!(input("/plugins")?.contains("installed, disabled"));
        assert!(input("2")?.contains("Enabled Claude"));
        assert!(input("/plugins list")?.contains("[enabled]"));
        input("/plugins disable claude")?;
        assert!(
            input("/login claude")
                .unwrap_err()
                .to_string()
                .contains("disabled")
        );
        let before = selection(&paths)?;
        fs::write(&file, b"replacement")?;
        assert!(
            input("/plugins enable claude")
                .unwrap_err()
                .to_string()
                .contains("integrity")
        );
        input("/plugins remove claude")?;
        assert!(input("n")?.contains("cancelled"));
        assert_eq!(selection(&paths)?, before);
        input("/plugins remove claude")?;
        assert!(input("yes")?.contains("Removed Claude"));
        assert_eq!(selection(&paths)?, json!({}));
        assert_eq!(fs::read(file)?, b"replacement");
        assert!(!paths.config_dir.join("config.json").exists());
        Ok(())
    }

    #[test]
    fn model_switch_revalidates_budget_and_effort_before_commit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = isolated_paths(dir.path())?;
        let file = paths.config_dir.join("config.json");
        let mut config = json!({"base_url":"http://localhost", "model":"old",
            "budget":{"models":{"old":{"context_window":8192},
                "new":{"context_window":4096,"supported_reasoning_efforts":["auto","high","persistent","high","default"]}}}});
        state::atomic(&file, &config)?;
        let mut args = vec!["--model=old".into()];
        let switch = || Pending::SwitchModel(vec!["old".into(), "new".into()], "chatgpt".into());
        let mut menu = Menu {
            pending: Some(switch()),
            ..Default::default()
        };
        for n in ["0", "3"] {
            assert!(
                menu.handle(n, &paths, &mut args, false)?
                    .unwrap()
                    .contains("out of range")
            );
            assert!(menu.switching_model());
        }
        menu.handle("2", &paths, &mut args, false)?;
        let picker = menu.picker(&paths, &args, false).unwrap();
        assert!(picker.heading.contains("for new"));
        assert_eq!(
            picker.options,
            [
                ("auto — provider default".to_owned(), "auto".to_owned()),
                ("high".to_owned(), "high".to_owned()),
                ("persistent".to_owned(), "persistent".to_owned())
            ]
        );
        assert!(
            menu.handle("low", &paths, &mut args, false)?
                .unwrap()
                .contains("listed")
        );
        assert!(menu.switching_model());
        let mut session_args = vec![format!(
            "--session={}",
            dir.path().join("test.jsonl").display()
        )];
        assert!(
            menu.handle("persistent", &paths, &mut session_args, false)?
                .unwrap()
                .contains("Saved for this session only")
        );
        assert_eq!(
            crate::model_settings::selection(&paths, &session_args)?,
            ("new".into(), "persistent".into(), false)
        );
        assert_eq!(crate::model_settings::base(&paths, &args)?, config);
        menu.pending = Some(switch());
        menu.handle("/cancel", &paths, &mut args, false)?;
        assert!(!menu.awaits_choice());
        assert_eq!(crate::model_settings::base(&paths, &args)?, config);

        menu.pending = Some(switch());
        menu.handle("new", &paths, &mut args, false)?;
        config["budget"]["models"]["new"]["supported_reasoning_efforts"] = json!(["low"]);
        state::atomic(&file, &config)?;
        assert!(
            menu.handle("high", &paths, &mut args, false)
                .unwrap_err()
                .to_string()
                .contains("does not support")
        );
        assert_eq!(args, ["--model=old"]);
        assert_eq!(crate::model_settings::base(&paths, &args)?, config);
        menu.pending = Some(switch());
        menu.handle("2", &paths, &mut args, false)?;
        let saved = menu.handle("low", &paths, &mut args, false)?.unwrap();
        assert!(saved.contains("4096 tokens"), "{saved}");
        assert!(args.is_empty());
        let value = crate::model_settings::base(&paths, &args)?;
        assert_eq!(value["model"], "new");
        assert_eq!(value["extra_body"]["reasoning_effort"], "low");
        assert_eq!(
            value["budget"]["connections"]["openai:http://localhost"],
            config["budget"]["models"]
        );
        Ok(())
    }

    #[test]
    fn malformed_selection_cannot_be_overwritten_by_disable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = isolated_paths(dir.path())?;
        let file = paths.config_dir.join("native-plugins.json");
        for record in [json!("broken"), Value::Null, json!([])] {
            let original = json!({"chatgpt":record, "claude":{"enabled":true}});
            state::atomic(&file, &original)?;
            let mut menu = Menu::default();
            let error = menu
                .handle("/plugins disable chatgpt", &paths, &mut vec![], false)
                .unwrap_err();
            assert!(error.is::<InvalidNativePluginRecord>());
            assert_eq!(error.to_string(), "Invalid native plugin record");
            assert_eq!(selection(&paths)?, original);
            assert!(!menu.working());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn staged_login_and_catalog_jobs_commit_only_the_selected_scope() -> Result<()> {
        use std::{env, os::unix::fs::PermissionsExt};

        // The child resolves proxy and capability caches via AppPaths::desktop().
        if env::var_os("I_TEST_MENU_CHILD").is_none() {
            let dir = tempfile::tempdir()?;
            let root = dir.path().canonicalize()?;
            let mut child = Command::new(env::current_exe()?);
            child
                .env_clear()
                .current_dir(&root)
                .env("HOME", &root)
                .env("PATH", &root)
                .env("TMPDIR", &root)
                .env("I_TEST_MENU_CHILD", "1")
                .arg("staged_login_and_catalog_jobs_commit_only_the_selected_scope");
            if let Some(profile) = env::var_os("LLVM_PROFILE_FILE") {
                child.env("LLVM_PROFILE_FILE", profile);
            }
            assert!(child.status()?.success());
            assert!(root.join("committed").is_file());
            return Ok(());
        }
        for key in ["HOME", "PATH", "TMPDIR"] {
            assert_eq!(env::var_os(key).unwrap(), env::current_dir()?.as_os_str());
        }
        let paths = isolated_paths(&env::current_dir()?)?;
        let file = paths.config_dir.join("config.json");
        let script = br#"#!/bin/sh
case "$3" in
  login) printf '{"signed_in":true}' ;;
  models) test ! -f "$HOME/offline" || exit 1
          printf '{"models":[{"id":"local"},{"id":"other"}]}' ;;
  *) exit 2 ;;
esac
"#;
        let helper = install_fixture(&paths, script, true)?;
        fs::set_permissions(helper, fs::Permissions::from_mode(0o700))?;
        let mut menu = Menu::default();
        let mut args = vec![];
        let mut input = |menu: &mut Menu, line: &str| -> Result<String> {
            menu.handle(line, &paths, &mut args, false)?
                .context("expected a menu response")
        };
        let poll = |menu: &mut Menu| -> Result<String> {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(message) = menu.poll(&paths)? {
                    return Ok(message);
                }
                ensure!(std::time::Instant::now() < deadline, "fixture job stalled");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        input(&mut menu, "/login")?;
        assert_eq!(menu.picker(&paths, &[], false).unwrap().options[0].1, "2");
        input(&mut menu, "2")?;
        let staged = menu
            .job
            .as_ref()
            .unwrap()
            .directory
            .as_ref()
            .unwrap()
            .path()
            .to_owned();
        assert!(menu.working());
        assert!(input(&mut menu, "wait")?.contains("waiting for provider"));
        input(&mut menu, "/cancel")?;
        assert!(!staged.exists());
        assert!(menu.poll(&paths)?.is_none());

        fs::write("offline", "")?;
        input(&mut menu, "/login claude")?;
        assert!(poll(&mut menu)?.contains("Signed in"));
        assert!(!menu.loading_models());
        assert!(poll(&mut menu)?.contains("manually"));
        assert!(menu.picker(&paths, &[], false).is_none());
        assert!(input(&mut menu, "bad\tname")?.contains("invalid model ID"));
        input(&mut menu, "/cancel")?;
        assert!(!file.exists());
        assert_eq!(
            fs::read_dir(paths.data_dir.join("connections/accounts/claude"))?.count(),
            0
        );

        fs::remove_file("offline")?;
        input(&mut menu, "/login claude")?;
        poll(&mut menu)?;
        poll(&mut menu)?;
        assert_eq!(menu.picker(&paths, &[], false).unwrap().options.len(), 2);
        for invalid in ["0", "3", " ", &"x".repeat(257)] {
            input(&mut menu, invalid)?;
            assert!(menu.awaits_choice());
            assert!(!file.exists());
        }
        input(&mut menu, "1")?;
        let saved = fs::read(&file)?;
        let mut config: Value = serde_json::from_slice(&saved)?;
        assert_eq!(config["model"], "local");
        check_connection(&paths, &config["provider"])?;
        assert!(input(&mut menu, "/model")?.contains("Cached"));
        input(&mut menu, "/cancel")?;

        fs::write("offline", "")?;
        input(&mut menu, "/model refresh")?;
        assert!(menu.loading_models());
        assert!(poll(&mut menu)?.contains("model unchanged"));
        assert!(!menu.awaits_choice());
        assert_eq!(fs::read(&file)?, saved);
        fs::remove_file("offline")?;
        input(&mut menu, "/model refresh")?;
        assert!(poll(&mut menu)?.contains("Choose a model"));
        input(&mut menu, "/cancel")?;
        input(&mut menu, "/model refresh")?;
        config["provider"]["exec"][2] = json!(paths.data_dir.join("changed"));
        state::atomic(&file, &config)?;
        assert!(
            poll(&mut menu)
                .unwrap_err()
                .to_string()
                .contains("account changed")
        );
        assert!(!menu.awaits_choice());
        assert_eq!(crate::model_settings::base(&paths, &[])?, config);
        fs::write("committed", "")?;
        Ok(())
    }
}
