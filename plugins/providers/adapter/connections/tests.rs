use super::*;
#[test]
fn usd_reference_preserves_selection_order_and_does_not_guess_prices() {
    let models = ["gpt-6.1-terra", "gpt-6.2-sol", "gpt-6.2-sol-preview"].map(str::to_owned);
    let list = model_list("chatgpt", &models, &Default::default());
    assert!(list.contains(
            "1  gpt-6.1-terra  [$1/5]\n2  gpt-6.2-sol  [$2/10]\n3  gpt-6.2-sol-preview  [no reference rate]"
        ));
    assert!(list.contains(CHATGPT_RATES));
    assert_eq!(
        model_list("claude", &models, &Default::default()),
        "1  gpt-6.1-terra\n2  gpt-6.2-sol\n3  gpt-6.2-sol-preview"
    );
}
#[test]
fn invalid_reference_snapshots_never_supply_prices_under_the_builtin_label() -> Result<()> {
    let root = tempfile::tempdir()?;
    let paths = paths(root.path());
    fs::create_dir_all(&paths.cache_dir)?;
    let file = paths.cache_dir.join("chatgpt-standard-rates.json");
    let models = ["gpt-6.2-sol".to_owned()];
    let builtin = model_list("chatgpt", &models, &Default::default());
    let prices = json!({"gpt-6.2-sol":[41, 2, 99]});
    for contents in [
        "{broken".to_owned(),
        json!({"checked":u64::MAX,"prices":prices}).to_string(),
        json!({"checked":1,"prices":{}}).to_string(),
        json!({"checked":1,"prices":{"gpt-6.2-sol":[41,2,99],"other":[1,2,3]}}).to_string(),
        json!({"checked":0,"prices":prices}).to_string(),
    ] {
        fs::write(&file, &contents)?;
        let rates = rates::Snapshot::read(&paths);
        assert!(!rates.checked_online());
        assert_eq!(model_list("chatgpt", &models, &rates), builtin);
        assert_eq!(fs::read_to_string(&file)?, contents);
    }
    Ok(())
}

#[test]
fn model_catalogs_support_native_and_api_shapes_without_hidden_duplicates() {
    assert_eq!(
        model_ids(&json!({"data":[{"id":"api-model"}]})),
        vec!["api-model"]
    );
    assert_eq!(
        model_ids(
            &json!({"models":[{"slug":"native-model"},{"slug":"native-model"},{"slug":"hidden","visibility":"hide"}]})
        ),
        vec!["native-model"]
    );
}
#[test]
fn installer_uses_the_tls_backend_enabled_in_the_native_binary() {
    assert_eq!(
        download_config(&super::super::proxy::Setting::Inherit)
            .unwrap()
            .tls_config()
            .provider(),
        ureq::tls::TlsProvider::NativeTls
    );
}
#[test]
fn menu_keeps_rendering_progress_and_cancel_does_not_wait_for_network() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let (entered, waiting) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let mut menu = Menu {
        installation: Some(
            super::super::installation::Job::start("chatgpt".into(), move |progress| {
                progress.progress("Downloading test package: 256 KiB")?;
                entered.send(()).unwrap();
                gate.recv().unwrap();
                progress.check()
            })
            .unwrap(),
        ),
        ..Menu::default()
    };
    waiting.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(menu.poll(&paths).unwrap().unwrap().contains("256 KiB"));
    assert!(
        menu.handle("/cancel", &paths, &mut vec![], false)
            .unwrap()
            .unwrap()
            .contains("cancelled")
    );
    assert!(!menu.working());
    assert!(!paths.config_dir.join("native-plugins.json").exists());
    release.send(()).unwrap();
}
pub(super) fn paths(root: &Path) -> AppPaths {
    let paths = AppPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        cache_dir: root.join("cache"),
        runtime_dir: root.join("runtime"),
    };
    for dir in [&paths.config_dir, &paths.data_dir] {
        fs::create_dir_all(dir).unwrap();
    }
    paths
}
fn registered(paths: &AppPaths) -> PathBuf {
    let exe = paths.data_dir.join("fake-helper");
    fs::write(&exe, b"fixture executable").unwrap();
    save_selection(paths, |v| {
        v["chatgpt"] =
            json!({"enabled":true,"executable":"fake-helper","sha256":hash(b"fixture executable")});
        Ok(())
    })
    .unwrap();
    exe
}
#[test]
fn activation_preserves_advanced_settings_and_backs_up_without_leaking_api_key() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let exe = registered(&paths);
    let file = paths.config_dir.join("config.json");
    state::atomic(&file,&json!({"plugins":"builtin.json","io_limit_bytes":1000,"max_tokens":1234,"api_key":"YOUR_API_KEY","provider_operations":true})).unwrap();
    let mut args = vec![
        "--model".into(),
        "old".into(),
        "--protocol=openai".into(),
        "-C".into(),
        ".".into(),
    ];
    activate(&paths, &mut args, "chatgpt", "test-model", None).unwrap();
    let value: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(value["model"], "test-model");
    assert_eq!(
        value["provider"]["exec"][0],
        json!(dunce::canonicalize(exe).unwrap())
    );
    assert_eq!(value["plugins"], "builtin.json");
    assert_eq!(value["max_tokens"], 1234);
    assert_eq!(value["provider_operations"], false);
    assert!(!value.to_string().contains("YOUR_API_KEY"));
    assert!(!args.iter().any(|s| s == "old" || s == "--protocol=openai"));
    let backups: Vec<_> = fs::read_dir(&paths.config_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with("backup.json"))
        .collect();
    assert_eq!(backups.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(backups[0].path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
#[test]
fn disabled_or_modified_helpers_never_change_connection_configuration() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let exe = registered(&paths);
    enable(&paths, "chatgpt", false).unwrap();
    assert!(activate(&paths, &mut vec![], "chatgpt", "test", None).is_err());
    assert!(!paths.config_dir.join("config.json").exists());
    fs::write(&exe, b"changed").unwrap();
    assert!(enable(&paths, "chatgpt", true).is_err());
    assert!(
        !selection(&paths).unwrap()["chatgpt"]["enabled"]
            .as_bool()
            .unwrap()
    );
}
#[test]
fn selected_config_reconnect_preserves_its_account_instead_of_default_account() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    registered(&paths);
    let default_account = paths.data_dir.join("account-a");
    let selected_account = paths.data_dir.join("account-b");
    fs::create_dir_all(&default_account).unwrap();
    fs::create_dir_all(&selected_account).unwrap();
    let selected_account = dunce::canonicalize(selected_account).unwrap();
    let config = |account: &Path| json!({"model":"current-model","provider":{"completion":"plugin","managed_connection":"chatgpt","exec":["retired-helper","--data-dir",account,"worker"]}});
    let default = config(&default_account);
    state::atomic(&paths.config_dir.join("config.json"), &default).unwrap();
    let selected = paths.config_dir.join("selected.json");
    state::atomic(&selected, &config(&selected_account)).unwrap();
    let mut backend = vec!["--config".into(), selected.to_string_lossy().into_owned()];
    Menu::default()
        .handle("/plugins reconnect chatgpt", &paths, &mut backend, false)
        .unwrap();
    let after = super::super::model_settings::current(&paths, &backend).unwrap();
    assert_eq!(after["provider"]["exec"][2], json!(selected_account));
    assert_eq!(
        super::super::model_settings::current(&paths, &[]).unwrap(),
        default
    );
}
#[cfg(unix)]
#[test]
fn selected_config_account_commands_use_its_directory_not_the_default() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let exe = registered(&paths);
    let script = b"#!/bin/sh\nprintf '{\"directory\":\"%s\",\"action\":\"%s\"}\\n' \"$2\" \"$3\"\n";
    fs::write(&exe, script).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    save_selection(&paths, |value| {
        value["chatgpt"]["sha256"] = json!(hash(script));
        Ok(())
    })
    .unwrap();
    let default_account = paths.data_dir.join("account-a");
    let selected_account = paths.data_dir.join("account-b");
    fs::create_dir_all(&default_account).unwrap();
    fs::create_dir_all(&selected_account).unwrap();
    let selected_account = dunce::canonicalize(selected_account).unwrap();
    let config = |account: &Path| json!({"provider":{"managed_connection":"chatgpt","exec":[exe,"--data-dir",account,"worker"]}});
    let default = config(&default_account);
    state::atomic(&paths.config_dir.join("config.json"), &default).unwrap();
    let selected = paths.config_dir.join("selected.json");
    state::atomic(&selected, &config(&selected_account)).unwrap();
    let mut backend = vec!["--config".into(), selected.to_string_lossy().into_owned()];
    for command in [
        "status chatgpt",
        "models chatgpt",
        "use chatgpt saved",
        "logout chatgpt",
        "logout chatgpt --account saved",
    ] {
        let output = Menu::default()
            .handle(&format!("/plugins {command}"), &paths, &mut backend, false)
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(value["directory"], json!(selected_account), "{command}");
    }
    assert_eq!(
        super::super::model_settings::current(&paths, &[]).unwrap(),
        default
    );
}
#[test]
fn selected_config_registration_uses_its_account_and_keeps_one_stable_host() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let account_a = paths.data_dir.join("account-a");
    let account_b = paths.data_dir.join("account-b");
    let host_b = format!("urn:uuid:{}", uuid::Uuid::new_v4());
    for (account, host) in [
        (&account_a, format!("urn:uuid:{}", uuid::Uuid::new_v4())),
        (&account_b, host_b.clone()),
    ] {
        fs::create_dir_all(account).unwrap();
        state::atomic(&account.join("accounts.json"), &json!({"host":host,"active":"saved","accounts":[{"id":"saved","client_id":account.file_name().unwrap().to_str().unwrap(),"credentials":{"refresh_token":"SYNTHETIC_ONLY"}}]})).unwrap();
    }
    let config = |account: &Path| json!({"provider":{"managed_connection":"chatgpt","exec":["helper","--data-dir",account,"worker"]}});
    state::atomic(&paths.config_dir.join("config.json"), &config(&account_a)).unwrap();
    let selected = paths.config_dir.join("selected.json");
    state::atomic(&selected, &config(&account_b)).unwrap();
    let backend = vec!["--config".into(), selected.to_string_lossy().into_owned()];
    let staged = tempfile::tempdir().unwrap();
    stage_registration(&paths, &backend, "chatgpt", "saved", staged.path()).unwrap();
    let read = |dir: &Path| {
        serde_json::from_slice::<Value>(&fs::read(dir.join("accounts.json")).unwrap()).unwrap()
    };
    let registration = read(staged.path());
    assert_eq!(registration["host"], host_b);
    assert_eq!(registration["accounts"][0]["client_id"], "account-b");
    assert!(registration["accounts"][0]["credentials"].is_null());
    stage_new_registration(&paths, &backend, staged.path()).unwrap();
    assert_eq!(read(staged.path())["host"], host_b);
    stage_new_registration(&paths, &[], staged.path()).unwrap();
    assert_eq!(read(staged.path())["host"], host_b);
    assert_eq!(
        read(&account_b)["accounts"][0]["credentials"]["refresh_token"],
        "SYNTHETIC_ONLY"
    );
}
#[test]
fn reconnect_updates_only_the_installed_helper_binding_without_login_or_account_replacement() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let exe = registered(&paths);
    let account = paths.data_dir.join("connections/accounts/previous");
    fs::create_dir_all(&account).unwrap();
    let account = dunce::canonicalize(account).unwrap();
    fs::write(
        account.join("accounts.json"),
        b"synthetic-private-existing-state",
    )
    .unwrap();
    let provider = json!({"completion":"plugin","managed_connection":"chatgpt","exec":[paths.data_dir.join("retired-helper"),"--data-dir",account,"worker"]});
    let config = json!({"model":"current-model","provider":provider,"max_tokens":1234,
            "budget":{"enabled":true,"context_window":500000},
            "extra_body":{"reasoning":{"effort":"high"}}});
    state::atomic(&paths.config_dir.join("config.json"), &config).unwrap();
    let result = Menu::default()
        .handle("/plugins reconnect chatgpt", &paths, &mut vec![], false)
        .unwrap()
        .unwrap();
    assert!(result.contains("No login or model request"));
    let after = super::super::model_settings::current(&paths, &[]).unwrap();
    let mut expected = config.clone();
    expected["provider"]["exec"][0] = json!(dunce::canonicalize(exe).unwrap());
    assert_eq!(after, expected);
    state::atomic(&paths.config_dir.join("config.json"), &config).unwrap();
    enable(&paths, "chatgpt", false).unwrap();
    Menu::default()
        .handle("/plugins enable chatgpt", &paths, &mut vec![], false)
        .unwrap();
    assert_eq!(
        super::super::model_settings::current(&paths, &[]).unwrap(),
        expected
    );
    assert_eq!(
        fs::read(account.join("accounts.json")).unwrap(),
        b"synthetic-private-existing-state"
    );
    assert!(
        Menu::default()
            .handle("/plugins reconnect claude", &paths, &mut vec![], false)
            .is_err()
    );
}
fn archive(target: &str, extra: bool) -> Vec<u8> {
    archive_with_build(target, extra, b"fixture")
}
fn archive_with_build(target: &str, extra: bool, payload: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for name in [
        format!("bin/{}", executable("chatgpt")),
        format!("bin/{}", executable("claude")),
        "BUILD.json".into(),
        "LICENSE".into(),
        "README.txt".into(),
        "THIRD_PARTY_LICENSES.txt".into(),
    ] {
        zip.start_file(&name, zip::write::SimpleFileOptions::default())
            .unwrap();
        if name == "BUILD.json" {
            write!(
                zip,
                "{}",
                json!({"format_version":1,"kind":"optional-connections","target":target})
            )
            .unwrap();
        } else {
            zip.write_all(payload).unwrap();
        }
    }
    if extra {
        zip.start_file("../escape", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"bad").unwrap();
    }
    zip.finish().unwrap().into_inner()
}
#[test]
fn local_upgrade_and_rollback_require_enable_and_preserve_account() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let account = paths.data_dir.join("connections/accounts/previous");
    fs::create_dir_all(&account).unwrap();
    let account = dunce::canonicalize(account).unwrap();
    let marker = account.join("accounts.json");
    fs::write(&marker, b"synthetic").unwrap();
    let mut expected = json!({"model":"retained","provider":{"completion":"plugin",
        "managed_connection":"chatgpt","exec":[paths.data_dir.join("old"),"--data-dir",account,"worker"]},
        "extra_body":{"reasoning":{"effort":"high"}}});
    state::atomic(&paths.config_dir.join("config.json"), &expected).unwrap();
    let mut hashes = Vec::new();
    for build in ["first", "second", "first"] {
        let file = root.path().join("test.zip");
        fs::write(
            &file,
            archive_with_build(target().unwrap(), false, build.as_bytes()),
        )
        .unwrap();
        let p = paths.clone();
        let job = super::super::installation::Job::start("chatgpt".into(), move |progress| {
            install_local(&p, "chatgpt", &file, progress)
        })
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(super::super::installation::Event::Finished(result)) = job.poll() {
                result.unwrap();
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let state = selection(&paths).unwrap();
        assert_eq!(state["chatgpt"]["enabled"], false);
        hashes.push(state["chatgpt"]["sha256"].clone());
        Menu::default()
            .handle("/plugins enable chatgpt", &paths, &mut vec![], false)
            .unwrap();
        let exe = checked_exe(&paths, "chatgpt", true).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), build.as_bytes());
        expected["provider"]["exec"][0] = json!(dunce::canonicalize(exe).unwrap());
        assert_eq!(
            super::super::model_settings::current(&paths, &[]).unwrap(),
            expected
        );
        assert_eq!(fs::read(&marker).unwrap(), b"synthetic");
    }
    assert_ne!(hashes[0], hashes[1]);
    assert_eq!(hashes[0], hashes[2]);
}
#[test]
fn local_packages_use_the_same_validation_and_never_enable_automatically() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let file = root.path().join("local.zip");
    fs::write(&file, archive(target().unwrap(), false)).unwrap();
    let p = paths.clone();
    let f = file.clone();
    let job = super::super::installation::Job::start("chatgpt".into(), move |progress| {
        install_local(&p, "chatgpt", &f, progress)
    })
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(super::super::installation::Event::Finished(result)) = job.poll() {
            result.unwrap();
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let before = selection(&paths).unwrap();
    assert_eq!(before["chatgpt"]["release"], "local-build");
    assert_eq!(before["chatgpt"]["enabled"], false);
    assert!(checked_exe(&paths, "chatgpt", false).is_ok());
    fs::write(&file, archive("wrong-target", false)).unwrap();
    let p = paths.clone();
    let job = super::super::installation::Job::start("chatgpt".into(), move |progress| {
        install_local(&p, "chatgpt", &file, progress)
    })
    .unwrap();
    loop {
        if let Some(super::super::installation::Event::Finished(result)) = job.poll() {
            assert!(result.is_err());
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(selection(&paths).unwrap(), before);
}
#[test]
fn archives_require_exact_members_and_correct_target() {
    let root = tempfile::tempdir().unwrap();
    assert!(extract(&archive("fixture", false), root.path(), "fixture").is_ok());
    let wrong = tempfile::tempdir().unwrap();
    assert!(extract(&archive("foreign", false), wrong.path(), "fixture").is_err());
    let extra = tempfile::tempdir().unwrap();
    assert!(extract(&archive("fixture", true), extra.path(), "fixture").is_err());
    assert!(!extra.path().parent().unwrap().join("escape").exists());
}
#[test]
fn pending_menus_do_not_consume_other_commands_or_busy_tasks() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let mut menu = Menu::default();
    let mut args = vec![];
    menu.handle("/plugins", &paths, &mut args, false).unwrap();
    assert!(
        menu.handle("/help", &paths, &mut args, false)
            .unwrap()
            .is_none()
    );
    assert!(
        menu.handle("ordinary task", &paths, &mut args, false)
            .unwrap()
            .is_none()
    );
    assert!(
        menu.handle("/plugins install chatgpt", &paths, &mut args, true)
            .unwrap()
            .unwrap()
            .contains("current task")
    );
    assert!(menu.pending.is_none());
}
#[test]
fn out_of_range_model_number_keeps_pending_login_and_does_not_write_config() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    registered(&paths);
    let mut menu = Menu {
        pending: Some(Pending::Model(
            "chatgpt".into(),
            vec!["fixture-model".into()],
            tempfile::tempdir_in(&paths.data_dir).unwrap(),
        )),
        ..Menu::default()
    };
    let result = menu
        .handle("9", &paths, &mut vec![], false)
        .unwrap()
        .unwrap();
    assert!(result.contains("range"), "{result}");
    assert!(menu.pending.is_some());
    assert!(!paths.config_dir.join("config.json").exists());
}
#[test]
fn reauthorization_stages_registration_without_copying_rotating_tokens() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let auth = paths.data_dir.join("connections/accounts/chatgpt");
    fs::create_dir_all(&auth).unwrap();
    let original = json!({"host":format!("urn:uuid:{}",uuid::Uuid::new_v4()),"active":"old","accounts":[{"id":"old","client_id":"issued","credentials":{"access_token":"SYNTHETIC_ACCESS","refresh_token":"SYNTHETIC_REFRESH"}}]});
    state::atomic(&auth.join("accounts.json"), &original).unwrap();
    let stage = tempfile::tempdir().unwrap();
    stage_registration(&paths, &[], "chatgpt", "old", stage.path()).unwrap();
    let copy: Value =
        serde_json::from_slice(&fs::read(stage.path().join("accounts.json")).unwrap()).unwrap();
    assert_eq!(copy["host"], original["host"]);
    assert_eq!(copy["accounts"][0]["client_id"], "issued");
    assert!(copy["accounts"][0]["credentials"].is_null());
    assert!(!copy.to_string().contains("SYNTHETIC_"));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(auth.join("accounts.json")).unwrap()).unwrap(),
        original
    );
}
#[test]
fn isolated_pending_logins_reuse_the_same_host_identity() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    stage_new_registration(&paths, &[], first.path()).unwrap();
    stage_new_registration(&paths, &[], second.path()).unwrap();
    let read = |dir: &Path| {
        serde_json::from_slice::<Value>(&fs::read(dir.join("accounts.json")).unwrap()).unwrap()
    };
    assert_eq!(read(first.path())["host"], read(second.path())["host"]);
    assert_eq!(read(first.path())["accounts"], json!([]));
}

#[test]
fn picker_never_projects_input_onto_other_models_or_accounts() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let path = tmp.path().join("session.json");
    let config = tmp.path().join("config.json");
    let backend = [
        "--config".into(),
        config.display().to_string(),
        "--session".into(),
        path.display().to_string(),
        "-C".into(),
        tmp.path().display().to_string(),
    ];
    let cfg = json!({"provider":{"managed_connection":"claude","exec":["test","test","fixture"]},"model":"a","budget":{"models":{"a":{"context_window":272000},"b":{"context_window":500000}}}});
    fs::write(&config, cfg.to_string()).unwrap();
    let menu = Menu {
        pending: Some(Pending::SwitchModel(
            vec!["a".into(), "b".into()],
            "claude".into(),
        )),
        ..Default::default()
    };
    let mut writer = i_session::session_log::Writer::open(&path, tmp.path()).unwrap();
    writer
        .commit(&[json!({"role":"user","content":"test"})], &Value::Null)
        .unwrap();
    let mut usage = json!({"resources":{"requests":2,"last_usage":{"input":99000},"last_main_usage":{"input":55000}}});
    writer.record_usage(&usage).unwrap();
    let rows = menu.picker(&paths, &backend, true).unwrap().options;
    assert!(rows[1].0.ends_with("500000 ctx · —"), "{rows:?}");
    assert!(!rows[0].0.contains('%'));
    let scope = crate::model_caps::config_scope(&cfg, &backend).unwrap();
    usage["meter_key"] = json!(crate::model_caps::meter_key(&scope, "a"));
    writer.record_usage(&usage).unwrap();
    let show = |args: &[String], zh| menu.picker(&paths, args, zh).unwrap().options;
    let rows = show(&backend, true);
    assert!(rows[0].0.ends_with("上次输入占比 20%  (当前)"), "{rows:?}");
    assert!(!rows[1].0.contains('%'));
    assert!(
        show(&backend, false)[0]
            .0
            .ends_with("Last request input 20%  (current)")
    );
    let mut switched = backend.to_vec();
    switched.extend(["--model".into(), "b".into()]);
    let rows = show(&switched, true);
    assert!(rows[1].0.ends_with("(当前)") && rows.iter().all(|r| !r.0.contains('%')));
    let mut other = cfg.clone();
    other["provider"]["exec"][2] = json!("other");
    fs::write(&config, other.to_string()).unwrap();
    assert!(show(&backend, true).iter().all(|r| !r.0.contains('%')));
    fs::write(&config, cfg.to_string()).unwrap();
    usage["resources"]["last_main_usage"] = Value::Null;
    writer.record_usage(&usage).unwrap();
    assert!(show(&backend, true).iter().all(|r| !r.0.contains('%')));
}
