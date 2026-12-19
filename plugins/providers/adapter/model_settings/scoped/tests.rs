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
