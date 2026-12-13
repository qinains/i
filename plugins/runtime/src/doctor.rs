//! Read-only diagnostics; never prepares a model generation request.
use super::{connections, model_settings, option, paths::AppPaths, proxy};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

fn endpoint(value: &Value) -> &'static str {
    let url = value["base_url"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| std::env::var("API_BASE_URL").ok());
    match url {
        None => "not_configured",
        Some(url) => match url::Url::parse(&url) {
            Ok(parsed) if parsed.host().is_some() && parsed.scheme() == "https" => "https",
            Ok(parsed) if parsed.host().is_some() && parsed.scheme() == "http" => "http",
            _ => "invalid",
        },
    }
}

fn inspect(paths: &AppPaths, args: &[String], online: bool) -> Result<Value> {
    let source = option(args, "--config").unwrap_or_else(|| {
        paths
            .config_dir
            .join("config.json")
            .to_string_lossy()
            .into_owned()
    });
    let config = match model_settings::current(paths, args) {
        Ok(config) => config,
        Err(_) => {
            return Ok(
                json!({"config": {"source":source,"status":"unreadable_or_invalid"},"generation_requests":0}),
            );
        }
    };
    let (model, _, custom) = model_settings::selection(paths, args)?;
    let managed = config["provider"]["managed_connection"]
        .as_str()
        .filter(|id| matches!(*id, "chatgpt" | "claude"));
    let mut report = json!({
        "config":{"source":source,"status":if std::path::Path::new(&source).is_file() {"loaded"} else {"not_found"}},
        "connection":managed.unwrap_or(if custom {"custom"} else {"direct"}),
        "model_configured":!model.trim().is_empty(),
        "endpoint":endpoint(&config),
        "proxy":proxy::description(paths, managed.unwrap_or("model")).unwrap_or_else(|_| json!({"status":"invalid"})),
        "generation_requests":0,
    });
    if let Some(id) = managed {
        report["connection_checks"] = connections::diagnose(paths, args, id, &model, online);
    } else {
        report["catalog"] = json!(if online {
            "not_probed_for_unmanaged_connection"
        } else {
            "not_requested"
        });
    }
    Ok(report)
}

pub(super) fn run(args: &[String]) -> Result<i32> {
    let mut online = false;
    let mut config = false;
    let mut input = args.iter();
    while let Some(arg) = input.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "Usage: i doctor [--config FILE] [--online]\nDefault: local checks only. --online: check the managed model catalog; login may renew. No generation."
                );
                return Ok(0);
            }
            "--online" if !online => online = true,
            "--config" if !config => {
                ensure!(
                    input
                        .next()
                        .is_some_and(|path| !path.is_empty() && !path.starts_with("--")),
                    "--config needs a file"
                );
                config = true;
            }
            _ => anyhow::bail!("usage: i doctor [--config FILE] [--online]"),
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&inspect(&AppPaths::desktop()?, args, online)?)?
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_diagnostics_never_expose_tokens_endpoints_or_proxy_urls() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: root.path().into(),
            data_dir: root.path().join("data"),
            cache_dir: root.path().join("cache"),
            runtime_dir: root.path().join("runtime"),
        };
        let secret = "secret-marker";
        std::fs::write(root.path().join("config.json"), json!({
            "api_key":secret,"base_url":format!("https://example.test/{secret}"),"model":"test-model"
        }).to_string()).unwrap();
        std::fs::write(
            root.path().join("proxy.json"),
            r#"{"default":"http://private-proxy.test:8080"}"#,
        )
        .unwrap();
        let report = inspect(&paths, &[], false).unwrap();
        assert_eq!(report["endpoint"], "https");
        assert_eq!(report["proxy"]["source"], "saved_default");
        assert_eq!(report["catalog"], "not_requested");
        assert!(!report.to_string().contains(secret));
        assert!(!report.to_string().contains("private-proxy"));
        assert!(!report.to_string().contains("example.test"));
    }
}
