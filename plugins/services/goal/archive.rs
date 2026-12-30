//! Immutable completed task pages. Only the atomically published goal selects a chain.
use super::Checklist;
use anyhow::{Context, Result, ensure};
use i_session::state;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn file(path: &Path, hash: &str) -> Result<PathBuf> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid milestone hash"
    );
    let target = path.with_extension(format!("milestones-{hash}.page"));
    ensure!(!target.is_symlink(), "unsafe milestone page");
    Ok(target)
}
#[cfg(test)]
thread_local! { static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
fn load(path: &Path, hash: &str) -> Result<Value> {
    #[cfg(test)]
    READS.with(|n| n.set(n.get() + 1));
    let value: Value = serde_json::from_slice(&state::read_bounded(&file(path, hash)?, 131072)?)?;
    ensure!(
        format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?)) == hash,
        "milestone page digest mismatch"
    );
    let items = value["items"]
        .as_array()
        .context("missing milestone items")?;
    ensure!(
        !items.is_empty() && items.iter().all(|item| item["status"] == "done"),
        "invalid milestone page"
    );
    Ok(value)
}
/// Caller holds the goal lock. Failed publication can leave only an unreferenced page.
pub(super) fn stage(path: &Path, hash: &str, value: &Value) -> Result<()> {
    let target = file(path, hash)?;
    if !target.try_exists()? {
        state::atomic(&target, value)?;
    }
    ensure!(load(path, hash)? == *value, "milestone conflict");
    Ok(())
}
pub fn verify(path: &Path, list: &Checklist, full: bool) -> Result<()> {
    walk(path, list, full, |_, _| Ok(()))
}
/// Check a single planning page against all frozen links without expanding history.
pub(super) fn exclude_frozen(
    path: &Path,
    list: &Checklist,
    ids: &mut Vec<i64>,
    failures: &std::collections::BTreeMap<i64, i64>,
) -> Result<()> {
    // Index only the bounded candidate window. Even after all matches, verify
    // the rest of the chain before publishing a stable, duplicate-preserving result.
    let mut remaining: std::collections::BTreeSet<_> = ids.iter().copied().collect();
    walk(path, list, true, |_, page| {
        for task in page["items"].as_array().unwrap() {
            if let Some(id) = task["requirement_id"].as_i64()
                && !remaining.is_empty()
                && failures
                    .get(&id)
                    .is_none_or(|seq| task["failure_seq"] == *seq)
            {
                remaining.remove(&id);
            }
        }
        Ok(())
    })?;
    ids.retain(|entry| remaining.contains(entry));
    Ok(())
}
// compact() emits a sorted subset of the live window. Completed tasks may
// leave gaps, and separate pages need not have globally ordered ranges.
fn advance(
    page: &Value,
    remaining: &mut usize,
    high: usize,
    active: &Value,
) -> Result<Option<String>> {
    let mut previous = 0;
    for item in page["items"].as_array().unwrap() {
        let id = item["id"].as_u64().context("missing milestone task ID")?;
        ensure!(
            id > previous
                && id <= high as u64
                && !active
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|live| live["id"] == id),
            "invalid or active milestone task ID"
        );
        previous = id;
    }
    *remaining = remaining
        .checked_sub(page["items"].as_array().unwrap().len())
        .context("milestone count mismatch")?;
    let next = match page.get("previous") {
        Some(Value::Null) if *remaining == 0 => None,
        Some(Value::String(hash))
            if *remaining > 0
                && hash.len() == 64
                && hash.bytes().all(|c| c.is_ascii_hexdigit()) =>
        {
            Some(hash.clone())
        }
        _ => anyhow::bail!("missing or invalid milestone link"),
    };
    Ok(next)
}
fn walk(
    path: &Path,
    list: &Checklist,
    full: bool,
    mut visit: impl FnMut(&str, &Value) -> Result<()>,
) -> Result<()> {
    let mut remaining = list.archived();
    let mut cursor = list.head().map(str::to_owned);
    ensure!(
        cursor.is_none() == (remaining == 0),
        "invalid milestone head"
    );
    let active = list.active();
    // Undo compactions newest first. IDs above the largest unseen ID form
    // a contiguous suffix; lower seen IDs must have been live at that cut.
    // Keep only that window, never a set proportional to the archive.
    let mut ceiling = list.high() as u64;
    let mut seen: std::collections::BTreeSet<_> = active
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_u64().unwrap())
        .collect();
    while let Some(hash) = cursor {
        let page = load(path, &hash)?;
        cursor = advance(&page, &mut remaining, list.high(), &active)?;
        if full {
            for task in page["items"].as_array().unwrap() {
                let id = task["id"].as_u64().unwrap(); // validated by advance
                ensure!(
                    id <= ceiling && seen.insert(id),
                    "duplicate archived milestone ID"
                );
            }
            while seen.remove(&ceiling) {
                ceiling -= 1;
            }
            ensure!(seen.len() <= 48, "invalid historical milestone window");
        }
        visit(&hash, &page)?;
        if !full {
            break;
        }
    }
    Ok(())
}
// Bounded membership hints only. Never cache tasks or use hints for audit,
// recovery, completion or publication. A changed head invalidates every hint.
struct Hint {
    path: PathBuf,
    head: String,
    cursor: String,
    total: usize,
    remaining: usize,
}
static HINTS: std::sync::Mutex<std::collections::VecDeque<Hint>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

pub fn page(path: &Path, list: &Checklist, cursor: &str) -> Result<Value> {
    let total = list.archived();
    if !cursor.is_empty() {
        file(path, cursor)?;
    }
    let Some(head) = list.head() else {
        ensure!(cursor.is_empty(), "unknown milestone cursor");
        return Ok(json!({"archived":0,"items":[],"next":null}));
    };
    let hint = HINTS.lock().ok().and_then(|hints| {
        hints
            .iter()
            .rev()
            .find(|h| h.path == path && h.head == head && h.total == total && h.cursor == cursor)
            .map(|h| h.remaining)
    });
    let mut remaining = hint.unwrap_or(total);
    let mut hash = if hint.is_some() { cursor } else { head }.to_owned();
    let active = list.active();
    loop {
        let value = load(path, &hash)?;
        let next = advance(&value, &mut remaining, list.high(), &active)?;
        if cursor.is_empty() || cursor == hash {
            if let Some(next) = next
                && let Ok(mut hints) = HINTS.lock()
            {
                if hints.len() >= 64 {
                    hints.pop_front();
                }
                hints.push_back(Hint {
                    path: path.to_owned(),
                    head: head.to_owned(),
                    total,
                    cursor: next,
                    remaining,
                });
            }
            return Ok(json!({"archived":total,"items":value["items"],"next":value["previous"]}));
        }
        hash = next.context("unknown milestone cursor")?;
    }
}

/// Locked, local redundancy for immutable pages only. The live checkpoint is
/// always authoritative; never import a goal, ledger or authorization here.
pub fn mirror(path: &Path, list: &Checklist, restore: bool) -> Result<Value> {
    let backup = path.with_extension("archive-copy.json");
    let (src, dst) = if restore {
        (backup.as_path(), path)
    } else {
        (path, backup.as_path())
    };
    // Preflight the complete source and any existing targets before publishing.
    // Bound the repair plan, not the archive. For a large initial copy
    // fall back to streaming rather than retaining every missing hash.
    const SPARSE_LIMIT: usize = 64;
    let mut missing = Vec::new();
    walk(src, list, true, |hash, _| {
        if file(dst, hash)?.try_exists()? {
            load(dst, hash)?;
        } else if missing.len() <= SPARSE_LIMIT {
            missing.push(hash.to_owned());
        }
        Ok(())
    })?;
    let mut copied = 0usize;
    let mut publish = |hash: &str, page: &Value| -> Result<()> {
        let target = file(dst, hash)?;
        if !target.try_exists()? {
            let mut tmp = tempfile::NamedTempFile::new_in(
                target.parent().context("missing archive parent")?,
            )?;
            serde_json::to_writer(&mut tmp, page)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(&target).map_err(|e| e.error)?;
            copied += 1;
        }
        Ok(())
    };
    if missing.len() > SPARSE_LIMIT {
        walk(src, list, true, publish)?;
    } else {
        for hash in missing {
            publish(&hash, &load(src, &hash)?)?;
        }
    }
    verify(dst, list, true)?;
    Ok(json!({"archived":list.archived(),"copied_pages":copied,"verified":true}))
}

#[test]
fn sequential_archive_reads_are_linear_and_hints_are_not_authority() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("check.json");
    let alt = root.path().join("second.json");
    let mut hashes = Vec::<String>::new();
    for id in 1..=256 {
        let value = json!({"previous":hashes.last(),"items":[{"id":id,"status":"done","task":"fixture","note":"checked"}]});
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?));
        stage(&path, &hash, &value)?;
        hashes.push(hash);
    }
    let list = |n: usize| {
        serde_json::from_value::<Checklist>(
            json!({"archive":{"head":hashes[n-1],"high":n},"active":[]}),
        )
    };
    let full = list(256)?;
    let mut cursor = String::new();
    READS.with(|n| n.set(0));
    for id in (1..=256).rev() {
        let result = page(&path, &full, &cursor)?;
        assert_eq!(result["items"][0]["id"], id);
        cursor = result["next"].as_str().unwrap_or_default().into();
    }
    assert!(cursor.is_empty());
    assert_eq!(READS.with(|n| n.get()), 256);
    // The last cursor was just cached. The same head with a different archived
    // count must walk from the head, not reuse the previous remaining count.
    let inconsistent: Checklist =
        serde_json::from_value(json!({"archive":{"head":hashes.last(),"high":257},"active":[]}))?;
    READS.with(|n| n.set(0));
    let err = page(&path, &inconsistent, &hashes[0]).unwrap_err();
    assert!(err.to_string().contains("invalid milestone link"));
    assert_eq!(READS.with(|n| n.get()), 256);
    assert_eq!(page(&path, &full, &hashes[0])?["items"][0]["id"], 1);
    // An older published checkpoint must not expose a staged future page.
    assert!(page(&path, &list(1)?, &hashes[1]).is_err());
    std::fs::copy(file(&path, &hashes[1])?, file(&alt, &hashes[1])?)?;
    assert!(page(&alt, &full, &hashes[1]).is_err());
    std::fs::write(file(&path, &hashes[1])?, "{}")?;
    assert!(page(&path, &full, &hashes[1]).is_err());
    assert!(verify(&path, &full, true).is_err());
    Ok(())
}

#[test]
fn frozen_filter_publishes_only_after_full_validation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let mut hashes = Vec::<String>::new();
    for id in 1..=256 {
        let value = json!({"previous":hashes.last(),"items":[{"id":id,"status":"done","requirement_id":id,"failure_seq":id}]});
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?));
        stage(&path, &hash, &value)?;
        hashes.push(hash);
    }
    let list: Checklist =
        serde_json::from_value(json!({"archive":{"head":hashes.last(),"high":256},"active":[]}))?;
    let failures = std::collections::BTreeMap::from([(255, 255), (254, 999)]);
    let mut ids = vec![300, 256, 255, 254, 1, 254, 257, 256];
    READS.with(|n| n.set(0));
    exclude_frozen(&path, &list, &mut ids, &failures)?;
    assert_eq!(ids, [300, 254, 254, 257]);
    assert_eq!(READS.with(|n| n.get()), 256);
    std::fs::write(file(&path, &hashes[0])?, "{}")?;
    let mut ids = vec![256, 255];
    READS.with(|n| n.set(0));
    assert!(exclude_frozen(&path, &list, &mut ids, &failures).is_err());
    assert_eq!(READS.with(|n| n.get()), 256);
    assert_eq!(ids, [256, 255]);
    Ok(())
}

#[test]
fn broken_milestone_links_cannot_publish_or_restore_a_partial_mirror() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let goal = tmp.path().join("goal.json");
    let backup = goal.with_extension("archive-copy.json");
    let done = json!([{"id":1,"task":"checked","status":"done","note":"verified"}]);
    // Use real digests so the structural checks, not a checksum error, reject each page.
    for (items, previous, count, reason) in [
        (json!([]), Value::Null, 1, "invalid milestone page"),
        (
            json!([{"id":1,"status":"todo"}]),
            Value::Null,
            1,
            "invalid milestone page",
        ),
        (
            done.clone(),
            Value::Null,
            2,
            "missing or invalid milestone link",
        ),
        (
            done.clone(),
            json!("0".repeat(64)),
            1,
            "missing or invalid milestone link",
        ),
        (
            done.clone(),
            json!("short"),
            2,
            "missing or invalid milestone link",
        ),
        (
            done,
            json!("z".repeat(64)),
            2,
            "missing or invalid milestone link",
        ),
    ] {
        let value = json!({"items":items,"previous":previous});
        let data = serde_json::to_vec(&value)?;
        let hash = format!("{:x}", Sha256::digest(&data));
        let list: Checklist = serde_json::from_value(json!({
            "archive":{"head":hash,"high":count+1},
            "active":[{"id":count+1,"task":"open","status":"todo"}]
        }))?;
        for (src, dst, restore) in [(&goal, &backup, false), (&backup, &goal, true)] {
            let original = file(src, &hash)?;
            std::fs::write(&original, &data)?;
            assert_eq!(page(src, &list, "").unwrap_err().to_string(), reason);
            let error = mirror(&goal, &list, restore).unwrap_err();
            assert_eq!(error.to_string(), reason);
            assert!(!file(dst, &hash)?.exists());
            assert_eq!(std::fs::read(&original)?, data);
            std::fs::remove_file(original)?;
        }
    }
    Ok(())
}

#[test]
fn digest_valid_pages_cannot_claim_live_or_invalid_ids() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal.json");
    let active = json!([{"id":2,"task":"open","status":"todo"}]);
    for (a, b) in [(1, 3), (1, 2), (1, 4), (1, 1), (3, 1), (0, 3)] {
        let value = json!({"previous":null,"items":[{"id":a,"status":"done","requirement_id":42},{"id":b,"status":"done"}]});
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?));
        stage(&path, &hash, &value)?;
        let list: Checklist =
            serde_json::from_value(json!({"archive":{"head":hash,"high":3},"active":active}))?;
        let mut ids = vec![42];
        let valid = (a, b) == (1, 3);
        assert_eq!(page(&path, &list, "").is_ok(), valid, "{a},{b}");
        assert_eq!(verify(&path, &list, false).is_ok(), valid);
        assert_eq!(
            exclude_frozen(&path, &list, &mut ids, &Default::default()).is_ok(),
            valid
        );
        assert_eq!(ids, if valid { vec![] } else { vec![42] });
        assert_eq!(mirror(&path, &list, false).is_ok(), valid);
        assert_eq!(
            file(&path.with_extension("archive-copy.json"), &hash)?.exists(),
            valid
        );
    }
    Ok(())
}

#[test]
fn full_walk_rejects_repeated_ids_even_across_interleaved_pages() -> Result<()> {
    for (old, new, valid) in [
        (vec![2, 4], vec![1, 5], true),
        (vec![1, 4], vec![1, 5], false),
        (vec![2, 5], vec![1, 5], false),
        (vec![49], (1..=48).filter(|i| *i != 3).collect(), true),
        (vec![50], (1..=49).filter(|i| *i != 3).collect(), false),
    ] {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("goal.json");
        let backup = path.with_extension("archive-copy.json");
        let high = old.len() + new.len() + 1;
        let mut head = None::<String>;
        for page in [old, new] {
            let items: Vec<_> = page
                .into_iter()
                .map(|id| json!({"id":id,"status":"done","requirement_id":42}))
                .collect();
            let value = json!({"previous":head,"items":items});
            let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?));
            stage(&path, &hash, &value)?;
            head = Some(hash);
        }
        let hash = head.unwrap();
        let list: Checklist = serde_json::from_value(
            json!({"archive":{"head":hash,"high":high},"active":[{"id":3,"task":"open","status":"todo"}]}),
        )?;
        assert_eq!(verify(&path, &list, true).is_ok(), valid);
        let mut ids = vec![42, 43];
        assert_eq!(
            exclude_frozen(&path, &list, &mut ids, &Default::default()).is_ok(),
            valid
        );
        assert_eq!(ids, if valid { vec![43] } else { vec![42, 43] });
        assert_eq!(mirror(&path, &list, false).is_ok(), valid);
        assert_eq!(file(&backup, &hash)?.exists(), valid);
        if !valid {
            std::fs::rename(file(&path, &hash)?, file(&backup, &hash)?)?;
            let older = load(&backup, &hash)?["previous"]
                .as_str()
                .unwrap()
                .to_owned();
            std::fs::rename(file(&path, &older)?, file(&backup, &older)?)?;
            assert!(mirror(&path, &list, true).is_err());
            assert!(!file(&path, &hash)?.exists() && !file(&path, &older)?.exists());
        }
    }
    Ok(())
}

#[test]
fn sparse_mirrors_reread_only_missing_source_pages() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal.json");
    let backup = path.with_extension("archive-copy.json");
    let mut hashes = Vec::<String>::new();
    for id in 1..=256 {
        let value = json!({"previous":hashes.last(),"items":[{"id":id,"status":"done"}]});
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?));
        stage(&path, &hash, &value)?;
        hashes.push(hash);
    }
    let list: Checklist =
        serde_json::from_value(json!({"archive":{"head":hashes.last(),"high":256},"active":[]}))?;
    assert_eq!(mirror(&path, &list, false)?["copied_pages"], 256);
    for (restore, dst) in [(false, &backup), (true, &path)] {
        for missing in [0, 1, 64, 65] {
            for hash in hashes.iter().rev().take(missing) {
                std::fs::remove_file(file(dst, hash)?)?;
            }
            READS.with(|n| n.set(0));
            assert_eq!(mirror(&path, &list, restore)?["copied_pages"], missing);
            let expected = if missing <= 64 {
                3 * 256
            } else {
                4 * 256 - missing
            };
            assert_eq!(READS.with(|n| n.get()), expected);
        }
        let absent = file(dst, hashes.last().unwrap())?;
        let bad = file(dst, &hashes[0])?;
        let saved = std::fs::read(&bad)?;
        std::fs::remove_file(&absent)?;
        std::fs::write(&bad, b"{}")?;
        assert!(mirror(&path, &list, restore).is_err());
        assert!(!absent.exists());
        assert_eq!(std::fs::read(&bad)?, b"{}");
        std::fs::write(&bad, saved)?;
        assert_eq!(mirror(&path, &list, restore)?["copied_pages"], 1);
    }
    Ok(())
}
