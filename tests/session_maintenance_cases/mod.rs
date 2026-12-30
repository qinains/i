use super::support;
use i_session::{output_archive::Batch, session_lock::SessionLock, session_log::Writer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

fn cli(root: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut c, root);
    c.arg("-C").arg(root);
    c
}

#[test]
fn export_requires_selected_evidence_and_never_clobbers_or_discloses_private_content() {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let session = root.join("export.json");
    let out = root.join("dialogue.md");
    let mut writer = Writer::open(&session, &root).unwrap();
    let mut rows = vec![
        json!({"role":"user","content":"visible"}),
        json!({"role":"assistant","content":null}),
        json!({"role":"user","_i_tool_images":true,"content":"hidden images"}),
    ];
    writer.commit(&rows, &Value::Null).unwrap();
    let mut batch = Batch::new();
    let big = format!("selected\n{}hidden tail", "测".repeat(3000));
    let (id, _) = batch.push("read", &big).unwrap();
    let (short, _) = batch.push("read", "short\u{1b} sample").unwrap();
    batch.push("read", "hidden output").unwrap();
    batch.commit(&session).unwrap();
    let export = |ids: &[&str]| {
        let mut command = cli(&root);
        command
            .arg("--session")
            .arg(&session)
            .args(["--session-export", "--export-to"])
            .arg(&out);
        for id in ids {
            command.arg("--export-evidence").arg(id);
        }
        command.output().unwrap()
    };
    for (ids, reason) in [
        (vec![id.as_str(), "missing"], "evidence not found"),
        (vec![id.as_str(); 5], "at most four"),
    ] {
        let failure = export(&ids);
        assert!(!failure.status.success());
        assert!(String::from_utf8_lossy(&failure.stderr).contains(reason));
        assert!(!out.exists());
    }
    let success = export(&[&id, &short]);
    assert!(success.status.success(), "{success:?}");
    let text = fs::read_to_string(&out).unwrap();
    assert_eq!(text.matches("## Selected evidence").count(), 2);
    assert_eq!(text.matches("[excerpt: more bytes omitted]").count(), 1);
    assert!(text.contains("visible") && text.contains("    selected\n"));
    assert!(text.contains("    short sample") && !text.contains("hidden"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&out).unwrap().permissions().mode() & 0o077, 0);
    }
    assert!(!export(&[]).status.success());
    assert_eq!(fs::read_to_string(&out).unwrap(), text);
    fs::remove_file(&out).unwrap();
    rows.push(json!({"role":"user","_i_private_context_used":true,"content":"private task"}));
    writer.commit(&rows, &Value::Null).unwrap();
    assert!(export(&[&id, "missing"]).status.success());
    assert_eq!(
        fs::read_to_string(out).unwrap(),
        "# Session export\n\nDialogue and evidence withheld: this session used private context.\n"
    );
}

#[test]
fn cleanup_inspects_registered_history_even_when_local_sessions_are_absent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let sessions = super::workspace_store(&root).join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let session = sessions.join("registered.json");
    Writer::open(&session, &root)
        .unwrap()
        .commit(&[json!({"role":"user","content":"task"})], &Value::Null)
        .unwrap();
    let snapshot = fs::read(&session).unwrap();
    let unrelated = sessions.join("wrong.json.blobs");
    fs::write(&unrelated, "not an image directory").unwrap();
    let mut batch = Batch::new();
    let text = "keep this evidence".repeat(2048);
    let (id, _) = batch.push("read", &text).unwrap();
    batch.commit(&session).unwrap();
    let cleanup = |limit: &str| {
        cli(&root)
            .args(["--clean-disk", "--orphan-images", "--apply-cleanup"])
            .env("I_WARN_HISTORY_MIB", "0")
            .env("I_WARN_IMAGES_MIB", "0")
            .env("I_WARN_OUTPUTS_MIB", limit)
            .output()
            .unwrap()
    };
    let success = cleanup("1");
    assert!(success.status.success(), "{success:?}");
    let report = String::from_utf8(success.stdout).unwrap();
    assert!(report.contains("Attachments dominate storage"));
    assert!(report.contains("history: "));
    assert_eq!(report.matches("advisory limit").count(), 1);
    assert!(report.contains("No files removed"));
    let failed = cleanup("not a threshold");
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("invalid outputs storage threshold"));
    assert_eq!(fs::read(&session).unwrap(), snapshot);
    assert_eq!(
        fs::read_to_string(unrelated).unwrap(),
        "not an image directory"
    );
    assert_eq!(
        i_session::output_archive::complete(&session, &id, text.len()).unwrap(),
        Some(text)
    );
    assert!(!root.join(".i/sessions").exists());
}

#[test]
fn orphan_cleanup_rechecks_after_confirmation_and_preserves_recovery_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let sessions = root.join(".i").join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let session = sessions.join("named.json");
    let live = "data:image/png;base64,bGl2ZQ==";
    let orphan = "data:image/png;base64,b2xk";
    Writer::open(&session, &root)
        .unwrap()
        .commit(
            &[json!({"role":"user","content":[{"type":"image_url","image_url":{"url":live}}]})],
            &Value::Null,
        )
        .unwrap();
    let snapshot = fs::read(&session).unwrap();
    let blobs = sessions.join("named.json.blobs");
    let image = |url: &str| blobs.join(format!("{:x}.img", Sha256::digest(url)));
    // A Windows listing can mix separators. Check the entire candidate, not a
    // byte substring of the rendered path (including for the negative case).
    let assert_candidate = |listing: &str, url: &str| {
        let rows: Vec<_> = listing
            .lines()
            .filter_map(|line| line.strip_prefix("Orphan image: "))
            .map(|row| {
                let (size, path) = row.split_once(" bytes  ").unwrap();
                (size.parse::<usize>().unwrap(), Path::new(path))
            })
            .collect();
        assert_eq!(rows, [(url.len(), image(url).as_path())], "{listing}");
    };
    let old = image(orphan);
    fs::write(&old, orphan).unwrap();
    let mut batch = Batch::new();
    let (id, _) = batch.push("read", "retained evidence").unwrap();
    batch.commit(&session).unwrap();
    let cleanup = || {
        let mut cmd = cli(&root);
        cmd.args(["--clean-disk", "--orphan-images"])
            .env("I_WARN_OUTPUTS_MIB", "0");
        cmd
    };
    let no_candidates = || {
        let result = cleanup().arg("--apply-cleanup").output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("Reclaimable: 0 bytes"));
        assert_eq!(fs::read_to_string(&old).unwrap(), orphan);
    };
    no_candidates(); // Too recent.
    let aged = SystemTime::now() - Duration::from_secs(2 * 86400);
    for path in [image(live), old.clone()] {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(aged)
            .unwrap();
    }
    let lock = SessionLock::acquire(&session).unwrap();
    no_candidates();
    drop(lock);
    fs::write(image(live), "corrupt").unwrap();
    no_candidates();
    fs::write(image(live), live).unwrap();
    let preview = cleanup().output().unwrap();
    let listing = String::from_utf8(preview.stdout).unwrap();
    assert!(preview.status.success());
    assert_candidate(&listing, orphan);
    assert!(listing.contains(&format!("Reclaimable: {} bytes", orphan.len())));
    assert!(listing.contains("above 0 MiB advisory limit"));
    assert!(old.exists());
    let confirm = |answer: &[u8], before_answer: &dyn Fn() -> Option<SessionLock>| {
        let mut child = cleanup()
            .arg("--apply-cleanup")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut prompt = Vec::new();
        let mut diagnostics = BufReader::new(child.stderr.take().unwrap());
        diagnostics.read_until(b'?', &mut prompt).unwrap();
        assert!(String::from_utf8_lossy(&prompt).contains("Delete the listed cleanup candidates?"));
        let _guard = before_answer();
        child.stdin.take().unwrap().write_all(answer).unwrap();
        child.wait_with_output().unwrap()
    };
    assert!(!confirm(b"n\n", &|| None).status.success());
    assert!(old.exists());
    let busy = confirm(b"y\n", &|| Some(SessionLock::acquire(&session).unwrap()));
    assert!(busy.status.success());
    assert_eq!(fs::read_to_string(&old).unwrap(), orphan);

    // Corruption after preview makes even a confirmed collection unsafe.
    let damaged = confirm(b"y\n", &|| {
        fs::write(image(live), "damaged after preview").unwrap();
        None
    });
    assert!(damaged.status.success());
    assert!(!String::from_utf8_lossy(&damaged.stdout).contains("Removed unreferenced image"));
    assert_eq!(fs::read_to_string(&old).unwrap(), orphan);
    assert_eq!(
        fs::read_to_string(image(live)).unwrap(),
        "damaged after preview"
    );
    fs::write(image(live), live).unwrap();

    // A second eligible orphan appearing during the prompt was never approved.
    let late = "data:image/png;base64,bmV3";
    let applied = confirm(b"Y\n", &|| {
        fs::write(image(late), late).unwrap();
        fs::File::options()
            .write(true)
            .open(image(late))
            .unwrap()
            .set_modified(aged)
            .unwrap();
        None
    });
    assert!(applied.status.success());
    let output = String::from_utf8(applied.stdout).unwrap();
    assert_candidate(&output, orphan);
    let removed: Vec<_> = output
        .lines()
        .filter_map(|line| line.strip_prefix("Removed unreferenced image: "))
        .map(Path::new)
        .collect();
    assert_eq!(removed, [old.as_path()], "{output}");
    assert!(!old.exists());
    assert_eq!(fs::read_to_string(image(late)).unwrap(), late);
    let next = cleanup().output().unwrap();
    assert!(next.status.success());
    assert_candidate(&String::from_utf8(next.stdout).unwrap(), late);
    assert_eq!(fs::read_to_string(image(late)).unwrap(), late);
    assert_eq!(fs::read(image(live)).unwrap(), live.as_bytes());
    assert_eq!(fs::read(&session).unwrap(), snapshot);
    assert_eq!(
        i_session::output_archive::complete(&session, &id, 100)
            .unwrap()
            .as_deref(),
        Some("retained evidence")
    );
}
