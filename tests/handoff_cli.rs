#![cfg(feature = "native")]

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

struct TestMailbox {
    home: tempfile::TempDir,
    alpha: PathBuf,
    beta: PathBuf,
}

impl TestMailbox {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let alpha = home.path().join("alpha");
        let beta = home.path().join("beta");
        fs::create_dir(&alpha).unwrap();
        fs::create_dir(&beta).unwrap();
        let fixture = Self { home, alpha, beta };
        fixture.run(&fixture.alpha, &["register", "alpha", "review"]);
        fixture.run(&fixture.beta, &["register", "beta", "build"]);
        fixture
    }

    fn command(&self, dir: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        command
            .arg("handoff")
            .current_dir(dir)
            .env_remove("I_HANDOFF_TOKEN");
        for (key, name) in [
            ("I_DATA_DIR", "data"),
            ("I_CACHE_DIR", "cache"),
            ("I_RUNTIME_DIR", "runtime"),
            ("I_CONFIG_DIR", "config"),
        ] {
            command.env(key, self.home.path().join(name));
        }
        command
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Value {
        result(self.command(dir).args(args).output().unwrap())
    }

    fn adapter(&self, peer: &str, token: &str, body: Value) -> Output {
        let mut child = self
            .command(self.home.path())
            .args(["adapter", peer])
            .env("I_HANDOFF_TOKEN", token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

fn result(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn handoff_round_trip_persists_both_receipts_and_deduplicates_between_processes() {
    let m = TestMailbox::new();
    let id = "155efa10-d58c-4c0a-a8bd-886644ea03d2";
    let args = ["send", "alpha", "beta", "Build and test", id];
    let sent = m.run(&m.alpha, &args);
    assert_eq!(sent["status"], "queued");
    assert_eq!(m.run(&m.alpha, &args), sent);
    assert!(
        !m.command(&m.alpha)
            .args(["accept", "beta", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !m.command(&m.alpha)
            .args(["accept", "alpha", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(m.run(&m.beta, &["inbox", "beta"]), json!([sent]));
    let ack = m.run(&m.beta, &["accept", "beta", id]);
    assert_eq!(ack["status"], "accepted");
    assert_eq!(m.run(&m.beta, &["accept", "beta", id]), ack);
    assert_eq!(m.run(&m.alpha, &["inbox", "alpha"]), json!([ack]));
    let reply = ["reply", "beta", id, "completed", "Built; tests passed."];
    let done = m.run(&m.beta, &reply);
    assert_eq!(m.run(&m.beta, &reply), done);
    assert_eq!(m.run(&m.alpha, &["inbox", "alpha"]), json!([done]));
    assert!(done["accepted_at"].is_number() && done["replied_at"].is_number());
    assert!(
        !m.command(&m.beta)
            .args(["reply", "beta", id, "failed", "different"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        m.run(&m.beta, &["send", "beta", "alpha", "Review the build"])["status"],
        "queued"
    );
    assert_eq!(
        m.run(&m.alpha, &["inbox", "alpha"])
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn adapter_tokens_scope_dispatch_and_replies_and_do_not_implicitly_grant_inbound_tasks() {
    let m = TestMailbox::new();
    let registered = m.run(&m.alpha, &["register-adapter", "codex", "alpha"]);
    let token = registered["token"].as_str().unwrap();
    assert!(
        !m.adapter("codex", "bad", json!({"op":"inbox"}))
            .status
            .success()
    );
    assert!(
        !m.adapter(
            "codex",
            token,
            json!({"op":"send","to":"alpha","text":"not granted"})
        )
        .status
        .success()
    );
    let delivery = m.run(&m.alpha, &["send", "alpha", "codex", "Inspect build"]);
    let id = &delivery["id"];
    assert_eq!(
        result(m.adapter("codex", token, json!({"op":"claim","id":id})))["claimed"],
        true
    );
    assert_eq!(
        result(m.adapter("codex", token, json!({"op":"claim","id":id})))["claimed"],
        false
    );
    assert_eq!(
        result(m.adapter("codex", token, json!({"op":"submitted","id":id})))["status"],
        "submitted"
    );
    assert_eq!(
        result(m.adapter("codex", token, json!({"op":"accept","id":id})))["status"],
        "accepted"
    );
    assert_eq!(
        result(m.adapter(
            "codex",
            token,
            json!({"op":"reply","id":id,"outcome":"completed","text":"Reviewed"})
        ))["status"],
        "completed"
    );
    assert_eq!(
        m.run(&m.alpha, &["inbox", "alpha"])[0]["reply"]["text"],
        "Reviewed"
    );
    let rotated = m.run(&m.alpha, &["rotate-adapter", "codex"]);
    assert!(
        !m.adapter("codex", token, json!({"op":"inbox"}))
            .status
            .success()
    );
    assert!(
        m.adapter(
            "codex",
            rotated["token"].as_str().unwrap(),
            json!({"op":"inbox"})
        )
        .status
        .success()
    );
    let allowed = m.run(
        &m.alpha,
        &["register-adapter", "external", "alpha", "alpha"],
    );
    let token = allowed["token"].as_str().unwrap();
    assert!(
        !m.adapter(
            "external",
            token,
            json!({"op":"send","to":"beta","text":"not granted"})
        )
        .status
        .success()
    );
    let sent = result(m.adapter(
        "external",
        token,
        json!({"op":"send","to":"alpha","text":"Please review"}),
    ));
    m.run(&m.alpha, &["accept", "alpha", sent["id"].as_str().unwrap()]);
    m.run(
        &m.alpha,
        &[
            "reply",
            "alpha",
            sent["id"].as_str().unwrap(),
            "blocked",
            "Waiting for artifacts",
        ],
    );
    assert_eq!(
        result(m.adapter("external", token, json!({"op":"inbox"})))[0]["reply"]["outcome"],
        "blocked"
    );
}

#[test]
fn adapter_administration_is_limited_to_its_owner_workspace() {
    let m = TestMailbox::new();
    let denied = |dir: &Path, args: &[&str]| {
        let output = m.command(dir).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(
            output.stdout.is_empty(),
            "administration must not return a token on denial"
        );
    };
    denied(m.home.path(), &["register-adapter", "outsider", "alpha"]);
    denied(&m.beta, &["register-adapter", "outsider", "alpha", "alpha"]);
    denied(&m.beta, &["register-adapter", "outsider", "beta", "alpha"]);
    let registered = m.run(&m.alpha, &["register-adapter", "codex", "alpha"]);
    assert_eq!(registered["owner"], "alpha");
    denied(m.home.path(), &["rotate-adapter", "codex"]);
    denied(&m.beta, &["rotate-adapter", "codex"]);
    assert!(
        m.adapter(
            "codex",
            registered["token"].as_str().unwrap(),
            json!({"op":"inbox"})
        )
        .status
        .success()
    );
    assert_eq!(
        m.run(&m.alpha, &["rotate-adapter", "codex"])["peer"],
        "codex"
    );
}
