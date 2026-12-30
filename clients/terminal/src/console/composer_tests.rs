use super::*;

#[test]
fn config_categories_expose_only_their_own_fields() {
    let layout = statusline::Layout::default();
    let categories = config_options(&layout, None);
    assert!(
        categories
            .iter()
            .any(|(_, key)| key == "section:appearance")
    );
    assert!(!categories.iter().any(|(_, key)| key == "clear"));
    for (_, key) in &categories {
        let section = key.strip_prefix("section:").unwrap();
        let rows = config_options(&layout, Some(section));
        let resets: Vec<_> = rows
            .iter()
            .map(|(_, k)| k.as_str())
            .filter(|k| k.starts_with("reset_"))
            .collect();
        assert_eq!(resets, [format!("reset_{section}")]);
    }
    let top = config_options(&layout, Some("top"));
    assert_eq!(top[1].1, "clear");
    assert_eq!(top[2].1, "reset_top");
    assert!(top.iter().any(|(_, key)| key == "top:tool"));
    assert!(!top.iter().any(|(_, key)| key.starts_with("bottom:")));
    let bottom = config_options(&layout, Some("bottom"));
    assert_eq!(bottom[1].1, "clear");
    assert_eq!(bottom[2].1, "reset_bottom");
    let appearance = config_options(&layout, Some("appearance"));
    assert!(appearance.iter().any(|(_, key)| key == "emoji"));
    assert!(!appearance.iter().any(|(_, key)| key == "clear"));
}
#[test]
fn command_sort_is_user_appearance_and_persists() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(dir.join("statusline.json"), r#"{"emoji":false}"#).unwrap();
    let label = || {
        let layout = statusline::Layout::load(dir).unwrap();
        assert!(
            !config_options(&layout, Some("top"))
                .iter()
                .any(|r| r.1 == "command_sort")
        );
        config_options(&layout, Some("appearance"))
            .into_iter()
            .find(|r| r.1 == "command_sort")
            .unwrap()
            .0
    };
    assert_eq!(label(), "Command sort: Frequency");
    for _ in 0..2 {
        assert!(
            !statusline::Layout::toggle(dir, "command_sort")
                .unwrap()
                .emoji
        );
        assert_eq!(label(), "Command sort: Name (A-Z)");
        statusline::Layout::toggle(dir, "command_sort").unwrap();
        assert_eq!(label(), "Command sort: Frequency");
    }
    statusline::Layout::toggle(dir, "command_sort").unwrap();
    statusline::Layout::toggle(dir, "reset_appearance").unwrap();
    assert_eq!(label(), "Command sort: Frequency");
}
#[test]
fn network_samples_are_private_frames_and_require_authentication() {
    let net = dashboard::Samples::default();
    let signals = RunSignals {
        net: Some(net.clone()),
        ..RunSignals::default()
    };
    let sample = json!({"stage":"native.model.request","body":{"example":"local only"}});
    let input = format!("before\x1etoken:net:{sample}\x1eafter");
    let mut visible = Vec::new();
    relay(
        input.as_bytes(),
        &mut visible,
        &AtomicBool::new(false),
        Some("token"),
        Some(&signals),
    )
    .unwrap();
    assert_eq!(visible, b"beforeafter");
    let mut captured = net.lock().unwrap().rows.pop_front().unwrap();
    assert!(
        captured
            .as_object_mut()
            .unwrap()
            .remove("sequence")
            .unwrap()
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(captured, sample);
    relay(
        input.as_bytes(),
        &mut Vec::new(),
        &AtomicBool::new(false),
        Some("wrong"),
        Some(&signals),
    )
    .unwrap();
    assert!(net.lock().unwrap().rows.is_empty());
}

#[test]
fn network_summary_requires_matching_control_token_and_never_logs_traffic() {
    let mut summary = json!(i_protocol::NetworkSummary::default());
    summary["attempts"] = json!(5);
    summary["tool_retries"] = json!(4);
    let input = format!("before\x1etoken:network:{summary}\x1eafter");
    for key in ["wrong", "token"] {
        let signals = RunSignals::default();
        let mut visible = Vec::new();
        relay(
            input.as_bytes(),
            &mut visible,
            &AtomicBool::new(false),
            Some(key),
            Some(&signals),
        )
        .unwrap();
        let report = *signals.network.lock().unwrap();
        if key == "token" {
            assert_eq!(report.unwrap().tool_retries, 4);
            assert_eq!(visible, b"beforeafter");
        } else {
            assert!(report.is_none());
        }
        assert!(signals.net.is_none());
    }
}

#[test]
fn resource_control_frames_do_not_leak_into_the_transcript() {
    let resources = json!({"requests":2,"priced_responses":1,"padding":"x".repeat(2200)});
    let input = format!(
        "before\x1etoken:resources:{}\x1ebetween\x1etoken:resources:{resources}\x1eafter",
        "x".repeat(17000)
    );
    let signals = RunSignals::default();
    let mut visible = Vec::new();
    relay(
        input.as_bytes(),
        &mut visible,
        &AtomicBool::new(false),
        Some("token"),
        Some(&signals),
    )
    .unwrap();
    assert_eq!(visible, b"beforebetweenafter");
    let resources = *signals.resources.lock().unwrap();
    assert!(statusline::detail(None, resources).contains("Req 2"));
}
#[test]
fn elapsed_labels_switch_units_without_losing_seconds() {
    for (seconds, label) in [
        (60, "01:00"),
        (89, "01:29"),
        (125, "02:05"),
        (3599, "59:59"),
        (3600, "01:00:00"),
        (3723, "01:02:03"),
    ] {
        assert_eq!(elapsed_label(seconds), label);
    }
    let t = &crate::labels::UI.timing;
    assert_eq!(elapsed_label(0), "00:00");
    assert_eq!(elapsed_label(8), "00:08");
    assert_eq!(elapsed_label(59), "00:59");
    assert_eq!(elapsed_label(86400), format!("1{} 00:00:00", t.day));
    assert_eq!(elapsed_label(1536845), format!("17{} 18:54:05", t.day));
}
#[test]
fn live_session_is_throttled_but_turn_and_tool_show_seconds() {
    let ui = &crate::labels::UI;
    let t = &ui.timing;
    let expected = |session: &str, turn: u64, phase: &str, seconds: u64| {
        [
            format!("{} {session}", ui.scope_session),
            format!("{} 00:{turn:02}", t.turn),
            format!("{phase} 00:{seconds:02}"),
        ]
    };
    let saved = Duration::from_secs(62);
    let timing = TurnTiming {
        elapsed: Duration::from_secs(39),
        tool: Some(Duration::from_secs(3)),
        tool_running: true,
    };
    assert_eq!(
        timing.live_labels(saved, None),
        expected("01:32", 39, &t.tool, 3)
    );
    let next = TurnTiming {
        elapsed: Duration::from_secs(40),
        tool_running: false,
        ..timing
    };
    assert_eq!(
        next.live_labels(saved, None),
        expected("01:32", 40, &t.tool, 3)
    );
    assert_eq!(
        next.live_labels(saved, Some(Duration::from_secs(2))),
        expected("01:32", 40, &t.model, 2)
    );
    assert_eq!(
        next.live_status(
            "[Waiting for model]".into(),
            &[statusline::Top::Tool],
            Some(Duration::from_secs(2))
        ),
        "[Waiting for model]"
    );
    assert_eq!(
        timing.live_status("[Tool running]".into(), &[statusline::Top::Tool], None),
        "[Tool running]"
    );
    assert_eq!(
        timing.labels(saved + timing.elapsed),
        expected("01:41", 39, &t.tool, 3)
    );
}
#[test]
fn reflection_slash_valid_scopes_are_explicit_analysis_flags() {
    for (text, expected) in [
        ("/reflect", vec!["--analyze", "reflection"]),
        ("/reflect all", vec!["--analyze", "reflection"]),
        (
            "/reflect user",
            vec!["--analyze", "reflection", "--analysis-role", "user"],
        ),
        (
            "/reflect assistant",
            vec!["--analyze", "reflection", "--analysis-role", "assistant"],
        ),
    ] {
        assert_eq!(reflection_args(text).unwrap().unwrap(), expected);
    }
    assert!(reflection_args("ordinary task").unwrap().is_none());
    assert!(reflection_args("/reflection").unwrap().is_none());
    for text in [
        "/reflect tool",
        "/reflect unknown",
        "/reflect user extra",
        "/reflect\nuser",
    ] {
        assert!(reflection_args(text).is_err(), "{text}");
    }
}

#[test]
fn large_draft_uses_only_a_length_and_marker_on_argv() {
    let text = "private task\n/exit\n".repeat(10000);
    let command = task_command("i", &[], &Task::from(text.clone())).unwrap();
    let length = format!("--console-input-bytes={}", text.len());
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [length.as_str(), "--", "@console-stdin"]
    );
}

#[test]
fn agent_mode_is_snapshotted_per_launch() {
    use i_services::fleet::mode::Preference;
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("demo.json");
    let args = ["--session".into(), session.to_string_lossy().into_owned()];
    let command = || task_command("i", &args, &Task::from("first")).unwrap();
    let original = command();
    Preference::Solo.save(&session).unwrap();
    assert!(original.get_args().any(|arg| arg == "--agent-mode=auto"));
    assert!(command().get_args().any(|arg| arg == "--agent-mode=solo"));
}

#[test]
fn private_memory_arguments_belong_to_one_task_only() {
    let mut task = Task::from("first message");
    task.memory = vec!["selected-id".into()];
    let command = task_command("i", &[], &task).unwrap();
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["--use-memory", "selected-id", "--", "first message"]
    );
    let normal = task_command("i", &[], &Task::from("follow up")).unwrap();
    assert_eq!(normal.get_args().collect::<Vec<_>>(), ["--", "follow up"]);
}

#[test]
fn reflection_slash_does_not_turn_into_a_task_or_override_session_configuration() {
    let args = vec![
        "--session".into(),
        "session.json".into(),
        "--plugins".into(),
        "plugins.json".into(),
        "--config".into(),
        "config.json".into(),
    ];
    let command = task_command("i", &args, &Task::from("/reflect user")).unwrap();
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert_eq!(
        argv,
        [
            "--session",
            "session.json",
            "--plugins",
            "plugins.json",
            "--config",
            "config.json",
            "--analyze",
            "reflection",
            "--analysis-role",
            "user"
        ]
    );
    assert!(!argv.contains(&"--") && !argv.contains(&"--task") && !argv.contains(&"/reflect user"));
    let ordinary = task_command("i", &[], &Task::from("normal request")).unwrap();
    assert_eq!(
        ordinary.get_args().collect::<Vec<_>>(),
        ["--", "normal request"]
    );
}

#[test]
fn reflection_slash_busy_or_queued_is_rejected_before_steering_or_followups() {
    for text in [
        "/reflect",
        "/reflect all",
        "/reflect user",
        "/reflect assistant",
    ] {
        assert!(reflection_when_idle(text, true).is_err());
        assert!(reflection_when_idle(text, false).unwrap().is_some());
    }
    assert!(
        reflection_when_idle("ordinary steering", true)
            .unwrap()
            .is_none()
    );
}

#[test]
fn reflection_console_manifest_keeps_analysis_cwd_relative_to_original_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths {
        config_dir: dir.path().join("config"),
        data_dir: dir.path().join("data"),
        cache_dir: dir.path().join("cache"),
        runtime_dir: dir.path().join("runtime"),
    };
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::create_dir(dir.path().join("policy")).unwrap();
    let source = dir.path().join("plugins.json");
    fs::write(&source, json!({"tools":[],"hooks":[],"modules":{"sample":{"declaration":"sample.json"}},"analyses":[{"name":"reflection","selection":{},"exec":["worker","reflection"],"cwd":"policy"}]}).to_string()).unwrap();
    let args = vec!["--plugins".into(), source.to_str().unwrap().into()];
    let (value, external) = manifest(
        &args,
        &dir.path().join("inbox.json"),
        &dir.path().join("mode.json"),
        &paths,
    )
    .unwrap();
    assert!(external);
    assert_eq!(
        value["modules"]["sample"]["declaration"],
        json!(dunce::canonicalize(dir.path()).unwrap().join("sample.json"))
    );
    assert_eq!(
        value["analyses"][0]["cwd"],
        json!(dunce::canonicalize(dir.path()).unwrap().join("policy"))
    );
}

#[test]
fn image_task_owns_private_temporary_files_until_finished_or_discarded() {
    let root = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(root.path()).unwrap();
    let args = vec!["-C".to_owned(), root.to_str().unwrap().to_owned()];
    let png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let task = image_task(
        "",
        std::slice::from_ref(&png),
        &[Marker {
            offset: 0,
            number: 1,
        }],
        &args,
    )
    .unwrap();
    let path = root.join(&task.images[0].1);
    assert_eq!(fs::read(&path).unwrap(), png);
    assert!(path.starts_with(root.join(".i/attachments")));
    drop(task);
    assert!(!path.exists());
    assert!(image_task("/approve", &[png], &[], &args).is_err());
}

#[cfg(unix)]
#[test]
fn writable_shares_require_ask_regardless_of_local_flags() {
    use crate::share::Access;
    assert!(share_requires_ask(Some(Access::Control)));
    assert!(share_requires_ask(Some(Access::Submit)));
    assert!(!share_requires_ask(Some(Access::View)));
    assert!(!share_requires_ask(None));
}
