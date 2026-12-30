//! Public display prices only. No account data, provider headers or billing overrides.
use super::*;
use std::collections::BTreeMap;

const DAY: u64 = 86400;
const SNAPSHOT_LIMIT: usize = 64 * 1024;
type Prices = BTreeMap<String, [f64; 3]>;
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Snapshot {
    checked: u64,
    prices: Prices,
}
fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}
fn valid(values: &[f64; 3]) -> bool {
    values
        .iter()
        .all(|n| n.is_finite() && *n > 0.0 && *n < 10000.0)
        && values[1] <= values[0]
}
impl Snapshot {
    pub fn checked_online(&self) -> bool {
        self.checked != 0
    }
    pub fn read(paths: &AppPaths) -> Self {
        let path = paths.cache_dir.join("chatgpt-standard-rates.json");
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Self::default();
        }
        state::read_bounded(&path, SNAPSHOT_LIMIT)
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
            .filter(|s| {
                s.checked_online()
                    && s.checked <= now()
                    && !s.prices.is_empty()
                    && s.prices.values().all(valid)
            })
            .unwrap_or_default()
    }
    pub fn label(&self) -> String {
        if self.checked == 0 {
            "built-in 2026-12-08".into()
        } else {
            let age = now().saturating_sub(self.checked);
            format!(
                "{}checked {}h ago",
                if age >= DAY { "stale · " } else { "" },
                age / 3600
            )
        }
    }
    pub fn price(&self, id: &str) -> Option<String> {
        self.prices
            .get(id)
            .map(|[input, _, output]| format!("${input}/{output}"))
    }
}

fn parse(html: &str) -> Result<Prices> {
    let tags = regex::Regex::new("<[^>]+>")?;
    let model = regex::Regex::new(r"^GPT-([0-9]+(?:\.[0-9]+)?) (Sol|Astra|Luna|Terra)$")?;
    for table in html.split("<table").skip(1) {
        let Some((table, _)) = table.split_once("</table>") else {
            continue;
        };
        let mut rows = table.split("</tr>");
        let header = tags
            .replace_all(rows.next().unwrap_or_default(), "")
            .replace(char::is_whitespace, "");
        if !header.ends_with("ModelAvailableinInputCachedinputOutput") {
            continue;
        }
        let mut prices = Prices::new();
        for row in rows {
            let cells = row
                .split("</td>")
                .take(5)
                .map(|v| tags.replace_all(v, "").trim().to_owned())
                .collect::<Vec<_>>();
            if cells.len() != 5 || !cells[1].contains("Codex") {
                continue;
            }
            let name = cells[0]
                .split(" / ")
                .next()
                .unwrap()
                .split(" (")
                .next()
                .unwrap();
            let Some(m) = model.captures(name) else {
                continue;
            };
            let mut values = [0.0; 3];
            for (dst, cell) in values.iter_mut().zip(&cells[2..]) {
                *dst = cell
                    .strip_prefix('$')
                    .context("unknown currency")?
                    .parse()?;
            }
            let id = format!("gpt-{}-{}", &m[1], m[2].to_ascii_lowercase());
            ensure!(
                valid(&values) && prices.insert(id, values).is_none(),
                "ambiguous rate"
            );
        }
        ensure!(prices.len() >= 2, "incomplete rate table");
        return Ok(prices);
    }
    bail!("missing Standard rate table")
}

fn public_config() -> Result<ureq::config::Config> {
    download_config(&crate::proxy::snapshot("chatgpt")?)
}

fn update(paths: &AppPaths, config: impl FnOnce() -> Result<ureq::config::Config>) -> Result<()> {
    fs::create_dir_all(&paths.cache_dir)?;
    let _guard = state::Lock::acquire(&paths.cache_dir.join("chatgpt-rates.lock"))?;
    if now().saturating_sub(Snapshot::read(paths).checked) < DAY {
        return Ok(());
    }
    let retry = paths.cache_dir.join("chatgpt-rates.attempt");
    if retry
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|age| age.as_secs() < 3600)
    {
        return Ok(());
    }
    state::atomic(&retry, &json!(now()))?;
    let mut response = ureq::Agent::new_with_config(config()?)
        .get("https://help.openai.com/en/articles/20001415-chatgpt-rate-card-for-enterprise-usd-pricing")
        .config()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .call()?;
    ensure!(response.status() == 200, "unexpected status");
    let html = response
        .body_mut()
        .with_config()
        .limit(2_000_000)
        .read_to_string()?;
    let prices = parse(&html)?;
    let snapshot = json!(Snapshot {
        checked: now(),
        prices
    });
    // state::atomic writes pretty JSON. Never replace a usable stale snapshot
    // with a file that Snapshot::read will reject on the next launch.
    ensure!(
        serde_json::to_vec_pretty(&snapshot)?.len() <= SNAPSHOT_LIMIT,
        "rate snapshot too large"
    );
    state::atomic(
        &paths.cache_dir.join("chatgpt-standard-rates.json"),
        &snapshot,
    )
}
pub(super) fn refresh(paths: &AppPaths) {
    if cfg!(test)
        || std::env::var_os("I_OFFLINE_RATES").is_some()
        || now().saturating_sub(Snapshot::read(paths).checked) < DAY
    {
        return;
    }
    let paths = paths.clone();
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = update(&paths, public_config);
    });
}
#[test]
#[ignore = "fetches the public rate card"]
fn public_rate_refresh() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut paths = AppPaths::desktop()?;
    paths.cache_dir = dir.path().to_owned();
    update(&paths, public_config)?;
    let rates = Snapshot::read(&paths);
    ensure!(rates.checked_online(), "missing rate card");
    println!("{:?}", rates.prices.keys());
    Ok(())
}
#[cfg(test)]
mod refresh_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use ureq::{
        Body, SendBody,
        http::{Request, Response},
        middleware::MiddlewareNext,
    };

    fn table(count: usize) -> String {
        let mut html = String::from(
            "<table><tr><th>Model</th><th>Available in</th><th>Input</th><th>Cached input</th><th>Output</th></tr>",
        );
        for i in 0..count {
            html.push_str(&format!(
                "<tr><td>GPT-6.{i} Sol</td><td>Codex</td><td>$2</td><td>$0.1</td><td>$10</td></tr>"
            ));
        }
        html + "</table>"
    }

    // End the middleware chain here: no resolver, proxy or public network.
    fn attempt(paths: &AppPaths, status: u16, html: String) -> Result<()> {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let result = update(paths, move || {
            Ok(ureq::Agent::config_builder()
                .proxy(None)
                .https_only(true)
                .middleware(
                    move |request: Request<SendBody<'_>>, _: MiddlewareNext<'_>| {
                        seen.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(request.method(), "GET");
                        assert_eq!(request.uri().host(), Some("help.openai.com"));
                        assert_eq!(request.uri().scheme_str(), Some("https"));
                        for key in [
                            "authorization",
                            "cookie",
                            "openai-organization",
                            "chatgpt-account-id",
                        ] {
                            assert!(!request.headers().contains_key(key));
                        }
                        Ok(Response::builder()
                            .status(status)
                            .body(Body::builder().data(html.as_bytes()))
                            .unwrap())
                    },
                )
                .build())
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        result
    }

    fn stale(root: &Path) -> Result<(AppPaths, PathBuf, Vec<u8>)> {
        let paths = super::super::tests::paths(root);
        fs::create_dir_all(&paths.cache_dir)?;
        let file = paths.cache_dir.join("chatgpt-standard-rates.json");
        let old = json!({"checked":1,"prices":{"gpt-6.1-sol":[7,1,21]}})
            .to_string()
            .into_bytes();
        fs::write(&file, &old)?;
        Ok((paths, file, old))
    }

    #[test]
    fn refresh_publishes_only_valid_prices_then_skips_fresh_data_under_lock() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (paths, file, _) = stale(dir.path())?;
        let mut html = table(3);
        html.insert_str(0, "<table>unclosed<table>unrelated</table>");
        let html = html.replace("GPT-6.0 Sol", "Unknown model");
        attempt(&paths, 200, html)?;
        let saved = fs::read(&file)?;
        let snapshot = Snapshot::read(&paths);
        assert!(snapshot.checked_online());
        assert_eq!(snapshot.label(), "checked 0h ago");
        assert_eq!(snapshot.prices.len(), 2);
        assert_eq!(snapshot.prices["gpt-6.1-sol"], [2., 0.1, 10.]);
        assert_eq!(snapshot.prices["gpt-6.2-sol"], [2., 0.1, 10.]);
        let retry = paths.cache_dir.join("chatgpt-rates.attempt");
        fs::remove_file(&retry)?;
        update(&paths, || panic!("a fresh cache needs no request"))?;
        assert!(!retry.exists());
        assert_eq!(fs::read(file)?, saved);
        Ok(())
    }

    #[test]
    fn refusal_and_bad_tables_preserve_stale_data_and_throttle_a_second_attempt() -> Result<()> {
        for (status, html) in [
            (403, table(2)),
            (429, table(2)),
            (302, table(2)),
            (200, table(2) + &" ".repeat(2_000_000)),
            (200, table(1)),
            (200, table(2).replace("6.1 Sol", "6.0 Sol")),
            (200, table(2).replace("$0.1", "$9")),
            (200, table(2).replace("Codex", "Other")),
        ] {
            let dir = tempfile::tempdir()?;
            let (paths, file, old) = stale(dir.path())?;
            assert!(attempt(&paths, status, html).is_err());
            let retry = paths.cache_dir.join("chatgpt-rates.attempt");
            let stamp = fs::read(&retry)?;
            update(&paths, || panic!("failed refresh should be throttled"))?;
            assert_eq!(fs::read(&retry)?, stamp);
            assert_eq!(fs::read(file)?, old);
            assert!(Snapshot::read(&paths).label().starts_with("stale"));
        }
        Ok(())
    }

    #[test]
    fn expired_attempt_allows_recovery_but_an_unavailable_lock_prevents_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (paths, file, old) = stale(dir.path())?;
        let lock = paths.cache_dir.join("chatgpt-rates.lock");
        let retry = paths.cache_dir.join("chatgpt-rates.attempt");
        fs::create_dir(&lock)?;
        assert!(update(&paths, || panic!("request without lock")).is_err());
        assert!(!retry.exists());
        assert_eq!(fs::read(&file)?, old);
        fs::remove_dir(lock)?;
        assert!(update(&paths, || bail!("fixture configuration unavailable")).is_err());
        assert_eq!(fs::read(&file)?, old);
        fs::File::options()
            .write(true)
            .open(&retry)?
            .set_modified(std::time::UNIX_EPOCH)?;
        attempt(&paths, 200, table(2))?;
        assert_eq!(
            Snapshot::read(&paths).price("gpt-6.1-sol").as_deref(),
            Some("$2/10")
        );
        Ok(())
    }

    #[test]
    fn oversized_serialized_table_cannot_replace_the_last_readable_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (paths, file, old) = stale(dir.path())?;
        let html = table(1100);
        assert!(html.len() < 2_000_000);
        let snapshot = json!(Snapshot {
            checked: now(),
            prices: parse(&html)?
        });
        assert!(serde_json::to_vec(&snapshot)?.len() < SNAPSHOT_LIMIT);
        assert!(serde_json::to_vec_pretty(&snapshot)?.len() > SNAPSHOT_LIMIT);
        let result = attempt(&paths, 200, html);
        assert_eq!(result.unwrap_err().to_string(), "rate snapshot too large");
        assert_eq!(fs::read(&file)?, old);
        assert_eq!(
            Snapshot::read(&paths).price("gpt-6.1-sol").as_deref(),
            Some("$7/21")
        );
        Ok(())
    }
}

#[test]
fn standard_prices_only() {
    let header = "<table><tr><th>Model</th><th>Available in</th><th>Input</th><th>Cached input</th><th>Output</th></tr>";
    let row = "<tr><td>GPT-6.2 Sol / GPT-6.2 Sol Work</td><td>Work, Codex</td><td>$2</td><td>$0.1</td><td>$10</td></tr>";
    let page = format!("{header}{row}{}</table>", row.replace("Sol", "Astra"));
    assert_eq!(parse(&page).unwrap()["gpt-6.2-sol"], [2., 0.1, 10.]);
    assert!(parse(&page.replace("Cached input", "Other")).is_err());
    assert!(parse(&page.replace("$2", "-")).is_err());
}
