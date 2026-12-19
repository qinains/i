//! One leased file: checkpoint followed by checksummed, ordered changes.
use super::{Entry, Journal, MAX_JOURNAL_BYTES, Receipt};
use crate::state::{commit_temp, read_bounded};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::OpenOptions, io::Write, path::PathBuf};
use uuid::Uuid;

const HEADER: &[u8] = b"i-share-v1\n";
const LIMIT: usize = MAX_JOURNAL_BYTES + 1024 * 1024;
const MAX_DELTAS: usize = 256;
// An accepted queue must still fit a checkpoint when all receipts gain a
// completion UUID, a full-width turn number and a terminal status.
const RECEIPT_RESERVE: usize = (super::MAX_SUBMISSIONS + 1) * 160;

fn checkpoint_limit(old: &Journal, new: &Journal) -> usize {
    if new.last_sequence > old.last_sequence {
        MAX_JOURNAL_BYTES - RECEIPT_RESERVE
    } else {
        MAX_JOURNAL_BYTES
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    turn: u64,
    sequence: u64,
    added: Vec<Entry>,
    updates: Vec<(usize, Receipt, Option<Uuid>)>,
}

impl Delta {
    fn between(old: &Journal, new: &Journal) -> Option<Self> {
        // Retiring entries changes positions and the deduplication index.
        // Checkpoint immediately so retired inputs do not linger in the log.
        if old.recent != new.recent || new.entries.len() < old.entries.len() {
            return None;
        }
        let mut updates = Vec::new();
        for (i, (a, b)) in old.entries.iter().zip(&new.entries).enumerate() {
            if !std::sync::Arc::ptr_eq(&a.input, &b.input) || a.background != b.background {
                return None;
            }
            if a.receipt != b.receipt || a.completion_key != b.completion_key {
                updates.push((i, b.receipt, b.completion_key));
            }
        }
        Some(Self {
            turn: new.last_turn,
            sequence: new.last_sequence,
            added: new.entries[old.entries.len()..].to_vec(),
            updates,
        })
    }

    fn apply(self, journal: &mut Journal) -> Result<()> {
        for (i, receipt, key) in self.updates {
            let entry = journal.entries.get_mut(i).context("missing share entry")?;
            ensure!(
                entry.receipt.sequence == receipt.sequence,
                "wrong share receipt"
            );
            entry.receipt = receipt;
            entry.completion_key = key;
        }
        journal.entries.extend(self.added);
        journal.last_sequence = self.sequence;
        journal.last_turn = self.turn;
        Ok(())
    }
}

fn digest(previous: &[u8; 32], data: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(previous)
        .chain_update(data)
        .finalize()
        .into()
}

pub(super) struct Store {
    path: PathBuf,
    end: usize,
    count: usize,
    hash: [u8; 32],
    pub(super) uncertain: bool,
}

impl Store {
    pub(super) fn load(path: PathBuf) -> Result<(Self, Journal)> {
        let mut store = Self {
            path,
            end: 0,
            count: 0,
            hash: [0; 32],
            uncertain: false,
        };
        if !store.path.try_exists()? {
            return Ok((store, Journal::default()));
        }
        let data = read_bounded(&store.path, LIMIT)?;
        let records = data.strip_prefix(HEADER).context("unsupported Share journal; use a new session or archive the queue while the host is stopped")?;
        store.end = HEADER.len();
        let mut state = None;
        for line in records.split_inclusive(|b| *b == b'\n') {
            let Some(line) = line.strip_suffix(b"\n") else {
                break;
            };
            ensure!(line.len() > 64, "short share record");
            let (checksum, payload) = line.split_at(64);
            store.hash = digest(&store.hash, payload);
            ensure!(
                checksum == hex(&store.hash).as_bytes(),
                "invalid share checksum or order"
            );
            match &mut state {
                None => state = Some(serde_json::from_slice::<Journal>(payload)?),
                Some(journal) => serde_json::from_slice::<Delta>(payload)?.apply(journal)?,
            }
            store.count += 1;
            ensure!(store.count <= MAX_DELTAS + 1, "too many share records");
            store.end += line.len() + 1;
        }
        let journal = state.context("missing share checkpoint")?;
        if store.end < data.len() {
            let file = OpenOptions::new().write(true).open(&store.path)?;
            file.set_len(store.end as u64)?;
            file.sync_all()?;
        }
        Ok((store, journal))
    }

    pub(super) fn persist(&mut self, old: &Journal, new: &Journal) -> Result<()> {
        ensure!(
            !self.uncertain,
            "share journal write uncertain; reopen host"
        );
        let limit = checkpoint_limit(old, new);
        if self.count > 0
            && self.count <= MAX_DELTAS
            && let Some(delta) = Delta::between(old, new)
        {
            let payload = serde_json::to_vec(&delta)?;
            let end = self.end + 65 + payload.len();
            if end <= limit {
                let hash = digest(&self.hash, &payload);
                let mut file = OpenOptions::new().append(true).open(&self.path)?;
                ensure!(
                    file.metadata()?.len() == self.end as u64,
                    "share journal changed"
                );
                self.uncertain = true;
                append_bytes(&mut file, hex(&hash).as_bytes())?;
                append_bytes(&mut file, &payload)?;
                append_bytes(&mut file, b"\n")?;
                file.sync_all()?;
                self.uncertain = false;
                self.hash = hash;
                self.end = end;
                self.count += 1;
                return Ok(());
            }
        }
        let payload = serde_json::to_vec(new)?;
        ensure!(payload.len() <= limit, "share journal full");
        let hash = digest(&[0; 32], &payload);
        crate::state::storage::stage(|| {
            let mut tmp =
                tempfile::NamedTempFile::new_in(self.path.parent().context("missing parent")?)?;
            tmp.write_all(HEADER)?;
            tmp.write_all(hex(&hash).as_bytes())?;
            tmp.write_all(&payload)?;
            tmp.write_all(b"\n")?;
            commit_temp(tmp, &self.path)
        })?;
        self.uncertain = true;
        crate::session_log::sync_parent(&self.path)?;
        self.uncertain = false;
        self.end = HEADER.len() + 65 + payload.len();
        self.hash = hash;
        self.count = 1;
        Ok(())
    }
}

// Only retry an unaccepted suffix, never a record or a failed sync.
fn append_bytes(file: &mut impl Write, mut bytes: &[u8]) -> Result<()> {
    crate::state::storage::stage(|| {
        while !bytes.is_empty() {
            match file.write(bytes) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(0) => anyhow::bail!("share journal write stalled"),
                other => bytes = &bytes[other?..],
            }
        }
        Ok(())
    })
}

fn hex(hash: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(64);
    for byte in hash {
        write!(&mut s, "{byte:02x}").unwrap();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share::{Delivery, Host, Input, Intent};
    use std::fs;

    #[test]
    fn out_of_space_after_partial_append_does_not_duplicate_prefix() {
        use crate::state::storage;
        struct Partial(Vec<u8>, bool);
        impl Write for Partial {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if !self.0.is_empty() && !self.1 {
                    self.1 = true;
                    return Err(std::io::ErrorKind::StorageFull.into());
                }
                let n = buf.len().min(3);
                self.0.extend_from_slice(&buf[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        fs::File::create(dir.path().join(storage::FILE))
            .unwrap()
            .set_len(storage::EMERGENCY)
            .unwrap();
        let mut file = Partial(Vec::new(), false);
        storage::with_reserve(dir.path(), || append_bytes(&mut file, b"abcdefg")).unwrap();
        assert_eq!(file.0, b"abcdefg");
        assert!(file.1);
    }

    fn prompt() -> Input {
        Input {
            id: Uuid::new_v4(),
            text: "中".repeat(4096),
            intent: Intent::FollowUp,
            png: None,
            model: None,
        }
    }

    #[test]
    fn new_submissions_leave_space_for_worst_case_receipts() {
        let old = Journal::default();
        let mut queued = Journal {
            last_sequence: super::super::MAX_SUBMISSIONS as u64,
            ..Default::default()
        };
        for sequence in 1..=queued.last_sequence {
            queued.entries.push(Entry {
                input: prompt().into(),
                receipt: Receipt {
                    sequence,
                    delivery: Delivery::Queued,
                },
                completion_key: None,
                control: false,
                background: true,
            });
        }
        let mut done = queued.clone();
        done.last_turn = u64::MAX;
        for entry in &mut done.entries {
            entry.completion_key = Some(Uuid::new_v4());
            entry.receipt.delivery = Delivery::Completed {
                turn: u64::MAX,
                status: i32::MIN,
            };
        }
        let growth =
            serde_json::to_vec(&done).unwrap().len() - serde_json::to_vec(&queued).unwrap().len();
        assert!(checkpoint_limit(&old, &queued) + growth <= checkpoint_limit(&queued, &done));
        assert_eq!(checkpoint_limit(&queued, &done), MAX_JOURNAL_BYTES);
    }

    #[test]
    fn unsupported_journal_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue");
        let bytes = serde_json::to_vec(&Journal::default()).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(Host::open(path.clone()).is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn claim_does_not_duplicate_input_and_recovery_only_discards_partial_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue");
        let mut host = Host::open(path.clone()).unwrap();
        let turn = host.start_turn().unwrap();
        host.end_turn(turn).unwrap();
        let item = prompt();
        host.submit(item.clone()).unwrap();
        let before = fs::read(&path).unwrap();
        host.claim(Intent::FollowUp, 1).unwrap();
        let after = fs::read(&path).unwrap();
        assert!(after.starts_with(&before));
        assert!(after.len() - before.len() < 512);
        drop(host);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"partial").unwrap();
        drop(file);
        let mut host = Host::open(path.clone()).unwrap();
        assert_eq!(
            host.submit(item.clone()).unwrap().delivery,
            Delivery::Interrupted
        );
        drop(host);
        assert_eq!(
            Host::open(path.clone())
                .unwrap()
                .submit(item)
                .unwrap()
                .delivery,
            Delivery::Interrupted
        );
        let mut data = fs::read(&path).unwrap();
        let last = data.len() - 2;
        data[last] ^= 1;
        fs::write(&path, &data).unwrap();
        assert!(Host::open(path.clone()).is_err());
        assert_eq!(fs::read(path).unwrap(), data);
    }

    #[test]
    fn rotates_and_rejects_reordered_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue");
        let (mut store, mut state) = Store::load(path.clone()).unwrap();
        for turn in 1..=MAX_DELTAS + 4 {
            let mut next = state.clone();
            next.last_turn = turn as u64;
            store.persist(&state, &next).unwrap();
            state = next;
        }
        assert_eq!(store.count, 3);
        assert_eq!(
            Store::load(path.clone()).unwrap().1.last_turn,
            state.last_turn
        );
        let bytes = fs::read(&path).unwrap();
        let mut lines: Vec<_> = bytes.split_inclusive(|b| *b == b'\n').collect();
        lines.swap(2, 3);
        fs::write(&path, lines.concat()).unwrap();
        assert!(Store::load(path).is_err());
    }
}
