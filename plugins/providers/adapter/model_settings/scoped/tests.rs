use super::*;

#[test]
fn merging_reset_and_promotion_preserve_secrets_and_constraints() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = AppPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        cache_dir: root.join("cache"),
        runtime_dir: root.join("run"),
    };
    let session = root.join("one");
    let store = Store {
        paths: &paths,
        flags: &[],
        root,
        session: &session,
    };
    fs::create_dir(&paths.config_dir)?;
    let config = json!({"model":"old","api_key":"never-copy","extra_body":{"reasoning_effort":"low"},
        "resources":{"max_requests":30,"rates":{"old":{"input":1}}},
        "tool_policy":{"deny":[{"tool":"write"},{"tool":"shell","when":{"command":"no"}}]},
        "budget":{"compaction":{"model_overrides":{"openai/project":{"reserve_tokens":8150}}}}});
    state::atomic(&paths.config_dir.join("config.json"), &config)?;
    store.layers()?;
    for (key, value) in [
        ("anthropic_cache_ttl", json!("1h")),
        ("anthropic_cache_refresh", json!(true)),
    ] {
        assert!(store.set(Project, key, Some(value.clone())).is_err());
        store.set(User, key, Some(value.clone()))?;
        assert_eq!(store.layers()?.get(User, key), Some(&value));
        store.set(User, key, None)?;
        assert!(store.layers()?.get(User, key).is_none());
    }
    assert!(!root.join(".i").exists());
    store.set(Project, "model", Some(json!("project")))?;
    store.set(Project, "max_requests", Some(json!(20)))?;
    store.set(Project, "shell", Some(json!("ask")))?;
    store.set(Session, "effort", Some(json!("medium")))?;
    store.set(Session, "summary_model", Some(json!("small")))?;
    store.set(Session, "reserve_tokens", Some(json!(4000)))?;
    assert!(store.set(Session, "max_requests", Some(json!(21))).is_err());
    assert!(store.set(Session, "write", Some(json!("ask"))).is_err());
    assert!(
        store
            .set(Project, "base_url", Some(json!("other")))
            .is_err()
    );
    let layers = store.layers()?;
    let mut resolved = config.clone();
    layers.apply(&mut resolved, &[], true)?;
    assert_eq!(resolved["model"], "project");
    assert_eq!(resolved["extra_body"]["reasoning_effort"], "medium");
    assert_eq!(resolved["resources"]["max_requests"], 20);
    assert_eq!(
        resolved["tool_policy"]["deny"],
        config["tool_policy"]["deny"]
    );
    assert_eq!(
        resolved["tool_policy"]["require_confirmation"][0]["tool"],
        "shell"
    );
    let policy: i_context_budget::compaction::Policy =
        serde_json::from_value(resolved["budget"]["compaction"].clone())?;
    assert_eq!(policy.resolve("openai", "project").reserve, 4000);
    assert_eq!(policy.summary_model.as_deref(), Some("small"));
    let other = root.join("two");
    let sibling = Store {
        session: &other,
        ..store
    };
    assert_eq!(
        sibling.layers()?.resolve("effort", Session),
        Some((User, &json!("low")))
    );
    store.set(
        User,
        "summary_model",
        layers.get(Session, "summary_model").cloned(),
    )?;
    store.set(Session, "effort", None)?;
    store.set(Session, "summary_model", None)?;
    assert_eq!(
        store.layers()?.resolve("summary_model", Session),
        Some((User, &json!("small")))
    );
    assert!(!fs::read_to_string(root.join(".i/settings.json"))?.contains("never-copy"));
    let mut expected = config;
    expected["budget"]["compaction"]["summary_model"] = json!("small");
    assert_eq!(base(&paths, &[])?, expected);
    Ok(())
}

#[test]
fn effort_choices_follow_model_metadata_and_survive_reload() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = AppPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        cache_dir: root.join("cache"),
        runtime_dir: root.join("run"),
    };
    let session = root.join("session");
    let store = Store {
        paths: &paths,
        flags: &[],
        root,
        session: &session,
    };
    fs::create_dir(&paths.config_dir)?;
    let config = json!({"model":"m","base_url":"http://localhost",
        "budget":{"models":{"m":{"supported_reasoning_efforts":["persistent-v2"]}}}});
    state::atomic(&paths.config_dir.join("config.json"), &config)?;
    assert_eq!(
        store.choices(&store.layers()?, Session, "effort")?,
        [json!("auto"), json!("persistent-v2")]
    );
    assert!(store.set(Session, "effort", Some(json!("high"))).is_err());
    assert!(!paths.config_dir.join("session-models").exists());
    store.set(Session, "effort", Some(json!("persistent-v2")))?;
    let mut effective = config.clone();
    store.layers()?.apply(&mut effective, &[], true)?;
    assert_eq!(effective["extra_body"]["reasoning_effort"], "persistent-v2");
    assert_eq!(base(&paths, &[])?, config);
    Ok(())
}

#[test]
fn untrusted_files_cannot_redirect_provider_or_relax_outer_caps() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join(".i/settings.json");
    fs::create_dir(path.parent().unwrap())?;
    let mut config = json!({"resources":{"max_requests":2,"max_estimated_usd":0.5},"tool_policy":{"deny":[{"tool":"shell"}]}});
    let load = |value: Value| -> Result<Layers> {
        fs::write(&path, value.to_string())?;
        Layers::load(tmp.path(), None, None, &config, &[])
    };
    for bad in [
        json!({"shell":"allow"}),
        json!({"base_url":"x"}),
        json!({"max_requests":0}),
        json!({"summary_model":"../x"}),
    ] {
        assert!(load(bad).is_err());
    }
    let before = config.clone();
    let layers = load(json!({"max_requests":100,"max_estimated_usd":2,"shell":"ask"}))?;
    layers.apply(&mut config, &[], true)?;
    assert_eq!(config, before);
    #[cfg(unix)]
    {
        fs::remove_file(&path)?;
        std::os::unix::fs::symlink(tmp.path().join("missing"), &path)?;
        assert!(Layers::load(tmp.path(), None, None, &config, &[]).is_err());
    }
    Ok(())
}

fn with_store(run: impl FnOnce(&Store<'_>, &Path) -> Result<()>) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = AppPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        cache_dir: root.join("cache"),
        runtime_dir: root.join("run"),
    };
    fs::create_dir(&paths.config_dir)?;
    let file = paths.config_dir.join("config.json");
    let config =
        json!({"model":"fixture","protocol":"openai","base_url":"https://fixture.invalid"});
    state::atomic(&file, &config)?;
    let session = root.join("session.json");
    let flags = [
        format!("--dir={}", root.display()),
        format!("--session={}", session.display()),
    ];
    run(
        &Store {
            paths: &paths,
            flags: &flags,
            root,
            session: &session,
        },
        &file,
    )
}

#[test]
fn model_picker_combines_only_active_connection_rates_and_visible_scopes() -> Result<()> {
    with_store(|store, file| {
        let mut config = base(store.paths, store.flags)?;
        config["budget"] = json!({
            "models":{"legacy":{}},
            "connections":{
                "openai:https://fixture.invalid":{"active":{},"fixture":{}},
                "openai:https://other.invalid":{"other":{}}
            }
        });
        config["resources"] = json!({"rates":{"rated":{},"active":{},"bad\nname":{}}});
        state::atomic(file, &config)?;
        store.set(Project, "model", Some(json!("project")))?;
        store.set(Session, "model", Some(json!("local")))?;
        store.set(Project, "summary_model", Some(json!("summary")))?;
        let before = fs::read(file)?;
        let layers = store.layers()?;
        let choices = |key| store.choices(&layers, Session, key);
        let mut expected = ["active", "fixture", "legacy", "local", "project", "rated"]
            .map(Value::from)
            .to_vec();
        assert_eq!(choices("model")?, expected);
        expected.push(json!("summary"));
        assert_eq!(choices("summary_model")?, expected);
        assert!(choices("max_estimated_usd")?.is_empty());
        assert_eq!(fs::read(file)?, before);
        assert_eq!(current(store.paths, store.flags)?["model"], "local");
        store.set(Session, "model", None)?;
        assert_eq!(current(store.paths, store.flags)?["model"], "project");
        store.set(Project, "model", None)?;
        assert_eq!(current(store.paths, store.flags)?["model"], "fixture");
        Ok(())
    })
}

#[test]
fn removing_user_overrides_preserves_the_original_budget_and_scoped_constraints() -> Result<()> {
    with_store(|store, file| {
        let mut config = base(store.paths, store.flags)?;
        config["budget"] = json!({"context_window":32000});
        state::atomic(file, &config)?;
        store.set(User, "model", Some(json!("second")))?;
        store.set(Project, "read", Some(json!("ask")))?;
        store.set(Session, "read", Some(json!("deny")))?;
        assert_eq!(
            store.layers()?.resolve("read", Session),
            Some((Session, &json!("deny")))
        );
        store.set(User, "model", None)?;
        let saved = base(store.paths, store.flags)?;
        assert!(saved.get("model").is_none());
        assert_eq!(
            saved["budget"],
            json!({"connections":{
                "openai:https://fixture.invalid":{"fixture":{"context_window":32000}}
            }})
        );
        for (key, value) in [
            ("anthropic_cache_ttl", json!("1h")),
            ("anthropic_cache_refresh", json!(true)),
        ] {
            assert!(store.choices(&store.layers()?, User, key)?.contains(&value));
            store.set(User, key, Some(value.clone()))?;
            assert_eq!(store.layers()?.get(User, key), Some(&value));
            assert!(store.set(Session, key, None).is_err());
            store.set(User, key, None)?;
        }
        for key in ["shell", "max_requests", "threshold_tokens"] {
            store.set(User, key, None)?;
        }
        assert_eq!(base(store.paths, store.flags)?, saved);
        assert_eq!(
            current(store.paths, store.flags)?["tool_policy"],
            json!({"deny":[{"tool":"read"}]})
        );
        store.set(Session, "read", None)?;
        assert_eq!(
            current(store.paths, store.flags)?["tool_policy"],
            json!({"require_confirmation":[{"tool":"read"}]})
        );
        Ok(())
    })
}

#[test]
fn picker_respects_custom_limits_and_rejects_invalid_edits_before_writing() -> Result<()> {
    with_store(|store, file| {
        let before = fs::read(file)?;
        let project = store.root.join(".i/settings.json");
        for (key, invalid) in [
            ("model", json!("")),
            ("model", json!("x".repeat(257))),
            ("model", json!("hidden\nmodel")),
            ("summary_model", json!(false)),
            ("enabled", json!("true")),
            ("threshold_tokens", json!(0)),
            ("keep_recent_tokens", json!(1_000_000_001)),
            ("read", json!("auto")),
            ("reserve_tokens", json!(-1)),
            ("max_requests", json!(1_000_001)),
        ] {
            assert!(store.set(Project, key, Some(invalid)).is_err(), "{key}");
        }
        store.set(Project, "read", None)?;
        assert!(!project.exists());
        store.set(Project, "max_requests", Some(json!(7)))?;
        let layers = store.layers()?;
        assert_eq!(store.choices(&layers, Project, "max_requests")?[0], 7);
        assert_eq!(
            store.choices(&layers, Session, "max_requests")?,
            [json!(1), json!(5)]
        );
        for key in ["threshold_tokens", "reserve_tokens", "keep_recent_tokens"] {
            let values = store.choices(&layers, Session, key)?;
            assert!(values.contains(&json!(8192)));
            store.set(Session, key, Some(json!(8192)))?;
        }
        let effective = current(store.paths, store.flags)?;
        assert_eq!(effective["resources"]["max_requests"], 7);
        assert_eq!(
            effective["budget"]["compaction"],
            json!({
                "threshold_tokens":8192,"reserve_tokens":8192,"keep_recent_tokens":8192
            })
        );
        assert_eq!(fs::read(file)?, before);
        assert!(!store.session.exists());
        Ok(())
    })
}

#[test]
fn malformed_base_sections_reject_session_overlays_without_persisting() -> Result<()> {
    with_store(|store, file| {
        store.set(Project, "max_requests", Some(json!(3)))?;
        store.set(Project, "shell", Some(json!("deny")))?;
        let project = store.root.join(".i/settings.json");
        let saved = fs::read(&project)?;
        let config = base(store.paths, store.flags)?;
        let load = || current(store.paths, store.flags);
        for (key, value) in [
            ("resources", json!("bad")),
            ("tool_policy", json!([])),
            ("tool_policy", json!({"deny":false})),
        ] {
            let mut invalid = config.clone();
            invalid[key] = value;
            state::atomic(file, &invalid)?;
            let before = fs::read(file)?;
            assert!(load().is_err(), "{key}");
            assert_eq!(fs::read(file)?, before);
            assert_eq!(fs::read(&project)?, saved);
            assert!(!store.session.exists());
        }
        state::atomic(file, &config)?;
        let effective = load()?;
        assert_eq!(effective["resources"]["max_requests"], 3);
        assert_eq!(effective["tool_policy"]["deny"], json!([{"tool":"shell"}]));
        assert_eq!(base(store.paths, store.flags)?, config);
        Ok(())
    })
}

#[test]
fn resetting_new_user_rules_preserves_unrelated_policy_and_removes_empty_limits() -> Result<()> {
    with_store(|store, file| {
        let mut config = base(store.paths, store.flags)?;
        let plugin = json!({"tool":"extension:format"});
        config["tool_policy"] = json!({"require_confirmation":[plugin]});
        state::atomic(file, &config)?;
        store.set(User, "shell", Some(json!("deny")))?;
        let saved = base(store.paths, store.flags)?;
        assert_eq!(saved["tool_policy"]["deny"], json!([{"tool":"shell"}]));
        assert_eq!(
            saved["tool_policy"]["require_confirmation"],
            json!([plugin])
        );
        assert_eq!(
            store.choices(&store.layers()?, Project, "shell")?,
            [json!("deny")]
        );
        assert!(store.set(Project, "shell", Some(json!("ask"))).is_err());
        assert!(!store.root.join(".i/settings.json").exists());
        store.set(User, "shell", None)?;
        assert_eq!(
            store.choices(&store.layers()?, Project, "shell")?,
            [json!("ask"), json!("deny")]
        );
        let baseline = base(store.paths, store.flags)?;
        for (key, value) in [
            ("reserve_tokens", json!(4096)),
            ("max_estimated_usd", json!(0.5)),
        ] {
            store.set(User, key, None)?;
            assert_eq!(base(store.paths, store.flags)?, baseline);
            store.set(User, key, Some(value.clone()))?;
            assert_eq!(store.layers()?.get(User, key), Some(&value));
            store.set(User, key, None)?;
            assert_eq!(base(store.paths, store.flags)?, baseline);
        }
        Ok(())
    })
}

#[test]
fn effort_resets_drop_only_endpoint_derived_thinking_and_keep_overlays_local() -> Result<()> {
    with_store(|store, file| {
        for (url, direct) in [
            ("https://fixture.invalid", false),
            ("https://api.deepseek.com/v1", true),
        ] {
            let mut config = base(store.paths, store.flags)?;
            config["base_url"] = json!(url);
            config["extra_body"] = json!({"thinking":{"type":"enabled"},"temperature":0.3});
            state::atomic(file, &config)?;
            store.set(User, "effort", Some(json!("high")))?;
            let saved = base(store.paths, store.flags)?;
            assert_eq!(saved["extra_body"]["reasoning_effort"], "high");
            assert_eq!(saved["extra_body"].get("thinking").is_none(), direct);
            store.set(User, "effort", None)?;
            let cleared = base(store.paths, store.flags)?;
            assert!(cleared["extra_body"].get("reasoning_effort").is_none());
            assert_eq!(cleared["extra_body"]["temperature"], 0.3);
            assert_eq!(cleared["extra_body"].get("thinking").is_none(), direct);
            state::atomic(file, &config)?;
            store.set(Session, "effort", Some(json!("high")))?;
            let effective = current(store.paths, store.flags)?;
            assert_eq!(effective["extra_body"]["reasoning_effort"], "high");
            assert_eq!(effective["extra_body"].get("thinking").is_none(), direct);
            assert_eq!(base(store.paths, store.flags)?, config);
            store.set(Session, "effort", None)?;
            assert_eq!(current(store.paths, store.flags)?, config);
        }
        Ok(())
    })
}

#[test]
fn managed_model_fallback_is_local_and_project_cache_settings_block_the_entire_edit() -> Result<()>
{
    with_store(|store, file| {
        let mut config = base(store.paths, store.flags)?;
        let choices = || store.choices(&store.layers()?, Session, "model");
        assert_eq!(choices()?, [json!("fixture")]);
        config["provider"] = json!({"managed_connection":"chatgpt"});
        state::atomic(file, &config)?;
        let managed = choices()?;
        assert!(managed.contains(&json!("fixture")));
        assert!(managed.contains(&json!("gpt-6.3-astra")));
        let project = store.root.join(".i/settings.json");
        fs::create_dir_all(project.parent().unwrap())?;
        let invalid = json!({"shell":"deny", "anthropic_cache_refresh":true});
        state::atomic(&project, &invalid)?;
        let before = fs::read(&project)?;
        assert!(choices().is_err());
        assert!(store.set(Project, "shell", Some(json!("ask"))).is_err());
        assert_eq!(fs::read(&project)?, before);
        assert_eq!(base(store.paths, store.flags)?, config);
        fs::remove_file(project)?;
        assert_eq!(choices()?, managed);
        Ok(())
    })
}

#[test]
fn permission_edits_preserve_conditional_rules_and_recheck_a_stale_choice() -> Result<()> {
    with_store(|store, file| {
        let mut config = base(store.paths, store.flags)?;
        let conditional = json!({"tool":"shell","when":{"command":"publish"}});
        config["tool_policy"] = json!({
            "require_confirmation":[{"tool":"read"},{"tool":"shell","when":{}}],
            "deny":[conditional]
        });
        state::atomic(file, &config)?;
        let choices = || store.choices(&store.layers()?, Session, "shell");
        assert!(choices()?.contains(&json!("ask")));
        for _ in 0..2 {
            store.set(User, "shell", Some(json!("deny")))?;
        }
        let saved = base(store.paths, store.flags)?;
        assert_eq!(
            saved["tool_policy"]["deny"],
            json!([conditional, {"tool":"shell"}])
        );
        assert_eq!(
            saved["tool_policy"]["require_confirmation"],
            json!([{"tool":"read"}])
        );
        assert_eq!(choices()?, vec![json!("deny")]);
        assert!(store.set(Session, "shell", Some(json!("ask"))).is_err());
        assert!(!session_file(&store.paths.config_dir, store.session)?.exists());
        assert_eq!(current(store.paths, store.flags)?, saved);
        store.set(User, "shell", None)?;
        let restored = base(store.paths, store.flags)?;
        assert_eq!(restored["tool_policy"]["deny"], json!([conditional]));
        assert!(store.layers()?.resolve("shell", Session).is_none());

        config["tool_policy"]["deny"] = json!("invalid");
        state::atomic(file, &config)?;
        let before = fs::read(file)?;
        assert!(store.set(User, "shell", Some(json!("deny"))).is_err());
        assert_eq!(fs::read(file)?, before, "earlier rule removal leaked");
        Ok(())
    })
}

#[test]
fn tighter_cost_cap_blocks_stale_writes_without_losing_rates_or_local_limits() -> Result<()> {
    with_store(|store, file| {
        let key = "max_estimated_usd";
        let mut config = base(store.paths, store.flags)?;
        config["resources"] = json!({"rates":{"fixture":{"input":2,"output":6}}});
        state::atomic(file, &config)?;
        store.set(Project, key, Some(json!(1.0)))?;
        store.set(Session, key, Some(json!(0.5)))?;
        let choices = || store.choices(&store.layers()?, Session, key);
        assert!(choices()?.contains(&json!(1.0)));
        let path = session_file(&store.paths.config_dir, store.session)?;
        let saved = fs::read(&path)?;
        store.set(User, key, Some(json!(0.2)))?;
        let allowed = choices()?;
        assert!(allowed.contains(&json!(0.1)));
        assert!(allowed.iter().all(|v| v.as_f64().unwrap() <= 0.2));
        for amount in [0.0, -1.0, 1.0] {
            assert!(store.set(Session, key, Some(json!(amount))).is_err());
        }
        assert_eq!(fs::read(&path)?, saved);
        assert_eq!(current(store.paths, store.flags)?["resources"][key], 0.2);
        store.set(User, key, None)?;
        assert_eq!(current(store.paths, store.flags)?["resources"][key], 0.5);
        assert_eq!(base(store.paths, store.flags)?, config);
        Ok(())
    })
}

#[test]
fn growing_an_override_past_the_reader_limit_preserves_the_readable_settings() -> Result<()> {
    with_store(|store, file| {
        let key = "reserve_tokens";
        let mut config = base(store.paths, store.flags)?;
        config["budget"]["compaction"] = json!({
            "reserve_tokens":4096, "model_overrides":{"openai/fixture":{"reserve_tokens":2048}}
        });
        config["padding"] = json!("");
        let remaining = 1_000_000 - serde_json::to_vec_pretty(&config)?.len();
        config["padding"] = json!("x".repeat(remaining));
        state::atomic(file, &config)?;
        store.set(User, key, Some(json!(8192)))?;
        let before = fs::read(file)?;
        assert_eq!(before.len(), 1_000_000);
        assert_eq!(store.layers()?.get(User, key), Some(&json!(8192)));
        let result = store.set(User, key, Some(json!(16384)));
        assert_eq!(fs::metadata(file)?.len(), 1_000_000);
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Preferences too large")
        );
        assert!(fs::read(file)? == before);
        assert_eq!(store.layers()?.get(User, key), Some(&json!(8192)));
        store.set(User, key, None)?;
        assert_eq!(store.layers()?.get(User, key), Some(&json!(4096)));
        Ok(())
    })
}

#[test]
fn compaction_edits_stay_model_scoped_and_invalid_budgets_are_not_rewritten() -> Result<()> {
    with_store(|store, file| {
        let mut config = base(store.paths, store.flags)?;
        let key = "reserve_tokens";
        config["budget"] = json!({"compaction":{"reserve_tokens":4096,"model_overrides":{
            "openai/fixture":{"reserve_tokens":8192},"openai/other":{"reserve_tokens":2048}
        }}});
        state::atomic(file, &config)?;
        store.set(User, key, Some(json!(16384)))?;
        let saved = base(store.paths, store.flags)?;
        let policy = &saved["budget"]["compaction"];
        assert_eq!(policy[key], 4096);
        assert_eq!(policy["model_overrides"]["openai/fixture"][key], 16384);
        assert_eq!(policy["model_overrides"]["openai/other"][key], 2048);
        store.set(User, key, None)?;
        assert_eq!(store.layers()?.get(User, key), Some(&json!(4096)));
        for bad in [json!(false), json!({"compaction":[]})] {
            config["budget"] = bad;
            state::atomic(file, &config)?;
            let before = fs::read(file)?;
            assert!(store.set(User, key, Some(json!(2048))).is_err());
            assert_eq!(fs::read(file)?, before);
        }
        Ok(())
    })
}
