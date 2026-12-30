use super::*;
#[test]
fn first_run_install_choice_is_remembered_but_errors_are_retryable() {
    for accepted in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut installs = 0;
        first_run_once(
            root.path(),
            || Ok(accepted),
            || {
                installs += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(installs, usize::from(accepted));
        first_run_once(
            root.path(),
            || panic!("asked twice"),
            || panic!("installed twice"),
        )
        .unwrap();
    }
    let root = tempfile::tempdir().unwrap();
    assert!(first_run_once(root.path(), || bail!("EOF"), || Ok(())).is_err());
    assert!(first_run_once(root.path(), || Ok(true), || bail!("install failed")).is_err());
    first_run_once(root.path(), || Ok(false), || panic!("declined")).unwrap();
}

#[test]
fn concurrent_first_runs_only_prompt_once() {
    let root = tempfile::tempdir().unwrap();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                first_run_once(
                    root.path(),
                    || {
                        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Ok(false)
                    },
                    || panic!("declined"),
                )
                .unwrap();
            });
        }
    });
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}
#[test]
fn install_is_verified_atomic_and_preserves_previous_executable() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let bin = root.path().join("bin");
    std::fs::write(&source, b"first executable").unwrap();
    assert!(install::copy(&source, &bin, false, Some(&"0".repeat(64))).is_err());
    assert!(!bin.exists());
    let target = install::copy(&source, &bin, false, None).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"first executable");
    assert_eq!(install::copy(&source, &bin, false, None).unwrap(), target);
    std::fs::write(&source, b"second executable").unwrap();
    install::copy(&source, &bin, true, None).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"second executable");
    let backup = std::fs::read_dir(&bin)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().contains(".backup-"))
        .unwrap();
    assert_eq!(std::fs::read(backup.path()).unwrap(), b"first executable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o755
        );
        std::fs::remove_file(&target).unwrap();
        symlink(&source, &target).unwrap();
        assert!(install::copy(&source, &bin, true, None).is_err());
    }
}
#[test]
fn deployment_options_and_secret_references_fail_closed() {
    assert!(
        options(
            &["--key".into(), "never-print-this".into()],
            &["--model"],
            &[]
        )
        .unwrap_err()
        .to_string()
        .find("never-print-this")
        .is_none()
    );
    assert!(options(&["--model".into()], &["--model"], &[]).is_err());
    assert!(options(&["--replace=true".into()], &[], &["--replace"]).is_err());
    assert!(i_services::deployment_key("I_CREDENTIAL_invalid", String::new()).is_err());
    assert_eq!(
        i_services::deployment_key("I_CREDENTIAL_invalid", "env-priority".into()).unwrap(),
        "env-priority"
    );
    assert!(super::super::credentials::store("invalid\nkey").is_err());
}

#[test]
fn large_local_build_replaces_large_binary_with_exact_backup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("source");
    let bin = root.path().join("bin");
    let len = 64 * 1024 * 1024 + 1;
    std::fs::File::create(&source)?.set_len(len)?;
    let target = install::copy(&source, &bin, false, None)?;
    std::fs::File::create(&source)?.set_len(len + 1)?;
    install::copy(&source, &bin, true, None)?;
    let backup = std::fs::read_dir(&bin)?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().contains(".backup-"))
        .unwrap();
    assert_eq!(backup.metadata()?.len(), len);
    assert!(std::fs::read(backup.path())?.iter().all(|b| *b == 0));
    std::fs::File::create(&source)?.set_len(128 * 1024 * 1024 + 1)?;
    assert!(install::copy(&source, &bin, true, None).is_err());
    assert_eq!(target.metadata()?.len(), len + 1);
    Ok(())
}

#[test]
fn config_backup_keeps_original_size_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let config = root.path().join("config");
    std::fs::write(&config, b"original")?;
    assert_eq!(std::fs::read(backup(&config)?)?, b"original");
    std::fs::File::create(&config)?.set_len(64 * 1024 * 1024 + 1)?;
    assert!(backup(&config).is_err());
    assert_eq!(std::fs::read_dir(root.path())?.count(), 2);
    Ok(())
}
