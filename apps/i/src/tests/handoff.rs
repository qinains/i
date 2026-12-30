use super::*;
use crate::interoperable_context::{check, export, root_instructions};
use sha2::{Digest, Sha256};

#[test]
fn instruction_preview_respects_utf8_boundaries_and_rejects_invalid_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let file = root.join("AGENTS.md");
    assert!(root_instructions(root)?.is_none());
    fs::write(&file, " \n\t")?;
    // ENOTDIR is not a missing instruction file.
    #[cfg(unix)]
    {
        assert!(root_instructions(&file).is_err());
        assert_eq!(fs::read(&file)?, b" \n\t");
    }
    assert!(root_instructions(root)?.is_none());
    fs::write(&file, format!("{}领", "a".repeat(8192 - 3)))?;
    let exact = root_instructions(root)?.unwrap();
    assert!(exact.contains('领') && !exact.contains("truncated"));
    fs::write(&file, format!("{}领hidden", "a".repeat(8191)))?;
    let preview = root_instructions(root)?.unwrap();
    assert!(preview.contains("preview truncated"));
    assert!(!preview.contains(['领', '�']) && !preview.contains("hidden"));
    for size in [1, 8192, 8193] {
        let mut bytes = vec![b'x'; size];
        bytes[0] = 0xff;
        fs::write(&file, &bytes)?;
        assert!(
            root_instructions(root)
                .unwrap_err()
                .to_string()
                .contains("valid UTF-8")
        );
        assert_eq!(fs::read(&file)?, bytes);
    }
    Ok(())
}

#[test]
fn rejected_export_never_creates_a_partial_directory_or_overwrites_a_bundle() -> Result<()> {
    let (_dir, ws) = workspace();
    let output = ws.root.join("handoff");
    fs::write(ws.root.join("notes"), "one")?;
    for path in [
        ".", "../notes", ".git", ".SSH", ".AWS", ".I", ".ENV", ".env.dev", "a.PEM", "a.key", "a:b",
        "a\nb",
    ] {
        assert!(
            export(&ws, &output, &["notes".into(), path.into()], None, false).is_err(),
            "{path:?}"
        );
        assert!(!output.try_exists()?);
    }
    for entries in [
        vec![],
        vec!["notes".into(); 17],
        vec!["notes".into(), "./notes".into()],
        vec![ws.root.join("notes")],
    ] {
        assert!(export(&ws, &output, &entries, None, false).is_err());
        assert!(!output.try_exists()?);
    }
    let selection = ["./notes".into()];
    export(&ws, &output, &selection, None, false)?;
    fs::write(ws.root.join("notes"), "two")?;
    assert!(export(&ws, &output, &selection, None, false).is_err());
    check(&output)?;
    assert_eq!(fs::read(output.join("files/notes"))?, b"one");
    assert_eq!(fs::read(ws.root.join("notes"))?, b"two");
    Ok(())
}

#[test]
fn verification_rejects_malformed_conflicting_and_over_budget_declarations_before_reading()
-> Result<()> {
    let (_dir, ws) = workspace();
    let output = ws.root.join("handoff");
    fs::create_dir(ws.root.join("docs"))?;
    fs::write(ws.root.join("docs/a"), "one")?;
    fs::write(ws.root.join("docs/b"), "two")?;
    export(
        &ws,
        &output,
        &["docs/a".into(), "docs/b".into()],
        None,
        false,
    )?;
    check(&output)?;
    let manifest = output.join("manifest.json");
    let original: Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    let doc = |path: &str, bytes: u64| json!({"path":path,"bytes":bytes,"sha256":"unused"});
    let limit = 4 * 1024 * 1024;
    let oversized: Vec<_> = (0..5).map(|n| doc(&format!("files/{n}"), limit)).collect();
    let long = format!("files/{}", "x".repeat(4097));
    for (key, replacement, expected) in [
        ("version", json!(2), "unsupported"),
        ("format", json!("other"), "unsupported"),
        ("unexpected", json!(1), "invalid handoff manifest"),
        (
            "task_card",
            json!({"path":"notes", "sha256":"unused"}),
            "invalid task card path",
        ),
        ("files", json!([]), "invalid handoff selection"),
        (
            "files",
            json!(vec![doc("files/a", 1); 17]),
            "invalid handoff selection",
        ),
        ("files", json!([doc("notes", 1)]), "inside files/"),
        ("files", json!([doc(&long, 1)]), "too long"),
        ("files", json!([doc("files//a", 1)]), "non-portable"),
        ("files", json!([doc("files/a\\b", 1)]), "non-portable"),
        (
            "files",
            json!([doc("files/a", limit + 1)]),
            "quota exceeded",
        ),
        ("files", json!(oversized), "quota exceeded"),
        (
            "files",
            json!([doc("files/a", 1), doc("files/a", 1)]),
            "conflicting",
        ),
        (
            "files",
            json!([doc("files/a", 1), doc("files/a/b", 1)]),
            "conflicting",
        ),
        (
            "files",
            json!([doc("files/a/b", 1), doc("files/a", 1)]),
            "conflicting",
        ),
    ] {
        let mut changed = original.clone();
        changed[key] = replacement;
        let bytes = serde_json::to_vec(&changed)?;
        fs::write(&manifest, &bytes)?;
        let error = check(&output).unwrap_err().to_string();
        assert!(error.contains(expected), "{expected}: {error}");
        assert_eq!(fs::read(&manifest)?, bytes);
    }
    fs::write(&manifest, serde_json::to_vec(&original)?)?;
    check(&output)?;
    let file = output.join("files/docs/a");
    for (body, expected) in [("ab", "size mismatch"), ("abc", "checksum mismatch")] {
        fs::write(&file, body)?;
        assert!(check(&output).unwrap_err().to_string().contains(expected));
        assert_eq!(fs::read_to_string(&file)?, body);
    }
    assert_eq!(fs::read(ws.root.join("docs/a"))?, b"one");
    Ok(())
}

#[test]
fn card_only_handoff_requires_valid_contents_even_with_a_matching_checksum() -> Result<()> {
    let (_dir, ws) = workspace();
    let output = ws.root.join("handoff");
    fs::write(ws.root.join("notes"), "one")?;
    export(&ws, &output, &["notes".into()], None, false)?;
    fs::remove_file(output.join("files/notes"))?;
    fs::remove_dir(output.join("files"))?;
    let card = output.join("task-card.json");
    for (data, valid) in [
        (json!(null), false),
        (json!({"goal":""}), false),
        (json!({"goal":"review"}), true),
    ] {
        let bytes = serde_json::to_vec_pretty(&data)?;
        fs::write(&card, &bytes)?;
        let manifest = json!({"format":"i-context-handoff", "version":1, "files":[],
            "task_card":{"path":"task-card.json", "sha256":format!("{:x}",Sha256::digest(&bytes))}});
        fs::write(output.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
        assert_eq!(check(&output).is_ok(), valid);
        assert_eq!(fs::read(&card)?, bytes);
    }
    Ok(())
}
