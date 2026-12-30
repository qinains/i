use super::*;
use anyhow::Result;
use serde_json::json;
use std::{fs, io::BufRead, net::TcpListener, os::unix::fs::PermissionsExt};

fn local(ui: &mut Ui, line: &str) -> Result<()> {
    ui.apply_draft(line)?;
    ui.deferred_keys.push(Key::Enter);
    assert!(
        ui.next(Duration::ZERO)?.is_none(),
        "command escaped to the model: {line}"
    );
    assert!(ui.pending.is_empty());
    Ok(())
}

fn drain(ui: &mut Ui) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(4);
    while ui.media.is_some() || ui.local_shell.is_some() || ui.search.is_some() {
        assert!(Instant::now() < deadline, "local worker did not settle");
        assert!(ui.next(Duration::from_millis(10))?.is_none());
    }
    assert!(ui.pending.is_empty());
    Ok(())
}

fn menu(ui: &Ui) -> String {
    ui.picker
        .as_ref()
        .unwrap()
        .options
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn local_shell_stays_local_and_never_runs_an_approval_answer() -> Result<()> {
    isolated_screen(|ui| {
        local(ui, "!")?;
        assert!(menu(ui).contains("one line"));
        ui.close_picker()?;
        local(ui, "!echo one\necho two")?;
        assert!(menu(ui).contains("one line"));
        ui.close_picker()?;
        local(ui, "!printf never")?;
        assert!(menu(ui).contains("Workspace unavailable"));
        ui.close_picker()?;
        let root = std::env::current_dir()?;
        ui.set_workspace(&root, &root);
        ui.editor.approval_pending = true;
        local(ui, "!printf bad > unexpected")?;
        assert!(ui.local_shell.is_none());
        assert!(!root.join("unexpected").exists());
        ui.editor.approval_pending = false;
        local(
            ui,
            "!printf local > local-only; printf first; printf second >&2; exit 7",
        )?;
        drain(ui)?;
        assert_eq!(fs::read_to_string("local-only")?, "local");
        assert!(menu(ui).contains("firstsecond"));
        ui.close_picker()?;
        local(ui, "!true")?;
        drain(ui)?;
        assert!(menu(ui).contains("[no output]"));
        ui.close_picker()?;
        local(ui, "!exec /bin/sleep 10")?;
        assert!(ui.local_shell.is_some());
        ui.editor.replace_draft("!printf bad > unexpected");
        ui.run_local()?;
        assert!(menu(ui).contains("Already running"));
        ui.close_picker()?;
        assert!(ui.local_shell.is_none());
        assert!(!root.join("unexpected").exists());
        Ok(())
    })
}

#[test]
fn media_capture_is_a_reviewable_draft_and_never_replaces_input_or_approval() -> Result<()> {
    isolated_screen(|ui| {
        let root = std::env::current_dir()?;
        // isolated_screen gives the child a one-directory PATH. Never call a real camera.
        assert_eq!(std::env::var_os("PATH").unwrap(), root.as_os_str());
        let fake = root.join("ffmpeg");
        fs::write("clip one", "fixture")?;
        local(ui, "/video clip one")?;
        assert!(ui.media.is_none());
        ui.set_workspace(&root, &root);
        for invalid in [
            "/video",
            "/camera",
            "/video .",
            "/video missing",
            "/video --start -1 clip one",
            "/video --start 3",
            "/video clip\none",
            "/video clip one",
        ] {
            local(ui, invalid)?;
            assert!(ui.media.is_none());
            assert_eq!(ui.draft_text(), invalid);
        }
        fs::write(
            &fake,
            r#"#!/bin/sh
set -eu
printf '%s\n' "$@" > "$PATH/arguments"
case "$*" in
    *"-ss 1 "*) exit 9 ;;
    *"-ss 2 "*) exit 0 ;;
    *"-ss 3 "*) printf invalid > frame-1.png; exit 0 ;;
    *"-ss 4 "*) exec /bin/sleep 10 ;;
esac
printf '\211PNG\r\n\032\nfirst' > frame-1.png
printf '\211PNG\r\n\032\nsecond' > frame-2.png
"#,
        )?;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o700))?;
        ui.editor.approval_pending = true;
        local(ui, "/video clip one")?;
        assert!(ui.media.is_none() && !root.join("arguments").exists());
        ui.editor.approval_pending = false;
        for offset in 1..=3 {
            local(ui, &format!("/video --start {offset} 'clip one'"))?;
            drain(ui)?;
            assert!(ui.images.is_empty() && ui.draft_text().is_empty());
        }
        local(ui, "/video --start 4 clip one")?;
        assert!(ui.media.is_some());
        ui.start_media()?;
        ui.deferred_keys.push(Key::Escape);
        assert!(ui.next(Duration::ZERO)?.is_none());
        assert!(ui.media.is_none());
        local(ui, "/video clip one")?;
        ui.editor.replace_draft("new instruction");
        drain(ui)?;
        assert_eq!(ui.draft_text(), "new instruction");
        assert!(ui.images.is_empty());
        local(ui, "/video clip one")?;
        ui.editor.approval_pending = true;
        drain(ui)?;
        ui.editor.approval_pending = false;
        assert!(ui.images.is_empty());
        local(ui, "/video --start 7 \"clip one\"")?;
        drain(ui)?;
        let args = fs::read_to_string("arguments")?;
        assert!(args.contains("-protocol_whitelist\nfile\n"));
        assert!(args.contains("-ss\n7\n-i\n") && args.contains("-an\n"));
        assert!(ui.draft_text().starts_with("Video samples from 7s"));
        assert_eq!(ui.images.len(), 2);
        ui.start_media()?;
        assert!(ui.media.is_none());
        ui.deferred_keys.push(Key::Enter);
        let Some(Input::Attachments {
            line,
            images,
            markers,
        }) = ui.next(Duration::ZERO)?
        else {
            anyhow::bail!("missing explicit image submission")
        };
        assert_eq!(markers.len(), 2);
        assert!(images[0].ends_with(b"first") && images[1].ends_with(b"second"));
        assert!(!line.contains("clip one"));
        assert!(ui.images.is_empty());
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            local(ui, "/camera capture")?;
            drain(ui)?;
            assert!(ui.draft_text().starts_with("Camera snapshot"));
            assert!(fs::read_to_string("arguments")?.contains("-frames:v\n1\n"));
            ui.deferred_keys.push(Key::Cancel);
            assert!(ui.next(Duration::ZERO)?.is_none());
            assert!(ui.images.is_empty() && ui.draft_text().is_empty());
        }
        Ok(())
    })
}

#[test]
fn local_search_respects_prompt_gates_and_late_results_never_replace_a_picker() -> Result<()> {
    isolated_screen(|ui| {
        let config = i_services::paths::AppPaths::desktop()?.config_dir;
        fs::create_dir_all(&config)?;
        let server = TcpListener::bind(("127.0.0.1", 0))?;
        let endpoint = format!("http://{}/fixture", server.local_addr()?);
        fs::write(
            config.join("web.json"),
            json!({"allow_private_network":true,"endpoint":endpoint}).to_string(),
        )?;
        for invalid in ["/search", "/search github", "/search configured one\ntwo"] {
            local(ui, invalid)?;
            assert!(menu(ui).contains("/proxy search"));
            ui.close_picker()?;
        }
        ui.editor.approval_pending = true;
        local(ui, "/search configured do-not-send")?;
        assert!(ui.search.is_none());
        ui.editor.approval_pending = false;
        for (query, body) in [
            (
                "saved rows",
                json!({"results":[{"url":"file:///fixture"},{"url":"https://example.invalid/a","title":"Local hit","content":"a sample"}]}),
            ),
            ("empty", json!({"results":[]})),
            ("failed", json!({"unexpected":true})),
            (
                "late",
                json!({"results":[{"url":"https://example.invalid/late"}]}),
            ),
        ] {
            local(ui, &format!("/search configured {query}"))?;
            assert!(matches!(ui.picker_kind(), Some(PickerKind::Search)));
            ui.search_public()?;
            let (mut socket, _) = server.accept()?;
            let mut reader = io::BufReader::new(socket.try_clone()?);
            let mut request = String::new();
            reader.read_line(&mut request)?;
            assert!(
                request.starts_with(&format!(
                    "GET /fixture?count=5&q={} ",
                    query.replace(' ', "+")
                )),
                "{request}"
            );
            for header in reader.lines() {
                if header?.is_empty() {
                    break;
                }
            }
            if query == "late" {
                ui.close_picker()?;
                ui.inspect("Inspector", "still visible")?;
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.to_string().len()
            )?;
            drop(socket);
            drain(ui)?;
            let shown = menu(ui);
            match query {
                "saved rows" => {
                    assert!(shown.contains("Local hit") && shown.contains("a sample"));
                    assert_eq!(ui.picker.as_ref().unwrap().options.len(), 1);
                }
                "empty" => {
                    assert!(shown.contains("No results"));
                    ui.deferred_keys.push(Key::Enter);
                    assert!(ui.next(Duration::ZERO)?.is_none());
                }
                "failed" => assert!(shown.contains("Search failed")),
                _ => assert!(shown.contains("still visible")),
            }
            ui.close_picker()?;
        }
        assert!(ui.pending.is_empty() && ui.draft_text().is_empty());
        Ok(())
    })
}
