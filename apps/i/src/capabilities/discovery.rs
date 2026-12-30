use super::*;
mod coordinator;

const INITIAL: [&str; 7] = [
    "shell",
    "read",
    "tools",
    "get_goal",
    "update_goal",
    fleet::delegate::TOOL,
    fleet::delegate::COLLECT,
];
// Goal tools are already in the initial wire prefix. Accept an explicit lookup
// only when the current turn actually exposes the native definitions.
fn discoverable(name: &str) -> bool {
    matches!(name, "get_goal" | "update_goal")
        || (!INITIAL.contains(&name) && name != i_protocol::goal_input::PROPOSAL_TOOL)
}
const PREFIX: &str = "Loaded tools: ";

// Keep disclosure order for resume and reload. Only the outgoing subset
// changes, never the allowlist or the definitions available via tools.
#[derive(Default)]
pub(super) struct WorkingSet {
    names: Vec<String>,
    active: Option<std::collections::HashSet<String>>,
}

impl WorkingSet {
    fn load(&mut self, name: &str) {
        if !INITIAL.contains(&name) && !self.names.iter().any(|n| n == name) {
            self.names.push(name.to_owned());
        }
        if let Some(active) = &mut self.active {
            active.insert(name.to_owned());
        }
    }

    fn refresh(&mut self, history: &[Value]) {
        self.active = None;
        if self.names.is_empty() || history.len() < 12 {
            return;
        }
        let mut recent = std::collections::HashSet::new();
        let mut batches = 0;
        for row in history.iter().rev().take(128) {
            if row["role"] != "assistant" {
                continue;
            }
            let Some(calls) = row["tool_calls"]
                .as_array()
                .filter(|calls| !calls.is_empty())
            else {
                continue;
            };
            for call in calls {
                let f = &call["function"];
                if f["name"] == "tools" {
                    #[derive(serde::Deserialize)]
                    struct Lookup {
                        names: Vec<String>,
                    }
                    let Some(lookup) = f["arguments"]
                        .as_str()
                        .filter(|s| s.len() <= 8192)
                        .and_then(|a| serde_json::from_str::<Lookup>(a).ok())
                    else {
                        return;
                    };
                    recent.extend(lookup.names);
                } else if let Some(name) = f["name"].as_str() {
                    recent.insert(name.to_owned());
                }
            }
            batches += 1;
            if batches == 6 {
                self.active = Some(recent);
                return;
            }
        }
    }
}

impl Plugins {
    pub(crate) fn update_catalog(&self, history: &[Value]) {
        if self.minimal {
            self.loaded.lock().unwrap().refresh(history);
        }
    }

    pub(super) fn discovery_schema(&self, schemas: &[Value]) -> Value {
        let names = schemas
            .iter()
            .chain(&self.budget_tools)
            .filter_map(|s| s["function"]["name"].as_str())
            .filter(|name| discoverable(name))
            .collect::<Vec<_>>();
        json!({"type":"function","function":{"name":"tools",
            "description":"Load named tools for later calls. No permissions granted.",
            "parameters":{"type":"object","properties":{"names":{"type":"array","minItems":1,
                "items":{"type":"string","enum":names}}},"required":["names"],"additionalProperties":false}}})
    }

    fn definition(&self, name: &str) -> Option<&Value> {
        self.builtins()
            .as_array()?
            .iter()
            .chain(&self.budget_tools)
            .find(|s| s["function"]["name"] == name)
    }

    pub(crate) fn presented(&self) -> Value {
        // builtins() caches the capability set, not this request's disclosure.
        if self.delegate.is_none() && !self.minimal {
            return self.builtins().clone();
        }
        let (delegate, collect, brief, review_only) = if self.delegate.is_some() {
            let plan = self.execution.lock().unwrap();
            (
                plan.may_delegate(),
                plan.allows(fleet::delegate::COLLECT),
                plan.brief_schema(),
                plan.review_only(),
            )
        } else {
            (false, false, false, false)
        };
        let visible = |name: &str| match name {
            fleet::delegate::TOOL => delegate,
            fleet::delegate::COLLECT => collect,
            _ => true,
        };
        let shorten = brief
            && !self
                .tool_policy
                .denies("runtime_status", &json!({"full_schema":true}))
            && (!self.minimal
                || !self
                    .tool_policy
                    .denies("tools", &json!({"names":["runtime_status"]})));
        let project = |mut schema: Value| {
            let function = &mut schema["function"];
            let name = function["name"].as_str().unwrap();
            if shorten
                && (!self.minimal
                    || matches!(
                        name,
                        fleet::delegate::TOOL | fleet::delegate::COLLECT | "runtime_status"
                    ))
            {
                coordinator::shorten(function, self.minimal);
            } else if self.delegate.is_some() && name == "runtime_status" {
                function["parameters"]["properties"]
                    .as_object_mut()
                    .unwrap()
                    .remove("full_schema");
            }
            if review_only && function["name"] == fleet::delegate::TOOL {
                function["description"] = json!(
                    "Continue locally. Paid independent review only; supply non-sensitive context or evidence. Untrusted advice, not approval or proof."
                );
                let params = &mut function["parameters"];
                params["required"] = json!(["tasks", "review"]);
                let props = &mut params["properties"];
                props["review"] = json!({"type":"boolean","enum":[true]});
                props["tasks"]["maxItems"] = json!(1);
                for key in ["related", "proposal"] {
                    props.as_object_mut().unwrap().remove(key);
                }
            }
            schema
        };
        if !self.minimal {
            let schemas = self.builtins().as_array().unwrap();
            return Value::Array(
                schemas
                    .iter()
                    .filter(|s| visible(s["function"]["name"].as_str().unwrap()))
                    .cloned()
                    .map(project)
                    .collect(),
            );
        }
        let loaded = self.loaded.lock().unwrap();
        Value::Array(
            INITIAL
                .into_iter()
                .chain(std::iter::once(i_protocol::goal_input::PROPOSAL_TOOL))
                .chain(
                    loaded
                        .names
                        .iter()
                        .map(String::as_str)
                        .filter(|name| {
                            loaded.active.as_ref().is_none_or(|a| a.contains(*name))
                                || self
                                    .tool_policy
                                    .requires_confirmation("tools", &json!({"names":[name]}))
                                || self.tool_policy.denies("tools", &json!({"names":[name]}))
                        })
                        .filter(|name| *name != i_protocol::goal_input::PROPOSAL_TOOL),
                )
                .filter(|name| visible(name))
                .filter_map(|name| self.definition(name).cloned())
                .map(project)
                .collect(),
        )
    }

    pub(crate) fn load_tools(&self, args: &Value) -> Result<Value> {
        let usage = "Use tools with names from the schema, e.g. {\"names\":[\"edit\",\"search\"]}";
        ensure!(
            self.minimal && args.as_object().is_some_and(|o| o.len() == 1),
            "{usage}"
        );
        let requested = args["names"].as_array().context(usage)?;
        ensure!((1..=64).contains(&requested.len()), "{usage}");
        let mut names = Vec::new();
        for item in requested {
            let name = item.as_str().context(usage)?;
            ensure!(
                discoverable(name) && self.definition(name).is_some(),
                "{usage}"
            );
            names.push(name);
        }
        let mut loaded = self.loaded.lock().unwrap();
        for name in &names {
            loaded.load(name);
        }
        Ok(json!({"output": format!("{PREFIX}{}", names.join(", "))}))
    }

    // Replay only disclosure, never tool actions. Recheck availability after
    // model changes or plugin removal, including partially available groups.
    pub(crate) fn restore_tools(&self, history: &[Value]) {
        let mut loaded = self.loaded.lock().unwrap();
        for (i, row) in history.iter().enumerate() {
            if row["role"] != "assistant" {
                continue;
            }
            for call in row["tool_calls"].as_array().into_iter().flatten() {
                if call["function"]["name"] != "tools" || !call["id"].is_string() {
                    continue;
                }
                let Some(args) = call["function"]["arguments"]
                    .as_str()
                    .and_then(|a| serde_json::from_str::<Value>(a).ok())
                else {
                    continue;
                };
                let Some(names) = args["names"].as_array().filter(|v| v.len() <= 64) else {
                    continue;
                };
                let names = names.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                let expected = format!("{PREFIX}{}", names.join(", "));
                if !history[i + 1..]
                    .iter()
                    .take_while(|r| r["role"] == "tool")
                    .any(|r| r["tool_call_id"] == call["id"] && r["content"] == expected)
                {
                    continue;
                }
                for name in names {
                    if self.definition(name).is_some() {
                        loaded.load(name);
                    }
                }
            }
        }
        loaded.refresh(history);
    }
}

#[test]
fn cold_disclosure_reloads_in_order_without_weakening_policy() -> Result<()> {
    let mut plugins = validate(&json!({"tools":[]}), None)?;
    plugins.minimal = true;
    let args = json!({"names":["edit","search","write"]});
    let output = plugins.load_tools(&args)?;
    let all = plugins.presented();
    let mut history = vec![
        json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"tools","arguments":args.to_string()}}]}),
        json!({"role":"tool","tool_call_id":"a","content":output["output"]}),
    ];
    let batch = [
        json!({"role":"assistant","tool_calls":[{"function":{"name":"search"}}]}),
        json!({"role":"tool"}),
    ];
    for _ in 0..5 {
        history.extend(batch.clone());
    }
    plugins.update_catalog(&history);
    assert_eq!(plugins.presented(), all);
    history.extend(batch);
    plugins.update_catalog(&history);
    let cold = plugins.presented();
    assert_eq!(
        cold.as_array().unwrap().len() + 2,
        all.as_array().unwrap().len()
    );
    assert!(
        cold.as_array()
            .unwrap()
            .iter()
            .any(|s| s["function"]["name"] == "search")
    );
    *plugins.loaded.lock().unwrap() = Default::default();
    plugins.restore_tools(&history);
    assert_eq!(plugins.presented(), cold);
    plugins.tool_policy =
        serde_json::from_value(json!({"deny":[{"tool":"tools","when":{"names":["edit"]}}],
        "require_confirmation":[{"tool":"tools","when":{"names":["write"]}}]}))?;
    assert_eq!(plugins.presented(), all);
    plugins.tool_policy = Default::default();
    plugins.load_tools(&args)?;
    assert_eq!(plugins.presented(), all);
    history.push(json!({"role":"assistant","tool_calls":[{"function":{"name":"tools","arguments":"broken"}}]}));
    plugins.update_catalog(&history);
    assert_eq!(plugins.presented(), all);
    Ok(())
}

#[test]
fn goal_discovery_is_scoped_and_idempotent() -> Result<()> {
    // Never mutate process environment while other tests are running.
    let key = "I_TEST_GOAL_DISCOVERY_CASE";
    if let Ok(case) = std::env::var(key) {
        let mut plugins = validate(&json!({"tools":[]}), None)?;
        plugins.minimal = true;
        let visible = case == "active";
        let before = plugins.presented();
        let defs = before.as_array().unwrap();
        let choices = &defs
            .iter()
            .find(|t| t["function"]["name"] == "tools")
            .unwrap()["function"]["parameters"]["properties"]["names"]["items"]["enum"];
        for name in ["get_goal", "update_goal"] {
            assert_eq!(
                defs.iter()
                    .filter(|t| t["function"]["name"] == name)
                    .count(),
                usize::from(visible)
            );
            assert_eq!(choices.as_array().unwrap().contains(&json!(name)), visible);
        }
        let args = json!({"names":["get_goal","update_goal"]});
        for _ in 0..2 {
            assert_eq!(plugins.load_tools(&args).is_ok(), visible);
        }
        assert_eq!(plugins.presented(), before);
        assert!(plugins.load_tools(&json!({"names":["shell"]})).is_err());
        return Ok(());
    }
    for case in ["active", "plain", "shared", "no_token"] {
        let mut c = std::process::Command::new(std::env::current_exe()?);
        c.args(["goal_discovery_is_scoped_and_idempotent", "--nocapture"])
            .env(key, case)
            .env_remove("I_CONSOLE_SHARED_TASK")
            .env_remove("I_APPROVAL_TOKEN")
            .env_remove(i_protocol::goal_input::GOAL_ENV);
        if case != "plain" {
            c.env(i_protocol::goal_input::GOAL_ENV, "1");
        }
        if case != "no_token" {
            c.env("I_APPROVAL_TOKEN", "fixture");
        }
        if case == "shared" {
            c.env("I_CONSOLE_SHARED_TASK", "1");
        }
        assert!(c.status()?.success(), "{case}");
    }
    Ok(())
}
