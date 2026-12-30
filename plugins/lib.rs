//! Native capability catalog. This crate has no dependency on either client.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, io,
    path::{Path, PathBuf},
};

use i_session::{session_meter, state, steering};
pub mod fleet;
mod providers {
    pub mod adapter {
        use crate::{
            Context, Result, budget, configured, context, ensure, installation, option, paths,
            session_meter, state, text, without,
        };
        #[cfg(test)]
        use crate::{Value, json};

        pub mod chat_stream;
        pub mod connection_job;
        pub mod connections;
        pub mod credentials;
        pub mod model_caps;
        pub mod model_evaluation;
        pub mod model_settings;
        pub mod presets;
        pub mod provider;
        pub mod provider_files;
        #[cfg(test)]
        pub mod provider_tests;
        pub mod proxy;
        pub mod responses;
    }
}
use providers::adapter::responses;
pub use providers::adapter::{
    chat_stream, connections, credentials, model_caps, model_evaluation, model_settings, presets,
    provider_files, proxy,
};
mod context {
    pub(crate) use src::context::{digest, update};
    pub mod src {
        use crate::{configured, state, text};

        pub mod budget;
        pub mod cache;
        pub mod compact;
        #[cfg(test)]
        pub mod compact_tests;
        pub mod context;
    }
}
pub use context::src::cache;
use context::src::{budget, compact};
mod tools {
    pub mod native {
        use crate::{configured, state, text};

        pub mod search;
        pub mod terminal;
        pub mod web;
    }
}
pub use tools::native::terminal;
use tools::native::{search, web};
mod memory {
    pub(crate) use src::memory::handle;
    pub mod src {
        use crate::{context, state, text};

        pub mod memory;
        pub mod personal_memory;
    }
}

pub use memory::src::personal_memory;

mod skills {
    #[cfg(test)]
    pub(crate) use src::skills::handle;
    pub(crate) use src::skills::handle_with_activity;
    pub mod src {
        use crate::{configured, context, state, text};

        pub mod skills;
    }
}
mod observers {
    use crate::{HOST_VERSION, build_version, state};
    pub mod brand;
    pub mod codex_usage;
    mod design;
    mod settings;
    pub mod statusline;
    pub mod task_meter;
}
pub use observers::{brand, codex_usage, statusline, task_meter};
mod services {
    use crate::{HOST_VERSION, configured, context, executable, option, proxy, state, text};
    #[cfg(test)]
    use crate::{
        Path, Value, brand, budget, cache, compact, handle, json, memory, responses, search,
        skills, steering, web,
    };

    pub mod approval;
    #[cfg(test)]
    pub mod approval_tests;
    pub mod desktop;
    pub mod goal;
    pub mod goal_budget;
    pub mod installation;
    #[cfg(test)]
    pub mod optimization_tests;
    pub mod paths;
    pub mod prompts;
    pub mod reflection;
    #[cfg(test)]
    pub mod reflection_tests;
    pub mod smoke;
    #[cfg(test)]
    pub mod tests;
}
pub use budget::managed_anchor as managed_budget_anchor;
pub use fs2::available_space;
pub use services::{approval, desktop, goal, goal_budget, paths};
use services::{installation, prompts, reflection, smoke};
pub fn existing_workspace_store(
    root: &std::path::Path,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    paths::AppPaths::desktop()?.existing_workspace(root)
}
pub fn workspace_session(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
        "invalid session name"
    );
    let (_, store) = paths::AppPaths::desktop()?.workspace(root, None)?;
    state::inside(&store, &Path::new("sessions").join(format!("{name}.json")))
}
pub use model_settings::{bind_legacy_budget, budget_connection};
pub static HOST_VERSION: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
pub fn build_version(version: &str) -> String {
    use sha2::{Digest, Sha256};
    let fingerprint = (|| -> io::Result<String> {
        let mut executable = std::fs::File::open(env::current_exe()?)?;
        let mut hash = Sha256::new();
        io::copy(&mut executable, &mut hash)?;
        let digest = format!("{:x}", hash.finalize());
        Ok(digest[..12].to_owned())
    })()
    .unwrap_or_else(|_| "unavailable".into());
    format!("i {version} (build {fingerprint})")
}
pub fn model_proxy() -> Result<Option<String>> {
    proxy::model()
}
pub fn chatgpt_loopback_proxy() -> Option<std::net::SocketAddr> {
    proxy::snapshot("chatgpt").ok()?.loopback()
}
pub fn public_search(source: &str, query: &str) -> Result<Value> {
    let paths = paths::AppPaths::desktop()?;
    let file = paths.config_dir.join("web.json");
    let args = if source == "configured" && file.try_exists()? {
        vec!["--config".to_owned(), file.to_string_lossy().into_owned()]
    } else {
        vec![]
    };
    let value = web::handle(
        "tool",
        serde_json::json!({"name":"web_search","arguments":{"source":source,"query":query}}),
        &args,
    )?;
    Ok(serde_json::from_str(text(&value, "output")?)?)
}
pub fn apply_connection_proxy(command: &mut std::process::Command, id: &str) -> Result<()> {
    proxy::apply_connection(command, id)
}
pub fn managed_budget_epoch() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
pub fn managed_budget_identity(provider: &Value) -> Option<String> {
    connections::budget_identity(&paths::AppPaths::desktop().ok()?, provider)
}
pub fn check_connection(provider: &Value) -> Result<()> {
    if provider.get("managed_connection").is_some() {
        ensure!(
            provider["completion"] == "plugin",
            "managed connection requires plugin completion"
        );
        connections::check_connection(&paths::AppPaths::desktop()?, provider)?;
    }
    Ok(())
}
pub fn deployment_key(name: &str, current: String) -> Result<String> {
    if !current.is_empty() || !name.starts_with("I_CREDENTIAL_") {
        return Ok(current);
    }
    credentials::load(name)
}
pub fn resolve_manifest(value: Value) -> Result<Value> {
    if value.get("builtin_profile").is_none() {
        if value["tools"].as_array().is_some_and(|tools| {
            tools
                .iter()
                .any(|tool| matches!(tool["name"].as_str(), Some("search" | "find_files")))
        }) {
            return desktop::resolve_legacy(value, &paths::AppPaths::desktop()?);
        }
        return Ok(value);
    }
    ensure!(
        value.as_object().is_some_and(|v| v
            .keys()
            .all(|k| matches!(k.as_str(), "builtin_profile" | "tools")))
            && value["tools"] == json!([]),
        "invalid portable builtin manifest"
    );
    let profile = text(&value, "builtin_profile")?;
    desktop::manifest(
        &paths::AppPaths::desktop()?,
        if profile == "configured" {
            None
        } else {
            Some(profile)
        },
    )
}

pub fn without(args: &[String], flag: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            iter.next();
        } else if !arg.starts_with(&format!("{flag}=")) {
            result.push(arg.clone());
        }
    }
    result
}
mod catalog;
pub use catalog::{handle, module_names};

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("missing string: {key}"))
}
pub fn option(args: &[String], flag: &str) -> Option<String> {
    args.iter().enumerate().find_map(|(i, arg)| {
        arg.strip_prefix(&format!("{flag}="))
            .map(str::to_owned)
            .or_else(|| (arg == flag).then(|| args.get(i + 1).cloned()).flatten())
    })
}
fn configured(args: &[String]) -> Result<(Value, PathBuf)> {
    match option(args, "--config") {
        Some(path) => {
            let path = dunce::canonicalize(path)?;
            Ok((
                serde_json::from_slice(&state::read_bounded(&path, 256_000)?)?,
                path.parent().unwrap().into(),
            ))
        }
        None => Ok((json!({}), env::current_dir()?)),
    }
}
pub use handle as dispatch;
pub fn bundled_host() -> bool {
    HOST_VERSION.get().is_some() || env::args().nth(1).as_deref() == Some("--runtime")
}

pub fn executable() -> Result<Vec<String>> {
    let mut argv = vec![
        env::current_exe()?
            .to_str()
            .context("executable path must be UTF-8")?
            .to_owned(),
    ];
    if bundled_host() {
        argv.push("--runtime".into());
    }
    Ok(argv)
}
