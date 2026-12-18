use super::*;

// Use the same bounded, verified helper as the interactive selector.
pub(crate) fn managed_catalog(paths: &AppPaths, provider: &Value) -> Result<Value> {
    check_connection(paths, provider)?;
    let id = provider["managed_connection"]
        .as_str()
        .context("missing managed model provider")?;
    let data = provider["exec"][2]
        .as_str()
        .context("missing managed login directory")?;
    let mut job =
        super::super::connection_job::Job::catalog(paths, id.to_owned(), PathBuf::from(data))?;
    loop {
        if let Some(data) = job
            .poll()
            .map_err(|_| anyhow::anyhow!("managed model catalog unavailable"))?
        {
            return Ok(data);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn login_scope(paths: &AppPaths, id: &str, directory: &Path) -> Option<String> {
    let (protocol, url) = match id {
        "chatgpt" => ("responses", "https://api.openai.com/v1"),
        "claude" => ("anthropic", "https://api.anthropic.com/v1"),
        _ => return None,
    };
    let exe = checked_exe(paths, id, true).ok()?;
    let provider = json!({"managed_connection":id,"exec":[exe,"--data-dir",directory,"worker"]});
    super::super::model_caps::scope(&provider, protocol, url, "")
}

pub fn share_models(session: Option<&std::path::Path>) -> Result<(String, Vec<String>, Value)> {
    let paths = AppPaths::desktop()?;
    let args: Vec<_> = session
        .map(|p| format!("--session={}", p.display()))
        .into_iter()
        .collect();
    let config = super::super::model_settings::current(&paths, &args)?;
    let (current, effort, _) = super::super::model_settings::selected(&config, &args);
    let mut ids = if let Ok(allowed) = std::env::var("I_SHARE_MODELS") {
        allowed
            .split(',')
            .map(str::trim)
            .take(100)
            .map(str::to_owned)
            .collect()
    } else if let Some(id) = config["provider"]["managed_connection"]
        .as_str()
        .filter(|id| IDS.contains(id))
    {
        let scope = super::super::model_caps::config_scope(&config, &[]);
        let data = managed_catalog(&paths, &config["provider"])?;
        let latest = super::super::model_settings::current(&paths, &[])?;
        ensure!(
            latest["provider"]["managed_connection"] == id
                && super::super::model_caps::config_scope(&latest, &[]) == scope,
            "model account changed; refresh the catalog"
        );
        if let Some(scope) = scope {
            let _ = super::super::model_caps::remember(&paths, &scope, &data);
        }
        model_ids(&data)
    } else {
        Vec::new()
    };
    ids.retain(|id| {
        !id.is_empty()
            && id.len() <= 256
            && !id.starts_with('-')
            && !id.chars().any(char::is_control)
    });
    let mut offered = ids.clone();
    if !current.is_empty() {
        offered.push(current.clone());
    }
    let mut caps = super::super::model_caps::for_config(&config, &[], &offered)?;
    for id in offered {
        if super::super::model_caps::check(&caps[&id], Some(&effort), false, true).is_err() {
            caps[&id]["incompatible"] = json!(true);
        }
    }
    Ok((current, ids, caps))
}

pub(crate) fn model_ids(value: &Value) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    value
        .get("data")
        .or_else(|| value.get("models"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry["visibility"] != "hide")
        .filter_map(|entry| entry["id"].as_str().or_else(|| entry["slug"].as_str()))
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
        .filter(|id| seen.insert((*id).to_owned()))
        .take(1024)
        .map(str::to_owned)
        .collect()
}

pub(super) const CHATGPT_RATES: &str =
    "https://help.openai.com/en/articles/20001415-chatgpt-rate-card-enterprise-token-based-pricing";

pub(super) fn model_list(provider: &str, models: &[String], rates: &rates::Snapshot) -> String {
    let mut lines = model_rows(provider, models, rates);
    if provider == "chatgpt" {
        lines.insert(0, model_pricing_note().into());
        lines.push(format!(
            "Rate snapshot ({}): {CHATGPT_RATES}\nNot API pricing or your actual charge. For account usage: ChatGPT > Settings > Usage.",rates.label()
        ));
    }
    lines.join("\n")
}

pub(super) fn model_pricing_note() -> &'static str {
    "ChatGPT Work/Codex Standard reference (Enterprise USD per 1M tokens, input/output; not actual charges)."
}

pub(super) fn model_rows(
    provider: &str,
    models: &[String],
    rates: &rates::Snapshot,
) -> Vec<String> {
    let chatgpt = provider == "chatgpt";
    models
        .iter()
        .enumerate()
        .map(|(n, id)| {
            let mut line = format!("{}  {id}", n + 1);
            if chatgpt {
                if let Some(rate) = rates.price(id) {
                    return format!("{line}  [{rate}]");
                }
                let rate = match id.as_str() {
                    "gpt-6.2-sol" | "gpt-6.1-sol" | "gpt-6-sol" => "$2/10",
                    "gpt-6.2-astra" => "$8/40",
                    "gpt-6.1-terra" => "$1/5",
                    "gpt-6-astra" => "$10/50",
                    "gpt-6-luna" => "$0.1/0.5",
                    "gpt-5.6-sol" => "$5/30",
                    "gpt-5.6-terra" => "$2/12",
                    "gpt-5.6-luna" => "$0.2/1.2",
                    _ => "no reference rate",
                };
                let source = if rates.checked_online() && rate.starts_with('$') {
                    " · built-in"
                } else {
                    ""
                };
                line.push_str(&format!("  [{rate}{source}]"));
            }
            line
        })
        .collect()
}
