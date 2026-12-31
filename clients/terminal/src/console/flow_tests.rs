use super::*;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use std::fs::File;
use std::os::unix::fs::PermissionsExt;

struct Fixture(std::process::Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn mock_runner(script: &str) -> Result<String> {
    let path = env::current_dir()?.join("runner");
    fs::write(&path, script)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    Ok(format!("--bin={}", path.display()))
}

// The console owns stdin, signal handlers and terminal modes. Exercise it in a
// fresh process without redirecting the test runner or changing its environment.
pub(crate) fn isolated(
    script: Option<&str>,
    run: impl FnOnce() -> Result<()>,
    check: impl FnOnce(&str),
) -> Result<()> {
    exercise(script, &[], run, check)
}

fn exercise(
    script: Option<&str>,
    steps: &[(&str, &str)],
    run: impl FnOnce() -> Result<()>,
    check: impl FnOnce(&str),
) -> Result<()> {
    exercise_with_host(script, steps, false, run, check)
}

fn exercise_with_host(
    script: Option<&str>,
    mut steps: &[(&str, &str)],
    bundled_copy: bool,
    run: impl FnOnce() -> Result<()>,
    check: impl FnOnce(&str),
) -> Result<()> {
    if let Some(root) = env::var_os("I_TEST_CONSOLE_ROOT") {
        let root = PathBuf::from(root);
        assert_eq!(env::current_dir()?, root);
        assert_eq!(env::var_os("HOME").unwrap(), root.as_os_str());
        assert_eq!(env::var_os("PATH").unwrap(), root.as_os_str());
        run()?;
        File::create_new("completed")?;
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let mut exe = env::current_exe()?;
    if bundled_copy {
        let copy = root.join("i");
        fs::copy(exe, &copy)?;
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o700))?;
        exe = copy;
    }
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .current_dir(&root)
        .env("PATH", env::join_paths([&root])?)
        .env("I_TEST_CONSOLE_ROOT", &root)
        .env("HOME", &root)
        .env("TMPDIR", &root)
        .env("I_LANG", "en")
        .env("I_OFFLINE_RATES", "1")
        .env("I_FIXED_COMPOSER", "1")
        .env("I_NO_TITLE_ANIMATION", "1")
        .env("NO_COLOR", "1")
        .env("TERM", "xterm")
        .args(["--exact", "--nocapture", thread::current().name().unwrap()]);
    if let Some(profile) = env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    let mut terminal = None;
    let log = root.join("output");
    if let Some(script) = script {
        let input = root.join("input");
        fs::write(&input, script)?;
        let out = File::create_new(&log)?;
        cmd.stdin(File::open(input)?)
            .stdout(out.try_clone()?)
            .stderr(out);
    } else {
        let size = nix::pty::Winsize {
            ws_row: 32,
            ws_col: 110,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = nix::pty::openpty(Some(&size), None)?;
        fcntl(&pty.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        let slave = File::from(pty.slave);
        cmd.stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave);
        terminal = Some(File::from(pty.master));
    }
    let mut child = Fixture(cmd.spawn()?);
    drop(cmd);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut output = Vec::new();
    let mut cursor = 0;
    let status = loop {
        let status = child.0.try_wait()?;
        if let Some(master) = &mut terminal {
            // Nonblocking drain: no data yet (WouldBlock), or last slave closed (EIO).
            if let Err(e) = master.take(65_536).read_to_end(&mut output)
                && e.kind() != io::ErrorKind::WouldBlock
                && e.raw_os_error() != Some(nix::libc::EIO)
            {
                return Err(e.into());
            }
            if let Some((&(marker, keys), rest)) = steps.split_first()
                && String::from_utf8_lossy(&output[cursor..]).contains(marker)
            {
                master.write_all(keys.as_bytes())?;
                cursor = output.len();
                steps = rest;
            }
        }
        if let Some(status) = status {
            break status;
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "console timed out at {:?}: {:?}",
                steps.first(),
                String::from_utf8_lossy(&output[output.len().saturating_sub(1400)..])
            );
        }
        thread::sleep(Duration::from_millis(5));
    };
    if script.is_some() {
        output = fs::read(log)?;
    }
    let text = String::from_utf8_lossy(&output);
    assert!(status.success(), "{status}: {text}");
    assert!(root.join("completed").is_file(), "{text}");
    assert!(steps.is_empty(), "missing prompt: {:?}", steps.first());
    check(&text);
    Ok(())
}

#[cfg(target_os = "macos")]
fn login_ticket_flow(matching: bool) -> Result<()> {
    let steps = if matching {
        vec![
            ("recovered gate open", "/deny\r"),
            ("recovered gate closed", "/exit\r"),
        ]
    } else {
        vec![("review /recover before continuing", "/exit\r")]
    };
    exercise(
        None,
        &steps,
        || {
            let paths = AppPaths::desktop()?;
            let workspace = env::current_dir()?;
            let (_, store) = paths.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "reopen")?;
            let mut writer = i_session::session_log::Writer::open(&session, &workspace)?;
            writer.commit(&[], &Value::Null)?;
            let input = "inspect fixture";
            let ticket = login::arm(&paths, &workspace, &session, input, false)?;
            let (handle, file) = ticket.keep()?;
            drop(handle);
            let saved = if matching { input } else { "changed request" };
            writer.commit(&[json!({"role":"user","content":saved})], &Value::Null)?;
            drop(writer);
            let before = i_session::session_log::read(&session)?;
            let id = file.file_name().unwrap().to_str().unwrap();
            // The login path chooses its own worker, not a caller-provided --bin.
            mock_runner(
                r#"#!/bin/sh
set -e
printf 'call\n' >> calls
printf '%s\n' "$@" > arguments
printf '\036%s:tool-approval:32\036recovered gate open\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > decision
printf 'recovered gate closed\n'
"#,
            )?;
            fs::rename("runner", "i")?;
            assert_eq!(run(&[format!("--login-ticket={id}")])?, 0);
            assert!(!file.try_exists()?);
            assert!(login::claim(id).is_err());
            assert_eq!(i_session::session_log::read(&session)?, before);
            if matching {
                assert_eq!(fs::read_to_string("calls")?, "call\n");
                let arguments = fs::read_to_string("arguments")?;
                assert!(arguments.contains("Continue the interrupted task"));
                assert!(!arguments.contains(input));
                assert_eq!(
                    serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                    json!({"id":32,"decision":"deny"})
                );
            } else {
                for name in ["calls", "arguments", "decision"] {
                    assert!(!Path::new(name).try_exists()?);
                }
            }
            Ok(())
        },
        |text| assert_eq!(text.contains("continuing from checkpoint"), matching),
    )
}

#[cfg(target_os = "macos")]
#[test]
fn matching_login_ticket_continues_once_and_requires_fresh_approval() -> Result<()> {
    login_ticket_flow(true)
}

#[cfg(target_os = "macos")]
#[test]
fn stale_login_ticket_does_not_dispatch_the_changed_request() -> Result<()> {
    login_ticket_flow(false)
}

#[test]
fn an_answer_never_grants_the_next_scoped_tool_request() -> Result<()> {
    exercise(
        None,
        &[
            ("Choose a route", "\x1b[B"),
            ("> B. Scenic", "\r"),
            ("fixture gate ready", "/deny\r"),
            ("fixture gate closed", "/exit\r"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf '\036%s:question:%s\036' "$I_APPROVAL_TOKEN" '{"question":"Choose a route","options":["Short","Scenic"]}' >&2
IFS= read -r response
printf '%s\n' "$response" > "$HOME/answer"
printf '\036%s:question-done\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s:tool-approval:7\036fixture gate ready\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r response
printf '%s\n' "$response" > "$HOME/decision"
printf 'fixture gate closed\n'
"#,
            )?;
            let args = [
                "--session-name=gate".into(),
                "--task=fixture".into(),
                "--ask".into(),
                "--no-logo".into(),
                "--no-statusline".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 0);
            let read = |name| -> Result<Value> { Ok(serde_json::from_slice(&fs::read(name)?)?) };
            assert_eq!(read("answer")?, json!({"choice":1}));
            assert_eq!(read("decision")?, json!({"id":7,"decision":"deny"}));
            Ok(())
        },
        |output| assert!(!output.contains("no pending approval")),
    )
}

#[test]
fn stopping_share_during_a_question_keeps_the_local_answer_separate_from_approval() -> Result<()> {
    use i_session::share::{Access, Delivery, Request, Response, SessionHost};
    exercise(
        None,
        &[
            ("Ctrl+P Open notes", "/share\r"),
            ("http://localhost/fixture", "shared task\r"),
            ("Review destination?", "/share stop\r"),
            ("[sharing stopped]", "/answer local only\r"),
            ("fixture gate after stop", "/deny\r"),
            ("fixture finished after stop", "/exit\r"),
        ],
        || {
            // PATH contains only the fixture root. Keep the bridge open until /share stop.
            let paths = AppPaths::desktop()?;
            let plugin = paths.config_dir.join("share/main.mjs");
            fs::create_dir_all(plugin.parent().unwrap())?;
            fs::write(&plugin, "")?;
            mock_runner(
                r#"#!/bin/sh
set -e
test "$2" = serve-paired && test "$4" = control || exit 1
printf 'http://localhost/fixture\n'
while IFS= read -r line; do :; done
"#,
            )?;
            fs::rename("runner", "node")?;
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
for last do :; done
printf '%s\n' "$last" >> "$HOME/calls"
test -n "$I_CONSOLE_SHARED_TASK" && test "$I_CONSOLE_GATE" = 1 || exit 2
printf '%s' "$I_CONSOLE_SHARED_TASK" > "$HOME/submission"
printf '\036%s:question:%s\036' "$I_APPROVAL_TOKEN" '{"question":"Review destination?"}' >&2
IFS= read -r answer
printf '%s\n' "$answer" > "$HOME/answer"
printf '\036%s:question-done\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s\036fixture gate after stop\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
printf 'fixture finished after stop\n'
"#,
            )?;
            let args = [
                "--session-name=shared".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 0);
            assert_eq!(fs::read_to_string("calls")?, "shared task\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("answer")?)?,
                json!({"text":"local only"})
            );
            assert_eq!(fs::read_to_string("decision")?, "n\n");
            let id = uuid::Uuid::parse_str(&fs::read_to_string("submission")?)?;
            let (_, store) = paths.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "shared")?;
            let directory = crate::share::console::directory(&store, &session).unwrap();
            let host = SessionHost::open(&directory, Some(&session))?;
            let Response::Receipt { receipt } =
                host.dispatch(Access::Owner, Request::Lookup { id })?
            else {
                anyhow::bail!("missing shared task receipt")
            };
            assert_eq!(receipt.sequence, 1);
            assert_eq!(receipt.delivery, Delivery::Completed { turn: 1, status: 0 });
            assert!(host.claim_followup()?.is_none());
            assert!(!host.state()?.remote_questions());
            Ok(())
        },
        |output| {
            assert!(output.contains("Approval stays in ask mode"));
            assert!(!output.contains("no pending approval"));
        },
    )
}

#[test]
fn session_switch_keeps_approval_and_history_scoped_to_the_saved_session() -> Result<()> {
    isolated(
        Some(
            "/approval ask\n/new\n/approval auto\n/resume missing\n/resume saved\n/approval status\n/exit\n",
        ),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let saved = named_session(&store, "saved")?;
            i_session::session_log::Writer::open(&saved, &workspace)?.commit(
                &[
                    json!({"role":"system","content":"fixture"}),
                    json!({"role":"user","content":"saved prompt"}),
                ],
                &Value::Null,
            )?;
            let before = i_session::session_log::inspect(&saved)?;
            let args = [
                "--session-name=saved",
                "--no-statusline",
                "--no-logo",
                "--bin=./no-runner",
            ]
            .map(String::from);
            assert_eq!(run(&args)?, 0);
            assert_eq!(
                console_sessions::approval_mode(&store, &saved)?.as_deref(),
                Some("ask")
            );
            assert_eq!(i_session::session_log::inspect(&saved)?, before);
            Ok(())
        },
        |output| {
            let (_, switched) = output.split_once("[new session:").expect("created session");
            let (_, failed) = switched.split_once("[mode: auto;").expect("set new mode");
            let (_, resumed) = failed
                .split_once("[Session unchanged:")
                .expect("rejected missing session");
            assert!(resumed.contains("[mode: ask;"), "{output}");
        },
    )
}

#[test]
fn approval_footer_requires_a_confirmed_choice_and_never_launches_a_turn() -> Result<()> {
    // Fixed 32-row PTY. Keep approval first so the target is independent of path widths.
    const CLICK: &str = "\x1b[<0;2;32M\x1b[<0;2;32m";
    exercise(
        None,
        &[
            ("[ask]", CLICK),
            ("Auto · tools may run without asking", "\x1b[B"),
            ("> Auto", "\x1b"),
            ("Ctrl+P Open notes", "/approval status\r"),
            ("[mode: ask;", "\x1b"),
            ("Ctrl+P Open notes", CLICK),
            ("Auto · tools may run without asking", "\x1b[B"),
            ("> Auto", "\r"),
            ("[mode: auto;", "\x1b"),
            ("Ctrl+P Open notes", "\x07"),
            ("no confirmed update or console busy", "/exit\r"),
        ],
        || {
            statusline::Layout::save_command(
                &AppPaths::desktop()?.config_dir,
                &["bottom", "approval"],
            )?;
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/unexpected\"\nexit 1\n")?;
            let args = ["--ask".into(), "--no-logo".into(), runner];
            assert_eq!(run(&args)?, 0);
            assert!(!Path::new("unexpected").try_exists()?);
            Ok(())
        },
        |text| {
            let (cancelled, confirmed) = text.split_once("[mode: ask;").unwrap();
            assert!(!cancelled.contains("[auto]"));
            assert!(confirmed.contains("[auto]"));
        },
    )
}

#[test]
fn local_config_changes_only_the_reviewed_session_and_usage_never_launches_a_turn() -> Result<()> {
    exercise(
        None,
        &[
            ("Ctrl+P Open notes", "/config\r"),
            ("【Session】", "\x1b[D"),
            ("【Project】", "\r"),
            ("Adaptive", "\x1b"),
            ("Context · strategy", "\x1b[C"),
            ("【Session】", "\r"),
            ("[x] Inherit", "\x1b[B\r"),
            ("[x] Model-managed", "\x1b"),
            ("Context · strategy", "\x1b"),
            ("Ctrl+P Open notes", "/usage\r"),
            ("Codex usage unavailable", "\x1b"),
            ("Ctrl+P Open notes", "/exit\r"),
        ],
        || {
            let root = env::current_dir()?;
            let paths = AppPaths::desktop()?;
            let (_, store) = paths.workspace(&root, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "local")?;
            goal::ensure_checkpoint(&session, &root)?;
            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/unexpected\"\nexit 1\n")?;
            assert_eq!(
                run(&["--session-name=local".into(), "--no-logo".into(), runner])?,
                0
            );
            assert!(!Path::new("unexpected").try_exists()?);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            assert_eq!(crate::model_settings::project_strategy(&root)?, None);
            assert_eq!(crate::model_settings::context_strategy(&paths, &[])?, None);
            assert_eq!(
                crate::model_settings::session_strategy(&paths.config_dir, &session)?,
                Some(crate::model_settings::Strategy::ModelManaged)
            );
            Ok(())
        },
        |text| assert!(text.contains("no model request")),
    )
}

#[test]
fn unknown_submission_review_restores_the_original_input_without_resending() -> Result<()> {
    exercise(
        None,
        &[
            ("Ctrl+P Open notes", "review local changes\r"),
            ("Submission and billing unknown", "/recover\r"),
            ("Saved local input", "/restore\r"),
            ("restored to draft; Enter sends", "\x15/exit\r"),
        ],
        || {
            let root = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&root, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "uncertain")?;
            goal::ensure_checkpoint(&session, &root)?;
            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner(
                r#"#!/bin/sh
for arg do last=$arg; done
printf '%s\n' "$last" >> "$HOME/calls"
printf '\036%s:submission-unknown\036' "$I_APPROVAL_TOKEN" >&2
exit 17
"#,
            )?;
            let args = [
                "--session-name=uncertain".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 17);
            assert_eq!(fs::read_to_string("calls")?, "review local changes\n");
            let inbox = steering::session_path(&store, &session)?;
            let held = steering::recover_inputs(&inbox, &session)?;
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["text"], "review local changes");
            assert_eq!(held[0]["reviewed"], true);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            Ok(())
        },
        |output| {
            // A PTY redraws the same lines; verify both messages, not the repaint count.
            assert!(
                output.contains("1 unconsumed local input(s) held; /restore only copies to draft")
            );
            assert!(output.contains("Saved local input · /restore only copies to draft"));
            assert!(!output.contains("nothing sent"));
            assert!(output.contains("/events network") && output.contains("/history"));
        },
    )
}

#[test]
fn resubmitting_edited_recovery_keeps_one_draft_and_requires_a_fresh_decision() -> Result<()> {
    exercise(
        None,
        &[
            ("held; /restore", "/restore --discard extra\r"),
            ("invalid slash command arguments", "/restore\r"),
            ("restored to draft; Enter sends", " amended\r"),
            ("confirm amended task", "/restore --discard\r"),
            ("finish the current task before restoring", "/deny\r"),
            ("Turn failed: 17", "/restore --discard\r"),
            ("Discarded 0 previously restored", "/exit\r"),
        ],
        || {
            let root = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&root, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "reviewed")?;
            goal::ensure_checkpoint(&session, &root)?;
            let before = i_session::session_log::inspect(&session)?;
            let inbox = steering::session_path(&store, &session)?;
            let source = steering::followups::enqueue(&inbox, "recover this")?;
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
for arg do last=$arg; done
printf '%s\n' "$last" >> "$HOME/calls"
printf '\036%s:tool-approval:83\036confirm amended task\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" >> "$HOME/decision"
exit 17
"#,
            )?;
            let args = [
                "--session-name=reviewed".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 17);
            assert_eq!(fs::read_to_string("calls")?, "recover this amended\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":83,"decision":"deny"})
            );
            let held = steering::recover_inputs(&inbox, &session)?;
            assert_eq!(held.len(), 1);
            assert_eq!(steering::source_ids(&held[0])?, [source]);
            assert_eq!(held[0]["text"], "recover this amended");
            assert_ne!(held[0]["reviewed"], true);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            Ok(())
        },
        |text| assert!(!text.contains("no pending approval")),
    )
}

#[test]
fn failed_followup_is_held_once_and_never_silently_replayed() -> Result<()> {
    isolated(
        Some("/queue preserve this input\n"),
        || {
            let workspace = env::current_dir()?;
            let runner = mock_runner(
                r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/invocations"
printf '\036%s:tool-name:read\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s:tool-done:19\036' "$I_APPROVAL_TOKEN" >&2
exit 17
"#,
            )?;
            let args = [
                "--session-name=failed".into(),
                "--no-logo".into(),
                "--no-statusline".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 17);
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            let session = named_session(&store, "failed")?;
            let inbox = steering::session_path(&store, &session)?;
            let held = steering::settle(&inbox, &session, false)?;
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["text"], "preserve this input");
            let mut recovered = queue::Queue::default();
            let mut ui = crate::console_ui::tests::decoder();
            recovered.recover(&mut ui, &inbox, &session)?;
            assert!(recovered.has_held());
            assert!(!recovered.ready());
            assert_eq!(steering::settle(&inbox, &session, false)?, held);
            let calls = fs::read_to_string("invocations")?;
            assert_eq!(calls.lines().count(), 1);
            assert!(calls.contains("preserve this input"));
            Ok(())
        },
        |output| assert!(output.contains("held; /restore"), "{output}"),
    )
}

#[test]
fn context_uses_the_sealed_totals_and_switching_sessions_invalidates_file_preview() -> Result<()> {
    isolated(
        Some("/context show\n/context diff 2\n/rewind 9@2\n/new\n/rewind apply 9\n/exit\n"),
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
case "$*" in
    *"--session-context show") printf '%s\n' '{"sealed_working_copy":{"text_bytes":120,"by_role":{"user":120}},"text_bytes":{"original":460},"text_bytes_removed":1}' ;;
    *"--session-context diff2") printf 'context delta two\n' ;;
    *"--file-rewind preview --rewind-id=9@2") printf 'previewed revision two\n' ;;
    *) printf '%s\n' "$*" >> "$HOME/unexpected"; exit 1 ;;
esac
"#,
            )?;
            let args = ["--no-logo".into(), "--no-statusline".into(), runner];
            assert_eq!(run(&args)?, 0);
            assert!(!Path::new("unexpected").try_exists()?);
            Ok(())
        },
        |text| {
            assert!(text.contains(": 340 B"), "{text}");
            assert!(text.contains("context delta two"));
            assert!(text.contains("previewed revision two"));
            assert!(text.contains("preview this change with /rewind ID"));
        },
    )
}

#[test]
fn resume_only_accepts_unambiguous_workspace_sessions_and_launch_flags() -> Result<()> {
    isolated(
        Some(""),
        || {
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let id = uuid::Uuid::new_v4();
            let name = format!("console-{}", id.simple());
            let path = named_session(&store, &name)?;
            fs::write(&path, b"fixture")?;
            let args = [id.to_string(), "--ask".into(), "--dir".into(), ".".into()];
            let start = resume_args(&args)?;
            assert_eq!(&start[..3], &args[1..]);
            assert_eq!(start[3], format!("--session-name={name}"));
            assert_eq!(resume_session(&store, &id.simple().to_string())?, path);
            assert_eq!(short_session(&name), id.simple().to_string());
            for invalid in ["".to_string(), "a".repeat(65), "-option".into()] {
                assert!(resume_args(&[invalid]).is_err());
            }
            // A UUID-shaped literal name is still valid when no generated alias exists.
            for literal in [
                uuid::Uuid::new_v4().to_string(),
                "z".repeat(32),
                "a".repeat(64),
            ] {
                let exact = named_session(&store, &literal)?;
                fs::write(&exact, b"literal")?;
                assert_eq!(resume_session(&store, &literal)?, exact);
                assert_eq!(
                    resume_args(std::slice::from_ref(&literal))?,
                    [format!("--session-name={literal}")]
                );
                assert_eq!(fs::read(exact)?, b"literal");
            }
            for alias in [
                "console-short",
                "console-0123456789abcdef0123456789abcdeF",
                "console-0123456789abcdef0123456789abcdez",
            ] {
                assert_eq!(short_session(alias), alias);
            }
            assert!(resume_args(&[name.clone(), "--model".into(), "--allow-all".into()]).is_err());
            fs::write(named_session(&store, &args[0])?, b"another")?;
            assert!(
                resume_args(&args)
                    .unwrap_err()
                    .to_string()
                    .contains("ambiguous")
            );
            assert_eq!(resume_session(&store, &name)?, path);
            for flag in ["--task", "--bin", "--model"] {
                assert!(resume_args(&[name.clone(), flag.into()]).is_err());
            }
            assert!(resume_args(&["../other".into()]).is_err());
            assert_eq!(fs::read(path)?, b"fixture");
            Ok(())
        },
        |_| {},
    )
}

#[test]
fn prompt_preview_rejects_a_slash_reply_then_applies_and_undoes_only_in_the_editor() -> Result<()> {
    exercise(
        None,
        &[
            ("Ask before running tools", "draft for review"),
            ("draft for review", "\x10"),
            ("Improve prompt · fixture", "\r"),
            ("Unable to improve", "\x1b"),
            ("draft for review", "\x10"),
            ("Improve prompt · fixture", "\r"),
            ("edited locally", "\r"),
            ("edited locally", "\x10"),
            ("Undo", "\x1b[6~\x1b[A\r"),
            ("draft for review", "\x15/exit\r"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
[ -f "${1#--plugins=}" ] || exit 1
shift
printf '%s\n' "$*" >> calls
[ "$1" = --improve-draft ] || exit 1
if [ -e first ]; then
    /bin/cat > second
    printf 'edited locally'
else
    /bin/cat > first
    printf '/approval auto'
fi
"#,
            )?;
            let args = [
                "--session-name=preview".into(),
                "--model=fixture".into(),
                "--no-logo".into(),
                "--ask".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 0);
            assert_eq!(
                fs::read_to_string("calls")?,
                "--improve-draft improve --model=fixture\n".repeat(2)
            );
            for path in ["first", "second"] {
                assert_eq!(fs::read_to_string(path)?, "draft for review");
            }
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            assert!(!named_session(&store, "preview")?.try_exists()?);
            Ok(())
        },
        |text| assert!(!text.contains("/approval auto")),
    )
}

fn clipboard_fixture(fail_first: bool) -> Result<()> {
    // The subprocess PATH contains only this temporary directory.
    let paste = if cfg!(target_os = "macos") {
        "osascript"
    } else {
        "wl-paste"
    };
    if !fail_first {
        File::create_new("tried")?;
    }
    image::RgbaImage::new(1, 1).save("sample.png")?;
    fs::write(
        paste,
        r#"#!/bin/sh
set -e
if [ ! -e tried ]; then
    printf tried > tried
    exit 1
fi
if [ "$1" = -e ]; then
    /bin/cat sample.png > "$3"
else
    /bin/cat sample.png
fi
"#,
    )?;
    fs::set_permissions(paste, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn an_attachment_never_answers_approval_or_reaches_the_worker_while_blocked() -> Result<()> {
    exercise(
        None,
        &[
            ("image gate ready", "inspect now\x16"),
            ("[Image #1]", "\r"),
            ("image message rejected", "\x15/deny\r"),
            ("image gate closed", "/exit\r"),
        ],
        || {
            clipboard_fixture(false)?;
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf 'call\n' >> calls
printf '\036%s:tool-approval:22\036image gate ready\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > decision
printf 'image gate closed\n'
"#,
            )?;
            assert_eq!(
                run(&[
                    "--task=fixture".into(),
                    "--ask".into(),
                    "--no-logo".into(),
                    runner
                ])?,
                0
            );
            assert_eq!(fs::read_to_string("calls")?, "call\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":22,"decision":"deny"})
            );
            assert!(!Path::new(".i/attachments").try_exists()?);
            Ok(())
        },
        |text| {
            assert!(text.contains("attachments are not approval answers"));
            assert!(text.contains("restored to draft"));
            assert!(!text.contains("image message queued"));
        },
    )
}

#[test]
fn clipboard_paste_failure_preserves_the_caption_and_success_stages_one_private_file() -> Result<()>
{
    exercise(
        None,
        &[
            ("Ask before running tools", "inspect sample"),
            ("inspect sample", "\x16"),
            ("image paste failed", "\x16"),
            ("[Image #1]", "\r"),
            ("fixture image received", "/exit\r"),
        ],
        || {
            clipboard_fixture(true)?;
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf 'call\n' >> calls
while [ "$1" != --image ]; do shift; done
printf '%s' "$2" > path
/bin/cat "$2" > received
[ "$3" = -- ] && [ "$#" = 4 ] || exit 1
printf '%s' "$4" > caption
printf 'fixture image received\n'
"#,
            )?;
            assert_eq!(run(&["--no-logo".into(), "--ask".into(), runner])?, 0);
            assert_eq!(fs::read_to_string("calls")?, "call\n");
            assert_eq!(fs::read_to_string("caption")?, "inspect sample");
            assert_eq!(fs::read("received")?, fs::read("sample.png")?);
            let staged = PathBuf::from(fs::read_to_string("path")?);
            assert_eq!(staged.parent(), Some(Path::new(".i/attachments")));
            assert!(!staged.try_exists()?);
            Ok(())
        },
        |text| assert!(text.contains("image message queued")),
    )
}

fn reopen_paused_goal() -> Result<()> {
    let workspace = env::current_dir()?;
    let paths = AppPaths::desktop()?;
    let (_, store) = paths.workspace(&workspace, None)?;
    fs::create_dir_all(store.join("sessions"))?;
    let session = named_session(&store, "review")?;
    goal::ensure_checkpoint(&session, &workspace)?;
    let (_, task) = goal::command(
        &store,
        &session,
        &workspace,
        goal::Request::Command("--paused budget 2 - - review receipts"),
        false,
    )?;
    assert!(task.is_none());
    fs::create_dir_all(&paths.config_dir)?;
    let policy = paths.config_dir.join("fleet.json");
    let invalid = "{broken-fixture-do-not-print";
    fs::write(&policy, invalid)?;
    let before = i_session::session_log::inspect(&session)?;
    let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/unexpected\"\nexit 1\n")?;
    let args = ["--session-name=review".into(), "--no-logo".into(), runner];
    assert_eq!(run(&args)?, 0);
    assert!(!Path::new("unexpected").try_exists()?);
    assert_eq!(fs::read_to_string(&policy)?, invalid);
    assert_eq!(i_session::session_log::inspect(&session)?, before);
    let saved = goal::saved(&store, &session)?.expect("reopened goal");
    assert_eq!(saved.objective, "review receipts");
    assert_eq!(saved.latest.unwrap().status, "paused");
    assert_eq!(saved.budget.unwrap().summary(), "requests 0/2");
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum UpgradeTurn {
    Committed,
    MissingReceipt,
    Failed,
}

// Only replace the temporary copy. Stop at console_run's handoff, before exec.
fn schedule_upgrade(turn: UpgradeTurn) -> Result<()> {
    if let Ok(text) = env::var("I_TEST_CHECKPOINT") {
        return commit_local_turn("current", text);
    }
    let mut steps = vec![
        ("CLI updated · Ctrl+G", "\x07"),
        ("Upgrade scheduled", "\x07"),
        ("Upgrade cancelled", "\x07"),
        ("Upgrade scheduled", "/approval ask\r"),
    ];
    match turn {
        UpgradeTurn::Failed => steps.push(("Upgrade deferred · review /recover", "/exit\r")),
        UpgradeTurn::MissingReceipt => steps.push(("[Turn finished]", "/exit\r")),
        UpgradeTurn::Committed => (),
    }
    exercise_with_host(
        None,
        &steps,
        true,
        || {
            let workspace = env::current_dir()?;
            assert_eq!(env::current_exe()?, workspace.join("i"));
            i_services::HOST_VERSION.set("fixture").unwrap();
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            let session = named_session(&store, "current")?;
            fs::write("next", "#!/bin/sh\nexit 1\n")?;
            fs::set_permissions("next", fs::Permissions::from_mode(0o700))?;
            match turn {
                UpgradeTurn::Failed => drop(File::create_new("fail")?),
                UpgradeTurn::Committed => drop(File::create_new("save")?),
                UpgradeTurn::MissingReceipt => (),
            }
            // Wait for the user to tighten the policy, rather than racing a timer.
            let runner = mock_runner(&format!(
                r#"#!/bin/sh
set -e
printf '%s\n' "$*" >> calls
if [ -f save ]; then
    for last do :; done
    I_TEST_CHECKPOINT="$last" ./i --exact '{}' >/dev/null
fi
/bin/mv next i
tries=0
while ! /usr/bin/grep -q '"ask"' "$I_CONSOLE_APPROVAL_MODE_FILE"; do
    [ -f "$I_CONSOLE_APPROVAL_MODE_FILE" ] && [ "$tries" -lt 250 ] || exit 3
    tries=$((tries + 1))
    /bin/sleep 0.05
done
if [ -f fail ]; then exit 7; fi
printf 'finished before upgrade\n'
"#,
                thread::current().name().unwrap()
            ))?;
            let args = [
                "--session-name=current".into(),
                "--task=do not replay".into(),
                "--no-logo".into(),
                runner,
            ];
            let mut restart = None;
            let status = console_run(&args, &mut restart)?;
            let calls = fs::read_to_string("calls")?;
            assert_eq!(calls.lines().count(), 1);
            assert!(calls.contains("do not replay"));
            assert_eq!(
                console_sessions::approval_mode(&store, &session)?.as_deref(),
                Some("ask")
            );
            let inbox = steering::session_path(&store, &session)?;
            let held = steering::recover_inputs(&inbox, &session)?;
            assert_eq!(status, if turn == UpgradeTurn::Failed { 7 } else { 0 });
            if turn == UpgradeTurn::Committed {
                assert!(held.is_empty());
                let saved = i_session::session_log::inspect(&session)?;
                assert_eq!(saved["messages"][0]["content"], "do not replay");
                let (watch, options) = restart.expect("switch at the successful turn boundary");
                assert!(watch.confirmed());
                assert_eq!(option(&options, "--session").as_deref(), session.to_str());
                assert!(options.iter().any(|a| a == "--ask"));
                assert!(!options.iter().any(|a| a.starts_with("--task")
                    || a.starts_with("--session-name")
                    || a.contains("do not replay")));
                fs::write("newer", "#!/bin/sh\nexit 2\n")?;
                fs::set_permissions("newer", fs::Permissions::from_mode(0o700))?;
                fs::rename("newer", "i")?;
                assert!(!watch.confirmed(), "a second replacement needs new consent");
            } else {
                assert!(restart.is_none());
                assert_eq!(held.len(), 1);
                assert_eq!(held[0]["text"], "do not replay");
            }
            Ok(())
        },
        |output| {
            let (before, after) = output.split_once("Upgrade cancelled").unwrap();
            assert!(before.contains("Upgrade scheduled"));
            assert!(after.contains("Upgrade scheduled"));
            assert_eq!(
                output.contains("finished before upgrade"),
                turn != UpgradeTurn::Failed
            );
            assert_eq!(
                output.contains("Upgrade deferred"),
                turn == UpgradeTurn::Failed
            );
        },
    )
}

#[test]
fn scheduled_switch_waits_for_success_and_preserves_the_live_approval_policy() -> Result<()> {
    schedule_upgrade(UpgradeTurn::Committed)
}

#[test]
fn scheduled_switch_is_blocked_by_an_uncommitted_local_draft() -> Result<()> {
    schedule_upgrade(UpgradeTurn::MissingReceipt)
}

#[test]
fn scheduled_switch_is_deferred_if_the_turn_fails() -> Result<()> {
    schedule_upgrade(UpgradeTurn::Failed)
}

#[test]
fn upgrade_handoff_cannot_resume_an_interrupted_goal_or_approve_its_pending_write() -> Result<()> {
    isolated(
        Some("/recover\n/exit\n"),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "unconfirmed")?;
            goal::ensure_checkpoint(&session, &workspace)?;
            let (_, task) = goal::command(
                &store,
                &session,
                &workspace,
                goal::Request::Command("--paused budget 2 - - review pending write"),
                false,
            )?;
            assert!(task.is_none());
            let mut writer = i_session::session_log::Writer::open(&session, &workspace)?;
            writer.begin(&json!({
                "assistant":{"role":"assistant","tool_calls":[{"id":"edit","type":"function",
                    "function":{"name":"write","arguments":"unconfirmed-arguments"}}]},
                "calls":[{"id":"edit","status":"waiting_approval"}]
            }))?;
            drop(writer);
            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/unexpected\"\nexit 1\n")?;
            assert_eq!(
                run(&[
                    "--upgrade-goal=stale-fixture".into(),
                    "--session-name=unconfirmed".into(),
                    "--allow-all".into(),
                    "--no-logo".into(),
                    runner,
                ])?,
                0
            );
            assert!(!Path::new("unexpected").try_exists()?);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            let saved = goal::saved(&store, &session)?.unwrap();
            assert_eq!(saved.latest.unwrap().status, "paused");
            assert_eq!(saved.budget.unwrap().summary(), "requests 0/2");
            Ok(())
        },
        |text| {
            assert!(text.contains("Goal handoff unavailable"), "{text}");
            assert!(text.contains("no commands replayed"));
            assert!(text.contains("Open goal · review /goal and /history"));
            assert!(!text.contains("unconfirmed-arguments"));
            assert!(!text.contains("continuing goal"));
        },
    )
}

#[test]
fn piped_reopen_reports_a_paused_goal_and_invalid_fleet_policy_without_replay() -> Result<()> {
    isolated(Some("/model fleet\n/exit\n"), reopen_paused_goal, |text| {
        assert!(text.contains("Open goal · /goal to inspect"));
        assert!(text.contains("fleet configuration unavailable"));
        assert!(!text.contains("broken-fixture-do-not-print"));
    })
}

#[test]
fn goal_picker_reopen_and_escape_never_resume_or_spend_budget() -> Result<()> {
    exercise(
        None,
        &[
            ("Resume goal", "\x1b"),
            // Row 30 is the timing strip; the goal follows the session clock.
            ("Ctrl+P Open notes", "\x1b[<0;22;30M\x1b[<0;22;30m"),
            ("No tasks yet", "\x1b"),
            ("Ctrl+P Open notes", "/exit\r"),
        ],
        reopen_paused_goal,
        |text| {
            assert!(text.contains("review receipts"));
            assert!(!text.contains("Goal running"));
        },
    )
}

#[test]
fn paused_goal_survives_session_switch_without_replaying_or_spending_budget() -> Result<()> {
    isolated(
        Some(
            "/goal --paused budget 2 - - inspect fixtures\n/goal append verify output\n/goal append verify output\n/new\n/resume planned\n/recover\n/goal status\n/events goal\n/exit\n",
        ),
        || {
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/unexpected\"\nexit 1\n")?;
            let args = ["--session-name=planned".into(), "--no-logo".into(), runner];
            assert_eq!(run(&args)?, 0);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "planned")?;
            let saved = goal::saved(&store, &session)?.expect("goal retained");
            assert_eq!(saved.objective, "inspect fixtures\n\n+ verify output");
            assert!(!saved.done);
            assert_eq!(saved.budget.unwrap().summary(), "requests 0/2");
            assert!(!Path::new("unexpected").try_exists()?);
            Ok(())
        },
        |text| {
            assert!(text.contains("Goal saved without starting"), "{text}");
            assert!(text.contains("Already appended; no changes"));
            assert!(text.contains("before explicitly using /goal resume"));
        },
    )
}

#[test]
fn steering_supersedes_a_live_approval_and_escape_preserves_reviewable_inputs() -> Result<()> {
    use i_protocol::harness::HarnessEvent as E;
    exercise(
        None,
        &[
            (
                "fixture awaiting approval",
                "/supplement additional details\r",
            ),
            ("current tools continue", "/steer change direction\r"),
            ("fixture received decision", "/approve\r"),
            ("no pending approval", "\x1b\x1b"),
            ("restored to draft; Enter sends", "\x15/exit\r"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf 'start\n' >> "$HOME/calls"
printf '\036%s:tool-approval:41\036fixture awaiting approval\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
printf 'fixture received decision\n'
if IFS= read -r late; then printf '%s\n' "$late" > "$HOME/unexpected"; fi
"#,
            )?;
            let args = [
                "--session-name=steered".into(),
                "--task=initial task".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":41,"decision":"superseded"})
            );
            assert!(!Path::new("unexpected").try_exists()?);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "steered")?;
            let inbox = steering::session_path(&store, &session)?;
            let events = steering::timeline(&inbox)?;
            let kinds: Vec<_> = events
                .iter()
                .filter_map(|e| match e.kind {
                    E::UserSupplement | E::UserSteering | E::CancellationRequested => Some(e.kind),
                    _ => None,
                })
                .collect();
            assert_eq!(
                kinds,
                [E::UserSupplement, E::UserSteering, E::CancellationRequested]
            );
            let held = steering::settle(&inbox, &session, false)?;
            let texts: Vec<_> = held
                .iter()
                .map(|row| row["text"].as_str().unwrap())
                .collect();
            assert_eq!(
                texts,
                ["initial task", "additional details", "change direction"]
            );
            assert!(held.iter().all(|row| row["reviewed"] == true));
            assert!(steering::pending(&inbox)?.is_empty());
            Ok(())
        },
        |text| {
            assert!(text.contains("Approval superseded by new instructions"));
            assert!(text.contains("Turn interrupted by Esc"));
        },
    )
}

#[test]
fn exit_discards_followups_but_still_delivers_the_pending_denial() -> Result<()> {
    exercise(
        None,
        &[
            (
                "fixture waiting for decision",
                "/queue must not run\r/recover\r",
            ),
            ("wait for the active turn", "/exit\r"),
            (
                "exit requested; queued follow-ups discarded",
                "/queue after exit\r",
            ),
            ("exiting; only approvals are accepted", "/deny\r"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf 'start\n' >> "$HOME/calls"
printf '\036%s:tool-approval:17\036fixture waiting for decision\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
"#,
            )?;
            let args = [
                "--session-name=closing".into(),
                "--task=running".into(),
                "--no-logo".into(),
                "--ask".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 0);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":17,"decision":"deny"})
            );
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "closing")?;
            let inbox = steering::session_path(&store, &session)?;
            let mut queue = queue::Queue::default();
            queue.recover(&mut crate::console_ui::tests::decoder(), &inbox, &session)?;
            assert!(!queue.ready());
            let held = steering::settle(&inbox, &session, false)?;
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["text"], "running");
            Ok(())
        },
        |text| assert!(!text.contains("no pending approval")),
    )
}

#[test]
fn reopening_after_network_restore_never_replays_an_unconfirmed_write() -> Result<()> {
    use i_protocol::harness::HarnessEvent::{NetworkLost, NetworkRestored};
    isolated(
        Some("/events network\n/recover\n/restore\n/exit\n"),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "reconnect")?;
            let inbox = steering::session_path(&store, &session)?;
            let mut writer = i_session::session_log::Writer::open(&session, &workspace)?;
            writer.commit(
                &[json!({"role":"system","content":"fixture"})],
                &Value::Null,
            )?;
            let (turn, id) = steering::begin_console_task(
                &inbox,
                false,
                None,
                Some((&session, "unsaved direction")),
                None,
                &[],
            )?;
            writer.begin(&json!({
                "assistant":{"role":"assistant","tool_calls":[{"id":"edit","type":"function",
                    "function":{"name":"write","arguments":"private-arguments"}}]},
                "calls":[{"id":"edit","status":"pending"}]
            }))?;
            writer.tool("edit", "executing", None)?;
            steering::publish(&inbox, NetworkLost)?;
            steering::publish(&inbox, NetworkRestored)?;
            drop(writer);

            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/replayed\"\nexit 1\n")?;
            assert_eq!(
                run(&[
                    "--session-name=reconnect".into(),
                    "--no-logo".into(),
                    runner
                ])?,
                0
            );
            assert!(!Path::new("replayed").try_exists()?);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            let rows = steering::settle(&inbox, &session, false)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["id"], id.unwrap());
            assert_eq!(rows[0]["reviewed"], true);
            assert_eq!(rows[0]["text"], "unsaved direction");
            let events = steering::timeline(&inbox)?;
            let network: Vec<_> = events
                .iter()
                .filter(|e| e.turn_id == turn)
                .filter(|e| matches!(e.kind, NetworkLost | NetworkRestored))
                .collect();
            assert_eq!(network.len(), 2);
            assert_eq!(network[0].kind, NetworkLost);
            assert_eq!(network[1].kind, NetworkRestored);
            assert!(network[0].sequence < network[1].sequence);
            Ok(())
        },
        |output| {
            assert!(output.contains("no commands replayed"), "{output}");
            assert!(output.contains("NetworkLost"));
            assert!(output.contains("NetworkRestored"));
            assert!(output.contains("write: unknown outcome"));
            assert!(!output.contains("private-arguments"));
        },
    )
}

fn failed_goal_after_retry(frame: &str, reason: &str, warning: &str) -> Result<()> {
    use i_protocol::harness::HarnessEvent::{GoalCompleted, GoalPaused};
    isolated(
        Some("/goal budget 2 - - check the fixture\n"),
        || {
            let runner = mock_runner(&format!(
                r#"#!/bin/sh
printf 'attempt\n' >> "$HOME/attempts"
printf '\036%s:retry:2:response_transport_uncertain:1\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s:retry-done\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s:{frame}\036' "$I_APPROVAL_TOKEN" >&2
exit 9
"#
            ))?;
            assert_eq!(
                run(&[
                    "--session-name=uncertain".into(),
                    "--no-logo".into(),
                    runner
                ])?,
                9
            );
            assert_eq!(fs::read_to_string("attempts")?, "attempt\n");
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "uncertain")?;
            let saved = goal::saved(&store, &session)?.expect("goal retained");
            assert!(!saved.done);
            let latest = saved.latest.unwrap();
            assert_eq!(latest.status, "paused");
            assert_eq!(latest.detail, reason);
            let timeline = steering::timeline(&steering::session_path(&store, &session)?)?;
            assert_eq!(timeline.iter().filter(|e| e.kind == GoalPaused).count(), 1);
            assert!(!timeline.iter().any(|e| e.kind == GoalCompleted));
            Ok(())
        },
        |output| {
            assert!(output.contains(warning), "{output}");
            assert!(output.contains("duplicate charges"));
        },
    )
}

#[test]
fn unknown_submission_pauses_without_restarting_the_goal() -> Result<()> {
    failed_goal_after_retry(
        "submission-unknown",
        goal::UNKNOWN_SUBMISSION,
        "Submission and billing unknown",
    )
}

#[test]
fn invalid_response_after_retry_does_not_complete_the_goal() -> Result<()> {
    failed_goal_after_retry(
        "invalid-response",
        goal::INVALID_RESPONSE,
        "Response incomplete or invalid",
    )
}

#[test]
fn ctrl_c_during_backoff_keeps_the_unconfirmed_request_and_followup_held() -> Result<()> {
    exercise(
        None,
        &[
            ("fixture offline", "/queue independent followup\r/recover\r"),
            ("wait for the active turn", "\x03"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
printf 'start\n' >> "$HOME/calls"
printf '\036%s:retry:60:response_transport_uncertain:1\036fixture offline\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r line
"#,
            )?;
            let args = [
                "--session-name=offline".into(),
                "--task=unconfirmed".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            let resumed = resume_args(&["offline".into(), "--ask".into()])?;
            assert_eq!(resumed, ["--ask", "--session-name=offline"]);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "offline")?;
            let inbox = steering::session_path(&store, &session)?;
            let mut queue = queue::Queue::default();
            let mut ui = crate::console_ui::tests::decoder();
            for _ in 0..2 {
                queue.recover(&mut ui, &inbox, &session)?;
                assert_eq!(queue.counts(&inbox)?, (0, 2));
                assert!(!queue.ready());
            }
            let held = steering::settle(&inbox, &session, false)?;
            let mut texts: Vec<_> = held.iter().map(|r| r["text"].as_str().unwrap()).collect();
            texts.sort_unstable();
            assert_eq!(texts, ["independent followup", "unconfirmed"]);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            Ok(())
        },
        |output| {
            assert!(output.contains("i resume offline --ask"), "{output}");
            assert!(output.contains("not automatically replayed"));
        },
    )
}

#[test]
fn answering_an_async_question_does_not_decide_a_concurrent_tool_approval() -> Result<()> {
    use i_protocol::harness::HarnessEvent::QuestionAnswered;
    exercise(
        None,
        &[
            ("fixture simultaneous gate", "/questions\r"),
            ("Optional · /reply 11111111", "/reply 11111111 1\r"),
            ("Re: Route?", "/questions\r"),
            ("No pending questions", "/deny\r"),
            ("fixture received decision", "\x03"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf '\036%s:async-question:%s\036' "$I_APPROVAL_TOKEN" '{"id":"11111111111111111111111111111111","question":"Route?","options":["Short","Scenic"],"kind":"optional"}' >&2
printf '\036%s:tool-approval:87\036fixture simultaneous gate\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
printf 'fixture received decision\n' >&2
if IFS= read -r line; then printf '%s\n' "$line" > "$HOME/extra"; fi
"#,
            )?;
            let args = [
                "--session-name=overlap".into(),
                "--task=route".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":87,"decision":"deny"})
            );
            assert!(!Path::new("extra").try_exists()?);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "overlap")?;
            let inbox = steering::session_path(&store, &session)?;
            let events = steering::timeline(&inbox)?;
            let mut answers = events.iter().filter(|e| e.kind == QuestionAnswered);
            let answer = answers.next().unwrap();
            let id = "11111111111111111111111111111111";
            assert_eq!(answer.question_id.as_deref(), Some(id));
            assert!(!answer.interrupts && answers.next().is_none());
            let held = steering::settle(&inbox, &session, false)?;
            let reply = held.iter().find(|r| r["id"] == id).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(reply["text"].as_str().unwrap())?,
                json!({"type":"question_answered","question_id":id,"choice":1})
            );
            assert!(steering::pending(&inbox)?.is_empty());
            Ok(())
        },
        |output| assert!(!output.contains("no pending approval")),
    )
}

#[test]
fn async_picker_records_one_answer_and_a_skip_while_the_worker_continues() -> Result<()> {
    use i_protocol::harness::HarnessEvent::{QuestionAnswered, QuestionSkipped};
    exercise(
        None,
        &[
            ("fixture read complete", "/questions\r"),
            ("> A. Short", "\x1b[B"),
            ("> B. Scenic", "\r"),
            ("Re: Route?", "/reply 11111111 1\r"),
            ("unknown question", "/jobs\r"),
            (
                "? 1 · Ctrl+O / Shift+Enter · /questions",
                "/skip 22222222\r",
            ),
            ("Re: Stop?", "/questions\r"),
            ("No pending questions", "\x03"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
printf '\036%s:async-question:%s\036' "$I_APPROVAL_TOKEN" '{"id":"11111111111111111111111111111111","question":"Route?","options":["Short","Scenic"],"kind":"optional"}' >&2
printf '\036%s:async-question:%s\036' "$I_APPROVAL_TOKEN" '{"id":"22222222222222222222222222222222","question":"Stop?","kind":"decision"}' >&2
printf '\036%s:tool-name:read\036\036%s:tool-done:19\036fixture read complete\n' "$I_APPROVAL_TOKEN" "$I_APPROVAL_TOKEN" >&2
if IFS= read -r line; then printf '%s\n' "$line" > "$HOME/unexpected"; fi
"#,
            )?;
            let args = [
                "--session-name=choices".into(),
                "--task=check route".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            assert!(!Path::new("unexpected").try_exists()?);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "choices")?;
            let inbox = steering::session_path(&store, &session)?;
            let events = steering::timeline(&inbox)?;
            let replies: Vec<_> = events
                .iter()
                .filter(|e| matches!(e.kind, QuestionAnswered | QuestionSkipped))
                .map(|e| (e.kind, e.question_id.as_deref(), e.interrupts))
                .collect();
            let route = "11111111111111111111111111111111";
            let stop = "22222222222222222222222222222222";
            assert_eq!(
                replies,
                [
                    (QuestionAnswered, Some(route), false),
                    (QuestionSkipped, Some(stop), true)
                ]
            );
            let held = steering::settle(&inbox, &session, false)?;
            assert_eq!(held.len(), 3);
            let answer = held.iter().find(|r| r["id"] == route).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(answer["text"].as_str().unwrap())?,
                json!({"type":"question_answered","question_id":route,"choice":2})
            );
            assert!(steering::pending(&inbox)?.is_empty());
            Ok(())
        },
        |output| {
            let (history, reply) = output.split_once("Re: Route?").unwrap();
            assert!(history.contains("? Route?") && history.contains("B. Scenic"));
            assert!(reply.contains("Scenic") && reply.contains("[Skipped]"));
        },
    )
}

#[test]
fn replying_to_a_reopened_question_only_prepares_a_reviewable_draft() -> Result<()> {
    isolated(
        Some(
            "/questions\n/reply 33333333 B:details\n/reply 33333333 A\n/questions\n/recover\n/exit\n",
        ),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "unanswered")?;
            let id = "33333333333333333333333333333333";
            let question = json!({"question":"What next?","options":["Plan","Review"]});
            let pending = json!({"accepted":true,"status":"pending","question_id":id});
            let rows = [
                json!({"role":"user","content":"prepare"}),
                json!({"role":"assistant","tool_calls":[{"id":"q","type":"function",
                    "function":{"name":"ask_user_async","arguments":question.to_string()}}]}),
                json!({"role":"tool","tool_call_id":"q","content":pending.to_string()}),
            ];
            i_session::session_log::Writer::open(&session, &workspace)?
                .commit(&rows, &Value::Null)?;
            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/replayed\"\nexit 1\n")?;
            assert_eq!(
                run(&[
                    "--session-name=unanswered".into(),
                    "--no-logo".into(),
                    runner
                ])?,
                0
            );
            assert!(!Path::new("replayed").try_exists()?);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            let inbox = steering::session_path(&store, &session)?;
            assert!(!steering::has_pending(&inbox)?);
            let held = steering::settle(&inbox, &session, false)?;
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["id"], id);
            assert_eq!(
                serde_json::from_str::<Value>(held[0]["text"].as_str().unwrap())?,
                json!({"type":"question_answered","question_id":id,"choice":2,"text":"details"})
            );
            Ok(())
        },
        |output| {
            assert!(output.contains("What next?") && output.contains("B. Review"));
            assert!(output.contains("Response held locally"));
            assert!(output.contains("unknown question"));
            assert!(output.contains("No pending questions"));
            assert!(output.contains("Saved local input"));
        },
    )
}

#[test]
fn a_live_goal_amendment_revokes_approval_before_the_next_tool() -> Result<()> {
    use i_protocol::harness::HarnessEvent::{GoalAmended, GoalCompleted};
    exercise(
        None,
        &[
            (
                "Ask before running tools",
                "/goal budget 2 - - inspect fixtures\r",
            ),
            ("fixture goal approval", "/goal append inspect only\r"),
            ("fixture decision recorded", "/approve\r"),
            ("no pending approval", "/goal append inspect only\r"),
            ("Already appended", "/bg model on\r"),
            ("enable model terminals only while idle", "\x03"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
printf 'start\n' >> "$HOME/calls"
printf '\036%s:tool-approval:23\036fixture goal approval\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision || exit 1
printf '%s\n' "$decision" > "$HOME/decision"
printf 'fixture decision recorded\n'
if IFS= read -r line; then printf '%s\n' "$line" > "$HOME/unexpected"; fi
"#,
            )?;
            let args = [
                "--session-name=amended".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":23,"decision":"superseded"})
            );
            assert!(!Path::new("unexpected").try_exists()?);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "amended")?;
            let events = steering::timeline(&steering::session_path(&store, &session)?)?;
            let revisions: Vec<_> = events
                .iter()
                .filter(|e| e.kind == GoalAmended)
                .map(|e| e.goal_revision)
                .collect();
            assert_eq!(revisions, [Some(1)]);
            assert!(!events.iter().any(|e| e.kind == GoalCompleted));
            let saved = goal::saved(&store, &session)?.unwrap();
            assert!(!saved.done);
            assert_eq!(saved.budget.unwrap().summary(), "requests 0/2");
            let requirements = goal::document_view(&store, &session, false, 0)?;
            assert_eq!(requirements.body.matches("inspect only").count(), 1);
            Ok(())
        },
        |text| {
            assert!(text.contains("replan at the next safe boundary"));
            assert!(text.contains("Approval superseded by new instructions"));
        },
    )
}

#[test]
fn inspecting_a_finished_task_keeps_its_checks_separate_from_live_jobs() -> Result<()> {
    isolated(
        Some(
            "/task show\n/jobs\n/agents\n/agents inspect absent 1\n/bg list\n/new\n/task show\n/exit\n",
        ),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "checked")?;
            let mut writer = i_session::session_log::Writer::open(&session, &workspace)?;
            writer.set_task_card(Some(json!({"goal":"local smoke test"})))?;
            writer.commit(
                &[
                    json!({"role":"user","content":"check"}),
                    json!({"role":"assistant","content":"done","_i_verification_status":"passed"}),
                ],
                &Value::Null,
            )?;
            drop(writer);
            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/unexpected\"\nexit 1\n")?;
            assert_eq!(
                run(&["--session-name=checked".into(), "--no-logo".into(), runner])?,
                0
            );
            assert!(!Path::new("unexpected").try_exists()?);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            Ok(())
        },
        |output| {
            assert!(output.contains("Task: local smoke test"));
            assert!(output.contains("Last saved turn checks: passed (not a task-card verdict)"));
            assert!(output.contains("No live job."));
            assert!(output.contains("No matching recent agents in this session"));
            assert!(output.contains("Agent unavailable"));
            assert!(output.contains("background commands require a local interactive terminal"));
            assert!(output.contains("no active task card"));
        },
    )
}

#[test]
fn pausing_a_goal_does_not_accept_suggested_amendments_or_followups() -> Result<()> {
    use i_protocol::harness::HarnessEvent as E;
    exercise(
        None,
        &[
            (
                "Ask before running tools",
                "/goal budget 2 - - inspect fixtures\r",
            ),
            ("fixture checkpoint", "also support export\r"),
            ("目标补充待确认", "\x03new task: upload\r"),
            ("独立任务待确认", "\x03/steer stay local\r"),
            ("指导已排队", "/goal pause\r"),
            ("restored to draft; Enter sends", "\x15/exit\r"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
printf 'start\n' >> "$HOME/calls"
printf 'fixture checkpoint\n'
IFS= read -r line
"#,
            )?;
            let args = [
                "--session-name=paused".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "paused")?;
            let inbox = steering::session_path(&store, &session)?;
            let goal = goal::saved(&store, &session)?.unwrap();
            assert!(!goal.done);
            assert_eq!(goal.objective, "inspect fixtures");
            assert_eq!(goal.latest.unwrap().status, "paused");
            assert_eq!(goal.budget.unwrap().summary(), "requests 0/2");
            let events = steering::timeline(&inbox)?;
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e.kind, E::GoalAmended | E::GoalCompleted | E::UserFollowUp))
            );
            let kinds: Vec<_> = events
                .iter()
                .filter_map(|e| {
                    matches!(e.kind, E::UserSteering | E::CancellationRequested).then_some(e.kind)
                })
                .collect();
            assert_eq!(kinds, [E::UserSteering, E::CancellationRequested]);
            let held = steering::settle(&inbox, &session, false)?;
            assert_eq!(
                held.iter()
                    .filter(|row| row["text"] == "stay local")
                    .count(),
                1
            );
            assert!(held.iter().all(|row| row["reviewed"] == true));
            assert!(!steering::has_pending(&inbox)?);
            Ok(())
        },
        |output| assert!(output.contains("goal paused; /goal resume to continue")),
    )
}

#[test]
fn edited_followups_survive_a_worker_failure_but_never_run_on_their_own() -> Result<()> {
    exercise(
        None,
        &[
            (
                "fixture waiting",
                "/queue old\r/queue discard\r/queue last\r/queue --edit 1 revised\r",
            ),
            (
                "#1  revised",
                "/queue --drop 2\r/queue --before 3 1\r/queue --edit 2 rejected\r",
            ),
            (
                "queue unchanged: No pending local follow-up #2",
                "/fork\r/reload\r",
            ),
            ("reload requires an idle console", "/deny\r"),
            ("Turn failed: 17", "/restore\r"),
            ("restored to draft; Enter sends", "\x15/exit\r"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
printf 'start\n' >> "$HOME/calls"
printf '\036%s:tool-approval:31\036fixture waiting\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision || exit 1
printf '%s\n' "$decision" > "$HOME/decision"
exit 17
"#,
            )?;
            let args = [
                "--session-name=queued".into(),
                "--task=initial".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 17);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":31,"decision":"deny"})
            );
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "queued")?;
            let inbox = steering::session_path(&store, &session)?;
            let held = steering::settle(&inbox, &session, false)?;
            let texts: Vec<_> = held
                .iter()
                .map(|row| row["text"].as_str().unwrap())
                .collect();
            assert_eq!(texts, ["initial", "last", "revised"]);
            assert!(held.iter().all(|row| row["reviewed"] == true));
            assert!(!steering::has_pending(&inbox)?);
            Ok(())
        },
        |output| assert!(output.contains("before switching sessions")),
    )
}

#[test]
fn session_picker_and_failed_forks_keep_the_parent_until_a_branch_is_saved() -> Result<()> {
    isolated(
        Some(
            "/resume\n0\n/cancel\n/resume\n1\n/fork bad\n/fork 2\n/fork 1\n/approval ask\n/exit\n",
        ),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            let sessions = store.join("sessions");
            fs::create_dir_all(&sessions)?;
            let parent = named_session(&store, "original")?;
            let snapshot = json!({"version":1,"workspace":workspace,"messages":[
                {"role":"user","content":"check locally"},{"role":"assistant","content":"done"}
            ]});
            i_session::state::atomic(&parent, &snapshot)?;
            console_sessions::rename(&store, &parent, "Parent")?;
            fs::write("branch.json", serde_json::to_vec(&snapshot)?)?;
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf '%s %s\n' "$4" "$8" >> "$HOME/calls"
test "$3" = --session && test "$5" = --fork-session && test "$7" = --fork-at || exit 1
if test "$8" != 1; then printf 'index out of range\n' >&2; exit 2; fi
IFS= read -r saved < "$HOME/branch.json" || :
printf '%s\n' "$saved" > "$6"
"#,
            )?;
            assert_eq!(run(&["--no-logo".into(), runner])?, 0);
            let name = parent.display();
            assert_eq!(
                fs::read_to_string("calls")?,
                format!("{name} 2\n{name} 1\n")
            );
            let list = console_sessions::listing(&store, &sessions, &parent)?;
            assert_eq!(list.ids.len(), 2);
            let id = list.ids.iter().find(|name| *name != "original").unwrap();
            let branch = resume_session(&store, id)?;
            assert_eq!(console_sessions::title(&store, &branch), "Parent (branch)");
            assert_eq!(
                console_sessions::approval_mode(&store, &branch)?.as_deref(),
                Some("ask")
            );
            assert!(console_sessions::approval_mode(&store, &parent)?.is_none());
            assert_eq!(
                i_session::session_log::inspect(&parent)?["messages"],
                snapshot["messages"]
            );
            Ok(())
        },
        |output| {
            assert!(output.contains("enter a listed session number"));
            assert!(output.contains("Session selection cancelled"));
            assert!(output.contains("Session unchanged: invalid user message index"));
            assert!(output.contains("Session unchanged: index out of range"));
            assert!(output.contains("forked conversation; workspace files unchanged"));
        },
    )
}

#[test]
fn unanswered_decision_blocks_goal_completion_even_after_worker_success() -> Result<()> {
    use i_protocol::harness::HarnessEvent::{
        GoalCompleted, GoalPaused, QuestionAnswered, QuestionSkipped,
    };
    isolated(
        Some("/goal budget 2 - - check the fixture\n"),
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
printf 'attempt\n' >> "$HOME/attempts"
printf '\036%s:async-question:%s\036' "$I_APPROVAL_TOKEN" '{"id":"11111111111111111111111111111111","question":"Proceed?","kind":"decision"}' >&2
exit 0
"#,
            )?;
            let args = ["--session-name=decision".into(), "--no-logo".into(), runner];
            assert_eq!(run(&args)?, 0);
            assert_eq!(fs::read_to_string("attempts")?, "attempt\n");
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "decision")?;
            let saved = goal::saved(&store, &session)?.expect("goal retained");
            assert!(!saved.done);
            assert_eq!(saved.budget.unwrap().summary(), "requests 0/2");
            let latest = saved.latest.unwrap();
            assert_eq!(latest.status, "paused");
            assert_eq!(
                latest.detail,
                "unanswered user question; review before resuming"
            );
            let timeline = steering::timeline(&steering::session_path(&store, &session)?)?;
            assert_eq!(timeline.iter().filter(|e| e.kind == GoalPaused).count(), 1);
            assert!(
                !timeline
                    .iter()
                    .any(|e| matches!(e.kind, GoalCompleted | QuestionAnswered | QuestionSkipped))
            );
            Ok(())
        },
        |output| assert!(output.contains("unanswered user question"), "{output}"),
    )
}

#[test]
fn busy_console_rejects_idle_commands_without_forwarding_or_starting_another_task() -> Result<()> {
    exercise(
        None,
        &[
            ("fixture busy", "/reload\r"),
            ("reload requires an idle console", "/reflect assistant\r"),
            ("reflection requires an idle console", "/restore\r"),
            ("before restoring queued work", "/task clear\r"),
            ("before changing its task card", "/export save snapshot\r"),
            ("before exporting", "/memory\r"),
            ("for a new task while idle", "\x03"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
printf 'start\n' >> "$HOME/calls"
printf 'fixture busy\n'
if IFS= read -r line; then printf '%s\n' "$line" > "$HOME/unexpected"; fi
"#,
            )?;
            let args = [
                "--session-name=busy".into(),
                "--task=fixture".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            assert!(!Path::new("unexpected").try_exists()?);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "busy")?;
            let inbox = steering::session_path(&store, &session)?;
            assert!(!steering::has_pending(&inbox)?);
            Ok(())
        },
        |output| assert!(!output.contains("reflection makes an additional model request")),
    )
}

#[test]
fn failed_reload_preserves_the_active_manifest_for_the_next_explicit_task() -> Result<()> {
    exercise(
        None,
        &[
            ("Turn failed: 17", "/reload\r"),
            ("reload failed; previous plugins retained", "next task\r"),
            ("fixture reused", "/exit\r"),
        ],
        || {
            fs::write("api.json", "{}")?;
            let runner = mock_runner(
                r#"#!/bin/sh
while [ "$#" -gt 1 ] && [ "$1" != --plugins ]; do shift; done
[ "$1" = --plugins ] || exit 1
IFS= read -r active < "$2" || [ -n "$active" ] || exit 2
if [ ! -f "$HOME/first" ]; then
    printf '%s' "$active" > "$HOME/first"
    printf '%s\n' '{"plugins":"missing.json"}' > "$HOME/api.json"
    exit 17
fi
printf '%s' "$active" >> "$HOME/next"
printf 'fixture reused\n'
"#,
            )?;
            let args = [
                "--session-name=reload".into(),
                "--config=api.json".into(),
                "--task=setup".into(),
                "--no-logo".into(),
                "--no-statusline".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 0);
            let first = fs::read("first")?;
            let manifest: Value = serde_json::from_slice(&first)?;
            let hooks = manifest["hooks"].as_array().unwrap();
            assert!(hooks.iter().any(|hook| hook["module"] == "approval"));
            assert_eq!(fs::read("next")?, first);
            Ok(())
        },
        |output| assert!(!output.contains("plugins reloaded for next task")),
    )
}

fn closed_approval_worker() -> Result<String> {
    mock_runner(
        r#"#!/bin/sh
printf 'start\n' >> "$HOME/calls"
[ -f "$I_CONSOLE_OWNER_LEASE" ] || exit 2
printf '%s' "$I_CONSOLE_OWNER_LEASE" > "$HOME/lease"
exec 0<&-
printf '\036%s:tool-approval:13\036fixture pipe closed\n' "$I_APPROVAL_TOKEN" >&2
exec /bin/sleep 4
"#,
    )
}

#[test]
fn broken_approval_pipe_retires_only_the_worker_and_keeps_unconfirmed_inputs() -> Result<()> {
    exercise(
        None,
        &[
            ("fixture pipe closed", "/queue later\r/recover\r"),
            ("wait for the active turn", "/approve\r"),
            ("approval delivery failed", "\x15/approve\r"),
            ("no pending approval", "/exit\r"),
        ],
        || {
            let args = [
                "--session-name=pipe".into(),
                "--task=first".into(),
                "--ask".into(),
                "--no-logo".into(),
                closed_approval_worker()?,
            ];
            assert_eq!(run(&args)?, 130);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            assert!(!Path::new(&fs::read_to_string("lease")?).try_exists()?);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "pipe")?;
            let inbox = steering::session_path(&store, &session)?;
            let held = steering::settle(&inbox, &session, false)?;
            assert_eq!(held.len(), 2);
            assert_eq!(held[0]["text"], "first");
            assert_eq!(held[1]["text"], "later");
            assert!(!steering::has_pending(&inbox)?);
            Ok(())
        },
        |output| assert!(output.contains("review before retrying"), "{output}"),
    )
}

#[test]
fn broken_approval_pipe_when_steering_pauses_the_goal_without_applying_the_change() -> Result<()> {
    use i_protocol::harness::HarnessEvent as E;
    exercise(
        None,
        &[
            (
                "Ask before running tools",
                "/goal budget 2 - - inspect fixtures\r",
            ),
            ("fixture pipe closed", "/steer stay local\r"),
            ("approval delivery failed", "\x15/approve\r"),
            ("no pending approval", "/exit\r"),
        ],
        || {
            let args = [
                "--session-name=superseded".into(),
                "--ask".into(),
                "--no-logo".into(),
                closed_approval_worker()?,
            ];
            assert_eq!(run(&args)?, 130);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "superseded")?;
            let goal = goal::saved(&store, &session)?.unwrap();
            assert!(!goal.done);
            assert_eq!(goal.budget.unwrap().summary(), "requests 0/2");
            let latest = goal.latest.unwrap();
            assert_eq!(latest.status, "paused");
            assert_eq!(latest.detail, "approval delivery failed");
            let inbox = steering::session_path(&store, &session)?;
            let events = steering::timeline(&inbox)?;
            assert_eq!(
                events.iter().filter(|e| e.kind == E::UserSteering).count(),
                1
            );
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e.kind, E::GoalCompleted | E::GoalAmended))
            );
            let held = steering::settle(&inbox, &session, false)?;
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["text"], "stay local");
            assert!(!steering::has_pending(&inbox)?);
            Ok(())
        },
        |output| assert!(!output.contains("Approval superseded by new instructions")),
    )
}

#[test]
fn discarding_a_context_rejection_leaves_unstarted_work_held_across_the_next_turn() -> Result<()> {
    exercise(
        None,
        &[
            ("fixture at limit", "/queue independent\r/deny\r"),
            ("restored to draft; Enter sends", "\x15/restore --discard\r"),
            (
                "Discarded 1 previously restored draft",
                "/reflect assistant\r",
            ),
            ("fixture fresh lease", "/exit\r"),
        ],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf 'start\n' >> "$HOME/calls"
if [ -f "$HOME/lease" ]; then
    IFS= read -r previous < "$HOME/lease"
    [ ! -e "$previous" ]
    [ -f "$I_CONSOLE_OWNER_LEASE" ]
    printf '%s\n' "$*" > "$HOME/second"
    printf 'fixture fresh lease\n'
    exit 0
fi
printf '%s\n' "$I_CONSOLE_OWNER_LEASE" > "$HOME/lease"
printf '\036%s:tool-approval:42\036fixture at limit\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '\036%s:draft-context-limit\036' "$I_APPROVAL_TOKEN" >&2
exit 12
"#,
            )?;
            let args = [
                "--session-name=limited".into(),
                "--task=rejected".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 0);
            assert_eq!(fs::read_to_string("calls")?, "start\nstart\n");
            assert!(
                fs::read_to_string("second")?
                    .contains("--analyze reflection --analysis-role assistant")
            );
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "limited")?;
            let inbox = steering::session_path(&store, &session)?;
            let held = steering::recover_inputs(&inbox, &session)?;
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["text"], "independent");
            assert_ne!(held[0]["reviewed"], true);
            assert!(!steering::has_pending(&inbox)?);
            Ok(())
        },
        |output| assert!(!output.contains("reflection rejected")),
    )
}

#[test]
fn process_sigint_records_one_cancellation_and_recovers_each_input_once() -> Result<()> {
    use i_protocol::harness::HarnessEvent::CancellationRequested;
    exercise(
        None,
        &[("fixture before signal", "/queue unstarted\r/deny\r")],
        || {
            let runner = mock_runner(&format!(
                r#"#!/bin/sh
set -e
printf 'start\n' >> "$HOME/calls"
printf '\036%s:tool-approval:43\036fixture before signal\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
[ "$PPID" = "{}" ]
kill -s INT "$PPID"
IFS= read -r unexpected
"#,
                std::process::id()
            ))?;
            let args = [
                "--session-name=signal".into(),
                "--task=active".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "signal")?;
            let inbox = steering::session_path(&store, &session)?;
            let timeline = steering::timeline(&inbox)?;
            assert_eq!(
                timeline
                    .iter()
                    .filter(|e| e.kind == CancellationRequested)
                    .count(),
                1
            );
            let held = steering::recover_inputs(&inbox, &session)?;
            assert_eq!(held.len(), 2);
            assert_eq!(held[0]["text"], "active");
            assert_eq!(held[1]["text"], "unstarted");
            assert_eq!(steering::recover_inputs(&inbox, &session)?, held);
            assert!(!steering::has_pending(&inbox)?);
            assert_eq!(fs::read_to_string("calls")?, "start\n");
            Ok(())
        },
        |output| assert!(!output.contains("Turn failed:")),
    )
}

fn piped_step_limit(invalid: bool) -> Result<()> {
    isolated(
        Some("/continue never 2\n/queue second\n"),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "limit")?;
            let history = [
                json!({"role":"user","content":"first"}),
                json!({"role":"assistant","tool_calls":[{"id":"read","type":"function",
                    "function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":"read","content":"fixture"}),
            ];
            i_session::session_log::Writer::open(&session, &workspace)?
                .commit(&history, &Value::Null)?;
            // The first worker cannot finish until EOF closes its input, after /queue.
            let runner = mock_runner(
                r#"#!/bin/sh
for last do :; done
printf '%s\n' "$last" >> "$HOME/calls"
[ "$last" = first ] || exit 0
if IFS= read -r unexpected; then exit 91; fi
printf '\036%s:step-limit\036' "$I_APPROVAL_TOKEN" >&2
if [ -f "$HOME/invalid" ]; then printf '\036%s:invalid-response\036' "$I_APPROVAL_TOKEN" >&2; fi
exit 17
"#,
            )?;
            if invalid {
                File::create_new("invalid")?;
            }
            let args = [
                "--session-name=limit".into(),
                "--task=first".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, if invalid { 17 } else { 0 });
            let calls = fs::read_to_string("calls")?;
            assert_eq!(
                calls,
                if invalid {
                    "first\n"
                } else {
                    "first\nsecond\n"
                }
            );
            let inbox = steering::session_path(&store, &session)?;
            let held = steering::recover_inputs(&inbox, &session)?;
            // Even a dispatched second worker cannot acknowledge a draft without a commit.
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["text"], "second");
            let saved = i_session::session_log::inspect(&session)?;
            assert_eq!(saved["messages"], json!(history));
            assert!(saved["journal"].is_null());
            Ok(())
        },
        |text| assert!(text.contains("/continue · unavailable")),
    )
}

#[test]
fn piped_step_limit_drains_only_the_explicit_followup_after_a_closed_tool_batch() -> Result<()> {
    piped_step_limit(false)
}

#[test]
fn invalid_response_overrides_the_step_limit_even_after_a_closed_tool_batch() -> Result<()> {
    piped_step_limit(true)
}

// Successful local turns must commit their actual admission ID; otherwise the
// console correctly holds the original draft and will not auto-start any work.
fn commit_local_turn(name: &str, text: String) -> Result<()> {
    let workspace = env::current_dir()?;
    assert_eq!(
        env::var_os("I_TEST_CONSOLE_ROOT").as_deref(),
        Some(workspace.as_os_str())
    );
    assert_eq!(env::var_os("HOME").as_deref(), Some(workspace.as_os_str()));
    let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
    let session = resume_session(&store, name)?;
    let mut state = i_session::session_log::inspect(&session)?;
    let rows = state["messages"].as_array_mut().unwrap();
    let mut user = json!({"role":"user","content":text,"_i_local_input":true});
    steering::stamp_current(&mut user)?;
    assert!(user["_i_admission_id"].is_string());
    rows.push(user);
    rows.push(json!({"role":"assistant","content":"recorded"}));
    i_session::session_log::Writer::open(&session, &workspace)?.commit(rows, &Value::Null)?;
    steering::confirm_current(rows)
}

fn checkpointed(
    steps: &[(&str, &str)],
    script: &str,
    check: impl FnOnce(i32, &Path, &Path) -> Result<()>,
    transcript: impl FnOnce(&str),
) -> Result<()> {
    if let Ok(text) = env::var("I_TEST_CHECKPOINT") {
        return commit_local_turn("fixture", text);
    }
    exercise(
        None,
        steps,
        || {
            std::os::unix::fs::symlink(env::current_exe()?, "checkpoint")?;
            let runner = mock_runner(&format!(
                r#"#!/bin/sh
set -e
for last do :; done
if [ -z "$I_CONSOLE_GOAL_TOOLS" ]; then
    I_TEST_CHECKPOINT="$last" "$HOME/checkpoint" --exact '{}' >/dev/null
fi
{script}
"#,
                thread::current().name().unwrap()
            ))?;
            let args = [
                "--session-name=fixture".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            let code = run(&args)?;
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "fixture")?;
            let inbox = steering::session_path(&store, &session)?;
            assert!(steering::recover_inputs(&inbox, &session)?.is_empty());
            check(code, &store, &session)
        },
        transcript,
    )
}

#[test]
fn promoting_a_running_task_never_answers_approval_restarts_or_claims_completion() -> Result<()> {
    use i_protocol::harness::HarnessEvent as E;
    checkpointed(
        &[
            ("Ask before running tools", "inspect coverage\r"),
            ("fixture write approval", "/goal current\r"),
            ("finish approval or exit first", "/deny\r"),
            ("fixture ordinary turn continuing", "帮我转成/goal处理\r"),
            ("no matching goal request", "/goal current\r"),
            ("open goal exists", "/exit\r"),
        ],
        r#"printf '%s\n' "$last" >> "$HOME/calls"
[ -z "$I_CONSOLE_GOAL_TOOLS" ] || exit 81
notice="$I_CONSOLE_CANCEL_FILE.goal"
printf '\036%s:tool-approval:79\036fixture write approval\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
[ ! -e "$notice" ] || exit 82
printf 'fixture ordinary turn continuing\n'
# Wait for publication, not for a fixed delay. No further model request consumes it.
tries=0
while [ ! -f "$notice" ]; do
    [ "$tries" -lt 250 ] || exit 83
    tries=$((tries + 1))
    /bin/sleep 0.02
done
/bin/cp "$notice" "$HOME/notice"
"#,
        |code, store, session| {
            assert_eq!(code, 0);
            assert_eq!(fs::read_to_string("calls")?, "inspect coverage\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":79,"decision":"deny"})
            );
            let notice: String = serde_json::from_slice(&fs::read("notice")?)?;
            assert!(notice.starts_with("Session goal: inspect coverage\n"));
            let saved = goal::saved(store, session)?.unwrap();
            assert_eq!(saved.objective, "inspect coverage");
            assert!(!saved.done);
            assert_eq!(saved.latest.unwrap().status, "paused");
            let events = steering::timeline(&steering::session_path(store, session)?)?;
            assert_eq!(events.iter().filter(|e| e.kind == E::GoalPaused).count(), 1);
            assert!(!events.iter().any(|e| e.kind == E::GoalCompleted));
            Ok(())
        },
        |text| assert!(text.contains("current task continues without restarting")),
    )
}

#[test]
fn repeated_turns_stop_at_a_scoped_approval_and_cannot_restart_from_the_prompt() -> Result<()> {
    checkpointed(
        &[
            ("Ask before running tools", "/continue inspect 3\r"),
            ("fixture second approval", "/continue another 2\r"),
            ("/continue · unavailable", "/deny\r"),
            ("fixture denial received", "/continue status\r"),
            ("/continue · off", "/exit\r"),
        ],
        r#"printf '%s\n' "$last" >> "$HOME/calls"
if [ ! -f "$HOME/first" ]; then printf done > "$HOME/first"; exit 0; fi
printf '\036%s:tool-approval:49\036fixture second approval\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
printf 'fixture denial received\n'
"#,
        |code, _, _| {
            assert_eq!(code, 0);
            assert_eq!(fs::read_to_string("calls")?, "inspect\ninspect\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":49,"decision":"deny"})
            );
            Ok(())
        },
        |text| {
            assert!(text.contains("[/continue ×2]"));
            assert!(text.contains("[/continue ×1]"));
            assert!(!text.contains("[/continue ×0]"));
        },
    )
}

const PROPOSAL_WORKER: &str = r#"
if [ "$I_CONSOLE_GOAL_PROPOSAL" = 1 ]; then
    [ -z "$I_CONSOLE_GOAL_TOOLS" ]
    printf 'propose\n' >> "$HOME/calls"
    for text in '"/approve"' '"verify missing.fixture inspect only"' '"unexpected replacement"'; do
        printf '\036%s:goal-draft:%s\036' "$I_APPROVAL_TOKEN" "$text" >&2
    done
    exit 0
fi
[ "$I_CONSOLE_GOAL_TOOLS" = 1 ]
printf 'run\n' >> "$HOME/calls"
printf '%s\n' "$last" > "$HOME/prompt"
if [ "$revise" = 1 ]; then
    printf '\036%s:goal-revised\036' "$I_APPROVAL_TOKEN" >&2
    exit 0
fi
printf 'fixture goal worker\n'
IFS= read -r unexpected
"#;

#[test]
fn editing_a_paused_goal_keeps_budget_and_never_resubmits_its_previous_scope() -> Result<()> {
    checkpointed(
        &[
            ("Ask before running tools", "/goal edit\r"),
            (
                "pause an editable goal",
                "/goal --paused budget 2 - - receipts\r",
            ),
            ("Goal saved without starting", "/goal edit\r"),
            ("/goal edit receipts", " only\r"),
            (
                "Goal updated; budget and constraints retained",
                "/goal append\r",
            ),
            ("/goal append ", "check totals\r"),
            (
                "Goal extended; milestones retained",
                "/goal append check totals\r",
            ),
            ("Already appended; no changes", "/goal status\r"),
            ("requests 0/2", "/exit\r"),
        ],
        "printf started > \"$HOME/unexpected\"; exit 81",
        |code, store, session| {
            assert_eq!(code, 0);
            let saved = goal::saved(store, session)?.unwrap();
            assert_eq!(saved.objective, "receipts only\n\n+ check totals");
            assert_eq!(saved.latest.unwrap().status, "paused");
            assert!(!saved.done);
            assert_eq!(saved.budget.unwrap().summary(), "requests 0/2");
            assert!(!Path::new("unexpected").try_exists()?);
            Ok(())
        },
        |text| assert!(!text.contains("no open goal")),
    )
}

#[test]
fn live_approval_prevents_switching_forking_or_restoring_over_the_bound_task() -> Result<()> {
    checkpointed(
        &[
            ("Ask before running tools", "bound task\r"),
            ("fixture switch gate", "/new\r"),
            ("before switching sessions", "/resume fixture\r"),
            ("before switching sessions", "/fork --worktree extra\r"),
            ("before switching sessions", "/memory\r"),
            ("private memory can only be selected", "/goal edit\r"),
            ("pause an editable goal", "/deny\r"),
            ("fixture still bound", "/exit\r"),
        ],
        r#"printf '%s\n' "$last" >> "$HOME/calls"
printf '\036%s:tool-approval:93\036fixture switch gate\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
printf 'fixture still bound\n'
"#,
        |code, store, session| {
            assert_eq!(code, 0);
            assert_eq!(fs::read_to_string("calls")?, "bound task\n");
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":93,"decision":"deny"})
            );
            assert!(goal::saved(store, session)?.is_none());
            let log = i_session::session_log::inspect(session)?;
            assert_eq!(log["messages"].as_array().unwrap().len(), 2);
            assert_eq!(log["messages"][0]["content"], "bound task");
            Ok(())
        },
        |text| {
            assert!(!text.contains("[new session:"));
            assert!(!text.contains("[resumed session:"));
        },
    )
}

#[test]
fn goal_picker_cancel_and_abandoned_edits_preserve_the_paused_goal() -> Result<()> {
    checkpointed(
        &[
            (
                "Ask before running tools",
                "/goal --paused budget 2 - - check receipts\r",
            ),
            ("Goal saved without starting", "/goal\r"),
            // Page down to the last action, then accept the default (Cancel).
            ("Clear goal", "\x1b[6~\r"),
            ("Clear goal?", "\r"),
            ("Ctrl+P Open notes", "/goal\r"),
            ("Edit goal", "\x1b[6~\x1b[A\r"),
            ("/goal edit check receipts", "\x15/goal append\r"),
            ("/goal append ", "\x15/exit\r"),
        ],
        "printf started > \"$HOME/unexpected\"",
        |code, store, session| {
            assert_eq!(code, 0);
            let saved = goal::saved(store, session)?.expect("clear must default to Cancel");
            assert_eq!(saved.objective, "check receipts");
            assert_eq!(saved.latest.unwrap().status, "paused");
            assert_eq!(saved.budget.unwrap().summary(), "requests 0/2");
            assert!(!Path::new("unexpected").try_exists()?);
            Ok(())
        },
        |text| assert!(!text.contains("Goal cleared")),
    )
}

#[test]
fn goal_picker_clear_requires_explicit_confirmation_and_leaves_no_running_task() -> Result<()> {
    checkpointed(
        &[
            (
                "Ask before running tools",
                "/goal --paused retire old plan\r",
            ),
            ("Goal saved without starting", "/goal\r"),
            ("Clear goal", "\x1b[6~\r"),
            ("Clear goal?", "\x1b[B\r"),
            ("Goal cleared", "/goal edit\r"),
            ("pause an editable goal", "/goal\r"),
            ("New goal", "\r"),
            ("/goal ", "\x15/exit\r"),
        ],
        "printf started > \"$HOME/unexpected\"",
        |code, store, session| {
            assert_eq!(code, 0);
            assert!(goal::saved(store, session)?.is_none());
            assert!(!Path::new("unexpected").try_exists()?);
            Ok(())
        },
        |text| assert!(!text.contains("Goal started")),
    )
}

#[test]
fn reviewing_a_draft_from_a_pipe_never_creates_a_goal_or_submits_a_turn() -> Result<()> {
    isolated(
        Some("/goal review draft\n/goal · review draft\n/exit\n"),
        || {
            let runner = mock_runner("#!/bin/sh\nprintf called > \"$HOME/unexpected\"\n")?;
            let args = ["--session-name=review".into(), "--no-logo".into(), runner];
            let code = run(&args)?;
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = named_session(&store, "review")?;
            assert!(
                goal::saved(&store, &session)?.is_none(),
                "review saved a goal"
            );
            assert!(!Path::new("unexpected").try_exists()?);
            assert!(!session.try_exists()?);
            assert_eq!(code, 0);
            Ok(())
        },
        |text| assert_eq!(text.matches("no goal draft to review").count(), 2),
    )
}

#[test]
fn reviewing_a_draft_and_cancelling_preserves_it_after_an_invalid_save() -> Result<()> {
    checkpointed(
        &[
            ("Ask before running tools", "Should I create a goal?\r"),
            ("AI goal draft · not started", "/goal review draft\r"),
            ("Start draft", "\x1b"),
            ("Ctrl+P Open notes", "/goal --paused\r"),
            ("usage: /goal --paused TEXT", "/goal · review draft\r"),
            ("Edit draft", "\x1b[B\r"),
            ("/goal verify missing.fixture inspect only", "\x15/exit\r"),
        ],
        PROPOSAL_WORKER,
        |code, store, session| {
            assert_eq!(code, 0);
            assert_eq!(fs::read_to_string("calls")?, "propose\n");
            assert!(!Path::new("prompt").try_exists()?);
            assert!(goal::saved(store, session)?.is_none());
            Ok(())
        },
        |text| assert!(!text.contains("fixture goal worker")),
    )
}

#[test]
fn goal_picker_edit_and_discard_do_not_start_an_ai_proposal() -> Result<()> {
    checkpointed(
        &[
            ("Ask before running tools", "Should I create a goal?\r"),
            ("AI goal draft · not started", "/goal\r"),
            ("Edit draft", "\x1b[B\r"),
            ("/goal verify missing.fixture inspect only", "\x15/goal\r"),
            ("Discard draft", "\x1b[B\x1b[B\r"),
            ("Ctrl+P Open notes", "/goal\r"),
            ("New goal", "\x1b"),
            ("Ctrl+P Open notes", "/exit\r"),
        ],
        PROPOSAL_WORKER,
        |code, store, session| {
            assert_eq!(code, 0);
            assert_eq!(fs::read_to_string("calls")?, "propose\n");
            assert!(!Path::new("prompt").try_exists()?);
            assert!(goal::saved(store, session)?.is_none());
            Ok(())
        },
        |text| assert!(!text.contains("fixture goal worker")),
    )
}

#[test]
fn goal_picker_starts_only_the_reviewed_literal_and_pauses_the_bound_turn() -> Result<()> {
    use i_protocol::harness::HarnessEvent as E;
    checkpointed(
        &[
            ("Ask before running tools", "Should I create a goal?\r"),
            ("AI goal draft · not started", "/goal\r"),
            ("Start draft", "\r"),
            ("fixture goal worker", "/continue next 2\r"),
            ("/continue · unavailable", "/goal\r"),
            ("Pause goal", "\x1b[B\x1b[B\r"),
            ("goal paused; /goal resume to continue", "/exit\r"),
        ],
        PROPOSAL_WORKER,
        |code, store, session| {
            assert_eq!(code, 130);
            assert_eq!(fs::read_to_string("calls")?, "propose\nrun\n");
            let goal = goal::saved(store, session)?.unwrap();
            assert!(!goal.done && goal.verification.is_none());
            assert_eq!(goal.objective, "verify missing.fixture inspect only");
            assert!(fs::read_to_string("prompt")?.contains(&goal.objective));
            assert_eq!(goal.latest.unwrap().detail, "interrupted by user");
            let events = steering::timeline(&steering::session_path(store, session)?)?;
            let actions: Vec<_> = events
                .iter()
                .map(|e| e.kind)
                .filter(|e| {
                    matches!(
                        e,
                        E::GoalResumed | E::CancellationRequested | E::GoalCompleted
                    )
                })
                .collect();
            assert_eq!(actions, [E::GoalResumed, E::CancellationRequested]);
            Ok(())
        },
        |text| assert!(!text.contains("unexpected replacement")),
    )
}

#[test]
fn explicit_goal_start_does_not_trust_an_unmatched_revision_signal() -> Result<()> {
    use i_protocol::harness::HarnessEvent as E;
    checkpointed(
        &[
            (
                "Ask before running tools",
                "Use /goal for the plan and start it now.\r",
            ),
            ("no matching goal request", "/exit\r"),
        ],
        &format!("revise=1\n{PROPOSAL_WORKER}"),
        |code, store, session| {
            assert_eq!(code, 0);
            assert_eq!(fs::read_to_string("calls")?, "propose\nrun\n");
            let goal = goal::saved(store, session)?.unwrap();
            assert!(!goal.done);
            assert_eq!(goal.objective, "verify missing.fixture inspect only");
            assert_eq!(goal.latest.unwrap().status, "paused");
            let events = steering::timeline(&steering::session_path(store, session)?)?;
            assert_eq!(events.iter().filter(|e| e.kind == E::GoalPaused).count(), 1);
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e.kind, E::GoalAmended | E::GoalCompleted))
            );
            Ok(())
        },
        |text| {
            assert!(text.contains("AI goal created and started"));
            assert!(!text.contains("AI goal draft · not started"));
        },
    )
}

#[test]
fn an_amendment_never_promotes_or_replaces_an_existing_budgeted_goal() -> Result<()> {
    checkpointed(
        &[
            (
                "Ask before running tools",
                "Append to my goal and start it now\r",
            ),
            (
                "No editable goal",
                "/goal --paused budget 2 - - existing objective\r",
            ),
            (
                "Goal saved without starting",
                "Create a goal and start it now\r",
            ),
            ("open goal exists", "Append to my goal and start it now\r"),
            ("Amendment draft · not applied", "/goal\r"),
            ("Edit amendment draft", "\x1b[B\x1b[B\x1b[B\x1b[B\r"),
            ("missing.fixture inspect only", "\x15/exit\r"),
        ],
        PROPOSAL_WORKER,
        |code, store, session| {
            assert_eq!(code, 0);
            assert_eq!(fs::read_to_string("calls")?, "propose\npropose\npropose\n");
            let goal = goal::saved(store, session)?.unwrap();
            assert!(!goal.done && goal.documents.is_none());
            assert_eq!(goal.objective, "existing objective");
            assert_eq!(goal.budget.unwrap().summary(), "requests 0/2");
            assert_eq!(goal.latest.unwrap().status, "paused");
            Ok(())
        },
        |text| assert!(!text.contains("Goal running")),
    )
}

#[test]
fn invalid_and_missing_native_plugins_preserve_the_selection_and_leave_the_console_usable()
-> Result<()> {
    isolated(
        Some("/plugins disable chatgpt\n/plugins disable claude\n/exit\n"),
        || {
            let config = AppPaths::desktop()?.config_dir;
            fs::create_dir_all(&config)?;
            let file = config.join("native-plugins.json");
            let original = r#"{"chatgpt":"broken"}"#;
            fs::write(&file, original)?;
            assert_eq!(run(&["--no-logo".into(), "--bin=./unused".into()])?, 0);
            assert_eq!(fs::read_to_string(file)?, original);
            Ok(())
        },
        |text| {
            assert!(
                text.contains(
                    "Invalid native plugin record. The current connection was not changed."
                )
            );
            assert!(text.contains("[plugin operation failed: Plugin is not installed;"));
            assert_eq!(text.matches("[plugin operation failed:").count(), 1);
            assert!(text.contains("exit requested; queued follow-ups discarded"));
        },
    )
}

#[test]
fn inspecting_tools_and_changing_future_policy_never_answer_the_live_gate() -> Result<()> {
    checkpointed(
        &[
            ("Ask before running tools", "inspect\r"),
            ("Route detail?", "/tools\r"),
            (
                "resolve the current selection before opening",
                "/answer choose later\r",
            ),
            ("fixture write gate", "/approval auto\r"),
            ("current approval still needs", "/goal append blocked\r"),
            ("finish approval or exit first", "/deny\r"),
            ("fixture denied", "/tools\r"),
            ("Choose a recent tool call to inspect", "invalid\r"),
            ("select a tool call or enter its number", "#1\r"),
            ("recorded text", "/tools\r"),
            ("Choose a recent tool call to inspect", "/cancel\r/exit\r"),
        ],
        r#"printf '\036%s:tool-view:%s\036' "$I_APPROVAL_TOKEN" '{"type":"tool","name":"read","id":"r","arguments":"{}"}' >&2
printf '\036%s:tool-view:%s\036' "$I_APPROVAL_TOKEN" '{"type":"tool_result","id":"r","display":{"output":"recorded text","elapsed_ms":17}}' >&2
printf '\036%s:question:%s\036' "$I_APPROVAL_TOKEN" '{"question":"Route detail?"}' >&2
IFS= read -r answer
printf '%s\n' "$answer" > "$HOME/answer"
printf '\036%s:question-done\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s:tool-approval:51\036fixture write gate\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
printf 'fixture denied\n'
"#,
        |code, store, session| {
            assert_eq!(code, 0);
            assert!(goal::saved(store, session)?.is_none());
            assert_eq!(
                console_sessions::approval_mode(store, session)?.as_deref(),
                Some("auto")
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("answer")?)?,
                json!({"text":"choose later"})
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":51,"decision":"deny"})
            );
            Ok(())
        },
        |text| assert!(!text.contains("no pending approval")),
    )
}

#[test]
fn rejected_private_image_restores_the_caption_and_image_but_not_the_memory_grant() -> Result<()> {
    exercise(
        None,
        &[
            ("Ask before running tools", "/memory\r"),
            ("choose a private memory for the next task", "\r"),
            ("private memory attached: Image note", "check sample\x16"),
            ("[Image #1]", "\r"),
            ("restored to draft; Enter sends", "\r"),
            ("fixture received retry", "/exit\r"),
        ],
        || {
            clipboard_fixture(false)?;
            let note = crate::personal_memory::remember(
                &env::current_dir()?,
                "Image note".into(),
                "synthetic private body".into(),
            )?;
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf '%s\n' "$*" >> calls
while [ "$1" != --image ]; do shift; done
[ "$3" = -- ] && [ "$4" = 'check sample' ] && [ "$#" = 4 ] || exit 1
if [ ! -f first ]; then
    /bin/cat "$2" > first
    printf '\036%s:draft-context-limit\036' "$I_APPROVAL_TOKEN" >&2
    exit 12
fi
/bin/cat "$2" > second
printf 'fixture received retry\n'
"#,
            )?;
            assert_eq!(run(&["--no-logo".into(), "--ask".into(), runner])?, 0);
            let calls = fs::read_to_string("calls")?;
            let mut turns = calls.lines();
            assert!(
                turns
                    .next()
                    .unwrap()
                    .contains(&format!("--use-memory {}", note.id))
            );
            assert!(!turns.next().unwrap().contains("--use-memory"));
            assert!(turns.next().is_none());
            assert!(!calls.contains(&note.text));
            assert_eq!(fs::read("first")?, fs::read("sample.png")?);
            assert_eq!(fs::read("second")?, fs::read("first")?);
            assert!(fs::read_dir(".i/attachments")?.next().is_none());
            Ok(())
        },
        |text| {
            assert!(text.contains("private memory attached to this task only"));
            assert!(text.contains("private memory not restored; select it again"));
        },
    )
}

#[test]
fn changed_memory_destination_holds_the_image_until_the_user_resubmits() -> Result<()> {
    exercise(
        None,
        &[
            ("Ask before running tools", "/memory\r"),
            ("choose a private memory for the next task", "\x1b"),
            ("private memory selection cleared", "/memory\r"),
            ("choose a private memory for the next task", "\r"),
            ("private memory attached: Local note", "original\x16"),
            ("[Image #1]", "\r"),
            ("restored to draft; Enter sends", " revised\r"),
            ("fixture saw revised caption", "/exit\r"),
        ],
        || {
            crate::personal_memory::remember(
                &env::current_dir()?,
                "Local note".into(),
                "synthetic private body".into(),
            )?;
            clipboard_fixture(false)?;
            fs::write("target.json", r#"{"model":"original"}"#)?;
            // Place the configuration change exactly between selection and send.
            let paste = if cfg!(target_os = "macos") {
                "osascript"
            } else {
                "wl-paste"
            };
            fs::rename(paste, "copy-image")?;
            fs::write(
                paste,
                r#"#!/bin/sh
set -e
printf '%s' '{"model":"other"}' > target.json
exec ./copy-image "$@"
"#,
            )?;
            fs::set_permissions(paste, fs::Permissions::from_mode(0o700))?;
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf '%s\n' "$*" >> calls
while [ "$1" != --image ]; do shift; done
/bin/cat "$2" > received
printf '%s' "$4" > caption
printf 'fixture saw revised caption\n'
"#,
            )?;
            assert_eq!(
                run(&[
                    "--config=target.json".into(),
                    "--no-logo".into(),
                    "--ask".into(),
                    runner
                ])?,
                0
            );
            let calls = fs::read_to_string("calls")?;
            assert_eq!(calls.lines().count(), 1);
            assert!(!calls.contains("--use-memory"));
            assert_eq!(fs::read_to_string("caption")?, "original revised");
            assert_eq!(fs::read("received")?, fs::read("sample.png")?);
            assert!(fs::read_dir(".i/attachments")?.next().is_none());
            Ok(())
        },
        |text| {
            assert!(text.contains("model configuration changed; private memory was not attached"));
            assert!(!text.contains("private memory attached to this task only"));
        },
    )
}

#[test]
fn a_private_turn_cannot_persist_steering_or_replay_discarded_followups() -> Result<()> {
    exercise(
        None,
        &[
            ("Ask before running tools", "/memory\r"),
            ("choose a private memory for the next task", "\r"),
            ("private memory attached: Fixture note", "private job\r"),
            ("fixture private gate", "/questions\r"),
            ("No active non-private task", "/steer ignored\r"),
            ("private task; steering not saved or sent", "/queue later\r"),
            ("follow-up queued in memory only", "/exit\r"),
            ("exit requested; queued follow-ups discarded", "/deny\r"),
        ],
        || {
            let workspace = env::current_dir()?;
            let note = crate::personal_memory::remember(
                &workspace,
                "Fixture note".into(),
                "synthetic-only body".into(),
            )?;
            let runner = mock_runner(
                r#"#!/bin/sh
set -e
printf '%s\n' "$*" >> "$HOME/calls"
printf '\036%s:tool-approval:52\036fixture private gate\n' "$I_APPROVAL_TOKEN" >&2
IFS= read -r decision
printf '%s\n' "$decision" > "$HOME/decision"
"#,
            )?;
            let args = [
                "--session-name=private".into(),
                "--ask".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 0);
            let calls = fs::read_to_string("calls")?;
            assert_eq!(calls.lines().count(), 1);
            assert!(calls.contains(&format!("--use-memory {}", note.id)));
            assert!(!calls.contains(&note.text));
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read("decision")?)?,
                json!({"id":52,"decision":"deny"})
            );
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            let session = named_session(&store, "private")?;
            let inbox = steering::session_path(&store, &session)?;
            assert!(!session.try_exists()?);
            let events = steering::timeline(&inbox)?;
            assert_eq!(events.len(), 1);
            assert_eq!(
                events[0].kind,
                i_protocol::harness::HarnessEvent::UserMessage
            );
            assert_eq!(events[0].sequence, 1);
            assert!(events[0].consumed && !events[0].interrupts);
            let raw = fs::read_to_string(&inbox)?;
            for body in ["private job", "ignored", "later", &note.text, &note.id] {
                assert!(!raw.contains(body));
            }
            let persisted: Value = serde_json::from_str(&raw)?;
            assert_eq!(persisted["items"], json!([]));
            for key in ["held", "followups", "revision", "admission"] {
                assert!(persisted.get(key).is_none());
            }
            assert!(steering::recover_inputs(&inbox, &session)?.is_empty());
            Ok(())
        },
        |text| assert!(!text.contains("synthetic-only body")),
    )
}

#[test]
fn piped_recovery_and_debug_controls_never_launch_a_task_or_create_a_checkpoint() -> Result<()> {
    isolated(
        Some(concat!(
            "/recover\n/restore\n/restore --discard\n/steer\n/supplement\n",
            "/model fleet\n/share status\n/network status\n/network stats\n/network raw\n",
            "/debug record\n/net on\n/reload extra\n/reload\n/recover\n/exit\n"
        )),
        || {
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = named_session(&store, "unsent")?;
            fs::write(
                "i",
                r#"#!/bin/sh
[ "$#" = 2 ] && [ "$1" = --check-plugins ] && [ -s "$2" ] || exit 1
printf 'checked\n' >> "$HOME/validation"
printf '%s\n' '{"tools":[],"hooks":[]}'
"#,
            )?;
            fs::set_permissions("i", fs::Permissions::from_mode(0o700))?;
            let runner = mock_runner("#!/bin/sh\nprintf called > \"$HOME/unexpected\"\n")?;
            let args = ["--session-name=unsent".into(), "--no-logo".into(), runner];
            assert_eq!(run(&args)?, 0);
            assert_eq!(fs::read_to_string("validation")?, "checked\n");
            assert!(!session.try_exists()?);
            assert!(!Path::new("unexpected").try_exists()?);
            Ok(())
        },
        |text| {
            assert_eq!(text.matches("no saved checkpoint").count(), 2, "{text}");
            assert_eq!(text.matches("No managed network attempts").count(), 2);
            for note in [
                "no held queued work",
                "Discarded 0 previously restored",
                "usage: /steer TEXT",
                "No active non-private task",
                "fleet.json not configured · routing off",
                "Share requires an interactive workspace session",
                "usage: /network",
                "dashboard requires an interactive terminal",
                "network inspection requires an interactive terminal",
                "usage: /reload",
                "plugins reloaded for next task",
            ] {
                assert!(text.contains(note), "missing {note}: {text}");
            }
        },
    )
}

#[test]
fn saved_markdown_inspection_uses_reply_indexes_without_starting_a_turn() -> Result<()> {
    exercise(
        None,
        &[
            ("Ctrl+P Open notes", "/raw 0\r"),
            ("usage: /copy", "/raw 1 2\r"),
            ("usage: /copy", "/raw 3\r"),
            ("no such saved reply", "/raw 2\r"),
            ("first-markdown", "\x1b"),
            ("Ctrl+P Open notes", "/raw\r"),
            ("last-markdown", "\x1b"),
            ("Ctrl+P Open notes", "/task show\r"),
            ("no active task card", "\x1b"),
            ("Ctrl+P Open notes", "/exit\r"),
        ],
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "inspect")?;
            i_session::session_log::Writer::open(&session, &workspace)?.commit(
                &[
                    json!({"role":"system","content":"rules"}),
                    json!({"role":"user","content":"review"}),
                    json!({"role":"assistant","content":"**first-markdown**"}),
                    json!({"role":"user","content":"continue"}),
                    json!({"role":"assistant","content":"**last-markdown**"}),
                    json!({"role":"assistant","content":"check only", "_i_verification":true}),
                ],
                &Value::Null,
            )?;
            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/unexpected\"\nexit 1\n")?;
            assert_eq!(
                run(&["--session-name=inspect".into(), "--no-logo".into(), runner])?,
                0
            );
            assert!(!Path::new("unexpected").try_exists()?);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            Ok(())
        },
        |text| assert!(text.contains("Raw Markdown")),
    )
}

#[test]
fn piped_inspection_and_failed_task_card_changes_do_not_modify_the_checkpoint() -> Result<()> {
    isolated(
        Some(concat!(
            "/raw\n/copy 1\n/task set\n/task set --flag name.json\n",
            "/task clear\n/task show\n/exit\n"
        )),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "cards")?;
            goal::ensure_checkpoint(&session, &workspace)?;
            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner(
                r#"#!/bin/sh
printf '%s\n' "$@" >> "$HOME/actions"
[ "$1" = --task-card ] && [ "$2" = clear ]
"#,
            )?;
            assert_eq!(
                run(&["--session-name=cards".into(), "--no-logo".into(), runner])?,
                0
            );
            let prefix = format!(
                "--dir\n{}\n--session\n{}\n",
                workspace.display(),
                session.display()
            );
            assert_eq!(
                fs::read_to_string("actions")?,
                format!(
                    "--task-card\nset\n{prefix}--task-card-file\n{}/--flag name.json\n--task-card\nclear\n{prefix}",
                    workspace.display()
                )
            );
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            Ok(())
        },
        |text| {
            assert_eq!(
                text.matches("requires a local interactive terminal")
                    .count(),
                2
            );
            assert!(text.contains("usage: /task"));
            assert!(text.contains("task card not changed"));
            assert!(text.contains("task card cleared"));
            assert!(!text.contains("task card saved"));
        },
    )
}

#[test]
fn piped_export_errors_are_local_and_keep_the_saved_checkpoint() -> Result<()> {
    isolated(
        Some("/export preview first\n/export save report.md second\n/export\n/recover\n/exit\n"),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "evidence")?;
            goal::ensure_checkpoint(&session, &workspace)?;
            let before = i_session::session_log::inspect(&session)?;
            let runner = mock_runner(
                r#"#!/bin/sh
printf '%s\n' "$@" >> "$HOME/exports"
case "$*" in
  *--export-evidence=first) printf 'preview ready\n' ;;
  *--export-evidence=second) /bin/rm "$0"; printf 'destination occupied\n' >&2; exit 1 ;;
  *) exit 2 ;;
esac
"#,
            )?;
            let args = ["--session-name=evidence".into(), "--no-logo".into(), runner];
            assert_eq!(run(&args)?, 0);
            let recorded = fs::read_to_string("exports")?;
            let common = format!(
                "--dir\n{}\n--session\n{}\n--session-export\n",
                workspace.display(),
                session.display()
            );
            assert_eq!(
                recorded,
                format!(
                    "{common}--export-evidence=first\n{common}--export-to\nreport.md\n--export-evidence=second\n"
                )
            );
            assert!(!Path::new("report.md").try_exists()?);
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            Ok(())
        },
        |text| {
            assert_eq!(text.matches("preview ready").count(), 1);
            assert!(text.contains("local command failed: destination occupied"));
            assert!(text.contains("could not start local command"));
        },
    )
}

#[test]
fn piped_memory_selection_never_turns_invalid_choices_or_local_controls_into_tasks() -> Result<()> {
    isolated(
        Some(concat!(
            "/memory\n0\n999\n/cancel\n/memory\n1\n/memory clear\n",
            "/config\n/usage bad\n/meter\n/cache extra\n/agent solo\n/agent\n/fleet absent\n",
            "/rename\n/rename Local review\n/exit\n"
        )),
        || {
            let workspace = env::current_dir()?;
            let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "controls")?;
            goal::ensure_checkpoint(&session, &workspace)?;
            let before = i_session::session_log::inspect(&session)?;
            crate::personal_memory::remember(
                &workspace,
                "Local note".into(),
                "fixture body".into(),
            )?;
            let runner = mock_runner("#!/bin/sh\nprintf started > \"$HOME/unexpected\"\n")?;
            let args = ["--session-name=controls".into(), "--no-logo".into(), runner];
            assert_eq!(run(&args)?, 0);
            assert!(!Path::new("unexpected").try_exists()?);
            assert_eq!(
                console_sessions::explicit_title(&store, &session).as_deref(),
                Some("Local review")
            );
            assert_eq!(
                i_services::fleet::mode::Preference::load(Some(&session))?.as_str(),
                "solo"
            );
            assert_eq!(i_session::session_log::inspect(&session)?, before);
            Ok(())
        },
        |text| {
            assert_eq!(text.matches("enter a listed memory number").count(), 2);
            assert_eq!(text.matches("private memory selection cleared").count(), 2);
            assert!(text.contains("private memory attached: Local note"));
            assert!(!text.contains("fixture body"));
            assert!(text.contains("config requires an interactive terminal"));
            assert!(text.contains("usage: /usage"));
            assert!(text.contains("usage: /meter or /cache"));
            assert!(text.contains("Fleet unavailable"));
            assert!(text.contains("usage: /rename TITLE"));
        },
    )
}

#[test]
fn exit_interrupts_an_unanswerable_decision_without_fabricating_a_reply() -> Result<()> {
    use i_protocol::harness::HarnessEvent as E;
    exercise(
        None,
        &[("fixture waiting for answers", "/queue discard\r/exit\r")],
        || {
            let runner = mock_runner(
                r#"#!/bin/sh
printf 'started\n' >> "$HOME/calls"
printf '\036%s:async-question:%s\036' "$I_APPROVAL_TOKEN" '{"id":"11111111111111111111111111111111","question":"Proceed?","kind":"decision"}' >&2
printf '\036%s:await-answers\036fixture waiting for answers\n' "$I_APPROVAL_TOKEN" >&2
if IFS= read -r answer; then printf '%s' "$answer" > "$HOME/unexpected"; fi
"#,
            )?;
            let args = [
                "--session-name=waiting".into(),
                "--task=inspect".into(),
                "--no-logo".into(),
                runner,
            ];
            assert_eq!(run(&args)?, 130);
            assert_eq!(fs::read_to_string("calls")?, "started\n");
            assert!(!Path::new("unexpected").try_exists()?);
            let (_, store) = AppPaths::desktop()?.workspace(&env::current_dir()?, None)?;
            let session = resume_session(&store, "waiting")?;
            let inbox = steering::session_path(&store, &session)?;
            let events = steering::timeline(&inbox)?;
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == E::CancellationRequested)
                    .count(),
                1
            );
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e.kind, E::QuestionAnswered | E::QuestionSkipped))
            );
            let held = steering::recover_inputs(&inbox, &session)?;
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["text"], "inspect");
            Ok(())
        },
        |text| assert!(text.contains("exit requested; queued follow-ups discarded")),
    )
}
