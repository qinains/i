use super::*;

pub(super) fn validate_args(args: &[String]) -> Result<()> {
    ensure!(
        !args.iter().any(|arg| arg == "--yes"),
        "--yes was removed; use --yolo or --dangerously-skip-permissions"
    );
    let valued = [
        "--bin",
        "--task",
        "--config",
        "--plugins",
        "-C",
        "--dir",
        "--session",
        "--session-name",
        "--api-key-env",
        "--model",
        "--effort",
        "-m",
        "--base-url",
        "--protocol",
        "--image",
        "--max-tokens",
        "--max-steps",
        "--timeout",
        "--sessions",
    ];
    for (index, arg) in args.iter().enumerate() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        if valued.contains(&name) {
            let value = inline.or_else(|| {
                args.get(index + 1)
                    .map(String::as_str)
                    .filter(|value| !value.starts_with('-'))
            });
            ensure!(
                value.is_some_and(|value| !value.is_empty()),
                "{name} requires a value; use {name}=VALUE. Shell newlines need a trailing backslash."
            );
        }
    }
    Ok(())
}
fn resolve_worker_dir(entry: &mut Value, base: &Path) -> Result<()> {
    let relative = match entry.get("cwd") {
        Some(value) => value.as_str().context("plugin cwd must be a string")?,
        None => "",
    };
    let dir = base.join(relative);
    ensure!(dir.is_dir(), "invalid plugin directory: {}", dir.display());
    entry["cwd"] = json!(dir);
    Ok(())
}

pub(super) fn manifest(
    args: &[String],
    inbox: &Path,
    mode: &Path,
    paths: &AppPaths,
) -> Result<(Value, bool)> {
    let source = if let Some(path) = option(args, "--plugins") {
        Some(PathBuf::from(path))
    } else if let Some(path) = option(args, "--config") {
        let path = dunce::canonicalize(&path).with_context(|| format!("open API config {path}"))?;
        let config: Value = serde_json::from_slice(&state::read_bounded(&path, 1_000_000)?)?;
        let name: Option<PathBuf> = serde_json::from_value(config["plugins"].clone())
            .context("plugins must be a manifest path or null")?;
        name.map(|name| path.parent().unwrap().join(name))
    } else {
        None
    };
    let external = source.is_some();
    let mut manifest = json!({"tools":[],"hooks":[]});
    if let Some(path) = source {
        let path = dunce::canonicalize(&path)
            .with_context(|| format!("open plugin manifest {}", path.display()))?;
        manifest = super::super::resolve_manifest(serde_json::from_slice(&state::read_bounded(
            &path, 1_000_000,
        )?)?)?;
        if let Some(bindings) = manifest.get_mut("modules") {
            for binding in bindings
                .as_object_mut()
                .context("invalid modules")?
                .values_mut()
            {
                let name = binding["declaration"]
                    .as_str()
                    .context("missing module declaration")?;
                binding["declaration"] = json!(path.parent().unwrap().join(name));
            }
        }
        if let Some(provider) = manifest.get_mut("provider") {
            ensure!(provider.is_object(), "provider must be a binding");
            resolve_worker_dir(provider, path.parent().unwrap())?;
        }
        for section in ["tools", "hooks", "analyses"] {
            if manifest.get(section).is_none() {
                manifest[section] = json!([]);
            }
            for entry in manifest[section]
                .as_array_mut()
                .context("invalid plugin manifest")?
            {
                ensure!(entry.is_object(), "invalid {section} entry");
                resolve_worker_dir(entry, path.parent().unwrap())?;
            }
        }
    }
    let bindings = super::super::desktop::bindings(paths)?;
    if let Some(binding) = bindings.get("provider") {
        let mut provider = binding.clone();
        if provider.get("cwd").is_none() {
            provider["cwd"] = json!(paths.config_dir);
        }
        manifest["provider"] = provider;
    }
    let binding = &bindings["steering"];
    let mut argv = if let Some(exec) = binding["exec"].as_array() {
        exec.iter()
            .map(|arg| arg.as_str().unwrap().to_owned())
            .collect()
    } else {
        let mut argv = super::super::executable()?;
        argv.push("steering".into());
        argv
    };
    argv.extend([
        "--queue".into(),
        inbox.to_str().context("queue path must be UTF-8")?.into(),
    ]);
    manifest["hooks"].as_array_mut().unwrap().push(json!({"events":["before_turn","after_save"],"exec":argv,
        "cwd":binding.get("cwd").cloned().unwrap_or_else(|| json!(inbox.parent().unwrap())),"module":"steering"}));
    let hooks = manifest["hooks"].as_array_mut().context("invalid hooks")?;
    if !hooks.iter().any(|hook| hook["module"] == "approval") {
        let mut exec = super::super::executable()?;
        exec.push("approval".into());
        // Custom hooks run afterwards and may still require a prompt or deny in auto mode.
        hooks.insert(
            0,
            json!({"events":["tool_approval"],"exec":exec,"cwd":mode.parent(),"module":"approval"}),
        );
    }
    ensure!(
        hooks.iter().any(|hook| hook["module"] == "approval"
            && hook["events"].as_array().is_some_and(|events| events
                .iter()
                .any(|event| event == "tool_approval" || event == "*"))),
        "approval module must handle tool_approval"
    );
    for hook in hooks.iter_mut().filter(|hook| hook["module"] == "approval") {
        let binding = &bindings["approval"];
        if let Some(exec) = binding.get("exec") {
            hook["exec"] = exec.clone();
        }
        if let Some(cwd) = binding.get("cwd") {
            hook["cwd"] = cwd.clone();
        }
        hook["exec"]
            .as_array_mut()
            .context("invalid approval exec")?
            .extend([
                json!("--mode-file"),
                json!(mode.to_str().context("mode path must be UTF-8")?),
            ]);
    }
    if manifest.get("defer_file_tools").is_none() {
        manifest["defer_file_tools"] = json!(true);
    }
    Ok((manifest, external))
}

// Keep the admitted bindings intact when the console switches sessions. Only
// the generated steering worker's queue argument follows the new session.
pub(super) fn rebind_inbox(path: &Path, old: &Path, new: &Path) -> Result<()> {
    let mut manifest: Value = serde_json::from_slice(&state::read_bounded(path, 2_000_000)?)?;
    let arg = manifest["hooks"]
        .as_array_mut()
        .context("missing console hooks")?
        .iter_mut()
        .rev()
        .find(|hook| hook["module"] == "steering")
        .and_then(|hook| hook["exec"].as_array_mut())
        .and_then(|args| args.last_mut())
        .context("missing steering inbox")?;
    ensure!(*arg == json!(old), "unexpected steering inbox");
    *arg = json!(new);
    state::storage::stage(|| {
        let mut temp =
            tempfile::NamedTempFile::new_in(path.parent().context("missing runtime directory")?)?;
        serde_json::to_writer(&mut temp, &manifest)?;
        state::commit_temp(temp, path)
    })
}

#[test]
fn session_switch_rebinds_only_the_admitted_steering_worker() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("plugins.json");
    let mut manifest = json!({"hooks":[
        {"module":"external","exec":["worker","--queue","old"]},
        {"module":"steering","exec":["steering","--queue","old"]},
        {"module":"approval","exec":["approval"]}
    ]});
    state::atomic(&path, &manifest)?;
    let new = Path::new("new");
    assert!(rebind_inbox(&path, Path::new("wrong"), new).is_err());
    rebind_inbox(&path, Path::new("old"), new)?;
    manifest["hooks"][1]["exec"][2] = json!("new");
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(path)?)?, manifest);
    Ok(())
}

pub(super) fn replace_plugins(
    binary: &str,
    path: &Path,
    candidate: Value,
    check_connection: bool,
) -> Result<()> {
    let mut staged =
        tempfile::NamedTempFile::new_in(path.parent().context("missing runtime directory")?)?;
    serde_json::to_writer(&mut staged, &candidate)?;
    staged.flush()?;
    let mut child = Command::new(binary)
        .arg(if check_connection {
            "--check-plugins"
        } else {
            "--check-plugin-schema"
        })
        .arg(staged.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut output = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(2_000_001)
        .read_to_end(&mut output);
    if read.is_err() || output.len() > 2_000_000 {
        let _ = child.kill();
    }
    let status = child.wait()?;
    read?;
    ensure!(output.len() <= 2_000_000, "expanded manifest too large");
    ensure!(status.success(), "manifest validation failed");
    let resolved: Value = serde_json::from_slice(&output)?;
    ensure!(
        resolved["tools"].is_array() && resolved["hooks"].is_array(),
        "invalid validation response"
    );
    fs::write(staged.path(), output)?;
    state::commit_temp(staged, path)
}

#[test]
fn plugin_bindings_pin_the_approval_file_and_queue_without_rewriting_the_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let paths = super::storage::fixture_paths(&root);
    let config = root.join("config.json");
    let plugins = root.join("plugins.json");
    let queue = root.join("queue");
    let mode = root.join("approval");
    let worker = root.join("fixture");
    fs::create_dir(&paths.config_dir)?;
    fs::write(&config, r#"{"plugins":"plugins.json"}"#)?;
    fs::write(
        paths.config_dir.join("bindings.json"),
        json!({
            "provider":{"exec":[worker, "provider"]},
            "steering":{"exec":[worker, "steer"]},
            "approval":{"exec":[worker, "approve"],"cwd":root}
        })
        .to_string(),
    )?;
    let args = [format!("--config={}", config.display())];
    let load = || manifest(&args, &queue, &mode, &paths);
    let mut source = json!({"provider":{"exec":["old"]}, "hooks":[
        {"module":"approval","events":["tool_approval"],"exec":["old"]}
    ]});
    fs::write(&plugins, source.to_string())?;
    let (resolved, external) = load()?;
    assert!(external);
    assert_eq!(resolved["provider"]["cwd"], json!(paths.config_dir));
    assert_eq!(resolved["provider"]["exec"], json!([worker, "provider"]));
    assert_eq!(
        resolved["hooks"][0]["exec"],
        json!([worker, "approve", "--mode-file", mode])
    );
    assert_eq!(
        resolved["hooks"][1]["exec"],
        json!([worker, "steer", "--queue", queue])
    );
    assert_eq!(fs::read_to_string(&plugins)?, source.to_string());

    source["hooks"][0]["events"] = json!(["after_save"]);
    fs::write(&plugins, source.to_string())?;
    assert!(load().unwrap_err().to_string().contains("tool_approval"));
    source["provider"]["cwd"] = json!("missing");
    fs::write(&plugins, source.to_string())?;
    assert!(
        load()
            .unwrap_err()
            .to_string()
            .contains("invalid plugin directory")
    );
    assert!(!mode.exists());
    assert!(!queue.exists());
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn failed_validation_preserves_the_last_admitted_manifest() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("active.json");
    let validator = dir.path().join("validator");
    fs::write(
        &validator,
        r#"#!/bin/sh
test -s "$2" || exit 1
case "$1" in
    --check-plugin-schema) printf '%s' '{"tools":[],"hooks":[],"resolved":true}' ;;
    --check-plugins) printf '%s' '{"tools":[]}' ;;
    *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&validator, fs::Permissions::from_mode(0o700))?;
    let validate =
        |connection| replace_plugins(validator.to_str().unwrap(), &path, json!({}), connection);
    validate(false)?;
    let admitted = fs::read(&path)?;
    assert_eq!(
        serde_json::from_slice::<Value>(&admitted)?["resolved"],
        true
    );
    assert!(
        validate(true)
            .unwrap_err()
            .to_string()
            .contains("invalid validation response")
    );
    assert_eq!(fs::read(&path)?, admitted);
    fs::write(&validator, "#!/bin/sh\nexit 1\n")?;
    assert!(
        validate(false)
            .unwrap_err()
            .to_string()
            .contains("manifest validation failed")
    );
    assert_eq!(fs::read(&path)?, admitted);
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}
