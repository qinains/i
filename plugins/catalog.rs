//! Built-in service adapters. Registration is not permission to execute a tool.
use super::*;

struct Call<'a> {
    kind: &'a str,
    data: Value,
    args: &'a [String],
    workspace: &'a str,
    workspace_id: Option<&'a str>,
    locations: &'a paths::AppPaths,
    store: &'a Path,
}

struct Registration {
    name: &'static str,
    workspace_store: bool,
    run: fn(Call<'_>) -> Result<Value>,
}
const fn module(name: &'static str, run: fn(Call<'_>) -> Result<Value>) -> Registration {
    Registration {
        name,
        workspace_store: false,
        run,
    }
}
impl Registration {
    const fn persisted(mut self) -> Self {
        self.workspace_store = true;
        self
    }
}

const BUILTINS: &[Registration] = &[
    module("provider", |c| {
        provider_files::handle(
            c.kind,
            c.data,
            c.args,
            c.locations,
            c.workspace,
            c.workspace_id,
        )
    }),
    module("approval", |c| approval::handle(c.kind, c.data, c.args)),
    module("budget", |c| budget::handle(c.kind, c.data)),
    module("compact", |c| {
        compact::handle(c.kind, c.data, c.workspace, c.args)
    }),
    module("reflection", |c| reflection::handle(c.kind, c.data, c.args)),
    module("cache", |c| cache::handle(c.kind, c.data, c.store, c.args)).persisted(),
    module("responses", |c| responses::handle(c.kind, c.data)),
    module("memory", |c| memory::handle(c.kind, c.data, c.store)).persisted(),
    module("prompts", |c| {
        prompts::handle(c.kind, c.data, c.workspace, c.args)
    }),
    module("search", |c| {
        search::handle(c.kind, c.data, Path::new(c.workspace))
    }),
    module("web", |c| web::handle(c.kind, c.data, c.args)),
    module("skills", |c| {
        skills::handle_with_activity(
            c.kind,
            c.data,
            Path::new(c.workspace),
            c.args,
            Some(c.store),
        )
    })
    .persisted(),
    module("steering", |c| {
        steering::handle(
            c.kind,
            c.data,
            Path::new(&option(c.args, "--queue").context("steering requires --queue")?),
        )
    }),
    module("brand", |_| {
        Ok(json!({"output":brand::render(false,false)}))
    }),
    module("statusline", |c| {
        Ok(json!({"output":statusline::render(&c.data)}))
    }),
    module("smoke", |c| smoke::handle(c.kind, c.data, c.args)),
];

pub fn module_names() -> impl Iterator<Item = &'static str> {
    BUILTINS.iter().map(|m| m.name)
}
fn find(name: &str) -> Option<&'static Registration> {
    BUILTINS.iter().find(|m| m.name == name)
}
pub(crate) fn registered(name: &str) -> bool {
    find(name).is_some()
}

pub fn handle(command: &str, mut event: Value, args: &[String]) -> Result<Value> {
    let registration = find(command).with_context(|| format!("unknown plugin: {command}"))?;
    ensure!(event["data"].is_object(), "event data must be an object");
    let data = event["data"].take();
    let kind = text(&event, "event")?;
    let workspace = event["workspace"].as_str().unwrap_or(".");
    let locations: paths::AppPaths = match event.get("paths") {
        Some(value) => serde_json::from_value(value.clone())?,
        None => paths::AppPaths::desktop()?,
    };
    locations.validate()?;
    let mut resolved = args.to_vec();
    if option(args, "--config").is_none() {
        let file = locations.config_dir.join(format!("{command}.json"));
        if file.try_exists()? {
            resolved.extend(["--config".into(), file.to_string_lossy().into_owned()]);
        }
    }
    let args = resolved.as_slice();
    let workspace_id = event["workspace_id"].as_str();
    let store = if registration.workspace_store {
        locations.workspace(Path::new(workspace), workspace_id)?.1
    } else {
        PathBuf::from(workspace)
    };
    (registration.run)(Call {
        kind,
        data,
        args,
        workspace,
        workspace_id,
        locations: &locations,
        store: &store,
    })
}

#[test]
fn catalog_is_unique_and_unknown_names_fail_before_path_resolution() {
    let mut names = std::collections::BTreeSet::new();
    for name in module_names() {
        assert!(
            names.insert(name)
                && !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        );
    }
    let err = handle("../unknown", json!({"paths":false}), &[]).unwrap_err();
    assert!(err.to_string().contains("unknown plugin"));
}
