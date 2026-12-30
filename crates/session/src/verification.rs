//! The plan digest also commits to these expected digests. Source under test
//! remains live; only explicitly named verifier inputs go into the snapshot.
use crate::state;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Default, Deserialize)]
#[serde(transparent)]
pub struct PinnedFiles(BTreeMap<String, String>);

impl PinnedFiles {
    pub fn validate(&self, root: &Path, plan: &Value) -> Result<()> {
        if plan.get("pinned_files").is_none() {
            return Ok(());
        }
        ensure!(
            (1..=16).contains(&self.0.len()),
            "expected 1..16 pinned files"
        );
        for check in plan["checks"].as_array().context("missing checks")? {
            if check["kind"] == "command" {
                let argv = &check["argv"];
                ensure!(
                    matches!(argv[0].as_str(), Some("node" | "python3" | "sh"))
                        && argv[1]
                            .as_str()
                            .is_some_and(|path| self.0.contains_key(path)),
                    "pinned checks require node, python3 or sh followed by a pinned script"
                );
            }
        }
        self.verify(root)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }

    pub fn verify(&self, root: &Path) -> Result<()> {
        self.check(root, None)
    }

    pub fn stage(&self, root: &Path) -> Result<Option<tempfile::TempDir>> {
        if self.is_empty() {
            return Ok(None);
        }
        let dir = tempfile::tempdir()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
        }
        self.check(root, Some(dir.path()))?;
        Ok(Some(dir))
    }

    fn check(&self, root: &Path, snapshot: Option<&Path>) -> Result<()> {
        for (name, expected) in &self.0 {
            ensure!(
                name.len() <= 512
                    && !name.starts_with('-')
                    && !name.contains(['\\', ':'])
                    && !name.chars().any(char::is_control)
                    && name.split('/').all(|s| !matches!(s, "" | "." | "..")),
                "invalid pinned path"
            );
            let mut file = root.to_path_buf();
            for part in name.split('/') {
                file.push(part);
                ensure!(
                    !fs::symlink_metadata(&file)?.is_symlink(),
                    "pinned path contains a symbolic link"
                );
            }
            let bytes = state::read_bounded(&file, 1_048_576)?;
            ensure!(
                &format!("{:x}", Sha256::digest(&bytes)) == expected,
                "pinned verifier changed: {name}"
            );
            if let Some(dir) = snapshot {
                // Never re-open the mutable workspace file after checking it.
                use std::io::Write;
                let path = dir.join(name);
                fs::create_dir_all(path.parent().context("invalid snapshot path")?)?;
                let mut output = fs::File::create_new(path)?;
                output.write_all(&bytes)?;
                let mut permissions = output.metadata()?.permissions();
                permissions.set_readonly(true);
                output.set_permissions(permissions)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pinned_files_reject_missing_hashes_aliases_and_indirect_commands() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let script = root.join("run.js");
        fs::write(&script, "ok")?;
        let hash = format!("{:x}", Sha256::digest("ok"));
        let pins = |path: &str| -> Result<PinnedFiles> {
            Ok(serde_json::from_value(json!({(path):hash}))?)
        };
        let original = pins("run.js")?;
        let plan = |argv: Value| json!({"pinned_files":{"run.js":hash},"checks":[{"kind":"command","argv":argv}]});
        let check = plan(json!(["node", "run.js"]));
        original.validate(root, &check)?;
        let mixed = json!({"pinned_files":check["pinned_files"],
            "checks":[check["checks"][0],{"kind":"file_exists","path":"result.txt"}]});
        original.validate(root, &mixed)?;
        let long = "x".repeat(513);
        assert_eq!(
            pins(&long)?.verify(root).unwrap_err().to_string(),
            "invalid pinned path"
        );
        assert!(PinnedFiles::default().validate(root, &check).is_err());
        assert!(
            original
                .validate(root, &plan(json!(["node", "other.js"])))
                .is_err()
        );
        assert!(
            original
                .validate(root, &plan(json!(["env", "run.js"])))
                .is_err()
        );
        for name in [
            "",
            "/run.js",
            "a//b",
            "./run.js",
            "../run.js",
            "run.js/",
            "C:/run.js",
            "a\\run.js",
            "-c",
            "a\nrun.js",
        ] {
            assert!(pins(name)?.verify(root).is_err(), "{name}");
        }
        let snapshot = original.stage(root)?.unwrap();
        let copy = snapshot.path().join("run.js");
        assert!(copy.metadata()?.permissions().readonly());
        fs::write(&script, "changed")?;
        assert_eq!(fs::read_to_string(&copy)?, "ok");
        assert!(original.stage(root).is_err());
        fs::remove_file(script)?;
        assert!(original.verify(root).is_err());
        #[cfg(unix)]
        {
            fs::create_dir(root.join("scripts"))?;
            fs::write(root.join("scripts/run.js"), "ok")?;
            std::os::unix::fs::symlink("scripts", root.join("alias"))?;
            std::os::unix::fs::symlink("scripts/run.js", root.join("run.js"))?;
            assert!(pins("alias/run.js")?.verify(root).is_err());
            assert!(original.verify(root).is_err());
        }
        Ok(())
    }
}
