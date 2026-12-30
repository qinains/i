//! A completed turn can seal its accepted working copy into the last WAL frame.
//! Missing, stale, oversized or interrupted seals always use normal journal recovery.
use super::*;
use std::io::{Seek, SeekFrom};

const LIMIT: usize = 128 * 1024;

#[derive(Serialize, Deserialize)]
struct Seal {
    snapshot: Stamp,
    generation: String,
    workspace: PathBuf,
    start: usize,
    count: usize,
    message_bytes: usize,
    images: std::collections::BTreeSet<String>,
    task_card: Value,
    digest: String,
}

// Stop at the root generation key. Do not scan message bodies or accept a
// generation-looking string from an instruction or a nested object.
struct Generation<'a>(&'a mut Option<String>);
impl<'de> serde::de::Visitor<'de> for Generation<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session header")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if key == "log_generation" {
                *self.0 = Some(map.next_value()?);
                return Err(serde::de::Error::custom("end of header"));
            }
            map.next_value::<serde::de::IgnoredAny>()?;
        }
        Err(serde::de::Error::missing_field("log_generation"))
    }
}

pub(super) fn generation(path: &Path) -> Option<String> {
    use serde::Deserializer;
    let file = io::BufReader::new(File::open(path).ok()?.take(LIMIT as u64));
    let mut generation = None;
    let _ =
        serde_json::Deserializer::from_reader(file).deserialize_map(Generation(&mut generation));
    generation
}

impl Writer {
    pub fn hidden_rows(&self) -> usize {
        self.hidden
    }

    /// Must be called under the same exclusive session lock as open_for_turn.
    /// Returned state contains the host system slot and just the new suffix.
    pub fn resume_suffix(path: &Path, workspace: &Path, digest: &str) -> Option<Self> {
        Self::try_suffix(path, workspace, digest).ok()
    }

    fn try_suffix(path: &Path, workspace: &Path, digest: &str) -> Result<Self> {
        let snapshot = stamp(path).context("no snapshot")?;
        ensure!(snapshot.1 <= SNAPSHOT_MAX as u64, "snapshot too large");
        let generation = generation(path).context("missing generation")?;
        let log = log_path(path, &generation)?;
        let end = stamp(&log).context("no journal")?.1;
        ensure!(end > 0 && end <= LOG_MAX as u64, "invalid journal length");
        let mut file = File::open(&log)?;
        let start = end.saturating_sub(LIMIT as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::new();
        file.take(LIMIT as u64).read_to_end(&mut buf)?;
        let data = buf.strip_suffix(b"\n").context("unfinished journal")?;
        let line = data
            .rsplit(|c| *c == b'\n')
            .next()
            .context("missing seal")?;
        let mut frame: Value = serde_json::from_slice(checked_body(line)?)?;
        let seal: Seal = serde_json::from_value(
            frame
                .get_mut("working_seal")
                .context("missing seal")?
                .take(),
        )?;
        let record: Record = serde_json::from_value(frame)?;
        ensure!(
            record.seq > 0
                && record.seq <= 4098
                && seal.start.checked_add(line.len() + 1) == Some(end as usize)
                && seal.snapshot == snapshot
                && seal.generation == generation
                && seal.workspace == workspace
                && seal.digest == digest
                && seal.count >= 2
                && seal.count <= seal.message_bytes
                && seal.message_bytes < usize::MAX - SNAPSHOT_MAX,
            "stale working checkpoint"
        );
        ensure!(
            matches!(record.change, Change::Meter { .. }),
            "not a completed turn"
        );
        let mut state = json!({"version":1,"workspace":workspace,"log_generation":generation,
            "messages":[{"role":"system","content":""}],"message_runs":[],"task_card":seal.task_card});
        apply(&mut state, record.change)?;
        Ok(Self {
            rewind_turn: uuid::Uuid::new_v4(),
            rewind_index: 0,
            path: path.into(),
            lazy_images: true,
            poisoned: false,
            image_refs: seal.images,
            hidden: seal.count - 1,
            seal: None,
            loaded: Loaded {
                state,
                log: Some(log),
                seq: record.seq,
                end: end as usize,
            },
            message_bytes: seal.message_bytes,
            #[cfg(test)]
            fault: None,
        })
    }

    pub fn seal_working_copy(&mut self, digest: String) {
        if self.state()["journal"].is_null() && digest.len() == 64 {
            self.seal = Some(digest);
        }
    }

    pub(super) fn take_seal(&mut self) -> Option<Value> {
        let digest = self.seal.take()?;
        let state = self.state();
        let seal = Seal {
            snapshot: stamp(&self.path)?,
            generation: state["log_generation"].as_str()?.into(),
            workspace: state["workspace"].as_str()?.into(),
            start: self.loaded.end,
            count: self.hidden + state["messages"].as_array()?.len(),
            message_bytes: self.message_bytes,
            images: self.image_refs.clone(),
            task_card: state["task_card"].clone(),
            digest,
        };
        (serde_json::to_vec(&seal).ok()?.len() < LIMIT / 2).then(|| json!(seal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_requires_a_root_field_within_the_header_budget() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("session.json");
        for invalid in [
            r#"[]"#,
            r#"{"messages":[{"log_generation":"nested"}]}"#,
            r#"{"log_generation":false}"#,
        ] {
            fs::write(&path, invalid)?;
            assert!(generation(&path).is_none());
        }
        let header = r#"{"card":{"log_generation":"nested"},"log_generation":"root","messages":["#;
        fs::write(&path, header)?;
        assert_eq!(generation(&path).as_deref(), Some("root"));
        fs::write(&path, format!("{}{header}", " ".repeat(LIMIT)))?;
        assert!(generation(&path).is_none());
        Ok(())
    }

    #[test]
    fn stale_seal_metadata_never_overrides_journal_recovery() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("session.json");
        let _lock = crate::session_lock::SessionLock::acquire(&path)?;
        let digest = "a".repeat(64);
        let resume = || Writer::resume_suffix(&path, tmp.path(), &digest);
        let mut writer = Writer::open_for_turn(&path, tmp.path())?;
        writer.commit(
            &[
                json!({"role":"system"}),
                json!({"role":"user","content":"first"}),
            ],
            &Value::Null,
        )?;
        assert!(resume().is_none());
        writer.seal_working_copy(digest.clone());
        writer.record_usage(&json!({"resources":{"requests":1}}))?;
        let log = writer.loaded.log.clone().context("journal")?;
        drop(writer);
        let expected = inspect(&path)?;
        assert_eq!(resume().context("valid seal")?.hidden_rows(), 1);
        let raw = fs::read(&log)?;
        let frame: Value =
            serde_json::from_slice(checked_body(raw.strip_suffix(b"\n").context("frame")?)?)?;
        // Preserve the checksum so each case reaches the checkpoint admission checks.
        for (field, value) in [
            ("/seq", json!(0)),
            ("/seq", json!(4099)),
            ("/working_seal/start", json!(usize::MAX)),
            ("/working_seal/snapshot/1", json!(0)),
            ("/working_seal/generation", json!("0".repeat(32))),
            ("/working_seal/count", json!(1)),
            ("/working_seal/message_bytes", json!(0)),
            ("/working_seal/message_bytes", json!(usize::MAX)),
        ] {
            let mut changed = frame.clone();
            *changed.pointer_mut(field).context("fixture field")? = value;
            let body = changed.to_string();
            let bytes = format!("{:x} {body}\n", Sha256::digest(body.as_bytes()));
            fs::write(&log, &bytes)?;
            assert!(resume().is_none(), "{field}");
            if field == "/seq" {
                assert!(Writer::open_for_turn(&path, tmp.path()).is_err());
            } else {
                assert_eq!(Writer::open_for_turn(&path, tmp.path())?.state(), &expected);
            }
            assert_eq!(fs::read_to_string(&log)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn interrupted_meter_append_requires_reopen_and_charges_retry_once() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("session.json");
        let _lock = crate::session_lock::SessionLock::acquire(&path)?;
        let digest = "a".repeat(64);
        let resume = || Writer::resume_suffix(&path, tmp.path(), &digest);
        let mut writer = Writer::open_for_turn(&path, tmp.path())?;
        let messages = [
            json!({"role":"system"}),
            json!({"role":"user","content":"work"}),
        ];
        writer.commit(&messages, &Value::Null)?;
        writer.seal_working_copy("short".into());
        writer.record_usage(&json!({"resources":{"requests":1}}))?;
        assert!(Writer::resume_suffix(&path, tmp.path(), "short").is_none());
        writer.begin(&json!({"calls":[{"id":"x","status":"pending"}]}))?;
        writer.seal_working_copy(digest.clone());
        writer.record_usage(&json!({"resources":{"requests":1}}))?;
        assert!(resume().is_none());
        assert_eq!(inspect(&path)?["journal"]["calls"][0]["status"], "pending");
        writer.tool("x", "finished", Some(&json!({"output":"ok"})))?;
        writer.commit(&messages, &Value::Null)?;
        let before = inspect(&path)?;
        let usage = json!({"resources":{"requests":2,"priced_responses":2,"estimated_usd":0.25}});
        let key = uuid::Uuid::new_v4().to_string();
        writer.seal_working_copy(digest.clone());
        writer.fault = Some(crate::session_log::tests::WriteFault::DiskFull);
        assert!(writer.record_turn(&usage, Some(&key)).is_err());
        assert!(writer.requires_reopen());
        assert!(writer.record_turn(&usage, Some(&key)).is_err());
        assert_eq!(writer.state(), &before);
        drop(writer);
        assert!(resume().is_none());
        assert_eq!(inspect(&path)?, before);
        let mut writer = Writer::open_for_turn(&path, tmp.path())?;
        writer.seal_working_copy(digest.clone());
        writer.record_turn(&usage, Some(&key))?;
        drop(writer);
        let recovered = resume().context("repaired seal")?;
        assert_eq!(recovered.state()["completed_turn_key"], key);
        let meter = &recovered.state()["session_meter"];
        assert_eq!(meter["turns"], 3);
        assert_eq!(meter["requests"], 4);
        assert_eq!(meter["cost"], 0.25);
        assert_eq!(&inspect(&path)?["session_meter"], meter);
        Ok(())
    }

    #[test]
    fn display_waits_for_writer_even_when_opened_mid_turn() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("session.json");
        let mut idle = DisplayWatch::new(&path);
        let lock = crate::session_lock::SessionLock::acquire(&path)?;
        let mut writer = Writer::open_for_turn(&path, tmp.path())?;
        writer.commit(
            &[json!({"role":"system","content":"original"})],
            &Value::Null,
        )?;
        writer.record_turn(&json!({"resources":{"requests":1}}), None)?;
        drop(writer);
        let mut late = DisplayWatch::new(&path);
        assert!(!idle.changed(&path));
        assert!(!late.changed(&path));
        drop(lock);
        for watch in [&mut idle, &mut late] {
            assert!(watch.changed(&path));
            assert!(!watch.changed(&path));
            assert!(!watch.changed(&tmp.path().join("other.json")));
        }
        Ok(())
    }

    #[test]
    fn sealed_suffix_reopens_appends_rotates_and_rejects_stale_state() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("session.json");
        let digest = "a".repeat(64);
        let usage = json!({"resources":{"requests":1}});
        let mut writer = Writer::open_for_turn(&path, tmp.path())?;
        let first = vec![
            json!({"role":"system","content":"original"}),
            json!({"role":"user","content":"x".repeat(1_500_000)}),
            json!({"role":"assistant","content":"answer"}),
        ];
        writer.commit(&first, &Value::Null)?;
        writer.seal_working_copy(digest.clone());
        writer.record_turn(&usage, None)?;
        drop(writer);
        let open = || Writer::resume_suffix(&path, tmp.path(), &digest);
        assert!(Writer::resume_suffix(&path, tmp.path(), &"b".repeat(64)).is_none());
        assert!(Writer::resume_suffix(&path, &tmp.path().join("other"), &digest).is_none());
        let mut writer = Writer::try_suffix(&path, tmp.path(), &digest)?;
        assert_eq!(writer.hidden_rows(), 2);
        let mut suffix = vec![
            json!({"role":"system","content":"new prompt"}),
            json!({"role":"user","content":"second"}),
        ];
        writer.commit(&suffix, &Value::Null)?;
        assert!(open().is_none());
        writer.begin(&json!({"assistant":{},"calls":[{"id":"call","status":"pending"}]}))?;
        writer.tool("call", "executing", None)?;
        assert!(open().is_none());
        assert_eq!(
            inspect(&path)?["journal"]["calls"][0]["status"],
            "executing"
        );
        writer.tool("call", "finished", Some(&json!({"output":"ok"})))?;
        suffix.push(json!({"role":"assistant","content":"second reply"}));
        writer.commit(&suffix, &Value::Null)?;
        writer.seal_working_copy(digest.clone());
        writer.record_turn(&usage, None)?;
        drop(writer);
        let mut writer = open().context("second seal")?;
        assert_eq!(writer.hidden_rows(), 4);
        assert_eq!(writer.state()["session_meter"]["turns"], 2);
        let old_log = writer.loaded.log.clone();
        let mut tail = vec![
            suffix[0].clone(),
            json!({"role":"user","content":"z".repeat(LOG_TARGET+1)}),
        ];
        writer.commit(&tail, &Value::Null)?;
        assert_ne!(writer.loaded.log, old_log);
        tail.push(json!({"role":"assistant","content":"third reply"}));
        writer.commit(&tail, &Value::Null)?;
        writer.seal_working_copy(digest.clone());
        writer.record_turn(&usage, None)?;
        drop(writer);
        let state = inspect(&path)?;
        let messages = state["messages"].as_array().unwrap();
        assert_eq!(&messages[..3], &first);
        assert_eq!(&messages[3..5], &suffix[1..]);
        assert_eq!(&messages[5..], &tail[1..]);
        let writer = open().context("seal after rotation")?;
        let log = writer.loaded.log.as_ref().unwrap();
        OpenOptions::new()
            .append(true)
            .open(log)?
            .write_all(b"partial")?;
        assert!(open().is_none());
        assert!(inspect(&path)? == state);
        Ok(())
    }
}
