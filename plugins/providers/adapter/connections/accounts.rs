use super::*;

pub(super) fn helper(
    paths: &AppPaths,
    backend: &[String],
    id: &str,
    command: &str,
) -> Result<Value> {
    helper_args(paths, backend, id, &[command])
}
pub fn diagnose(
    paths: &AppPaths,
    backend: &[String],
    id: &str,
    model: &str,
    online: bool,
) -> Value {
    let release = selection(paths).ok().and_then(|value| {
        value[id]["release"]
            .as_str()
            .filter(|value| {
                value.len() <= 80
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b))
            })
            .map(str::to_owned)
    });
    let mut report =
        json!({"release":release,"catalog":if online {"skipped"} else {"not_requested"}});
    if checked_exe(paths, id, true).is_err() {
        report["plugin"] = json!("unavailable_disabled_or_integrity_check_failed");
        return report;
    }
    report["plugin"] = json!("verified");
    if id == "claude" && !online {
        report["login"] = json!("not_checked_offline");
        return report;
    }
    if id == "chatgpt"
        && !credential_directory(paths, backend, id).is_ok_and(|dir| {
            fs::symlink_metadata(dir.join("accounts.json")).is_ok_and(|meta| meta.is_file())
        })
    {
        report["login"] = json!("credential_store_missing_or_unavailable");
        return report;
    }
    let Ok(status) = helper(paths, backend, id, "status") else {
        report["login"] = json!("status_unavailable");
        return report;
    };
    let signed_in = status["accounts"].as_array().is_some_and(|accounts| {
        accounts
            .iter()
            .any(|a| a["active"] == true && a["signed_in"] == true)
    });
    report["login"] = json!(if signed_in {
        "saved_login_present"
    } else {
        "not_signed_in"
    });
    if online && signed_in {
        report["catalog"] = match helper(paths, backend, id, "models") {
            Ok(data) => {
                let models = data["models"]
                    .as_array()
                    .or_else(|| data["data"].as_array())
                    .or_else(|| data.as_array());
                models.map_or_else(|| json!({"status":"unrecognized_payload"}), |models| {
                    json!({"status":"reachable","selected_model_present":!model.is_empty()
                        && models.iter().any(|entry| entry["slug"] == model || entry["id"] == model)})
                })
            }
            Err(error) => {
                let message = error.to_string();
                let stage = if message.contains("network timeout") {
                    "network_timeout"
                } else if message.contains("connection/TLS/proxy failure") {
                    "connection_tls_or_proxy"
                } else if message.contains("HTTP 401") || message.contains("HTTP 403") {
                    "authorization_rejected"
                } else if message.contains("session refresh") {
                    "session_refresh_failed"
                } else {
                    "unavailable_unclassified"
                };
                json!({"status":"failed","stage":stage})
            }
        };
    }
    report
}
pub fn active_chatgpt_email(paths: &AppPaths, backend: &[String]) -> Result<String> {
    let config = option(backend, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.config_dir.join("config.json"));
    let config: Value = serde_json::from_slice(&state::read_bounded(&config, 1_000_000)?)?;
    ensure!(
        config["provider"]["managed_connection"] == "chatgpt",
        "select a managed ChatGPT connection first"
    );
    let status = helper(paths, backend, "chatgpt", "status")?;
    status["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|account| account["active"] == true && account["signed_in"] == true)
        .and_then(|account| account["email"].as_str())
        .filter(|email| !email.is_empty())
        .map(str::to_owned)
        .context("the current i ChatGPT login did not report an account email")
}
pub(super) fn helper_args(
    paths: &AppPaths,
    backend: &[String],
    id: &str,
    arguments: &[&str],
) -> Result<Value> {
    let exe = checked_exe(paths, id, true)?;
    let data = credential_directory(paths, backend, id)?;
    let mut command = Command::new(exe);
    super::super::proxy::snapshot(id)?.apply(&mut command);
    let output = command
        .args(["--data-dir"])
        .arg(data)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .context("Cannot start login plugin")?;
    ensure!(
        output.stdout.len() <= 2_000_000 && output.stderr.len() <= 16_000,
        "Login plugin output exceeds limit"
    );
    if !output.status.success() {
        // Helper diagnostics are deliberately credential-free; never print stdout/account details.
        let message: String = String::from_utf8_lossy(&output.stderr)
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(2000)
            .collect();
        bail!("{}: {}", title(id), message.trim());
    }
    serde_json::from_slice(&output.stdout).context("Invalid login plugin result")
}
pub(super) fn credential_directory(
    paths: &AppPaths,
    backend: &[String],
    id: &str,
) -> Result<PathBuf> {
    let config = option(backend, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.config_dir.join("config.json"));
    if config.try_exists()? {
        let config: Value = serde_json::from_slice(&state::read_bounded(&config, 1_000_000)?)?;
        if config["provider"]["managed_connection"] == id {
            let dir = Path::new(
                config["provider"]["exec"][2]
                    .as_str()
                    .context("Invalid managed credential directory")?,
            );
            let root = dunce::canonicalize(&paths.data_dir)?;
            let dir = dunce::canonicalize(dir)
                .context("Cannot open saved managed credential directory")?;
            return state::inside(
                &root,
                dir.strip_prefix(&root)
                    .context("Credential directory escapes plugin data")?,
            );
        }
    }
    state::inside(
        &paths.data_dir,
        Path::new(&format!("connections/accounts/{id}")),
    )
}
pub(super) fn stage_registration(
    paths: &AppPaths,
    backend: &[String],
    id: &str,
    account: &str,
    directory: &Path,
) -> Result<()> {
    ensure!(
        id == "chatgpt",
        "Explicit reauthorization accounts are supported for ChatGPT; use /login claude for its Console profile"
    );
    let source = credential_directory(paths, backend, id)?.join("accounts.json");
    let store: Value = serde_json::from_slice(&state::read_bounded(&source, 2_000_000)?)?;
    let mut selected = store["accounts"]
        .as_array()
        .context("Invalid saved ChatGPT registration")?
        .iter()
        .find(|entry| entry["id"] == account)
        .cloned()
        .context("Unknown saved ChatGPT account; list /plugins status chatgpt")?;
    // Reauthorize the registration, never clone a rotating session into a second lock domain.
    selected["credentials"] = Value::Null;
    state::atomic(
        &directory.join("accounts.json"),
        &json!({"host":store["host"],"active":account,"accounts":[selected]}),
    )
}
pub(super) fn stage_new_registration(
    paths: &AppPaths,
    backend: &[String],
    directory: &Path,
) -> Result<()> {
    let base = state::inside(&paths.data_dir, Path::new("connections/accounts/chatgpt"))?;
    fs::create_dir_all(&base)?;
    let _guard = state::Lock::acquire(&base.join("host.lock"))?;
    let file = base.join("host.json");
    let host = if file.try_exists()? {
        let value: Value = serde_json::from_slice(&state::read_bounded(&file, 8192)?)?;
        value["host"]
            .as_str()
            .context("Invalid ChatGPT host identity")?
            .to_owned()
    } else {
        let source = credential_directory(paths, backend, "chatgpt")?.join("accounts.json");
        let host = if source.try_exists()? {
            let value: Value = serde_json::from_slice(&state::read_bounded(&source, 2_000_000)?)?;
            value["host"]
                .as_str()
                .context("Invalid saved ChatGPT host identity")?
                .to_owned()
        } else {
            format!("urn:uuid:{}", uuid::Uuid::new_v4())
        };
        state::atomic(&file, &json!({"host":host}))?;
        host
    };
    uuid::Uuid::parse_str(
        host.strip_prefix("urn:uuid:")
            .context("Invalid ChatGPT host identity")?,
    )?;
    state::atomic(
        &directory.join("accounts.json"),
        &json!({"host":host,"active":null,"accounts":[]}),
    )
}
pub(super) fn activate(
    paths: &AppPaths,
    backend: &mut Vec<String>,
    id: &str,
    model: &str,
    directory: Option<&Path>,
) -> Result<()> {
    ensure!(
        !model.trim().is_empty() && model.len() <= 256 && !model.chars().any(char::is_control),
        "Invalid model name"
    );
    let exe = checked_exe(paths, id, true)?;
    let file = option(backend, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.config_dir.join("config.json"));
    fs::create_dir_all(
        file.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    ensure!(!file.is_symlink(), "Configuration cannot be a symlink");
    let _guard = state::Lock::acquire(&file.with_extension("lock"))?;
    let mut value: Value = if file.try_exists()? {
        serde_json::from_slice(&state::read_bounded(&file, 1_000_000)?)?
    } else {
        json!({})
    };
    ensure!(value.is_object(), "Invalid model configuration");
    if file.try_exists()? {
        let backup = file.with_extension(format!("{}.backup.json", uuid::Uuid::new_v4()));
        state::atomic(&backup, &value)?;
    }
    let data = directory
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(|| credential_directory(paths, backend, id))?;
    super::super::model_settings::bind_config_budget(&mut value);
    value["provider"] = json!({"completion":"plugin","managed_connection":id,"exec":[exe,"--data-dir",data,"worker"]});
    value["protocol"] = json!(if id == "claude" {
        "anthropic"
    } else {
        "responses"
    });
    value["base_url"] = json!(if id == "claude" {
        "https://api.anthropic.com/v1"
    } else {
        "https://api.openai.com/v1"
    });
    value["model"] = json!(model);
    value["provider_operations"] = json!(false);
    value["provider_cleanup"] = json!(false);
    for key in ["api_key", "api_key_env"] {
        value.as_object_mut().unwrap().remove(key);
    }
    if value.get("max_tokens").is_none() {
        value["max_tokens"] = json!(65536);
    }
    state::atomic(&file, &value)?;
    // Explicit invocation arguments must not override the newly selected connection.
    for flag in [
        "--config",
        "--model",
        "-m",
        "--base-url",
        "--protocol",
        "--api-key",
        "--api-key-env",
    ] {
        *backend = crate::without(backend, flag);
    }
    backend.extend(["--config".into(), file.to_string_lossy().into_owned()]);
    Ok(())
}

pub(super) fn enable_selected(paths: &AppPaths, backend: &[String], id: &str) -> Result<String> {
    enable(paths, id, true)?;
    if super::super::model_settings::current(paths, backend)
        .is_ok_and(|config| config["provider"]["managed_connection"] == id)
    {
        reconnect(paths, backend, id).with_context(|| {
            format!("Plugin enabled; run /plugins reconnect {id} to check its binding")
        })?;
        return Ok(format!(
            "Enabled {}. Reconnected existing account; no login or model request sent.",
            title(id)
        ));
    }
    Ok(format!("Enabled {}. Use /login {id}", title(id)))
}

pub(super) fn reconnect(paths: &AppPaths, backend: &[String], id: &str) -> Result<()> {
    let file = option(backend, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.config_dir.join("config.json"));
    ensure!(!file.is_symlink(), "Configuration cannot be a symlink");
    let _guard = state::Lock::acquire(&file.with_extension("lock"))?;
    let mut config = super::super::model_settings::base(paths, backend)?;
    ensure!(
        config["provider"]["managed_connection"] == id,
        "Reconnect only updates the currently selected managed connection; use /login to select another account"
    );
    ensure!(
        config["model"].as_str().is_some(),
        "Current connection has no model"
    );
    let before = config.clone();
    let exe = checked_exe(paths, id, true)?;
    let exec = config["provider"]["exec"]
        .as_array_mut()
        .context("Invalid managed worker binding")?;
    *exec.first_mut().context("Invalid managed worker binding")? = json!(exe);
    check_connection(paths, &config["provider"])?;
    if config != before {
        state::atomic(
            &file.with_extension(format!("{}.backup.json", uuid::Uuid::new_v4())),
            &before,
        )?;
        state::atomic(&file, &config)?;
    }
    Ok(())
}

pub fn check_connection(paths: &AppPaths, provider: &Value) -> Result<()> {
    if let Some(id) = provider.get("managed_connection") {
        let id = id.as_str().context("Invalid managed connection")?;
        let exe = checked_exe(paths, id, true)?;
        let args = provider["exec"]
            .as_array()
            .context("Invalid managed worker binding")?;
        ensure!(
            args.len() == 4
                && args[0].as_str().map(Path::new) == Some(exe.as_path())
                && args[1] == "--data-dir"
                && args[3] == "worker",
            "Installed plugin changed; run /plugins reconnect {id} to keep the current account"
        );
        let directory = Path::new(
            args[2]
                .as_str()
                .context("Invalid managed credential directory")?,
        );
        let root = dunce::canonicalize(&paths.data_dir)?;
        let canonical = dunce::canonicalize(directory)
            .context("Cannot open saved managed credential directory")?;
        ensure!(
            directory.is_absolute() && directory.is_dir(),
            "Invalid managed credential directory"
        );
        state::inside(
            &root,
            canonical
                .strip_prefix(&root)
                .context("Credential directory escapes plugin data")?,
        )?;
    }
    Ok(())
}

pub fn budget_identity(paths: &AppPaths, provider: &Value) -> Option<String> {
    if provider["managed_connection"] != "chatgpt" {
        return None;
    }
    let selected = selection(paths).ok()?;
    let record = &selected["chatgpt"];
    if record["enabled"] != true {
        return None;
    }
    let executable =
        state::inside(&paths.data_dir, Path::new(record["executable"].as_str()?)).ok()?;
    if executable != Path::new(provider["exec"][0].as_str()?) {
        return None;
    }
    let root = dunce::canonicalize(&paths.data_dir).ok()?;
    let directory = dunce::canonicalize(provider["exec"][2].as_str()?).ok()?;
    if !directory.starts_with(&root) {
        return None;
    }
    let account_file = state::inside(&directory, Path::new("accounts.json")).ok()?;
    if !fs::symlink_metadata(&account_file).ok()?.is_file() {
        return None;
    }
    let store: Value =
        serde_json::from_slice(&state::read_bounded(&account_file, 1_000_000).ok()?).ok()?;
    let active = store["active"].as_str()?;
    let account = store["accounts"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == active)?;
    let mut scopes: Vec<_> = account["credentials"]["scopes"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    scopes.sort_unstable();
    let metadata = fs::metadata(provider["exec"][0].as_str()?).ok()?;
    let updated = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let identity = json!([
        store["host"].as_str()?,
        active,
        account["issuer"].as_str()?,
        account["subject"].as_str()?,
        account["client_id"].as_str()?,
        scopes,
        metadata.len(),
        updated.as_secs(),
        updated.subsec_nanos(),
        record["sha256"].as_str()?,
        env!("CARGO_PKG_VERSION")
    ]);
    Some(super::super::context::digest(&identity))
}
