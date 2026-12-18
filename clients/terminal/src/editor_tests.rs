use super::*;
use crate::console_editor::LIMIT;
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
    ui.editor.paste("甲\n乙");
    let end = ui.editor.cursor;
    ui.editor.insert("中文");
    let (sender, input) = mpsc::sync_channel(1);
    ui.input = input;
    for (keys, expected) in [
        ("\x1b[D\x1b[D", end),
        ("\x1b[D", "[Image #1]".len()),
        ("\x1b[D", 0),
        ("\x1b[C\x1b[C", end),
        ("\x1b[D\r", "[Image #1]甲\n乙".len()),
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
    assert_eq!(ui.editor.text, "[Image #1]甲\n乙中文");
    sender.send(RawInput::Bytes(b"\r".to_vec())).unwrap();
    assert!(
        matches!(ui.next(Duration::ZERO).unwrap(),Some(Input::Attachments{line,images,..}) if line=="甲\n乙中文" && images.len()==1)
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
    editor.paste("literal\n[Image #1]");
    let images = vec![("[Image #1]".to_string(), vec![])];
    editor.place_cursor(editor.cursor - 2, &images);
    assert_eq!(editor.cursor, "[说明]".len());
    assert!(editor.expand_paste(&images).is_err());
    assert_eq!(editor.submit(), "[说明]literal\n[Image #1]");
}

#[test]
fn long_paste_is_a_compact_token_and_submits_full_text_with_caption() {
    let mut editor = Editor::default();
    let pasted = "中文\n".repeat(500);
    assert!(editor.paste(&pasted));
    assert!(editor.text.contains(&crate::labels::UI.paste));
    assert!(editor.text.len() < 100);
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
        format!("0123456789\n{}\nabcdefghij", "中间内容".repeat(60)),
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
fn short_multiline_paste_folds_without_losing_lines() {
    let mut editor = Editor::default();
    editor.paste("one\ntwo");
    assert!(editor.text.contains(&crate::labels::UI.paste));
    assert_eq!(editor.submit(), "one\ntwo");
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
        "/rewind",
        "/rewind some-id",
    ] {
        assert!(super::transient_command(line), "{line}");
    }
    for line in [
        "/context undo",
        "/approval ask",
        "/goal resume",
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
    assert!(ui.editor.text.contains(&crate::labels::UI.paste));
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
        size: (80, 24),
        task_status: None,
        task_finished: false,
        timings: None,
        footer: None,
        picker: None,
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
        saved_tools: None,
        live_tool_group: None,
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
            .contains("2 tool calls")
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
    assert!(log.details(3, false).unwrap().contains("Interrupted"));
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
    assert!(rows[0].text.contains("60 tool calls (last 48)"));
    assert!(rows[1].text.contains("#23 "));
    panel.selected = Some(70);
    assert!(panel.rows(80, 5)[1].text.contains("Step 70 · #70 "));
    let archived = ToolPanel {
        archived: true,
        log: panel.log.snapshot_since(65),
        ..ToolPanel::default()
    };
    assert!(archived.rows(80, 5)[0].text.contains("5 saved tool calls"));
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
    assert!(rows.iter().all(|row| !row.text.contains("Step")));
    panel.hit(ToolHit::Item(3), 8);
    let rows = panel.rows(80, 10);
    assert!(rows[1].text.contains("Step 3 · #3"));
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
