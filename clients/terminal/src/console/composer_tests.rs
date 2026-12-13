use super::*;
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
        (0, "0s"),
        (59, "59s"),
        (60, "1m 00s"),
        (125, "2m 05s"),
        (3723, "1h 02m 03s"),
    ] {
        assert_eq!(elapsed_label(seconds), label);
    }
}
#[test]
fn live_session_is_throttled_but_turn_and_tool_show_seconds() {
    let saved = Duration::from_secs(62);
    let timing = TurnTiming {
        elapsed: Duration::from_secs(39),
        tool: Some(Duration::from_secs(3)),
        tool_running: true,
    };
    assert_eq!(
        timing.live_labels(saved, None),
        ["Session 1m 32s", "Turn 39s", "Tool 3s"]
    );
    let next = TurnTiming {
        elapsed: Duration::from_secs(40),
        tool_running: false,
        ..timing
    };
    assert_eq!(
        next.live_labels(saved, None),
        ["Session 1m 32s", "Turn 40s", "Tool 3s"]
    );
    assert_eq!(
        next.live_labels(saved, Some(Duration::from_secs(2))),
        ["Session 1m 32s", "Turn 40s", "Model 2s"]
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
        ["Session 1m 41s", "Turn 39s", "Tool 3s"]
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
    let value = manifest(
        &args,
        &dir.path().join("inbox.json"),
        &dir.path().join("mode.json"),
        &paths,
    )
    .unwrap();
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
        String::new(),
        vec![png.clone()],
        vec![Marker {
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
    assert!(image_task("/approve".into(), vec![png], vec![], &args).is_err());
}

#[cfg(unix)]
#[test]
fn only_explicit_shell_opt_in_keeps_control_auto() {
    use crate::share::Access;
    assert!(!share_requires_ask(Some(Access::Control), true));
    assert!(share_requires_ask(Some(Access::Control), false));
    for opt in [false, true] {
        assert!(share_requires_ask(Some(Access::Submit), opt));
        assert!(!share_requires_ask(None, opt));
    }
}
