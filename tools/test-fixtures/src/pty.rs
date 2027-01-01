#[cfg(unix)]
fn pointer_row(drawn: &str, label: &str) -> Option<usize> {
    // A PTY read can stop between a redraw's label and its caret restore.
    // Never use a cursor position from a previous occurrence of that label.
    let (_, tail) = drawn.rsplit_once(label)?;
    let (before_column, _) = tail.rsplit_once("\x1b[3G")?;
    let up = before_column
        .rsplit_once("\x1b[")
        .and_then(|(_, movement)| movement.strip_suffix('A'))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0);
    Some(29 + up - before_column.matches("\r\n").count())
}

#[cfg(unix)]
fn latest_view(output: &str) -> &str {
    // A single read can include both sides of the console's erase-to-end redraw.
    output
        .rsplit_once("\x1b[0J")
        .map_or(output, |(_, view)| view)
}

#[cfg(unix)]
#[test]
fn summary_does_not_inherit_arguments_from_an_erased_view() {
    let details = "Arguments:\r\nORIGINAL\r\n\x1b[3G";
    let summary = "▾ [Changes] notes.txt\r\n+ REPLACED\r\n\x1b[3G";
    let both = format!("{details}\r\x1b[0J{summary}");
    assert!(!latest_view(&both).contains("Arguments:"));
    assert_eq!(latest_view(&both), summary);
    // A stale summary must not make an incomplete redraw look ready either.
    let partial = format!("{both}\r\x1b[0J▾ [Changes] notes.txt");
    assert!(!latest_view(&partial).contains("+ REPLACED"));
    let leaked = format!("{both}\r\x1b[0J{details}{summary}");
    assert!(latest_view(&leaked).contains("Arguments:"));
    assert_eq!(latest_view(details), details);
}

#[cfg(unix)]
#[test]
fn pointer_waits_for_the_latest_rows_caret_across_pty_reads() {
    let first = "▸ Changes\r\n\x1b[3G";
    let redraw = "▸ Changes\r\nnotes\r\n\x1b[2A\x1b[3G";
    assert_eq!(pointer_row(first, "▸ Changes"), Some(28));
    let mut frame = format!("{first}{redraw}");
    for end in first.len() + "▸ Changes".len()..frame.len() {
        assert_eq!(pointer_row(&frame[..end], "▸ Changes"), None);
    }
    frame.push_str("\x1b]7501;state=idle\x1b\\");
    assert_eq!(pointer_row(&frame, "▸ Changes"), Some(29));
    assert_eq!(pointer_row(&frame, "Edited notes.txt"), None);
}

#[cfg(unix)]
pub fn run(binary: &str) {
    use std::{
        fs::{self, File},
        io::Write,
        os::fd::{AsRawFd, FromRawFd},
        os::unix::fs::PermissionsExt,
        path::Path,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    struct Console {
        master: File,
        child: std::process::Child,
    }
    impl Drop for Console {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    impl Console {
        fn read(&mut self, duration: Duration) -> Vec<u8> {
            let end = Instant::now() + duration;
            let mut output = Vec::new();
            while Instant::now() < end {
                let mut descriptor = libc::pollfd {
                    fd: self.master.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let remaining = end.saturating_duration_since(Instant::now());
                // The descriptor remains owned by self throughout poll/read.
                if unsafe { libc::poll(&mut descriptor, 1, remaining.as_millis().max(1) as i32) }
                    <= 0
                {
                    break;
                }
                let mut bytes = [0u8; 65536];
                let count =
                    unsafe { libc::read(descriptor.fd, bytes.as_mut_ptr().cast(), bytes.len()) };
                if count <= 0 {
                    break;
                }
                output.extend_from_slice(&bytes[..count as usize]);
            }
            output
        }
        fn send(&mut self, bytes: &[u8]) -> String {
            self.master.write_all(bytes).unwrap();
            String::from_utf8_lossy(&self.read(Duration::from_millis(250))).into_owned()
        }
        fn await_cursor_report(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut output = Vec::new();
            while !output.windows(4).any(|bytes| bytes == b"\x1b[6n") {
                assert!(Instant::now() < deadline, "cursor report not requested");
                output.extend(self.read(Duration::from_millis(10)));
            }
        }
        #[track_caller]
        fn expect(&mut self, bytes: &[u8], ready: impl Fn(&str) -> bool) -> String {
            self.master.write_all(bytes).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut output = Vec::new();
            loop {
                output.extend(self.read(Duration::from_millis(250)));
                let text = String::from_utf8_lossy(&output);
                if ready(&text) {
                    return text.into_owned();
                }
                assert!(
                    Instant::now() < deadline,
                    "console response timed out for {bytes:?}: {text}"
                );
            }
        }
        fn click(
            &mut self,
            drawn: &str,
            label: &str,
            column: usize,
            ready: impl Fn(&str) -> bool,
        ) -> String {
            self.pointer(drawn, label, column, "0", 'm', ready)
        }
        fn fixed_click(
            &mut self,
            drawn: &str,
            label: &str,
            column: usize,
            ready: impl Fn(&str) -> bool,
        ) -> String {
            let before = drawn.rsplit_once(label).unwrap().0;
            let origin = before.rsplit_once("\x1b[2K").unwrap().0;
            let row = origin
                .rsplit_once("\x1b[")
                .unwrap()
                .1
                .strip_suffix(";1H")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            self.expect(
                format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").as_bytes(),
                ready,
            )
        }
        fn pointer(
            &mut self,
            drawn: &str,
            label: &str,
            column: usize,
            button: &str,
            suffix: char,
            ready: impl Fn(&str) -> bool,
        ) -> String {
            let row = pointer_row(drawn, label).expect("complete pointer frame");
            let mut input = String::new();
            if button == "0" {
                input.push_str(&format!("\x1b[<0;{column};{row}M"));
            }
            input.push_str(&format!("\x1b[<{button};{column};{row}{suffix}"));
            self.expect(input.as_bytes(), ready)
        }
    }
    // A successful mock worker must persist the actual admission, otherwise the
    // console correctly retains an uncommitted draft and refuses /resume.
    if binary == "--save-admission" {
        use serde_json::{Value, json};
        let args = std::env::args().skip(3).collect::<Vec<_>>();
        let session = args.windows(2).find(|pair| pair[0] == "--session").unwrap();
        let path = Path::new(&session[1]);
        let workspace = std::env::current_dir().unwrap();
        assert!(path.starts_with(workspace.join("data/workspaces")));
        let inbox = std::env::var_os("I_CONSOLE_STEERING_INBOX").unwrap();
        let inbox: Value = serde_json::from_slice(&fs::read(inbox).unwrap()).unwrap();
        let receipt = &inbox["admission"];
        assert_eq!(receipt["text"], args.last().unwrap().as_str());
        let mut state: Value = if receipt["start"] == 0 {
            json!({"version":1, "workspace":workspace, "messages":[]})
        } else {
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
        };
        state["messages"].as_array_mut().unwrap().push(json!({
            "role":"user", "content":receipt["text"],
            "_i_local_input":true, "_i_admission_id":receipt["id"]
        }));
        fs::write(path, state.to_string()).unwrap();
        return;
    }
    let binary = Path::new(binary)
        .canonicalize()
        .expect("build i-plugins before the PTY test");
    let root = tempfile::tempdir().unwrap();
    let backend = root.path().join("questions");
    fs::write(&backend, r#"#!/bin/sh
[ "$I_CONSOLE_QUESTIONS" = 1 ] || exit 1
"$I_PTY_FIXTURE" console-menu-pty --save-admission "$@" || exit 1
case "$*" in
*'Show tool details'*)
printf '\036%s:tool-view:%s\036' "$I_APPROVAL_TOKEN" '{"type":"step","step":3}' >&2
printf '\036%s:tool-view:%s\036' "$I_APPROVAL_TOKEN" '{"type":"tool","id":"edit-1","name":"edit","arguments":"{\"path\":\"notes.txt\",\"edits\":[{\"old\":\"ORIGINAL\",\"new\":\"REPLACED\"}]}"}' >&2
printf '\036%s:tool-view:%s\036' "$I_APPROVAL_TOKEN" '{"type":"tool_result","id":"edit-1","display":{"output":"Edited notes.txt","diff":{"path":"notes.txt","rows":[{"kind":"remove","old":2,"text":"ORIGINAL"},{"kind":"add","new":2,"text":"REPLACED"},{"kind":"context","old":3,"new":3,"text":"first context line"},{"kind":"context","old":4,"new":4,"text":"second context line"},{"kind":"context","old":5,"new":5,"text":"third context line"}]}}}' >&2
sleep 0.15
printf 'Tool transcript marker.\n'
exit 0 ;;
*'Finish without tools'*)
printf 'No tools needed.\n'
exit 0 ;;
*'Show activity phases'*)
for tool in read edit shell; do
  printf '\036%s:tool-name:%s\036' "$I_APPROVAL_TOKEN" "$tool" >&2
  sleep 0.6
  printf '\036%s:tool-done:600\036' "$I_APPROVAL_TOKEN" >&2
done
printf '\036%s:retry:8:response_transport_uncertain:4\036' "$I_APPROVAL_TOKEN" >&2
sleep 0.6
printf '\036%s:retry-done\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s:model\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s:writing:123\036' "$I_APPROVAL_TOKEN" >&2
sleep 0.6
printf '\036%s:model-done\036' "$I_APPROVAL_TOKEN" >&2
printf 'Activity complete.\n'
exit 0 ;;
*'Wait for model clock'*)
printf '\036%s:tool-view:%s\036' "$I_APPROVAL_TOKEN" '{"type":"step","step":42}' >&2
printf '\036%s:tool-done:90\036' "$I_APPROVAL_TOKEN" >&2
printf '\036%s:model\036' "$I_APPROVAL_TOKEN" >&2
# Keep the model running until the test has inspected the live context.
# Bound the wait in case the PTY driver exits early.
n=0
while [ ! -f "$HOME/finish-model-clock" ]; do
  n=$((n + 1))
  [ "$n" -le 300 ] || exit 1
  sleep 0.05
done
printf '\036%s:model-done\036' "$I_APPROVAL_TOKEN" >&2
printf 'Model clock finished.\n'
exit 0 ;;
*'Show scroll history'*)
n=1
while [ "$n" -le 60 ]; do
  printf 'history line %02d\n' "$n"
  n=$((n + 1))
done
exit 0 ;;
esac
case "$*" in
*'Ask for text'*) printf '\036%s:question:%s\036' "$I_APPROVAL_TOKEN" '{"question":"Which route?"}' >&2 ;;
*)
printf '\036%s:question:%s\036' "$I_APPROVAL_TOKEN" '{"question":"Choose a route","options":["Short","Scenic"]}' >&2
;;
esac
IFS= read -r response || exit 1
case "$*" in
*'Ask for details'*) [ "$response" = '{"choice":1,"text":"quiet"}' ] || exit 1 ;;
*'Ask for text'*) [ "$response" = '{"text":"custom route"}' ] || exit 1 ;;
*) [ "$response" = '{"choice":1}' ] || exit 1 ;;
esac
printf '\036%s:question-done\036' "$I_APPROVAL_TOKEN" >&2
printf 'Saved choice.\n'
"#).unwrap();
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o700)).unwrap();
    let mut master = -1;
    let mut slave = -1;
    let mut size = libc::winsize {
        ws_row: 30,
        ws_col: 110,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // openpty initializes two new owned descriptors on success.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut size,
            )
        },
        0
    );
    let master = unsafe { File::from_raw_fd(master) };
    let slave = unsafe { File::from_raw_fd(slave) };
    let color = std::env::var_os("I_TEST_CONSOLE_COLOR").is_some();
    let fixed = std::env::var_os("I_TEST_CONSOLE_FIXED").is_some();
    let model_fixture = std::env::var("I_TEST_FIXTURE_SHA256")
        .ok()
        .filter(|_| !fixed);
    if let Some(hash) = &model_fixture {
        let config = root.path().join("config");
        let data = root.path().join("data");
        let plugin = data.join("model-fixture");
        let credentials = data.join("mock-credentials");
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(&credentials).unwrap();
        fs::copy(std::env::current_exe().unwrap(), &plugin).unwrap();
        let plugin = plugin.canonicalize().unwrap();
        let credentials = credentials.canonicalize().unwrap();
        fs::write(
            config.join("native-plugins.json"),
            serde_json::json!({
                "chatgpt": {"enabled": true, "executable": "model-fixture", "sha256": hash}
            })
            .to_string(),
        )
        .unwrap();
        fs::write(config.join("config.json"), serde_json::json!({
            "model": "fixture-model",
            "provider": {"managed_connection": "chatgpt", "completion": "plugin", "exec": [plugin.to_str().unwrap(), "--data-dir", credentials.to_str().unwrap(), "worker"]}
        }).to_string()).unwrap();
    }
    let mut command = Command::new(binary);
    command
        .args(["console", "--no-logo", "--bin"])
        .arg(backend)
        .arg("-C")
        .arg(root.path())
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("LC_ALL", "en_US.UTF-8")
        .env("I_LANG", "en")
        .env("TERM", "xterm-256color")
        .env("TERM_PROGRAM", "pty-fixture")
        .env("I_OFFLINE_RATES", "1")
        .env("I_PTY_FIXTURE", std::env::current_exe().unwrap())
        .env_remove("ZELLIJ")
        .env("I_FIXED_COMPOSER", if fixed { "auto" } else { "0" })
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    if color {
        command.env_remove("NO_COLOR");
    } else {
        command.env("NO_COLOR", "1");
    }
    for (key, name) in [
        ("I_CONFIG_DIR", "config"),
        ("I_DATA_DIR", "data"),
        ("I_CACHE_DIR", "cache"),
        ("I_RUNTIME_DIR", "runtime"),
    ] {
        command.env(key, root.path().join(name));
    }
    let child = command.spawn().unwrap();
    let mut console = Console { master, child };
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut startup = Vec::new();
    let mut dock_ready = false;
    while !(startup
        .windows(b"\x1b[?2004h".len())
        .any(|bytes| bytes == b"\x1b[?2004h")
        && String::from_utf8_lossy(&startup).contains("[auto]")
        && startup.ends_with(if fixed {
            b"\x1b[29;3H"
        } else {
            b"\x1b[1A\x1b[3G"
        }))
    {
        assert!(
            Instant::now() < deadline,
            "console did not become ready: {}",
            String::from_utf8_lossy(&startup)
        );
        startup.extend(console.read(Duration::from_millis(25)));
        if !dock_ready && startup.windows(4).any(|bytes| bytes == b"\x1b[6n") {
            console.master.write_all(b"\x1b[2;1R").unwrap();
            dock_ready = true;
        }
    }
    assert!(startup.windows(8).any(|bytes| bytes == b"\x1b[?1002h"));
    if fixed {
        assert!(startup.windows(8).any(|bytes| bytes == b"\x1b[?1049h"));
        assert!(!dock_ready);
        let clock = console.expect(b"Wait for model clock\r", |text| {
            text.split_once("Turn(42) ")
                .is_some_and(|(_, steps)| steps.contains(" · Thinking 00:02"))
        });
        assert!(!clock.contains("[Thinking]"), "{clock}");
        // The turn starts before the backend reports step 42 and starts the model clock.
        let turns = clock.replace("Turn(42) ", "Turn ");
        let mut turn_ticks = turns.split("Turn ").skip(1);
        let mut model_ticks = clock.split("Turn(42) ").skip(1);
        for seconds in 0..=2 {
            let turn = format!("00:{seconds:02} · Thinking ");
            let model = format!(" · Thinking 00:{seconds:02}");
            assert!(turn_ticks.any(|tick| tick.starts_with(&turn)), "{clock}");
            assert!(model_ticks.any(|tick| tick.contains(&model)), "{clock}");
        }
        let context = console.expect(b"/context\r", |text| {
            text.contains("Context estimate: unknown") && text.contains("Enter / Esc close")
        });
        assert!(!context.contains("finish the task and resolve queued work first"));
        console.send(b"\x1b");
        fs::write(root.path().join("finish-model-clock"), b"").unwrap();
        console.expect(b"", |text| {
            text.contains("Model clock finished.")
                && text.contains("[Turn finished]")
                && text.contains("Tool 90ms")
        });
        let activity = console.expect(b"Show activity phases\r", |text| {
            text.contains("Activity complete.") && text.contains("[Turn finished]")
        });
        let mut tail = activity.as_str();
        for marker in [
            "Reading 00:00",
            "Editing 00:00",
            "Running 00:00",
            "possible duplicate charge",
            "Esc ×2",
            "Writing 00:00 · 123 chars",
        ] {
            tail = tail
                .split_once(marker)
                .unwrap_or_else(|| panic!("missing {marker}: {activity}"))
                .1;
        }
        console.expect(b"Ask for text\r", |text| {
            text.contains("Which route?") && text.contains("Waiting for your answer")
        });
        console.expect(b"custom route\r", |text| {
            text.contains("Saved choice.") && text.contains("[Turn finished]")
        });
        console.expect(b"Ask for details\r", |text| text.contains("> A. Short"));
        console.expect(b"B: quiet\r", |text| {
            text.contains("Saved choice.") && text.contains("[Turn finished]")
        });
        console.expect(b"Show scroll history\r", |text| {
            text.contains("history line 60") && text.contains("[Turn finished]")
        });
        console.expect(b"draft", |text| text.contains("> draft"));
        let frame = console.expect(b"\x1b[<64;2;1M", |text| {
            text.contains("history line 56")
                && text.contains("\x1b[29;8H")
                && text.contains("Back to bottom")
        });
        assert!(!frame.contains("history line 60"), "{frame}");
        assert!(
            frame.contains("\x1b[?2026h") && frame.ends_with("\x1b[29;8H\x1b[?2026l"),
            "{frame}"
        );
        console.expect(b"\x14", |text| text.contains("\x1b[?1000l"));
        console.expect(b"\x1b[1;5F", |text| {
            text.contains("history line 60") && text.contains("\x1b[29;8H")
        });
        let store = fs::read_dir(root.path().join("data/workspaces"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let sessions = store.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let messages = (1..=12).flat_map(|n| [
            serde_json::json!({"role":"user","content":format!("Saved task {n:02}")}),
            serde_json::json!({"role":"assistant","content":format!("Saved answer {n:02}")}),
            serde_json::json!({"role":"tool","content":"INTERNAL_TOOL_FIELD"}),
        ]).collect::<Vec<_>>();
        fs::write(
            sessions.join("before.json"),
            serde_json::json!({
                "version": 1,
                "workspace": fs::canonicalize(root.path()).unwrap(),
                "messages": messages,
            })
            .to_string(),
        )
        .unwrap();
        let resume = console.expect(b"\x15/resume before\r", |text| {
            text.contains("Saved task 09") && text.contains("Saved answer 12")
        });
        assert!(
            !resume.contains("Saved task 08") && !resume.contains("INTERNAL_TOOL_FIELD"),
            "{resume}"
        );
        assert!(
            resume.contains("\x1b[38;5;254;48;5;238m> Saved task 09\x1b[K"),
            "{resume}"
        );
        assert!(resume.contains("\x1b[2KSaved answer 12"), "{resume}");
        console.expect(b"\x14", |text| text.contains("\x1b[?1002h"));
        console.expect(b"\x1b[<64;2;1M", |text| {
            text.contains("Saved task 07") && text.contains("Saved answer 08")
        });
        console.expect(b"\x1b[<64;2;1M", |text| {
            text.contains("Saved answer 06") && text.contains("Saved answer 08")
        });
        console.expect(b"\x1b[5~", |text| text.contains("Saved task 01"));
        console.expect(b"\x1b[6~\x1b[6~", |text| text.contains("Saved answer 12"));
        let expanded = console.expect(b"Show tool details\r", |text| {
            text.contains("Changes: notes.txt")
                && text.contains("- ORIGINAL")
                && text.contains("+ REPLACED")
                && text.contains("[Turn finished]")
        });
        let item = console.fixed_click(&expanded, "▾ Step 3 · #1 edit", 5, |text| {
            text.contains("▸ #1 edit")
        });
        let collapsed = console.fixed_click(&item, "▾ 1 tool call", 3, |text| {
            text.contains("▸ 1 tool call")
        });
        let listed = console.fixed_click(&collapsed, "▸ 1 tool call", 3, |text| {
            text.contains("▸ #1 edit")
        });
        let details = console.fixed_click(&listed, "▸ #1 edit", 5, |text| {
            text.contains("Changes: notes.txt")
        });
        let collapse_item = console.fixed_click(&details, "▾ Step 3 · #1 edit", 5, |text| {
            text.rfind("▸ #1 edit")
                .zip(text.rfind("Tool transcript marker."))
                .is_some_and(|(tool, reply)| tool < reply)
        });
        console.fixed_click(&collapse_item, "▾ 1 tool call", 3, |text| {
            text.rfind("▸ 1 tool call")
                .zip(text.rfind("Tool transcript marker."))
                .is_some_and(|(tool, reply)| tool < reply)
        });
        fs::write(sessions.join("archived.json"), serde_json::json!({
            "version":1,"workspace":fs::canonicalize(root.path()).unwrap(),"messages":[
                {"role":"user","content":"Archived question"},
                {"role":"assistant","content":null,"tool_calls":[{"id":"edit","type":"function",
                    "function":{"name":"edit","arguments":"{\"path\":\"saved.txt\"}"}}]},
                {"role":"tool","tool_call_id":"edit","content":"Edited saved.txt",
                    "_i_tool_diff":{"path":"saved.txt","rows":[
                        {"kind":"remove","old":1,"text":"BEFORE"},{"kind":"add","new":1,"text":"AFTER"}
                    ]}},
                {"role":"assistant","content":null,"tool_calls":[{"id":"shell","type":"function",
                    "function":{"name":"shell","arguments":"{\"command\":\"pwd\"}"}}]},
                {"role":"tool","tool_call_id":"shell","content":"Saved command output"},
                {"role":"assistant","content":"Archived answer"}
            ]
        }).to_string()).unwrap();
        let archive = console.expect(b"/resume archived\r", |text| {
            text.contains("▸ 2 saved tool calls") && text.contains("Archived answer")
        });
        assert!(!archive.contains("▸ 1 saved tool call"), "{archive}");
        let drawer = console.fixed_click(&archive, "▸ 2 saved tool calls", 3, |text| {
            text.contains("▾ 2 saved tool calls")
                && text
                    .find("▸ #1 edit")
                    .zip(text.find("▸ #2 shell"))
                    // The unchanged answer row is not repainted.
                    .is_some_and(|(first, second)| first < second)
        });
        console.fixed_click(&drawer, "▸ #1 edit", 5, |text| {
            text.contains("Changes: saved.txt")
                && text.contains("- BEFORE")
                && text.contains("+ AFTER")
        });
        console.send(b"\x1b");
        console.expect(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\", |text| {
            text.contains("\x1b[39;48;2;224;224;224m> Archived question")
                && text.contains("\x1b[39;48;2;224;224;224m> \x1b[K")
        });
        console.expect(b"\x1b]11;rgb:00/00/00\x07", |text| {
            text.contains("\x1b[39;48;2;30;30;30m> Archived question")
                && text.contains("\x1b[39;48;2;30;30;30m> \x1b[K")
        });
        let fresh = console.expect(b"/new\r", |text| {
            text.contains("new session:") && text.contains("next task uses this conversation")
        });
        assert!(
            !fresh
                .rsplit_once("[new session:")
                .unwrap()
                .1
                .contains("Saved answer")
        );
        console.expect(b"\x15/exit\r", |text| {
            text.split_once("\x1b[?1049l")
                .is_some_and(|(_, replay)| replay.contains("new session:"))
        });
        assert!(console.child.wait().unwrap().success());
        println!("PASS: fixed composer");
        return;
    }
    assert!(dock_ready);
    assert!(
        String::from_utf8_lossy(&startup)
            .rsplit_once("\x1b[29;1H")
            .is_some_and(|(_, frame)| frame.contains("> "))
    );
    let store = fs::read_dir(root.path().join("data/workspaces"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::create_dir_all(store.join("sessions")).unwrap();
    fs::write(store.join("sessions/build.json"), serde_json::json!({
        "version": 1,
        "workspace": fs::canonicalize(root.path()).unwrap(),
        "messages": [
            {"role":"system","content":"ignored system"},
            {"role":"user","content":"earlier turn"},
            {"role":"assistant","content":"earlier answer"},
            {"role":"user","content":"second turn"},
            {"role":"user","content":"third turn"},
            {"role":"user","content":"先检查状态"},
            {"role":"assistant","content":"restored assistant"},
            {"role":"user","content":[{"type":"text","text":"继续打包"},{"type":"image_url","image_url":"never recall an image"}]}
        ],
    }).to_string()).unwrap();
    File::open(store.join("sessions/build.json"))
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(100))
        .unwrap();
    fs::write(store.join("sessions/review.json"), "{}").unwrap();
    let listed = console.expect(b"/resume\r", |text| {
        text.contains("Enter resume · Esc cancel")
    });
    assert!(
        listed.contains("> 1. review") && listed.contains("2. build"),
        "{listed}"
    );
    for (sample, style) in [
        (
            String::from_utf8_lossy(&startup).as_ref(),
            "\x1b[38;5;254;48;5;238m> \x1b[K",
        ),
        (&listed, "\x1b[38;5;254;48;5;238m\x1b[2K> /resume"),
        (&listed, "\x1b[1;38;5;231;48;5;24m> 1. review"),
        (&listed, "\x1b[1;36m"),
    ] {
        assert_eq!(sample.contains(style), color, "{sample}");
    }
    let rejected = console.expect(b"99\r", |text| {
        text.contains("enter a listed session number")
    });
    assert!(
        rejected.contains("enter a listed session number"),
        "{rejected}"
    );
    assert!(
        console
            .expect(b"\x1b[B", |text| text.contains("> 2. build"))
            .contains("> 2. build")
    );
    assert!(
        console
            .expect(b"\x1b[A", |text| text.contains("> 1. review"))
            .contains("> 1. review")
    );
    let resumed = console.expect(b"\x1b[B\r", |text| {
        text.contains("next task uses this conversation")
    });
    assert!(resumed.contains("build"), "{resumed}");
    assert!(resumed.contains("restored assistant") && resumed.contains("先检查状态"));
    assert!(!resumed.contains("ignored system") && !resumed.contains("earlier answer"));
    console.expect(b"\x1b[5~", |text| text.contains("earlier answer"));
    assert!(
        resumed.contains("next task uses this conversation"),
        "{resumed}"
    );
    console.send("未发送草稿".as_bytes());
    console.expect(b"\x1b[A", |text| text.contains("> 继续打包"));
    console.expect(b"\x1b[A", |text| text.contains("> 先检查状态"));
    console.expect(b"\x1b[B", |text| text.contains("> 继续打包"));
    console.expect(b"\x1b[B", |text| text.contains("> 未发送草稿"));
    console.send(b"\x15");
    let history = console.expect("/history 打包\n".as_bytes(), |text| {
        text.contains("newest first")
    });
    assert!(
        history.contains("1. 继续打包") && !history.contains("never recall an image"),
        "{history}"
    );
    console.send(b"\x1b");
    console.expect(b"/resume\r", |text| {
        text.contains("Enter resume · Esc cancel")
    });
    let cancelled = console.expect(b"\x1b", |text| text.contains("Session selection cancelled"));
    assert!(cancelled.contains("build"), "{cancelled}");
    let missing = console.expect(b"/resume missing\r", |text| {
        text.contains("no saved session")
    });
    assert!(missing.contains("build"), "{missing}");
    let renamed = console.expect("/rename 打包验证\r".as_bytes(), |text| {
        text.contains("打包验证") && text.contains("\x1b]0;打包验证\x07")
    });
    assert!(renamed.contains("[Session renamed: 打包验证]"), "{renamed}");
    console.expect(b"/approval ask\r", |text| text.contains("[mode: ask;"));
    let fresh = console.expect(b"/new\r", |text| {
        text.contains("next task uses this conversation")
            && text.contains("Session ")
            && text.split("\x1b]0;i #").skip(1).any(|rest| {
                rest.split_once('\x07').is_some_and(|(id, _)| {
                    id.len() == 8 && id.bytes().all(|c| c.is_ascii_hexdigit())
                })
            })
            && text.contains("[auto]")
    });
    assert!(fresh.contains("[new session:"), "{fresh}");
    assert!(store.join("sessions/build.json").is_file());
    let after_new = console.send(b"\x1b[A");
    assert!(
        !after_new.contains("继续打包") && !after_new.contains("先检查状态"),
        "{after_new}"
    );
    console.expect(b"/resume build\r", |text| {
        text.contains("next task uses this conversation")
            && text.contains("\x1b]0;打包验证\x07")
            && text.contains("[ask]")
    });
    // The first page prioritizes recently used commands, not necessarily /help.
    console.expect(b"/", |text| {
        text.contains("/resume") && text.contains("/approval")
    });
    let filtered = console.expect(b"appr", |text| {
        text.contains("Enter to show current approval mode")
    });
    assert!(
        filtered.contains("/approval") && !filtered.contains("/resume"),
        "{filtered}"
    );
    let filled = console.expect(b"\r", |text| text.contains("/approval ask"));
    assert!(
        filled.contains("/approval ask") && !filled.contains("[mode:"),
        "{filled}"
    );
    let chosen = console.expect(b"\x1b[B\x1b[B\t", |text| text.contains("/approval auto"));
    assert!(
        chosen.contains("/approval auto") && !chosen.contains("[mode:"),
        "{chosen}"
    );
    assert!(
        console
            .expect(b"\r", |text| text.contains("[mode: auto;"))
            .contains("[mode: auto;")
    );
    let pasted = console.send(b"\x1b[200~/exit\n/approval ask\x1b[201~");
    assert!(console.child.try_wait().unwrap().is_none() && !pasted.contains("exit requested"));
    assert!(!pasted.contains("[mode: ask;"));
    let rejected = console.expect(b"\r", |text| {
        text.contains("invalid slash command arguments")
            || text.contains("unknown or multiline slash command")
    });
    assert!(
        rejected.contains("invalid slash command arguments")
            || rejected.contains("unknown or multiline slash command"),
        "{rejected}"
    );
    assert!(
        console
            .expect(b"/not-real\r", |text| text
                .contains("unknown or multiline slash command"))
            .contains("unknown or multiline slash command")
    );
    console.expect(b"/sha\t", |text| {
        text.contains("/share view") && text.contains("/share stop")
    });
    console.send(b"\x15");
    console.send(b"/help");
    console.send(b"\x1b");
    thread::sleep(Duration::from_millis(150));
    console.read(Duration::from_millis(250));
    assert!(
        console
            .expect(b"\r", |text| text.contains("Show available commands"))
            .contains("Show available commands")
    );
    console.send(b"\x1b");
    console.expect(b"Ask and cancel\r", |text| {
        text.contains("Choose a route") && text.contains("kind=question")
    });
    console.expect(b"/jobs\r", |text| {
        text.contains("Waiting for your answer") && text.contains("queued")
    });
    console.expect(b"\x1b\x1b", |text| text.contains("Turn interrupted by Esc"));
    console.expect(b"Ask and answer\r", |text| text.contains("Choose a route"));
    console.expect(b"\x1b[B", |text| text.contains("> B. Scenic"));
    console.expect(b"\r", |text| {
        text.contains("Saved choice.") && text.contains("Turn finished")
    });
    let expanded = console.expect(b"Show tool details\r", |text| {
        text.rfind("#1 edit")
            .zip(text.rfind("[Turn finished]"))
            .is_some_and(|(tools, finished)| tools < finished)
            && pointer_row(text, "▸ Changes").is_some()
    });
    assert!(
        expanded.contains("- ORIGINAL") && expanded.contains("+ REPLACED"),
        "{expanded}"
    );
    let summary = console.click(&expanded, "▸ Changes", 29, |text| {
        let text = latest_view(text);
        text.contains("▾ [Changes] notes.txt")
            && text.contains("Changes: #1 notes.txt")
            && text.contains("- ORIGINAL")
            && pointer_row(text, "+ REPLACED").is_some()
    });
    assert!(!latest_view(&summary).contains("Arguments:"), "{summary}");
    let restored = console.expect(b"\x1b", |text| {
        let text = latest_view(text);
        pointer_row(text, "▾ Step 3 · #1 edit").is_some() && text.contains("Arguments:")
    });
    let item = console.click(&restored, "▾ Step 3 · #1 edit", 5, |text| {
        text.contains("▸ #1 edit") && pointer_row(text, "▾ 1 tool call").is_some()
    });
    let compact = console.click(&item, "▾ 1 tool call", 3, |text| {
        pointer_row(latest_view(text), "▸ 1 tool call").is_some()
    });
    let visible = latest_view(&compact);
    assert!(
        !visible.contains("ORIGINAL") && !visible.contains("Edited notes.txt"),
        "{compact}"
    );
    assert!(
        !compact.contains("\x1b[?1002l") && !compact.contains("Esc for mouse"),
        "{compact}"
    );
    let open = console.click(&compact, "▸ 1 tool call", 7, |text| {
        pointer_row(text, "    ▸ #1 edit").is_some()
    });
    let first_page = console.click(&open, "    ▸ #1 edit", 9, |text| {
        text.contains("Step 3 · #1 edit")
            && pointer_row(text, "Changes: notes.txt").is_some()
            && text.contains("- ORIGINAL")
            && text.contains("+ REPLACED")
    });
    assert_eq!(
        first_page.contains("\x1b[31m") && first_page.contains("\x1b[32m"),
        color
    );
    let next_page = console.pointer(&first_page, "Changes: notes.txt", 15, "65", 'M', |text| {
        pointer_row(text, "Edited notes.txt").is_some() && text.contains("2/2")
    });
    console.pointer(&next_page, "Edited notes.txt", 15, "64", 'M', |text| {
        text.contains("Changes: notes.txt") && text.contains("1/2")
    });
    let wheel = console.send(b"\x1b[<64;15;1M");
    assert!(!wheel.contains("\x1b[?1002l") && !wheel.contains("Esc for mouse"));
    let details = console.expect(b"/tools 1\r", |text| {
        text.contains("Arguments:") && text.contains("Changes: notes.txt")
    });
    assert!(
        details.contains("ORIGINAL")
            && details.contains("REPLACED")
            && details.contains("Edited notes.txt"),
        "{details}"
    );
    console.expect(b"/tools\r", |text| {
        text.contains("Choose a recent tool call to inspect") && text.contains("> #1 edit")
    });
    console.expect(b"\r", |text| {
        text.contains("Changes: notes.txt") && text.contains("Edited notes.txt")
    });
    let next_turn = console.expect(b"Finish without tools\r", |text| {
        text.contains("No tools needed.") && text.contains("Turn finished")
    });
    assert!(!next_turn.contains("[task:"), "{next_turn}");
    assert!(!next_turn.contains("\x1b[?1002h"), "{next_turn}");
    let current = next_turn.split_once("No tools needed.").unwrap().1;
    assert!(!current.contains("1 tool call"), "{current}");
    assert!(
        current.contains("Session ") && current.contains("Turn "),
        "{current}"
    );
    console.expect(b"/config\r", |text| {
        text.contains("【Session】") && text.contains("Context")
    });
    let user = console.expect(b"\x1b[C", |text| {
        text.contains("【User】") && text.contains("Appearance · screen & title")
    });
    let menu = user.rsplit_once("【User】").unwrap().1;
    let current = menu
        .lines()
        .position(|row| row.contains("> Context"))
        .unwrap();
    let appearance = menu
        .lines()
        .position(|row| row.contains("Appearance · screen & title"))
        .unwrap();
    console.expect(b"\x1b[B".repeat(appearance - current).as_slice(), |text| {
        text.contains("> Appearance")
    });
    console.expect(b"\r", |text| {
        text.contains("[x] Emoji icons") && text.contains("Screen mode: Auto")
    });
    console.expect(b"\x1b[B\x1b[B\r", |text| text.contains("> [ ] Emoji icons"));
    console.expect(b"\x1b[A\r", |text| {
        text.contains("> Restore appearance defaults") && text.contains("[x] Emoji icons")
    });
    console.expect(b"\x1b", |text| text.contains("Status line · above input"));
    console.expect(b"\x1b", |text| {
        text.rsplit_once("\x1b[0J")
            .is_some_and(|(_, last)| !last.contains("Emoji icons") && last.contains("Session "))
    });
    size.ws_row = 38;
    // Changing the PTY geometry triggers the console's resize path.
    assert_eq!(
        unsafe { libc::ioctl(console.master.as_raw_fd(), libc::TIOCSWINSZ, &size) },
        0
    );
    console.await_cursor_report();
    console.expect(b"\x1b[24;1R", |text| {
        text.rsplit_once("\x1b[35;1H").is_some_and(|(_, frame)| {
            frame.contains("> ") && frame.contains("[auto]") && frame.ends_with("\x1b[1A\x1b[3G")
        })
    });
    size.ws_row = 30;
    assert_eq!(
        unsafe { libc::ioctl(console.master.as_raw_fd(), libc::TIOCSWINSZ, &size) },
        0
    );
    console.await_cursor_report();
    console.expect(b"\x1b[23;1R", |text| {
        text.contains("\x1b[27;1H") && text.ends_with("\x1b[1A\x1b[3G")
    });
    console.expect(b"abcd", |text| text.contains("> abcd"));
    console.expect(b"\x14", |text| text.contains("\x1b[?1002l"));
    console.expect(b"\x14", |text| text.contains("\x1b[?1002h"));
    console.expect(b"\x1b[<0;5;29M\x1b[<0;5;29m", |text| {
        text.contains("\x1b[5G")
    });
    console.expect(b"X", |text| text.contains("> abXcd"));
    console.send(b"\x15");
    if model_fixture.is_some() {
        console.expect(b"/model\r", |text| {
            text.contains("> 1  fixture-model  [no reference rate]  (current)")
                && text.contains("2  gpt-6.2-sol  [$2/10]")
        });
        console.expect(b"\x1b[B", |text| text.contains("> 2  gpt-6.2-sol"));
        console.expect(b"\r", |text| {
            text.contains("Choose thinking effort for gpt-6.2-sol")
        });
        console.expect(b"\r", |text| {
            text.contains("gpt-6.2-sol") && !text.contains("Choose a model, or type")
        });
        let config_path = root.path().join("config/config.json");
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(saved["model"], "fixture-model");
        let selections = fs::read_dir(root.path().join("config/session-models"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
            .collect::<Vec<_>>();
        assert_eq!(selections.len(), 1);
        let selected = fs::read(&selections[0]).unwrap();
        let preference: serde_json::Value = serde_json::from_slice(&selected).unwrap();
        assert_eq!(preference["model"], "gpt-6.2-sol");
        console.expect(b"/model\r", |text| {
            text.contains("> 2  gpt-6.2-sol  [$2/10]  (current)")
        });
        console.expect(b"\x1b", |text| text.contains("7501;state=idle"));
        let unchanged: serde_json::Value =
            serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(unchanged, saved);
        assert_eq!(fs::read(&selections[0]).unwrap(), selected);
        console.expect(b"/login\r", |text| {
            text.contains("Choose a login provider") && text.contains("> 1  ChatGPT")
        });
        console.expect(b"\x1b", |text| text.contains("7501;state=idle"));
    }
    let disconnected = console.expect(b"\x03", |text| text.contains("i resume build"));
    assert!(disconnected.contains("Previously interrupted work is not automatically replayed."));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = console.child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(130));
            break;
        }
        assert!(Instant::now() < deadline, "console exit timed out");
        thread::sleep(Duration::from_millis(10));
    }
    println!(
        "PASS: slash menu, prefix, arrows, fill-only, explicit execution, Escape, unknown command, paste, exit"
    );
}

#[cfg(not(unix))]
pub fn run(_: &str) {
    panic!("the PTY smoke test requires Unix");
}
