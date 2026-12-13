#[cfg(unix)]
#[test]
fn slash_menu_pty_preserves_explicit_execution_and_paste_boundaries() {
    use std::{
        path::{Path, PathBuf},
        process::Command,
    };
    let fixture = std::env::var_os("I_TEST_FIXTURE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/i-test-fixtures")
        });
    assert!(
        fixture.is_absolute() && fixture.is_file(),
        "build the native PTY helper first: cargo build --manifest-path tools/test-fixtures/Cargo.toml --target-dir target"
    );
    use sha2::{Digest, Sha256};
    let fixture_hash = format!("{:x}", Sha256::digest(std::fs::read(&fixture).unwrap()));
    std::thread::scope(|scope| {
        let fixture_fixed = &fixture;
        scope.spawn(move || {
            let output = Command::new(fixture_fixed)
                .args(["console-menu-pty", env!("CARGO_BIN_EXE_i-plugins")])
                .env("I_TEST_CONSOLE_COLOR", "1")
                .env("I_TEST_CONSOLE_FIXED", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("PASS: fixed composer"));
        });
        for color in [false, true] {
            let fixture = &fixture;
            let fixture_hash = &fixture_hash;
            scope.spawn(move || {
                let mut command = Command::new(fixture);
                command.env_remove("I_TEST_CONSOLE_FIXED");
                command.env("I_TEST_FIXTURE_SHA256", fixture_hash);
                command.args(["console-menu-pty", env!("CARGO_BIN_EXE_i-plugins")]);
                if color {
                    command.env("I_TEST_CONSOLE_COLOR", "1");
                } else {
                    command.env_remove("I_TEST_CONSOLE_COLOR");
                }
                let output = command.output().unwrap();
                assert!(
                    output.status.success(),
                    "color={color}\n{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(String::from_utf8_lossy(&output.stdout).contains("PASS: slash menu"));
            });
        }
    });
}
