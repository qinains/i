use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn worker_keeps_state_and_echoes_request_ids() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_i-test-fixtures"))
        .args(["pool", "{}"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{}", json!({"id":41,"data":{}})).unwrap();
    writeln!(input, "{}", json!({"id":42,"data":{}})).unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let values: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(values[0]["id"], 41);
    assert_eq!(values[1]["id"], 42);
    assert_eq!(values[0]["data"]["pid"], values[1]["data"]["pid"]);
    assert_eq!(values[1]["data"]["n"], 2);
}

#[test]
fn response_body_fixture_distinguishes_phase_from_replay_class() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join(format!(
        "connection-fixture{}",
        std::env::consts::EXE_SUFFIX
    ));
    std::fs::copy(env!("CARGO_BIN_EXE_i-test-fixtures"), &bin).unwrap();
    let faults = dir.path().join("connect-failure-once");
    let kinds = ["unclassified_fixture_error", "response_body_interrupted"];
    std::fs::write(&faults, kinds.join("\n")).unwrap();
    let mut child = Command::new(bin)
        .arg("--data-dir")
        .arg(dir.path())
        .arg("worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for id in 1..=2 {
        writeln!(
            input,
            "{}",
            json!({"id":id,"event":"provider_complete","data":{"history":[]}})
        )
        .unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(!faults.exists());
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.lines().count(), kinds.len());
    for (i, line) in text.lines().enumerate() {
        let frame: Value = serde_json::from_str(line).unwrap();
        assert_eq!(
            frame,
            json!({"id":i+1,"error":"fixture connect failure","error_kind":kinds[i],"diagnostic_phase":"response_body"})
        );
    }
}
