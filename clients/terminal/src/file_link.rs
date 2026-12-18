use std::path::{Component, Path};

pub(crate) fn supported(name: &str) -> bool {
    if name.len() > 4096 || (name.contains("://") && !name.starts_with("file:///")) {
        return false;
    }
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    ext.len() <= 5
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "jpg"
                | "jpeg"
                | "png"
                | "webp"
                | "gif"
                | "heic"
                | "heif"
                | "avif"
                | "bmp"
                | "tif"
                | "tiff"
                | "mp4"
                | "mov"
                | "m4v"
                | "webm"
                | "mkv"
                | "avi"
                | "mpg"
                | "mpeg"
                | "mp3"
                | "m4a"
                | "wav"
                | "aac"
                | "ogg"
                | "flac"
                | "opus"
                | "pdf"
        )
}

// No filesystem work while scrolling. Resolve and validate the actual target at click time.
pub(crate) fn resolve(root: &Path, name: &str) -> Option<String> {
    let decoded;
    let name = if name.starts_with("file:///") {
        let url = url::Url::parse(name).ok()?;
        if url.host().is_some() || url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        decoded = url.to_file_path().ok()?;
        decoded.to_str()?
    } else {
        name
    };
    if !supported(name)
        || name.contains(char::is_control)
        || name.starts_with("//")
        || name.starts_with("\\\\")
        || name.contains("://")
    {
        return None;
    }
    let path = Path::new(name);
    if path.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(p) if p.to_string_lossy().contains(':'))
    }) {
        return None;
    }
    let actual = dunce::canonicalize(root.join(path)).ok()?;
    let root = dunce::canonicalize(root).ok()?;
    if !actual.starts_with(root) || !actual.is_file() || !supported(actual.to_str()?) {
        return None;
    }
    url::Url::from_file_path(actual).ok().map(Into::into)
}

#[test]
fn resolves_only_regular_workspace_media() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("work");
    std::fs::create_dir(&root).unwrap();
    for name in [
        "a #1.JPG",
        "demo.mov",
        "music.flac",
        "doc.pdf",
        "script.command",
    ] {
        std::fs::write(root.join(name), []).unwrap();
    }
    assert!(
        resolve(&root, "a #1.JPG")
            .unwrap()
            .ends_with("a%20%231.JPG")
    );
    for name in ["demo.mov", "music.flac", "doc.pdf"] {
        let uri = resolve(&root, root.join(name).to_str().unwrap()).unwrap();
        assert_eq!(resolve(&root, &uri).as_ref(), Some(&uri));
    }
    for name in [
        "../outside.png",
        "script.command",
        "missing.jpg",
        "file:///a.png",
        "//host/file.mp4",
    ] {
        assert!(resolve(&root, name).is_none());
    }
    #[cfg(unix)]
    {
        std::fs::write(dir.path().join("outside.png"), []).unwrap();
        for path in [dir.path().join("outside.png"), root.join("script.command")] {
            std::os::unix::fs::symlink(path, root.join("pic.png")).unwrap();
            assert!(resolve(&root, "pic.png").is_none());
            std::fs::remove_file(root.join("pic.png")).unwrap();
        }
    }
}
