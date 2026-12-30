//! Workspace-local performance hints. No prompts, session IDs or raw endpoints.
use super::*;
use i_session::state;
use std::io::Write;
use std::time::UNIX_EPOCH;

const MAX_BYTES: usize = 64 * 1024;

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    route: String,
    at: u64,
    ms: u64,
    ok: bool,
    micros: Option<u64>,
}

#[derive(Default)]
pub(in crate::fleet) struct History {
    pub count: usize,
    pub reliability: Option<u8>,
    pub median_ms: Option<u64>,
    pub median_micros: Option<u64>,
}

fn samples(path: &Path, now: u64) -> Result<Vec<Sample>> {
    ensure!(!path.is_symlink(), "invalid history");
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let mut samples: Vec<Sample> = serde_json::from_slice(&state::read_bounded(path, MAX_BYTES)?)?;
    samples.retain(|s| s.at <= now && now - s.at < 7 * 86400);
    Ok(samples)
}

pub(in crate::fleet) fn read(store: &Path, route: &str) -> Result<History> {
    let path = store.join("fleet-timing.json");
    let samples = samples(&path, UNIX_EPOCH.elapsed()?.as_secs())?;
    let recent: Vec<_> = samples
        .iter()
        .rev()
        .filter(|s| s.route == route)
        .take(16)
        .collect();
    let count = recent.len();
    let mut times = Vec::new();
    let mut costs = Vec::new();
    for sample in recent.into_iter().filter(|s| s.ok) {
        times.push(sample.ms);
        costs.extend(sample.micros);
    }
    let median = |mut v: Vec<u64>| {
        v.sort_unstable();
        (v.len() >= 3).then(|| v[v.len() / 2])
    };
    Ok(History {
        count,
        reliability: (count >= 4).then(|| (times.len() * 100 / count) as u8),
        median_ms: median(times),
        median_micros: median(costs),
    })
}

pub(in crate::fleet) fn record(store: &Path, route: &str, batch: &[Value]) -> Result<()> {
    if batch.is_empty() || batch.iter().any(|r| r["calls"] != 1) {
        return Ok(());
    }
    let path = store.join("fleet-timing.json");
    let lock = path.with_extension("lock");
    ensure!(!lock.is_symlink(), "invalid history lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)?;
    record_if_idle(file, &path, route, batch)
}

fn record_if_idle(file: std::fs::File, path: &Path, route: &str, batch: &[Value]) -> Result<()> {
    // Telemetry must not stall receipt delivery behind a busy writer.
    if file.try_lock().is_err() {
        return Ok(());
    }
    // A concurrent fork can retain a duplicate until exec. Closing just our
    // descriptor need not release the lock, even on a failed append.
    let result = append(path, route, batch);
    file.unlock()?;
    result
}

fn append(path: &Path, route: &str, batch: &[Value]) -> Result<()> {
    let at = UNIX_EPOCH.elapsed()?.as_secs();
    let mut data = samples(path, at)?;
    for result in batch {
        let micros = result["receipts"][0]["estimated_usd"]
            .as_f64()
            .map(|n| (n * 1e6).ceil() as u64);
        data.push(Sample {
            route: route.to_owned(),
            at,
            ms: result["elapsed_ms"].as_u64().context("missing latency")?,
            ok: result["ok"] == true,
            micros,
        });
    }
    data.drain(..data.len().saturating_sub(128));
    // Disposable hints, not a ledger. Publish atomically but never spend the
    // emergency disk reserve or force a disk flush for a cache update.
    let bytes = serde_json::to_vec(&data)?;
    ensure!(bytes.len() <= MAX_BYTES, "timing history too large");
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("missing store")?)?;
    tmp.write_all(&bytes)?;
    tmp.persist(path)?;
    Ok(())
}

#[test]
fn oversized_timing_update_preserves_the_readable_cache() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let row = json!({"calls":1,"elapsed_ms":10,"ok":true});
    record(dir.path(), "a", std::slice::from_ref(&row))?;
    assert!(record(dir.path(), &"x".repeat(65536), &[row]).is_err());
    assert_eq!(read(dir.path(), "a")?.count, 1);
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}

#[cfg(unix)]
#[test]
fn timing_lock_does_not_outlive_the_writer_with_a_duplicate_descriptor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fleet-timing.json");
    let lock = std::fs::File::create(path.with_extension("lock"))?;
    let inherited = lock.try_clone()?;
    let row = json!({"calls":1,"elapsed_ms":12,"ok":true});
    record_if_idle(lock.try_clone()?, &path, "a", std::slice::from_ref(&row))?;
    record(dir.path(), "a", std::slice::from_ref(&row))?;
    assert_eq!(read(dir.path(), "a")?.count, 2);
    assert!(record_if_idle(lock, &path, "a", &[row.clone(), json!({})]).is_err());
    assert_eq!(read(dir.path(), "a")?.count, 2);
    record(dir.path(), "a", &[row])?;
    assert_eq!(read(dir.path(), "a")?.count, 3);
    drop(inherited);
    Ok(())
}

#[test]
fn bounded_history_only_uses_matching_recent_single_calls() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = dir.path();
    let path = store.join("fleet-timing.json");
    let mut row = json!({"ok":true,"calls":1,"private":"never save this","receipts":[{"estimated_usd":0.0002}]});
    assert_eq!(read(store, "a")?.count, 0);
    for ms in [90, 40, 50, 10] {
        row["elapsed_ms"] = json!(ms);
        row["ok"] = json!(ms != 10);
        record(store, "a", std::slice::from_ref(&row))?;
    }
    row["calls"] = json!(2);
    record(store, "a", std::slice::from_ref(&row))?;
    assert_eq!(read(store, "b")?.count, 0);
    let history = read(store, "a")?;
    assert_eq!(history.count, 4);
    assert_eq!(history.median_ms, Some(50));
    assert_eq!(history.median_micros, Some(200));
    assert_eq!(history.reliability, Some(75));
    let lock = std::fs::File::open(path.with_extension("lock"))?;
    lock.lock()?;
    row["calls"] = json!(1);
    record(store, "a", std::slice::from_ref(&row))?;
    assert_eq!(read(store, "a")?.count, 4);
    drop(lock);
    assert!(!std::fs::read_to_string(&path)?.contains("private"));
    assert!(samples(&path, UNIX_EPOCH.elapsed()?.as_secs() + 7 * 86400)?.is_empty());
    std::fs::write(&path, "invalid")?;
    assert!(read(store, "a").is_err());
    Ok(())
}
