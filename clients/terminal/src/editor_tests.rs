use super::*;
use crate::console_editor::LIMIT;

#[test]
fn image_paste_restores_task_status_and_keeps_draft_on_failure() {
    let mut ui = decoder();
    ui.task_status = Some("running".to_owned());
    assert!(ui.editor.paste("draft"));
    assert!(ui.paste_image(|| anyhow::bail!("read failed")).is_err());
    assert!(ui.paste_image(|| Ok(vec![])).is_err());
    assert_eq!(ui.task_status.as_deref(), Some("running"));
    assert_eq!(ui.editor.text, "draft");
    assert!(ui.images.is_empty());
    ui.paste_image(|| Ok(vec![137, 80, 78, 71, 13, 10, 26, 10]))
        .unwrap();
    assert_eq!(ui.task_status.as_deref(), Some("running"));
    assert_eq!(ui.images.len(), 1);
}

#[test]
fn async_question_shortcut_and_custom_answer_keep_the_main_draft() {
    let mut ui = decoder();
    let (sender, input) = mpsc::sync_channel(2);
    ui.input = input;
    for bytes in [
        b"draft\x1b[13;2u".as_slice(),
        b"\x1b[27;2;13~",
        b"\x0f",
        b"\x1b[13;2:1u",
    ] {
        sender.send(RawInput::Bytes(bytes.to_vec())).unwrap();
        assert!(
            matches!(ui.next(Duration::ZERO).unwrap(), Some(Input::Line(line)) if line == "/questions")
        );
        assert_eq!(ui.editor.text, "draft");
    }
    let id = uuid::Uuid::new_v4();
    ui.picker = Some(ChoicePicker {
        page_bar: None,
        heading: Some("? Database?".into()),
        protect_draft: true,
        kind: PickerKind::AsyncQuestion(id),
        options: vec![("Manual".into(), String::new())],
        selected: 0,
        saved_editor: None,
    });
    assert_eq!(ui.picker.as_ref().unwrap().hint(), "? Database?");
    sender
        .send(RawInput::Bytes(b"\rSQLite\r".to_vec()))
        .unwrap();
    assert!(matches!(ui.next(Duration::ZERO).unwrap(),
        Some(Input::Picked(PickerKind::AsyncQuestion(key), value)) if key == id && value == "/answer SQLite"));
    ui.close_picker().unwrap();
    assert_eq!(ui.editor.text, "draft");
}

#[test]
fn plain_enter_only_opens_questions_from_an_empty_composer() {
    let mut ui = decoder();
    let (sender, input) = mpsc::sync_channel(2);
    ui.input = input;
    ui.pending_question = true;
    sender.send(RawInput::Bytes(b"\r".to_vec())).unwrap();
    assert!(
        matches!(ui.next(Duration::ZERO).unwrap(), Some(Input::Line(line)) if line == "/questions")
    );
    sender
        .send(RawInput::Bytes(b"ordinary text\r".to_vec()))
        .unwrap();
    assert!(
        matches!(ui.next(Duration::ZERO).unwrap(), Some(Input::Line(line)) if line == "ordinary text")
    );
}

#[test]
fn question_input_waits_for_confirmation_instead_of_echoing_raw_choices() {
    let mut ui = decoder();
    ui.history = Some(History::new(100));
    for (line, waiting) in [
        ("2:extra", true),
        ("/reply abcdef01 2", false),
        ("/skip abcdef01", false),
        ("ordinary next turn", false),
    ] {
        ui.local_question = waiting;
        assert!(ui.editor.insert(line));
        ui.deferred_keys = ui.keys.feed(b"\r");
        assert!(matches!(ui.next(Duration::ZERO).unwrap(),Some(Input::Line(s)) if s == line));
    }
    let history = ui.history.as_mut().unwrap();
    history.paint(&mut Vec::new(), 100, 20).unwrap();
    let shown = history.screen.join("\n");
    assert!(shown.contains("ordinary next turn"));
    assert!(!shown.contains("abcdef01") && !shown.contains("2:extra"));
}

#[test]
fn reviewed_draft_keeps_ids_on_edit_but_not_on_clear_or_recall() {
    let mut ui = decoder();
    ui.editor.replace_draft("older");
    ui.editor.submit();
    ui.editor.replace_draft("review");
    ui.bind_review(&["id".into()]);
    ui.editor.edit(Key::Previous);
    assert!(ui.editor.review_ids.is_empty());
    ui.editor.edit(Key::Next);
    assert!(ui.editor.insert(" edited"));
    assert_eq!(ui.editor.review_ids, ["id"]);
    ui.editor.edit(Key::Clear);
    assert!(ui.editor.insert("review edited"));
    assert!(ui.editor.review_ids.is_empty());
    ui.editor.replace_draft("a");
    ui.bind_review(&["id".into()]);
    ui.editor.edit(Key::Backspace);
    assert!(ui.editor.review_ids.is_empty());
}

#[test]
fn reviewed_question_echo_requires_a_matching_question_in_this_session() -> anyhow::Result<()> {
    use serde_json::json;
    let temp = tempfile::tempdir()?;
    let session = temp.path().join("session.json");
    let id = i_session::dialogue::question_id();
    let spec = json!({"question":"Database?", "options":["SQLite", "Other"]});
    let ack = json!({"accepted":true, "status":"pending", "question_id":id});
    let snapshot = json!({"version":1,"workspace":temp.path(),"messages":[
        {"role":"user","content":"inspect"},
        {"role":"assistant","tool_calls":[{"id":"q","function":{
            "name":"ask_user_async","arguments":spec.to_string()}}]},
        {"role":"tool","tool_call_id":"q","content":ack.to_string()}
    ]});
    i_session::state::atomic(&session, &snapshot)?;
    let body = json!({"type":"question_answered","choice":1,"question_id":id}).to_string();
    let mut ui = decoder();
    ui.editor.workspace = Some(temp.path().to_owned());
    ui.notification_session(&session);
    ui.history = Some(History::new(100));
    ui.editor.replace_draft(&body);
    let screen = |ui: &mut Ui| -> io::Result<String> {
        let history = ui.history.as_mut().unwrap();
        history.paint(&mut Vec::new(), 100, 20)?;
        Ok(history.screen.join("\n"))
    };
    assert!(!screen(&mut ui)?.contains("Re:"));
    ui.bind_review(std::slice::from_ref(&id));
    ui.deferred_keys = ui.keys.feed(b"\r");
    assert!(
        matches!(ui.next(Duration::ZERO)?, Some(Input::Reviewed(s, ids)) if s == body && ids == [id.clone()])
    );
    let shown = screen(&mut ui)?;
    assert!(
        shown.contains("↪ Re: Database?") && shown.contains("SQLite"),
        "{shown}"
    );
    assert!(!shown.contains("question_answered"));
    ui.history = Some(History::new(100));
    ui.editor.replace_draft(&body);
    ui.deferred_keys = ui.keys.feed(b"\r");
    assert!(matches!(ui.next(Duration::ZERO)?, Some(Input::Line(s)) if s == body));
    assert!(screen(&mut ui)?.contains("question_answered"));
    ui.notification_session(&temp.path().join("other.json"));
    ui.history = Some(History::new(100));
    ui.echo_submission(&body, None, &[id])?;
    let shown = screen(&mut ui)?;
    assert!(shown.contains("question_answered") && !shown.contains("Database?"));
    Ok(())
}

#[test]
fn ctrl_c_clears_draft_before_exit() {
    let mut ui = decoder();
    let (sender, input) = mpsc::sync_channel(1);
    ui.input = input;
    ui.stage_image(vec![137, 80, 78, 71, 13, 10, 26, 10])
        .unwrap();
    assert!(ui.editor.paste("第一行\n第二行"));
    sender.send(RawInput::Bytes(vec![3])).unwrap();
    assert!(ui.next(Duration::ZERO).unwrap().is_none());
    assert!(ui.editor.draft_text().is_empty());
    assert_eq!(ui.editor.cursor, 0);
    assert!(ui.images.is_empty());
    sender
        .send(RawInput::Bytes(b"/mod\x03new\r".to_vec()))
        .unwrap();
    assert!(matches!(ui.next(Duration::ZERO).unwrap(), Some(Input::Line(line)) if line == "new"));
    sender.send(RawInput::Bytes(vec![3])).unwrap();
    assert!(matches!(
        ui.next(Duration::ZERO).unwrap(),
        Some(Input::Cancel)
    ));
}

#[test]
fn combining_marks_do_not_bloat_paste_preview_or_change_the_body() {
    let mut ui = decoder();
    let text = format!("a{}\nend", "\u{301}".repeat(50_000));
    assert!(ui.editor.paste(&text));
    assert!(ui.editor.text.len() < 200);
    ui.editor.cursor = 0;
    assert!(ui.editor.expand_paste(&[]).unwrap());
    assert_eq!(ui.editor.text, text);
}

#[test]
fn input_row_fills_the_width_with_the_user_panel_color() {
    let mut output = Vec::new();
    paint_row(&mut output, "> hello", USER_PANEL, true).unwrap();
    assert_eq!(output, b"\x1b[38;5;254;48;5;238m> hello\x1b[K\x1b[0m");
}

#[test]
fn arrow_keys_skip_staged_blocks_and_enter_expands_only_text() {
    let mut ui = decoder();
    ui.stage_image(vec![137, 80, 78, 71, 13, 10, 26, 10])
        .unwrap();
    let body = "甲\n乙".repeat(171);
    ui.editor.paste(&body);
    let end = ui.editor.cursor;
    ui.editor.insert("中文");
    let (sender, input) = mpsc::sync_channel(1);
    ui.input = input;
    for (keys, expected) in [
        ("\x1b[D\x1b[D", end),
        ("\x1b[D", "[Image #1]".len()),
        ("\x1b[D", 0),
        ("\x1b[C\x1b[C", end),
        ("\x1b[D\r", "[Image #1]".len() + body.len()),
    ] {
        sender
            .send(RawInput::Bytes(keys.as_bytes().to_vec()))
            .unwrap();
        assert!(ui.next(Duration::ZERO).unwrap().is_none());
        assert_eq!(ui.editor.cursor, expected);
        assert_eq!(
            ui.editor.paste_at_cursor().is_some(),
            expected == "[Image #1]".len()
        );
    }
    assert_eq!(ui.editor.text, format!("[Image #1]{body}中文"));
    sender.send(RawInput::Bytes(b"\r".to_vec())).unwrap();
    assert!(
        matches!(ui.next(Duration::ZERO).unwrap(),Some(Input::Attachments{line,images,..}) if line==format!("{body}中文") && images.len()==1)
    );
}

#[test]
fn literal_brackets_are_editable_and_nested_image_markers_remain_literal() {
    let mut editor = Editor::default();
    editor.insert("[说明]");
    editor.edit(Key::Home);
    assert!(editor.paste_at_cursor().is_none());
    editor.edit(Key::End);
    editor.edit(Key::Left);
    assert_eq!(editor.cursor, "[说明".len());
    editor.edit(Key::End);
    let body = format!("{}\n[Image #1]", "literal".repeat(80));
    editor.paste(&body);
    let images = vec![("[Image #1]".to_string(), vec![])];
    editor.place_cursor(editor.cursor - 2, &images);
    assert_eq!(editor.cursor, "[说明]".len());
    assert!(editor.expand_paste(&images).is_err());
    assert_eq!(editor.submit(), format!("[说明]{body}"));
}

#[test]
fn long_paste_is_a_compact_token_and_submits_full_text_with_caption() {
    let mut editor = Editor::default();
    let pasted = "中文\n".repeat(500);
    assert!(editor.paste(&pasted));
    assert!(editor.text.contains(&crate::labels::UI.paste));
    assert!(unicode_width::UnicodeWidthStr::width(editor.text.as_str()) < 80);
    assert!(editor.insert(" explain this"));
    assert_eq!(editor.submit(), format!("{pasted} explain this"));
}
#[test]
fn sent_paste_preview_toggles_without_resubmitting_or_changing_draft() {
    let mut ui = decoder();
    ui.size = editor_size();
    ui.history = Some(History::new(100));
    ui.tools.tracking = true;
    for body in [
        "一段\n短内容".to_string(),
        format!("0123456789\n{}\nabcdefghij", "中间内容".repeat(125)),
    ] {
        assert!(ui.editor.paste(&body));
        if body.len() > 200 {
            assert!(ui.editor.text.ends_with("0123456789…abcdefghij]"));
        }
        ui.deferred_keys = ui.keys.feed(b"\r");
        assert!(matches!(ui.next(Duration::ZERO).unwrap(),Some(Input::Line(line)) if line == body));
    }
    ui.editor.insert("draft");
    for (i, open) in [false, true, false].into_iter().enumerate() {
        let history = ui.history.as_mut().unwrap();
        history.paint(&mut Vec::new(), 100, 20).unwrap();
        let screen = history.screen.join("\n");
        assert!(screen.contains("短内容"));
        assert_eq!(screen.contains("中间内容"), open);
        let row = history
            .screen
            .iter()
            .position(|s| s.contains(&crate::labels::UI.paste))
            .unwrap()
            + 1;
        if i == 2 {
            break;
        }
        ui.deferred_keys = ui
            .keys
            .feed(format!("\x1b[<0;5;{row}M\x1b[<0;5;{row}m").as_bytes());
        assert!(ui.next(Duration::ZERO).unwrap().is_none());
        assert_eq!(ui.editor.text, "draft");
    }
}

#[test]
fn short_multiline_paste_stays_editable_without_losing_lines() {
    let mut editor = Editor::default();
    editor.paste("one\ntwo");
    assert_eq!(editor.text, "one\ntwo");
    assert_eq!(editor.submit(), "one\ntwo");
    for len in [511, 512, 513] {
        for prefix in ["中", "\n"] {
            let text = format!("{prefix}{}", "🎯".repeat(len - 1));
            assert!(editor.paste(&text));
            assert_eq!(editor.has_folded_paste(), len > 512);
            if len <= 512 {
                assert_eq!(editor.text, text);
                editor.edit(Key::Backspace);
                assert!(editor.insert("🎯"));
            }
            assert_eq!(editor.submit(), text);
        }
    }
}
#[test]
fn folded_paste_budget_and_atomic_backspace_do_not_leave_hidden_content() {
    let mut editor = Editor::default();
    assert!(editor.paste(&"a".repeat(LIMIT - 10)));
    assert!(!editor.insert(&"b".repeat(20)));
    editor.edit(Key::Backspace);
    assert_eq!(editor.text, "");
    assert_eq!(editor.submit(), "");
}
#[test]
fn pending_image_waits_for_enter_and_allows_an_optional_caption() {
    let mut ui = decoder();
    let bytes = vec![137, 80, 78, 71, 13, 10, 26, 10];
    ui.stage_image(bytes.clone()).unwrap();
    assert_eq!(ui.editor.text, "[Image #1]");
    assert!(ui.pending.is_empty());
    let (sender, input) = mpsc::sync_channel(1);
    ui.input = input;
    sender.send(RawInput::Bytes(b"\r".to_vec())).unwrap();
    assert!(
        matches!(ui.next(Duration::ZERO).unwrap(),Some(Input::Attachments{line,images,markers}) if line.trim().is_empty()&&images==vec![bytes] && markers == vec![Marker {offset: 0, number: 1}])
    );
}
#[test]
fn clipboard_image_is_requested_only_by_an_explicit_ctrl_v_key() {
    let mut keys = Keys::default();
    assert_eq!(keys.feed(&[22]), vec![Key::Clipboard]);
    let mut editor = Editor::default();
    assert!(editor.paste("[Image #1]"));
    assert_eq!(editor.submit(), "[Image #1]");
}
#[test]
fn image_caption_does_not_rewrite_token_like_text_inside_a_folded_paste() {
    let mut ui = decoder();
    ui.stage_image(vec![137, 80, 78, 71, 13, 10, 26, 10])
        .unwrap();
    let text = format!("{}[Image #1]", "x".repeat(1000));
    ui.editor.paste(&text);
    let (sender, input) = mpsc::sync_channel(1);
    ui.input = input;
    sender.send(RawInput::Bytes(b"\r".to_vec())).unwrap();
    assert!(
        matches!(ui.next(Duration::ZERO).unwrap(),Some(Input::Attachments{line,..}) if line==text)
    );
}
#[test]
fn sent_images_follow_visible_order_and_offsets_count_expanded_utf8_bytes() {
    let mut editor = Editor::default();
    assert!(editor.paste(&"中".repeat(1001)));
    assert!(editor.insert("[Image #2]再看[Image #1]"));
    let (caption, positions) = editor.submit_with_images(&["[Image #1]", "[Image #2]"]);
    assert_eq!(caption, format!("{}再看", "中".repeat(1001)));
    assert_eq!(
        positions,
        [
            (
                1,
                Marker {
                    offset: 3003,
                    number: 2
                }
            ),
            (
                0,
                Marker {
                    offset: caption.len(),
                    number: 1
                }
            ),
        ]
    );
}
#[test]
fn slash_menu_filters_navigates_and_fills_without_submission() {
    let mut editor = Editor::default();
    editor.insert("/");
    assert!(editor.suggestions().iter().any(|entry| entry.0 == "/help"));
    assert!(
        !editor
            .suggestions()
            .iter()
            .any(|entry| entry.0 == "/approve")
    );
    editor.insert("mo");
    assert_eq!(editor.suggestions()[0].0, "/model");
    assert_eq!(editor.suggestions().len(), 1);
    editor.submit();
    editor.insert("/appr");
    assert_eq!(editor.suggestions()[0].0, "/approval");
    assert!(editor.completion_key(&Key::Enter));
    assert_eq!(editor.text, "/approval");
    assert_eq!(editor.suggestions().len(), 3);
    assert!(editor.completion_key(&Key::Next));
    assert!(editor.completion_key(&Key::Next));
    assert!(editor.completion_key(&Key::Tab));
    assert_eq!(editor.text, "/approval auto");
    assert!(!editor.completion_key(&Key::Enter));
    assert_eq!(editor.submit(), "/approval auto");
    editor.insert("/approval");
    assert_eq!(
        editor
            .suggestions()
            .into_iter()
            .map(|row| row.0)
            .collect::<Vec<_>>(),
        ["/approval", "/approval ask", "/approval auto"]
    );
    assert!(!editor.completion_key(&Key::Enter));
    assert_eq!(editor.submit(), "/approval");
}
#[test]
fn slash_menu_ignores_prose_paste_and_dismisses_until_edit() {
    let mut editor = Editor::default();
    editor.insert("path /mo");
    assert!(editor.suggestions().is_empty());
    editor.submit();
    editor.insert("/");
    assert!(editor.completion_key(&Key::Escape));
    assert!(editor.suggestions().is_empty());
    assert!(editor.completion_key(&Key::Escape));
    assert!(editor.suggestions().is_empty());
    editor.insert("mo");
    assert!(!editor.suggestions().is_empty());
    editor.submit();
    editor.paste("/exit\n/help");
    assert!(editor.suggestions().is_empty());
    assert_eq!(editor.submit(), "/exit\n/help");
}

#[test]
fn share_completion_preserves_default_and_permission_choices() {
    let mut editor = Editor::default();
    editor.insert("/sha");
    assert!(editor.completion_key(&Key::Tab));
    assert_eq!(editor.text, "/share");
    assert_eq!(editor.suggestions()[0].0, "/share");
    assert_eq!(editor.suggestions()[1].0, "/share view");
    assert!(editor.suggestions()[1].1.contains("read-only"));
    assert!(!editor.completion_key(&Key::Enter));
    assert!(editor.completion_key(&Key::Tab));
    assert_eq!(editor.suggestions()[0].0, "/share");
    assert_eq!(editor.suggestions()[1].0, "/share view");
    assert!(
        editor
            .suggestions()
            .iter()
            .any(|row| row.0 == "/share devices")
    );
    assert!(
        editor
            .suggestions()
            .iter()
            .any(|row| row.0 == "/share revoke")
    );
}

#[test]
fn subcommands_are_visible_without_a_space_and_support_multiple_words() {
    let mut editor = Editor::default();
    for entry in crate::command_catalog::visible(true) {
        let name = &entry.name;
        let args = entry.console_args();
        editor.approval_pending = matches!(name.as_str(), "/approve" | "/deny");
        editor.insert(name);
        assert!(editor.completion_key(&Key::Tab));
        assert_eq!(&editor.text, name);
        let rows = editor.suggestions();
        for arg in args {
            assert!(rows.iter().any(|row| row.0 == format!("{name} {arg}")));
        }
        editor.submit();
    }
    editor.approval_pending = false;
    editor.insert("/model effort me");
    assert!(editor.suggestions().is_empty());
    editor.submit();
    editor.insert("/share");
    assert!(editor.completion_key(&Key::Next));
    assert!(editor.completion_key(&Key::Enter));
    assert_eq!(editor.text, "/share view");
    assert!(!editor.completion_key(&Key::Enter));
}

#[test]
fn enter_opens_panels_from_a_prefix_but_tab_only_completes() {
    for (prefix, command) in [
        ("/conf", "/config"),
        ("/mo", "/model"),
        ("/resu", "/resume"),
        ("/cont", "/context"),
        ("/his", "/history"),
        ("/eve", "/events"),
        ("/events net", "/events network"),
        ("/events fl", "/events fleet"),
        ("/agen", "/agent"),
        ("/events qu", "/events question"),
        ("/met", "/meter"),
        ("/context sh", "/context show"),
    ] {
        for key in [Key::Enter, Key::Tab] {
            let mut editor = Editor::default();
            editor.insert(prefix);
            assert_eq!(editor.completion_key(&key), key == Key::Tab, "{prefix}");
            assert_eq!(editor.text, command);
            assert!(!editor.completion_key(&Key::Enter));
        }
    }
    let mut editor = Editor::default();
    editor.insert("/");
    let index = editor
        .suggestions()
        .iter()
        .position(|row| row.0 == "/model")
        .unwrap();
    for _ in 0..index {
        assert!(editor.completion_key(&Key::Next));
    }
    assert!(!editor.completion_key(&Key::Enter));
    assert_eq!(editor.submit(), "/model");
    for prefix in ["/exi", "/sha", "/context un", "/approval au", "/ne"] {
        let mut editor = Editor::default();
        editor.insert(prefix);
        assert!(editor.completion_key(&Key::Enter), "{prefix}");
    }
}

#[test]
fn complete_panel_commands_submit_on_enter_and_tab_keeps_subcommands() {
    for (name, subcommand) in [
        ("/agent", Some("/agent solo")),
        ("/agents", None),
        ("/model", Some("/model status")),
        ("/resume", None),
        ("/context", Some("/context show")),
        ("/history", None),
    ] {
        let mut editor = Editor::default();
        editor.insert(name);
        assert!(!editor.completion_key(&Key::Enter));
        assert_eq!(editor.submit(), name);
        editor.insert(name);
        assert!(editor.completion_key(&Key::Tab));
        if let Some(subcommand) = subcommand {
            assert!(editor.suggestions().iter().any(|row| row.0 == subcommand));
        }
        assert!(!editor.completion_key(&Key::Enter));
    }
}

#[test]
fn agent_mode_completion_preserves_agents_management_and_confirms_mutations() {
    let mut editor = Editor::default();
    editor.insert("/agen");
    assert_eq!(editor.suggestions()[0].0, "/agent");
    assert_eq!(editor.suggestions()[1].0, "/agents");
    assert!(editor.completion_key(&Key::Next));
    assert!(!editor.completion_key(&Key::Enter));
    assert_eq!(editor.submit(), "/agents");
    for mode in ["auto", "solo", "parallel", "fleet"] {
        editor.insert(&format!("/agent {}", &mode[..1]));
        assert!(editor.completion_key(&Key::Enter));
        assert_eq!(editor.text, format!("/agent {mode}"));
        assert!(!editor.completion_key(&Key::Enter));
        editor.submit();
    }
}

#[test]
fn all_console_commands_have_icons() {
    for entry in crate::command_catalog::visible(true) {
        let name = &entry.name;
        assert!(
            crate::console_editor::command_icon(name).is_some(),
            "{name}"
        );
    }
}

#[test]
fn command_icons_have_a_consistent_cell_width() {
    use unicode_segmentation::UnicodeSegmentation;
    for entry in crate::command_catalog::visible(true) {
        let name = &entry.name;
        let padded = crate::console_editor::padded_command_icon(name);
        let width: usize = padded
            .graphemes(true)
            .map(|g| crate::console_editor::glyph(g).1)
            .sum();
        assert_eq!(width, 3, "{name}");
        let icon = crate::console_editor::command_icon(name).unwrap();
        assert_eq!(icon.chars().count(), 1, "{name}");
    }
}

#[test]
fn read_only_panels_do_not_consume_mutation_commands() {
    for line in [
        "/config",
        "/context show",
        "/history query",
        "/tools",
        "/tools saved 1",
        "/meter",
        "/goal status",
        "/approval",
        "/jobs",
        "/fleet project",
        "/agent",
        "/agents",
        "/agents inspect project",
        "/events goal",
        "/events question",
        "/queue",
        "/recover",
        "/rewind",
        "/rewind some-id",
    ] {
        assert!(super::transient_command(line), "{line}");
    }
    for line in [
        "/context undo",
        "/agent solo",
        "/approval ask",
        "/goal resume",
        "/queue later",
        "/queue --drop 1",
        "/task clear",
        "/rewind apply some-id",
        "hello /meter",
    ] {
        assert!(!super::transient_command(line), "{line}");
    }
}

#[test]
fn mentions_complete_workspace_paths_without_reading_contents() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/my file.rs"), "private").unwrap();
    let mut editor = Editor::default();
    editor.workspace = Some(dunce::canonicalize(dir.path()).unwrap());
    editor.insert("see @sr");
    assert!(editor.completion_key(&Key::Tab));
    assert_eq!(editor.text, "see @src/");
    assert!(editor.completion_key(&Key::Enter));
    assert_eq!(editor.submit(), "see @\"src/my file.rs\" ");
    for input in ["user@src", "@../", "@/"] {
        editor.insert(input);
        assert!(editor.suggestions().is_empty());
        editor.submit();
    }
}

#[test]
fn bang_runs_once_by_default_and_background_requires_explicit_selection() {
    let mut editor = Editor::default();
    editor.insert("!");
    editor.paste("echo ok");
    assert!(!editor.completion_key(&Key::Enter));
    assert_eq!(editor.text, "!echo ok");
    assert!(editor.completion_key(&Key::Next));
    assert!(editor.completion_key(&Key::Enter));
    assert_eq!(editor.text, "/bg run echo ok");
    assert!(!editor.completion_key(&Key::Enter));
}

#[test]
fn fully_typed_slash_argument_submits_without_a_second_enter() {
    let mut editor = Editor::default();
    editor.insert("/approval auto");
    assert!(!editor.completion_key(&Key::Enter));
    assert_eq!(editor.submit(), "/approval auto");
}
#[test]
fn slash_menu_approval_context_and_escape_timeout() {
    let mut editor = Editor::default();
    editor.insert("/approve");
    assert!(editor.suggestions().is_empty());
    editor.approval_pending = true;
    assert_eq!(editor.suggestions()[0].0, "/approve");
    let mut keys = Keys::default();
    assert!(keys.feed(b"\x1b").is_empty());
    thread::sleep(Duration::from_millis(110));
    assert!(keys.expire_escape());
    assert!(!keys.expire_escape());
    assert!(keys.feed(b"\x1b[").is_empty());
    thread::sleep(Duration::from_millis(110));
    assert!(!keys.expire_escape());
}

#[test]
fn restored_draft_preserves_existing_text_and_queued_attachments_without_submitting() {
    let mut ui = decoder();
    assert!(ui.editor.insert("existing"));
    let png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    assert!(
        ui.restore_draft(
            "queued",
            vec![png.clone()],
            &[Marker {
                offset: 0,
                number: 3
            }]
        )
        .unwrap()
    );
    assert_eq!(ui.editor.text, "existing\n\n[Image #1]queued");
    assert_eq!(ui.images, [("[Image #1]".into(), png)]);
    assert!(ui.pending.is_empty());
    assert!(!ui.restore_draft(&"x".repeat(LIMIT), vec![], &[]).unwrap());
    assert_eq!(ui.editor.text, "existing\n\n[Image #1]queued");
}
#[test]
fn raw_menu_enter_fills_then_requires_a_second_enter_to_submit() {
    let mut ui = decoder();
    let (sender, input) = mpsc::sync_channel(4);
    ui.input = input;
    sender.send(RawInput::Bytes(b"/exi\r".to_vec())).unwrap();
    assert!(ui.next(Duration::ZERO).unwrap().is_none());
    assert_eq!(ui.editor.text, "/exit");
    sender.send(RawInput::Bytes(b"\r".to_vec())).unwrap();
    assert!(matches!(ui.next(Duration::ZERO).unwrap(), Some(Input::Line(line)) if line == "/exit"));
    sender
        .send(RawInput::Bytes(b"\x1b[200~/exit\n/help\x1b[201~".to_vec()))
        .unwrap();
    assert!(ui.next(Duration::ZERO).unwrap().is_none());
    assert_eq!(ui.editor.text, "/exit\n/help");
}
#[test]
fn chinese_backspace_and_delete_remove_whole_scalars() {
    let mut editor = Editor::default();
    assert!(editor.insert("你好"));
    editor.edit(Key::Backspace);
    assert_eq!(editor.text, "你");
    assert_eq!(editor.cursor, 3);
    editor.edit(Key::Backspace);
    editor.edit(Key::Backspace);
    assert_eq!(editor.text, "");
    editor.insert("中文");
    editor.edit(Key::Home);
    editor.edit(Key::Delete);
    assert_eq!(editor.text, "文");
    editor.edit(Key::Delete);
    editor.edit(Key::Delete);
    assert_eq!(editor.text, "");
}
#[test]
fn insertion_navigation_and_history_preserve_the_draft() {
    let mut editor = Editor::default();
    editor.insert("你好");
    editor.edit(Key::Left);
    editor.insert("，");
    assert_eq!(editor.text, "你，好");
    assert_eq!(editor.cursor, 6);
    editor.edit(Key::Home);
    editor.edit(Key::Right);
    editor.edit(Key::Delete);
    assert_eq!(editor.submit(), "你好");
    editor.insert("未提交");
    editor.edit(Key::Previous);
    assert_eq!(editor.text, "你好");
    editor.edit(Key::Next);
    assert_eq!(editor.text, "未提交");
    editor.edit(Key::Home);
    editor.edit(Key::Kill);
    assert!(editor.text.is_empty());
}
#[test]
fn approvals_do_not_enter_input_history() {
    let mut editor = Editor::default();
    editor.insert("任务");
    editor.submit();
    for response in [
        "y",
        "n",
        "Y",
        "/approve",
        "/deny",
        "/mode auto",
        "/approval ask",
        "/approval status",
        "/resume build",
    ] {
        editor.insert(response);
        editor.submit();
    }
    editor.edit(Key::Previous);
    assert_eq!(editor.text, "任务");
}
#[test]
fn utf8_and_navigation_sequences_can_be_split_across_reads() {
    let mut keys = Keys::default();
    assert!(keys.feed(&[0xe4]).is_empty());
    assert!(keys.feed(&[0xbd]).is_empty());
    assert_eq!(keys.feed(&[0xa0]), vec![Key::Text("你".into())]);
    assert!(keys.feed(b"\x1b[").is_empty());
    assert_eq!(keys.feed(b"D"), vec![Key::Left]);
    assert_eq!(
        keys.feed(b"\x7f\x1b[3~\x01\x05\x03"),
        vec![
            Key::Backspace,
            Key::Delete,
            Key::Home,
            Key::End,
            Key::Cancel
        ]
    );
}
#[test]
fn bracketed_paste_never_submits_embedded_newlines_or_control_c() {
    let mut keys = Keys::default();
    assert!(keys.feed(b"\x1b[200~").is_empty());
    assert!(keys.feed("中文\r\n/exit\u{3}".as_bytes()).is_empty());
    assert!(keys.feed(b"\x1b[20").is_empty());
    assert_eq!(
        keys.feed(b"1~"),
        vec![Key::Paste("中文\n/exit\u{3}".into())]
    );
    let mut editor = Editor::default();
    editor.insert("中文\n/exit\u{3}");
    assert_eq!(editor.text, "中文\n/exit");
    assert_eq!(keys.feed(b"\r"), vec![Key::Enter]);
}
#[test]
fn large_bracketed_paste_is_one_folded_draft_even_with_split_utf8() {
    let mut keys = Keys::default();
    let mut editor = Editor::default();
    let input = "段落\n/exit\n".repeat(15000);
    assert!(keys.feed(b"\x1b[200~").is_empty());
    for chunk in input.as_bytes().chunks(4093) {
        assert!(keys.feed(chunk).is_empty());
    }
    let events = keys.feed(b"\x1b[201~");
    let [Key::Paste(text)] = events.as_slice() else {
        panic!("expected a single paste")
    };
    assert!(editor.paste(text));
    assert!(editor.text.len() < 256);
    assert_eq!(editor.submit(), input);
    let current = "unfinished\nmore";
    assert!(editor.paste(current));
    editor.edit(Key::Previous);
    assert!(editor.text.len() < 256);
    assert_eq!(editor.draft_text(), input);
    editor.edit(Key::Next);
    assert_eq!(editor.submit(), current);
}

#[test]
fn oversized_paste_is_rejected_not_split_into_commands() {
    let mut keys = Keys::default();
    keys.feed(b"\x1b[200~");
    keys.feed(&vec![b'a'; LIMIT + 20]);
    assert_eq!(keys.feed(b"\x1b[201~"), vec![Key::TooLong]);
    assert_eq!(keys.feed("好".as_bytes()), vec![Key::Text("好".into())]);
    let mut editor = Editor::default();
    assert!(editor.insert("原文"));
    assert!(!editor.insert(&"x".repeat(LIMIT)));
    assert_eq!(editor.text, "原文");
}
#[test]
fn viewport_wraps_chinese_without_overflowing_the_terminal() {
    let mut editor = Editor::default();
    editor.insert(&"你好abc".repeat(40));
    for columns in 1..100 {
        for _ in 0..5 {
            let view = view(&editor, "Allow? [y/N] ", columns, 4);
            let lines: Vec<_> = view.text.split('\n').collect();
            assert!(lines.len() <= 4 && view.row < lines.len());
            assert!(
                lines
                    .iter()
                    .all(|line| line.graphemes(true).map(|g| glyph(g).1).sum::<usize>() < columns)
            );
            assert!(view.column < columns);
            editor.edit(Key::Left);
        }
    }
}
#[test]
fn wrapped_draft_keeps_its_beginning_and_cursor_until_viewport_is_full() {
    let mut editor = Editor::default();
    editor.insert("甲乙丙丁戊");
    let end = view(&editor, "", 8, 3);
    assert_eq!(
        end,
        View {
            text: "> 甲乙\n  丙丁\n  戊".into(),
            row: 2,
            column: 4
        }
    );
    for _ in 0..3 {
        editor.edit(Key::Left);
    }
    let middle = view(&editor, "", 8, 3);
    assert_eq!(middle.text, end.text);
    assert_eq!((middle.row, middle.column), (1, 2));
    editor.edit(Key::Home);
    let home = view(&editor, "", 8, 3);
    assert_eq!((home.row, home.column), (0, 2));
    assert_eq!(editor.submit(), "甲乙丙丁戊");
}
#[test]
fn mouse_moves_to_grapheme_boundaries_across_wrapped_and_explicit_rows() {
    let mut editor = Editor::default();
    editor.insert("甲乙丙\nX🙂");
    let (screen, hits) = view_with_hits(&editor, "", 7, 5, true);
    assert_eq!(screen.text, "> 甲乙\n  丙\n  X🙂");
    assert_eq!(clicked_offset(&hits[0], 3), Some(0));
    assert_eq!(clicked_offset(&hits[0], 4), Some("甲".len()));
    assert_eq!(clicked_offset(&hits[1], 0), Some("甲乙".len()));
    assert_eq!(clicked_offset(&hits[2], 5), Some(editor.text.len()));
}
#[test]
fn printable_unicode_is_drawn_and_edited_by_grapheme() {
    let text = "“中文”—a\u{301}👩\u{200d}💻";
    let mut editor = Editor::default();
    editor.insert(text);
    let rendered = view(&editor, "", 100, 4);
    assert_eq!(rendered.text, format!("> {text}"));
    assert_eq!(rendered.column, 12);
    editor.edit(Key::Left);
    assert_eq!(view(&editor, "", 100, 4).column, 10);
    editor.edit(Key::Delete);
    assert_eq!(editor.text, "“中文”—a\u{301}");
    editor.edit(Key::Backspace);
    assert_eq!(editor.text, "“中文”—");
    editor.insert("a\u{301}👩\u{200d}💻");
    assert_eq!(editor.submit(), text);
}

#[test]
fn display_escapes_control_sequences_and_standalone_invisible_characters() {
    for (input, escaped) in [
        ("\u{1b}", "\\u{1b}"),
        ("\u{9b}", "\\u{9b}"),
        ("\u{202e}", "\\u{202e}"),
        ("\u{301}", "\\u{301}"),
        ("\u{200b}", "\\u{200b}"),
    ] {
        assert_eq!(glyph(input), (escaped.into(), escaped.len()));
    }
}

#[test]
fn inserting_a_base_character_in_front_of_a_mark_keeps_cursor_on_a_boundary() {
    let mut editor = Editor::default();
    editor.insert("\u{301}");
    editor.edit(Key::Home);
    editor.insert("a");
    assert_eq!(editor.cursor, "a\u{301}".len());
    editor.edit(Key::Backspace);
    assert!(editor.text.is_empty());
}
#[test]
fn repeated_chinese_delete_cycles_return_to_the_empty_prompt() {
    let mut editor = Editor::default();
    for _ in 0..100 {
        editor.insert("中文");
        assert_eq!(view(&editor, "", 80, 4).column, 6);
        editor.edit(Key::Backspace);
        assert_eq!(view(&editor, "", 80, 4).column, 4);
        editor.edit(Key::Backspace);
        assert_eq!(
            view(&editor, "", 80, 4),
            View {
                text: "> ".into(),
                row: 0,
                column: 2
            }
        );
    }
}
#[test]
fn child_output_coalesces_wakes_and_rearms_after_consumption() {
    let mut ui = decoder();
    let mut sink = ui.sink(false);
    for _ in 0..16 {
        sink.write_all(b"a").unwrap();
    }
    assert!(ui.next(Duration::ZERO).unwrap().is_none());
    assert!(ui.input.try_recv().is_err());
    sink.write_all(b"b").unwrap();
    assert!(matches!(ui.input.try_recv(), Ok(RawInput::Wake)));
}

#[test]
fn losing_focus_suspends_theme_queries_and_refocus_requests_a_fresh_color() {
    let mut ui = decoder();
    let (sender, input) = mpsc::sync_channel(1);
    ui.input = input;
    ui.theme_probed = true;
    sender.send(RawInput::Bytes(b"\x1b[O".to_vec())).unwrap();
    ui.next(Duration::ZERO).unwrap();
    assert!(ui.unfocused && ui.theme_probed);
    sender.send(RawInput::Bytes(b"\x1b[I".to_vec())).unwrap();
    ui.next(Duration::ZERO).unwrap();
    assert!(!ui.unfocused && !ui.theme_probed);
}

pub(crate) fn decoder() -> Ui {
    let (sender, output) = mpsc::sync_channel(128);
    let (wake, input) = mpsc::sync_channel(1);
    Ui {
        local_shell: None,
        search: None,
        media: None,
        #[cfg(unix)]
        publisher: Default::default(),
        mode: None,
        sender,
        output,
        input,
        wake: Wake::new(wake),
        pending: VecDeque::new(),
        deferred_keys: Vec::new(),
        closed: false,
        keys: Keys::default(),
        escape_confirm: None,
        editor: Editor::default(),
        notes: Default::default(),
        utf8: [Vec::new(), Vec::new()],
        markdown: false,
        emoji: true,
        panel: None,
        theme_probed: false,
        unfocused: false,
        markdown_fence: None,
        markdown_code: None,
        markdown_line: Vec::new(),
        markdown_table: Vec::new(),
        markdown_style: markdown::Style { color: false },
        tail: String::new(),
        drawn: View::default(),
        dock: None,
        history: None,
        inline_saved: None,
        inline_changes: None,
        inline_changes_hit: None,
        size: (80, 24),
        task_status: None,
        task_finished: false,
        timings: None,
        footer: None,
        picker: None,
        local_question: false,
        pending_question: false,
        session: None,
        goal_hit: None,
        back_to_bottom_row: None,
        footer_hits: Default::default(),
        menu_hits: None,
        terminal_progress: false,
        last_progress_tick: None,
        program_status: ProgramStatus::Idle,
        program_title: ProgramTitle::default(),
        alerts: Default::default(),
        images: Vec::new(),
        tools: ToolPanel::default(),
        turn_changes: Default::default(),
        saved_tools: None,
        live_tool_group: None,
        live_changes_group: None,
    }
}
#[test]
fn drag_does_not_open_tools_and_escape_only_clears_the_selection() {
    let mut ui = decoder();
    ui.size = editor_size();
    ui.history = Some(History::new(ui.size.0));
    ui.history.as_mut().unwrap().screen = vec!["hello".into()];
    ui.dock = Some(Dock {
        output_row: 1,
        frame_top: Some(2),
        frame: Default::default(),
    });
    ui.tools.tracking = true;
    ui.tools.hits.push((Some(ToolHit::Group), 20));
    ui.deferred_keys = ui.keys.feed(b"\x1b[<0;1;2M\x1b[<32;4;2M");
    ui.next(Duration::ZERO).unwrap();
    assert!(ui.tools.selection.is_some());
    assert!(!ui.tools.open);
    ui.deferred_keys.push(Key::Escape);
    assert!(ui.next(Duration::ZERO).unwrap().is_none());
    assert!(ui.tools.selection.is_none());
    assert!(!ui.escape_armed());
    // Drag outside the content so this test never changes the real clipboard.
    ui.deferred_keys = ui.keys.feed(b"\x1b[<0;1;2M\x1b[<32;4;2M\x1b[<0;4;2m");
    ui.next(Duration::ZERO).unwrap();
    assert!(ui.tools.selection.is_none());
    assert!(!ui.tools.open);
    ui.deferred_keys = ui.keys.feed(b"\x1b[<0;1;2M\x1b[<32;4;2M\x1b[O");
    ui.next(Duration::ZERO).unwrap();
    assert!(ui.tools.selection.is_none());
    assert!(ui.tools.press.is_none());
    ui.deferred_keys = ui.keys.feed(b"\x1b[<0;1;2M\x1b[<0;1;2m");
    ui.next(Duration::ZERO).unwrap();
    assert!(ui.tools.open);
    ui.tools.tracking = false;
}

#[test]
fn typing_keeps_clicks_enabled_and_disarms_escape_confirmation() {
    let mut ui = decoder();
    assert!(ui.tools.mouse_mode.enabled(true));
    ui.deferred_keys.push(Key::Escape);
    assert!(matches!(
        ui.next(Duration::ZERO).unwrap(),
        Some(Input::Escape)
    ));
    assert!(ui.tools.mouse_mode.enabled(true));
    assert!(!ui.confirm_escape());
    ui.deferred_keys.push(Key::Backspace);
    ui.next(Duration::ZERO).unwrap();
    assert!(ui.tools.mouse_mode.enabled(true));
    assert!(!ui.confirm_escape());
    ui.escape_confirm = Some(Instant::now() - Duration::from_secs(3));
    assert!(!ui.confirm_escape());
    assert!(ui.confirm_escape());
    assert!(!ui.escape_armed());
}

#[test]
fn completed_edit_opens_colored_diff_at_first_page() {
    use serde_json::json;
    let mut ui = decoder();
    ui.history = Some(History::new(100));
    let args = json!({"path":"a.rs","edits":[{"old":"old","new":"new"}]});
    ui.tool_events(
        [json!({"type":"tool","id":"a","name":"edit","arguments":args.to_string()})].into(),
    )
    .unwrap();
    let pending = ui.tools.rows(100, 14);
    let preview = format!("[{}]", crate::labels::WORK[2]);
    assert!(pending.iter().any(|r| r.text.contains(&preview)));
    assert!(
        pending
            .iter()
            .any(|r| r.text.contains("+ new") && r.color == "\x1b[32m")
    );
    ui.tool_events([
        json!({"type":"tool_result","id":"a","display":{"output":"ok","diff":{"path":"a.rs","rows":[
            {"kind":"remove","old":1,"text":"old"},
            {"kind":"add","new":1,"text":"new"}
        ]}}})
    ].into()).unwrap();
    let rows = ui.tools.rows(100, 14);
    assert!(!rows[0].text.contains("+1 -1"));
    assert!(!rows.iter().any(|r| r.text.contains(&preview)));
    assert!(
        rows.iter()
            .any(|r| r.text.contains("+ new") && r.color == "\x1b[32m")
    );
    assert!(
        rows.iter()
            .any(|r| r.text.contains("- old") && r.color == "\x1b[31m")
    );
}

#[test]
fn turn_changes_cross_input_and_eviction_without_leaking_command_output() {
    use serde_json::json;
    let mut ui = decoder();
    ui.history = Some(History::new(100));
    let call = |id| json!({"type":"tool","id":id,"name":"shell","arguments":"{}"});
    let result = |id, text| {
        json!({"type":"tool_result","id":id,"name":"shell","display":{"output":"private output","diff":{"files":[
            {"path":"a.rs","rows":[{"kind":"add","new":1,"text":text}]}
        ]}}})
    };
    ui.tool_events([call(1)].into()).unwrap();
    ui.mark_tool_input("interrupt", false).unwrap();
    ui.tool_events([result(1, "first")].into()).unwrap();
    for id in 2..53 {
        ui.tool_events(
            [
                call(id),
                json!({"type":"tool_result","id":id,"display":{"output":"ok"}}),
            ]
            .into(),
        )
        .unwrap();
    }
    ui.tool_events([call(53), result(53, "second")].into())
        .unwrap();
    ui.finish_tool_turn().unwrap();
    let group = usize::MAX - 1;
    assert!(ui.open_saved_tools(group).unwrap());
    let rows = ui.saved_tools.as_ref().unwrap().1.rows(100, 18);
    assert!(rows[0].text.contains("a.rs +2 -0"));
    assert!(
        rows[0]
            .text
            .trim_start()
            .starts_with(&format!("▾ {}", crate::labels::WORK[1]))
    );
    assert!(
        rows[1]
            .text
            .contains(&format!("▾ [{}] a.rs", crate::labels::WORK[1]))
    );
    assert!(rows.iter().any(|r| r.text.contains("+ first")));
    assert!(rows.iter().any(|r| r.text.contains("+ second")));
    assert!(!rows.iter().any(|r| r.text.contains("private output")));
    ui.begin_tool_turn().unwrap();
    assert!(ui.turn_changes.snapshot().is_none());
}

#[test]
fn shell_files_remain_open_and_clickable_after_success() {
    use serde_json::json;
    let mut ui = decoder();
    ui.history = Some(History::new(100));
    ui.tool_events([
        json!({"type":"tool","id":"a","name":"shell","arguments":"{}"}),
        json!({"type":"tool_result","id":"a","name":"shell","display":{"output":"ok","diff":{"files":[
            {"path":"a.rs","status":"M","rows":[{"kind":"remove","old":1,"text":"first"}]},
            {"path":"b.rs","status":"A","rows":[{"kind":"add","new":1,"text":"second"}]}
        ]}}})
    ].into()).unwrap();
    assert!(ui.tools.open);
    ui.tools.hit(ToolHit::Item(1), 0);
    ui.tool_events([json!({"type":"tool","id":"b","name":"read"})].into())
        .unwrap();
    let mixed = ui.tools.rows(100, 18);
    assert_eq!(mixed.len(), 3);
    assert!(mixed[1].text.trim_start().starts_with("▸ #1 shell"));
    assert!(mixed[2].text.trim_start().starts_with("▸ #2 read"));
    assert!(!mixed[0].text.contains("+1 -1"));
    assert!(ui.open_saved_tools(usize::MAX - 1).unwrap());
    let panel = &mut ui.saved_tools.as_mut().unwrap().1;
    let files = panel.rows(100, 18);
    assert_eq!(files.len(), 3);
    assert!(
        files[0]
            .text
            .contains(&format!("2 {} +1 -1", crate::labels::WORK[3]))
    );
    panel.hit(files[2].hit.unwrap(), 0);
    let rows = panel.rows(100, 18);
    assert_eq!(
        rows[1].text.trim_start(),
        format!("▾ [{}] b.rs", crate::labels::WORK[1])
    );
    assert!(rows.iter().any(|r| r.text.contains("+ second")));
    assert!(!rows.iter().any(|r| r.text.contains("- first")));
}

#[test]
fn open_changes_follow_the_same_file_when_other_calls_settle_out_of_order() {
    use serde_json::json;
    let mut ui = decoder();
    ui.history = Some(History::new(100));
    let call = |id| json!({"type":"tool","id":id,"name":"edit"});
    let result = |id, path| json!({"type":"tool_result","id":id,"display":{"diff":{"path":path,"rows":[{"kind":"add","new":1,"text":path}]}}});
    ui.tool_events([call(1), call(2), result(2, "z.rs")].into())
        .unwrap();
    let group = ui.live_changes_group.unwrap();
    assert!(ui.open_saved_tools(group).unwrap());
    ui.tool_events([result(1, "a.rs")].into()).unwrap();
    assert_eq!(ui.live_changes_group, Some(group));
    let panel = &mut ui.saved_tools.as_mut().unwrap().1;
    let rows = panel.rows(100, 18);
    assert!(rows.iter().any(|r| r.text.contains("+ z.rs")));
    assert!(!rows.iter().any(|r| r.text.contains("+ a.rs")));
    panel.hit(rows[1].hit.unwrap(), 0);
    assert_eq!(panel.rows(100, 18).len(), 3);
    ui.finish_tool_turn().unwrap();
    ui.begin_tool_turn().unwrap();
    assert!(ui.open_saved_tools(group).unwrap());
    assert_eq!(ui.saved_tools.as_ref().unwrap().1.rows(100, 18).len(), 3);
    assert!(ui.open_saved_tools(usize::MAX).unwrap());
    let calls = ui.saved_tools.as_ref().unwrap().1.rows(100, 18);
    assert_eq!(calls.len(), 3);
    assert!(calls[1].text.contains("#1 edit"));
    assert!(calls[2].text.contains("#2 edit"));
}

#[test]
fn failed_turn_keeps_paginated_changes_without_success_banner() {
    let mut ui = decoder();
    ui.history = Some(History::new(100));
    for i in 1..=24 {
        ui.turn_changes.record(i,&serde_json::json!({"path":format!("{i:02}.rs"),"rows":[{"kind":"add","new":1,"text":"content"}]}));
    }
    ui.finish_tool_changes().unwrap();
    assert!(!ui.task_finished);
    ui.open_saved_tools(usize::MAX).unwrap();
    let panel = &mut ui.saved_tools.as_mut().unwrap().1;
    let rows = panel.rows(100, 10);
    assert!(
        rows[0]
            .text
            .contains(&format!("24 {}", crate::labels::WORK[3]))
    );
    let first = rows
        .iter()
        .find(|r| {
            r.text
                .contains(&format!("▸ [{}] 05.rs", crate::labels::WORK[1]))
        })
        .unwrap();
    panel.hit(first.hit.unwrap(), 0);
    assert!(
        panel
            .rows(100, 10)
            .iter()
            .any(|r| r.text.contains("+ content"))
    );
}

#[test]
fn inline_changes_survive_failure_and_clear_when_a_new_turn_begins() {
    let mut ui = decoder();
    for i in 1..=24 {
        ui.turn_changes.record(i,&serde_json::json!({"path":format!("{i:02}.rs"),"rows":[{"kind":"add","new":1,"text":"content"}]}));
    }
    ui.finish_tool_changes().unwrap();
    assert!(!ui.task_finished);
    ui.toggle_inline_changes().unwrap();
    let panel = &mut ui.saved_tools.as_mut().unwrap().1;
    assert_eq!(panel.log.file_entries_since(0).len(), 24);
    assert!(panel.rows(90, 10).iter().any(|r| r.text.contains("01.rs")));
    ui.toggle_inline_changes().unwrap();
    assert!(ui.saved_tools.is_none());
    ui.begin_tool_turn().unwrap();
    assert!(ui.inline_changes.is_none());
}

#[test]
fn shell_disclosure_respects_manual_close_and_keeps_progress() {
    use serde_json::json;
    let mut ui = decoder();
    let mut history = History::new(100);
    history.assistant_output = true;
    history.push("Checking status".into());
    history.assistant_output = false;
    ui.history = Some(history);
    let shell =
        |id| json!({"type":"tool","id":id,"name":"shell","arguments":r#"{"command":"ls"}"#});
    ui.tool_events([shell(1)].into()).unwrap();
    assert!(ui.tools.open);
    assert!(
        ui.tools
            .log
            .details(1, false)
            .unwrap()
            .contains("Checking status")
    );
    ui.tool_events([json!({"type":"tool_result","id":1,"text":"ok"})].into())
        .unwrap();
    assert!(!ui.tools.open);
    ui.tool_events([shell(2)].into()).unwrap();
    assert!(ui.tools.open);
    ui.tools.hit(ToolHit::Group, 0);
    ui.tool_events(
        [json!({"type":"tool_result","id":2,"text":"ERROR: failed","failed":true})].into(),
    )
    .unwrap();
    assert!(!ui.tools.open);
    assert_eq!(ui.tools.log.latest_failed(), Some(2));
}

#[test]
fn input_splits_tools_without_moving_late_results_or_resetting_steps() {
    use serde_json::json;
    let mut ui = decoder();
    ui.history = Some(History::new(100));
    ui.tool_events(
        [
            json!({"type":"step","step":7}),
            json!({"type":"tool","id":"a","name":"read"}),
        ]
        .into(),
    )
    .unwrap();
    let first = ui.live_tool_group.unwrap();
    ui.history.as_mut().unwrap().push("> second".into());
    ui.mark_tool_input("second\nline\x1b", false).unwrap();
    assert!(ui.live_tool_group.is_none());
    ui.open_saved_tools(first).unwrap();
    ui.tool_events(
        [
            json!({"type":"tool","id":"b","name":"read"}),
            json!({"type":"tool_result","id":"a","text":"late result"}),
        ]
        .into(),
    )
    .unwrap();
    let second = ui.live_tool_group.unwrap();
    assert_ne!(first, second);
    let panel = &ui.saved_tools.as_ref().unwrap().1;
    let rows = panel.rows(100, 4);
    assert!(rows[1].text.contains("#1 "));
    assert!(rows[2].text.contains("second line"));
    assert!(!rows[2].text.contains('\x1b'));
    assert!(panel.log.details(1, false).unwrap().contains("late result"));
    let mut items = ui.tools.log.list_since(ui.tools.previous_turn);
    assert_eq!(items.len(), 1);
    let (id, step, _) = items.next().unwrap();
    assert_eq!((id, step), (2, 7));
    drop(items);
    ui.tool_events(
        [
            json!({"type":"step","step":8}),
            json!({"type":"tool","id":"c","name":"read"}),
        ]
        .into(),
    )
    .unwrap();
    assert_eq!(ui.live_tool_group, Some(second));
    assert_eq!(ui.tools.previous_turn, 1);
    assert!(
        ui.tools
            .group_label(false)
            .unwrap()
            .contains(&crate::console_tools::group_title(2, false))
    );
    let steps: Vec<_> = ui
        .tools
        .log
        .list_since(1)
        .map(|(_, step, _)| step)
        .collect();
    assert_eq!(steps, [8, 7]);
    ui.mark_tool_input("next", true).unwrap();
    ui.interrupt_tools();
    let log = ui
        .history
        .as_ref()
        .unwrap()
        .group_log(second)
        .unwrap()
        .unwrap();
    assert_eq!(
        log.input_note.as_ref().unwrap().0,
        crate::labels::UI.queued_input
    );
    assert!(
        log.details(3, false)
            .unwrap()
            .contains(&crate::labels::OUTCOME[8])
    );
}

#[test]
fn tool_group_counts_evicted_calls_but_pages_only_retained_rows() {
    let mut panel = ToolPanel {
        open: true,
        previous_turn: 10,
        ..ToolPanel::default()
    };
    for n in 1..=70 {
        panel
            .log
            .apply(serde_json::json!({"type":"tool","id":n,"name":"read","step":n}));
    }
    let rows = panel.rows(80, 5);
    let title = crate::console_tools::group_title(60, false);
    let last = crate::labels::GROUP[4].replace("{count}", "48");
    assert!(rows[0].text.contains(&format!("{title} ({last})")));
    assert!(rows[1].text.contains("#23 "));
    panel.selected = Some(70);
    assert!(
        panel.rows(80, 5)[1]
            .text
            .contains(&format!("{} 70 · #70 ", crate::labels::UI.timing.step))
    );
    let archived = ToolPanel {
        archived: true,
        log: panel.log.snapshot_since(65),
        ..ToolPanel::default()
    };
    assert!(
        archived.rows(80, 5)[0]
            .text
            .contains(&crate::console_tools::group_title(5, true))
    );
}

#[test]
fn expanded_tool_calls_follow_execution_order() {
    let mut panel = ToolPanel {
        open: true,
        ..ToolPanel::default()
    };
    for n in 1..=3 {
        panel.log.apply(
            serde_json::json!({"type":"tool","id":n,"name":"shell","subject":format!("step {n}")}),
        );
    }
    let rows = panel.rows(80, 4);
    assert!(rows[0].text.contains("#3"));
    assert!(rows[1].text.contains("#1"));
    assert!(rows[2].text.contains("#2"));
    panel.hit(ToolHit::Group, 1);
    panel.hit(ToolHit::Group, 1);
    assert!(panel.rows(80, 4)[1].text.contains("#3"));
    panel.scroll(1, 2, -1);
    assert!(panel.rows(80, 4)[1].text.contains("#1"));
}
#[test]
fn tools_open_directly_and_details_keep_the_dispatch_step() {
    let mut panel = ToolPanel {
        open: true,
        ..ToolPanel::default()
    };
    for (number, step) in [(1, 1), (2, 1), (3, 3)] {
        panel
            .log
            .apply(serde_json::json!({"type":"tool","id":number,"step":step,"name":"shell"}));
    }
    let rows = panel.rows(80, 10);
    assert!(rows[1].text.contains("#1"));
    assert!(rows[2].text.contains("#2"));
    assert!(rows[3].text.contains("#3"));
    let step = &crate::labels::UI.timing.step;
    assert!(rows.iter().all(|row| !row.text.contains(step)));
    panel.hit(ToolHit::Item(3), 8);
    let rows = panel.rows(80, 10);
    assert!(rows[1].text.contains(&format!("{step} 3 · #3")));
}
#[test]
fn terminal_mouse_and_cursor_reports_are_not_editor_text() {
    let mut keys = Keys::default();
    assert!(keys.feed(b"\x1b[<0;8;").is_empty());
    assert_eq!(
        keys.feed(b"12m"),
        [Key::Mouse {
            column: 8,
            row: 12,
            action: PointerAction::Click
        }]
    );
    assert_eq!(keys.feed(b"\x1b[14;3R"), [Key::CursorRow(14)]);
    assert_eq!(
        keys.feed(b"\x1b[<0;8;12M"),
        [Key::Mouse {
            column: 8,
            row: 12,
            action: PointerAction::Press
        }]
    );
    assert_eq!(
        keys.feed(b"\x1b[<32;9;12M\x1b[<0;9;12m"),
        [
            Key::Mouse {
                column: 9,
                row: 12,
                action: PointerAction::Drag
            },
            Key::Mouse {
                column: 9,
                row: 12,
                action: PointerAction::Click
            }
        ]
    );
    assert_eq!(
        keys.feed(b"\x1b[<64;8;12M\x1b[<65;8;12M"),
        [
            Key::Mouse {
                column: 8,
                row: 12,
                action: PointerAction::Scroll(-1)
            },
            Key::Mouse {
                column: 8,
                row: 12,
                action: PointerAction::Scroll(1)
            },
        ]
    );
}
#[test]
fn pending_wheel_does_not_consume_a_click_on_the_same_draw() {
    let mut pointer = ToolPointer {
        action: PointerAction::Scroll(1),
        column: 4,
        row: 5,
        requested: Instant::now(),
        size: (80, 30),
        caret_offset: 4,
        hits: vec![],
        draw_generation: 9,
    };
    pointer.merge(8, PointerAction::Click, 10, 7);
    assert_eq!(pointer.action, PointerAction::Scroll(1));
    pointer.merge(9, PointerAction::Click, 10, 7);
    assert_eq!(
        (pointer.action, pointer.column, pointer.row),
        (PointerAction::Click, 10, 7)
    );
}
#[test]
fn background_utf8_is_decoded_per_stream_and_terminal_controls_are_inert() {
    let mut ui = decoder();
    ui.decode(0, &[0xe4], false).unwrap();
    ui.decode(1, b"err", false).unwrap();
    ui.decode(0, &[0xbd, 0xa0], false).unwrap();
    assert_eq!(ui.tail, "err你");
    ui.decode(1, b"\x1b[2J", false).unwrap();
    assert!(ui.tail.ends_with("\\u{1b}[2J"));
    assert!(!ui.tail.contains('\x1b'));
    ui.decode(0, &[0xe4], false).unwrap();
    ui.decode(0, &[], true).unwrap();
    assert!(ui.tail.ends_with('\u{fffd}'));
}
#[test]
fn resize_reflow_accounts_for_wide_character_wrap_gaps() {
    assert_eq!(reflow_rows("abc你好", 7, 4), 1);
    assert_eq!(reflow_rows("> 你好", 6, 80), 0);
    assert_eq!(
        reflow_cursor_row(
            &View {
                text: "> 甲乙丙\n丁戊己".into(),
                row: 1,
                column: 4
            },
            5
        ),
        2
    );
}
#[test]
fn history_query_accepts_enter_after_multibyte_text() {
    let mut keys = Keys::default();
    let mut editor = Editor::default();
    let mut submitted = None;
    for key in keys.feed("/history 打包\r".as_bytes()) {
        if editor.completion_key(&key) {
            continue;
        }
        match key {
            Key::Text(text) => assert!(editor.insert(&text)),
            Key::Enter => submitted = Some(editor.submit()),
            key => panic!("unexpected key: {key:?}"),
        }
    }
    assert_eq!(submitted.as_deref(), Some("/history 打包"));
    editor.edit(Key::Previous);
    assert!(editor.text.is_empty());
}
#[test]
fn title_spins_only_during_active_work_and_throttles_frames() {
    let mut title = ProgramTitle::default();
    let now = Instant::now();
    let next = now + TITLE_SPINNER_INTERVAL;
    assert_eq!(title.update(ProgramStatus::Idle, false, now), Some("i"));
    assert_eq!(
        title.update(ProgramStatus::Working, true, now),
        Some(WORKING_TITLES[0])
    );
    assert_eq!(title.update(ProgramStatus::Working, true, now), None);
    assert_eq!(
        title.update(ProgramStatus::Working, true, next),
        Some(WORKING_TITLES[1])
    );
    assert_eq!(
        title.update(ProgramStatus::Working, false, next),
        Some(WORKING_TITLES[0])
    );
    assert_eq!(
        title.update(
            ProgramStatus::Working,
            false,
            next + Duration::from_secs(60)
        ),
        None
    );
    assert_eq!(
        title.update(ProgramStatus::Approval, true, next),
        Some("! i")
    );
    assert_eq!(title.update(ProgramStatus::Done, true, next), Some("✓ i"));
    assert_eq!(title.update(ProgramStatus::Failed, true, next), Some("✕ i"));
    assert_eq!(title.update(ProgramStatus::Idle, true, next), Some("i"));
}

#[test]
fn title_pulses_while_waiting_and_clears_on_state_change() {
    let mut title = ProgramTitle::default();
    let now = Instant::now();
    let next = now + TITLE_ATTENTION_INTERVAL;
    assert_eq!(
        title.update(ProgramStatus::Working, true, now),
        Some(WORKING_TITLES[0])
    );
    assert_eq!(title.update(ProgramStatus::Choice, true, now), Some("! i"));
    assert_eq!(
        title.update(ProgramStatus::Choice, true, next - Duration::from_millis(1)),
        None
    );
    assert_eq!(title.update(ProgramStatus::Choice, true, next), Some(". i"));
    assert_eq!(
        title.update(ProgramStatus::Approval, true, next),
        Some("! i")
    );
    assert_eq!(
        title.update(
            ProgramStatus::Approval,
            true,
            next + TITLE_ATTENTION_INTERVAL
        ),
        Some(". i")
    );
    assert_eq!(title.update(ProgramStatus::Idle, true, next), Some("i"));
    let mut stat = ProgramTitle {
        static_only: true,
        ..ProgramTitle::default()
    };
    assert_eq!(stat.update(ProgramStatus::Choice, true, now), Some("! i"));
    assert_eq!(stat.update(ProgramStatus::Choice, true, next), None);
}

#[test]
fn notebook_input_does_not_dispatch_or_steer_even_with_coalesced_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ui = decoder();
    ui.set_notes_roots(tmp.path(), tmp.path());
    let (sender, input) = mpsc::sync_channel(1);
    ui.input = input;
    let send = |ui: &mut Ui, bytes: &[u8]| {
        sender.send(RawInput::Bytes(bytes.to_vec())).unwrap();
        ui.next(Duration::ZERO).unwrap()
    };
    assert!(send(&mut ui, b"\x10/goal append idea\r").is_none());
    assert!(ui.notes.open && ui.editor.text.is_empty());
    for key in [7, 16, 20, 22] {
        assert!(send(&mut ui, &[key]).is_none());
    }
    assert!(send(&mut ui, b"\t\r").is_none());
    assert_eq!(ui.editor.text, "/goal append idea");
    assert!(send(&mut ui, b"\x10\x10").is_none());
    assert!(matches!(send(&mut ui, &[16]), Some(Input::Improve)));
    assert!(matches!(send(&mut ui,b"\r"),Some(Input::Line(s)) if s=="/goal append idea"));
}
