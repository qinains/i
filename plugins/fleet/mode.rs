//! Per-session delegation preference. This is not a grant of tool or budget authority.
use anyhow::{Context, Result, ensure};
use i_session::state;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    str::FromStr,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Preference {
    #[default]
    Auto,
    Solo,
    Parallel,
    Fleet,
}

impl FromStr for Preference {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "solo" => Ok(Self::Solo),
            "parallel" => Ok(Self::Parallel),
            "fleet" => Ok(Self::Fleet),
            _ => Err("expected auto, solo, parallel or fleet".into()),
        }
    }
}

impl Preference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Solo => "solo",
            Self::Parallel => "parallel",
            Self::Fleet => "fleet",
        }
    }

    pub fn load(session: Option<&Path>) -> Result<Self> {
        let Some(session) = session else {
            return Ok(Self::Auto);
        };
        Ok(Self::read(session)?.1.unwrap_or_default())
    }

    pub fn save(self, session: &Path) -> Result<()> {
        // Never replace an unrelated file at a custom --session path.
        let (path, previous) = Self::read(session)?;
        if self == Self::Auto {
            if previous.is_some() {
                fs::remove_file(path)?;
            }
        } else {
            fs::create_dir_all(path.parent().context("missing session directory")?)?;
            state::atomic(&path, &serde_json::json!({"agent_mode":self.as_str()}))?;
        }
        Ok(())
    }

    pub fn session_deleted(session: &Path) -> Result<()> {
        // A custom session may have unrelated siblings. Remove only our own record.
        if let Ok((path, Some(_))) = Self::read(session) {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn read(session: &Path) -> Result<(PathBuf, Option<Self>)> {
        ensure!(session.file_name().is_some(), "missing session name");
        ensure!(!session.is_symlink(), "session path cannot be a symlink");
        // On Windows a lookup below a regular file can return NotFound, just
        // like a new session. Check the directory itself before defaulting.
        if let Some(parent) = session.parent().filter(|p| !p.as_os_str().is_empty()) {
            match fs::symlink_metadata(parent) {
                Ok(meta) => ensure!(meta.is_dir(), "expected a regular session directory"),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        // Keep the full name, including any custom extension. Not a session JSON file.
        let path = session.with_added_extension("agent-mode");
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok((path, None)),
            Err(error) => return Err(error.into()),
            Ok(meta) => ensure!(meta.is_file(), "expected a regular agent preference file"),
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Record {
            agent_mode: String,
        }
        let value: Record = serde_json::from_slice(&state::read_bounded(&path, 64)?)?;
        let mode = value.agent_mode.parse().map_err(anyhow::Error::msg)?;
        Ok((path, Some(mode)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_preserves_custom_session_names_and_resets_to_auto() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("sessions");
        let first = root.join("same.json");
        let second = root.join("same.other");
        assert_eq!(Preference::load(None)?, Preference::Auto);
        assert_eq!(Preference::load(Some(&first))?, Preference::Auto);
        Preference::Auto.save(&first)?;
        assert!(!root.exists());

        Preference::Solo.save(&second)?;
        fs::write(&second, "session")?;
        for mode in [
            Preference::Parallel,
            Preference::Fleet,
            Preference::Solo,
            Preference::Auto,
        ] {
            assert_eq!(mode.as_str().parse::<Preference>(), Ok(mode));
            mode.save(&first)?;
            assert_eq!(Preference::load(Some(&first))?, mode);
            assert_eq!(Preference::load(Some(&second))?, Preference::Solo);
            assert!(!first.exists());
        }
        assert!(!root.join("same.json.agent-mode").exists());
        assert_eq!(fs::read_to_string(second)?, "session");
        Ok(())
    }

    #[test]
    fn preference_reads_a_session_name_without_a_directory() -> Result<()> {
        let record = tempfile::Builder::new()
            .suffix(".agent-mode")
            .tempfile_in(".")?;
        let session = Path::new(record.path().file_stem().unwrap());
        fs::write(record.path(), br#"{"agent_mode":"solo"}"#)?;
        assert_eq!(Preference::load(Some(session))?, Preference::Solo);
        Ok(())
    }

    #[test]
    fn invalid_or_unrelated_sidecars_are_never_overwritten() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let session = dir.path().join("test");
        let sidecar = session.with_added_extension("agent-mode");
        let rejects = |path: &Path| {
            assert!(Preference::load(Some(path)).is_err());
            assert!(Preference::Fleet.save(path).is_err());
            assert!(Preference::Auto.save(path).is_err());
        };
        rejects(Path::new("."));
        for data in [
            r#""fleet""#,
            r#"{"agent_mode":"invalid"}"#,
            r#"{"agent_mode":"solo","extra":0}"#,
            r#"{"messages":[]}"#,
            &"x".repeat(65),
        ] {
            fs::write(&sidecar, data)?;
            rejects(&session);
            assert_eq!(fs::read_to_string(&sidecar)?, data);
        }
        let child = sidecar.join("child");
        rejects(&child);
        #[cfg(unix)]
        rejects(&child.join("nested")); // parent lookup itself returns ENOTDIR
        rejects(&dir.path().join("invalid\0name"));
        rejects(&dir.path().join("invalid\0directory").join("session"));
        Preference::session_deleted(&child)?;
        assert_eq!(fs::read_to_string(&sidecar)?, "x".repeat(65));
        fs::remove_file(&sidecar)?;
        fs::create_dir(&sidecar)?;
        rejects(&session);
        assert!(sidecar.is_dir());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn preference_rejects_live_and_dangling_links() -> Result<()> {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir()?;
        let session = dir.path().join("test.json");
        let sidecar = session.with_added_extension("agent-mode");
        let target = dir.path().join("target");
        let rejects = |path: &Path| {
            assert!(Preference::load(Some(path)).is_err());
            assert!(Preference::Solo.save(path).is_err());
            assert!(Preference::Auto.save(path).is_err());
        };
        symlink(&target, &sidecar)?;
        rejects(&session);
        assert!(!target.exists());
        fs::write(&target, r#""fleet""#)?;
        rejects(&session);
        assert!(sidecar.is_symlink());
        assert_eq!(fs::read_to_string(&target)?, r#""fleet""#);
        fs::remove_file(&sidecar)?;
        symlink(&target, &session)?;
        rejects(&session);
        symlink(dir.path(), dir.path().join("alias"))?;
        rejects(&dir.path().join("alias/other.json"));
        assert!(!dir.path().join("other.json.agent-mode").exists());
        Ok(())
    }
}
