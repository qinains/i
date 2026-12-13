use i::{
    platform::{Capabilities, FileSystem, native::NativeFs},
    workspace::{Limits, Workspace, path::validate, tool_schemas},
};
use serde_json::json;
use std::path::Path;

#[test]
fn reject_workspace_escape() {
    for p in [
        "../x", "/x", "C:/x", "a\\b", "x\0", "a/../b", "", ".", "././",
    ] {
        assert!(validate(p, false).is_err(), "{p:?}");
    }
    assert!(validate("中文/文件.txt", false).is_ok());
}
#[tokio::test]
async fn restricted_files_filter_direct_and_recursive_tools() {
    let root = tempfile::tempdir().unwrap();
    let local = NativeFs::new(root.path().into()).unwrap();
    let fs = NativeFs::new(root.path().into()).unwrap().restricted();
    for path in [
        ".env",
        ".i/attachments/file.png",
        "client.PEM",
        "id_ed25519",
        "credentials.json",
    ] {
        let p = Path::new(path);
        local.write_file(p, b"sentinel-private").await.unwrap();
        assert!(fs.read_file(p).await.is_err());
        assert!(fs.write_file(p, b"replacement").await.is_err());
        assert_eq!(local.read_file(p).await.unwrap(), b"sentinel-private");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(".env", root.path().join("alias")).unwrap();
        std::fs::hard_link(root.path().join(".env"), root.path().join("copy")).unwrap();
        for path in ["alias", "copy"] {
            assert!(fs.read_file(Path::new(path)).await.is_err());
            assert!(fs.write_file(Path::new(path), b"bad").await.is_err());
        }
    }
    fs.write_file(Path::new("safe.txt"), b"sentinel-public")
        .await
        .unwrap();
    let ws = Workspace::new(fs, Limits::browser());
    for (name, args) in [
        ("list", json!({})),
        ("glob", json!({"patterns":["**/*"]})),
        ("search", json!({"pattern":"sentinel"})),
    ] {
        let output = ws.execute(name, &args).await.unwrap().to_string();
        assert!(output.contains("safe.txt"), "{output}");
        for hidden in [
            ".env",
            "client.PEM",
            "sentinel-private",
            "alias",
            "copy",
            "credentials.json",
        ] {
            assert!(!output.contains(hidden), "{output}");
        }
    }
    assert_eq!(ws.archive(&Default::default()).await.unwrap().entries, 1);
    assert!(
        ws.execute("view_image", &json!({"path":".i/attachments/file.png"}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn unicode_binary_and_edit_semantics() {
    let root = tempfile::tempdir().unwrap();
    let ws = Workspace::new(
        NativeFs::new(root.path().into()).unwrap(),
        Limits::browser(),
    );
    ws.fs
        .write_file(Path::new("nested/中文.bin"), &[0, 255])
        .await
        .unwrap();
    assert_eq!(
        ws.fs.read_file(Path::new("nested/中文.bin")).await.unwrap(),
        [0, 255]
    );
    ws.execute("write", &json!({"path":"a.txt","content":"same\nsame\n"}))
        .await
        .unwrap();
    assert!(
        ws.execute(
            "edit",
            &json!({"path":"a.txt","edits":[{"old":"same","new":"x"}]})
        )
        .await
        .is_err()
    );
    ws.execute(
        "edit",
        &json!({"path":"a.txt","edits":[{"old":"same","new":"x","line_number":2}]}),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.txt")).unwrap(),
        "same\nx\n"
    );
    assert!(
        ws.execute("read", &json!({"files":[{"path":"nested/中文.bin"}]}))
            .await
            .unwrap()["output"]
            .as_str()
            .unwrap()
            .contains("expected UTF-8")
    );
    assert!(
        ws.execute("shell", &json!({"command":"true"}))
            .await
            .is_err()
    );
    let listing = ws.execute("list", &json!({})).await.unwrap();
    assert!(listing["output"].as_str().unwrap().contains("a.txt"));
}
#[test]
fn browser_schema_has_files_but_no_shell() {
    let schemas = tool_schemas(Capabilities::BROWSER);
    let names: Vec<_> = schemas
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["function"]["name"].as_str().unwrap())
        .collect();
    for name in [
        "read",
        "write",
        "edit",
        "view_image",
        "list",
        "download",
        "glob",
        "search",
    ] {
        assert!(names.contains(&name));
    }
    assert!(!names.contains(&"shell"));
}
#[cfg(unix)]
#[tokio::test]
async fn native_symlink_escape() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
    let fs = NativeFs::new(root.path().into()).unwrap();
    assert!(
        fs.write_file(Path::new("link/escape"), b"bad")
            .await
            .is_err()
    );
    assert!(!outside.path().join("escape").exists());
}
#[tokio::test]
async fn file_limit_prevents_write() {
    let root = tempfile::tempdir().unwrap();
    let ws = Workspace::new(
        NativeFs::new(root.path().into()).unwrap(),
        Limits {
            file_bytes: 2,
            write_bytes: 2,
            output_bytes: 100,
        },
    );
    assert!(
        ws.execute("write", &json!({"path":"x","content":"abc"}))
            .await
            .is_err()
    );
    assert!(!root.path().join("x").exists());
}

#[tokio::test]
async fn only_canonical_read_and_edit_forms_are_accepted() {
    let root = tempfile::tempdir().unwrap();
    let ws = Workspace::new(
        NativeFs::new(root.path().into()).unwrap(),
        Limits::browser(),
    );
    ws.fs.write_file(Path::new("a"), b"old\r\n").await.unwrap();
    for args in [
        json!({"path":"a"}),
        json!({"path":"a","offset":1,"limit":1}),
        json!({"files":[{"path":"a"}],"path":"missing"}),
        json!({"files":[{"path":"a"}],"offset":1}),
        json!({"files":[{"path":"a"}],"limit":1}),
    ] {
        assert!(
            ws.execute("read", &args).await.is_err(),
            "accepted obsolete or mixed read: {args}"
        );
    }
    for args in [
        json!({"path":"a","old":"old","new":"wrong"}),
        json!({"path":"a","old":"old","new":"wrong","edits":[{"old":"old","new":"new"}]}),
        json!({"path":"a","line_number":1,"edits":[{"old":"old","new":"new"}]}),
        json!({"path":"a","edits":[{"old":"old","new":"new","path":"other"}]}),
    ] {
        assert!(
            ws.execute("edit", &args).await.is_err(),
            "accepted obsolete or mixed edit: {args}"
        );
        assert_eq!(ws.fs.read_file(Path::new("a")).await.unwrap(), b"old\r\n");
    }
    ws.execute(
        "edit",
        &json!({"path":"a","edits":[{"old":"old","new":"new"}]}),
    )
    .await
    .unwrap();
    assert_eq!(ws.fs.read_file(Path::new("a")).await.unwrap(), b"new\r\n");
    assert!(
        ws.execute("read", &json!({"files":[{"path":"a"}]}))
            .await
            .is_ok()
    );
}
