//! Public display prices only. No account data, provider headers or billing overrides.
use super::*;
use std::collections::BTreeMap;

const DAY: u64 = 86400;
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
        state::read_bounded(&path, 65536)
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
            .filter(|s| s.checked <= now() && !s.prices.is_empty() && s.prices.values().all(valid))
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

fn update(paths: &AppPaths) -> Result<()> {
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
    let config = download_config(&crate::proxy::snapshot("chatgpt")?)?;
    let mut response=ureq::Agent::new_with_config(config)
        .get("https://help.openai.com/en/articles/20001415-chatgpt-rate-card-for-enterprise-usd-pricing")
        .config()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(12)))
        .build().call()?;
    ensure!(response.status() == 200, "unexpected status");
    let html = response
        .body_mut()
        .with_config()
        .limit(2_000_000)
        .read_to_string()?;
    let prices = parse(&html)?;
    state::atomic(
        &paths.cache_dir.join("chatgpt-standard-rates.json"),
        &json!(Snapshot {
            checked: now(),
            prices
        }),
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
        let _ = update(&paths);
    });
}
#[test]
#[ignore = "fetches the public rate card"]
fn public_rate_refresh() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut paths = AppPaths::desktop()?;
    paths.cache_dir = dir.path().to_owned();
    update(&paths)?;
    let rates = Snapshot::read(&paths);
    ensure!(rates.checked_online(), "missing rate card");
    println!("{:?}", rates.prices.keys());
    Ok(())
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
