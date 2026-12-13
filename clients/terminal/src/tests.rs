use crate::console;
use std::sync::atomic::{AtomicBool, Ordering};
#[test]
fn console_only_accepts_authenticated_stderr_approval_marker() {
    let approval = AtomicBool::new(false);
    let mut output = Vec::new();
    console::relay(
        "Allow? [y/N]".as_bytes(),
        &mut output,
        &approval,
        Some("secret-token"),
        None,
    )
    .unwrap();
    assert!(!approval.load(Ordering::Acquire));
    console::relay(
        "\x1esecret-token\x1eAllow?".as_bytes(),
        &mut output,
        &approval,
        Some("secret-token"),
        None,
    )
    .unwrap();
    assert!(approval.load(Ordering::Acquire));
    assert!(!String::from_utf8(output).unwrap().contains("secret-token"));
    approval.store(false, Ordering::Release);
    console::relay(
        "\x1esecret-token\x1e".as_bytes(),
        Vec::new(),
        &approval,
        None,
        None,
    )
    .unwrap();
    assert!(!approval.load(Ordering::Acquire));
}
#[test]
fn shell_progress_requires_the_authenticated_stderr_marker_and_does_not_approve() {
    let approval = AtomicBool::new(false);
    let shell = console::RunSignals::default();
    for (frame, active) in [
        ("\x1eunexpected:shell:300\x1e", false),
        ("\x1esecret-token:shell:300\x1e", true),
        ("\x1eunexpected:shell-done\x1e", true),
        ("\x1esecret-token:shell-done\x1e", false),
    ] {
        let mut output = Vec::new();
        console::relay(
            frame.as_bytes(),
            &mut output,
            &approval,
            Some("secret-token"),
            Some(&shell),
        )
        .unwrap();
        assert_eq!(shell.progress.lock().unwrap().is_some(), active);
        assert!(!approval.load(Ordering::Acquire));
        assert!(output.is_empty());
    }
}

#[test]
fn slot_footer_receives_only_valid_authenticated_frames() {
    let approval = AtomicBool::new(false);
    let signals = console::RunSignals::default();
    for (frame, accepted) in [
        (
            "\x1ewrong-token:slots:[{\"label\":\"Metric\",\"bps\":2500,\"paired\":1,\"responses\":1}]\x1e",
            false,
        ),
        (
            "\x1esecret-token:slots:[{\"label\":\"Metric\",\"bps\":2500,\"paired\":2,\"responses\":1}]\x1e",
            false,
        ),
        (
            "\x1esecret-token:slots:[{\"label\":\"Metric\",\"bps\":2500,\"paired\":1,\"responses\":1}]\x1e",
            true,
        ),
    ] {
        let mut output = Vec::new();
        console::relay(
            frame.as_bytes(),
            &mut output,
            &approval,
            Some("secret-token"),
            Some(&signals),
        )
        .unwrap();
        assert_eq!(!signals.slots.lock().unwrap().is_empty(), accepted);
        assert!(!approval.load(Ordering::Acquire));
        assert!(output.is_empty());
    }
}

#[test]
fn tool_clock_requires_authenticated_start_and_keeps_measured_runtime() {
    let approval = AtomicBool::new(false);
    let signals = console::RunSignals::default();
    let relay = |frame: &str| {
        console::relay(
            frame.as_bytes(),
            Vec::new(),
            &approval,
            Some("trusted"),
            Some(&signals),
        )
        .unwrap();
    };
    relay("\x1euntrusted:tool\x1e");
    assert!(signals.tool.lock().unwrap().is_none());
    relay("\x1etrusted:tool\x1e");
    assert!(matches!(
        *signals.tool.lock().unwrap(),
        Some(console::ToolClock::Running(_))
    ));
    relay("\x1etrusted:tool-done:813\x1e");
    assert!(
        matches!(*signals.tool.lock().unwrap(), Some(console::ToolClock::Finished(duration)) if duration.as_millis()==813)
    );
}
