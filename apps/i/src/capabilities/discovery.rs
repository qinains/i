use super::*;

const INITIAL: [&str; 3] = ["shell", "read", "tools"];
const PREFIX: &str = "Loaded tools: ";

impl Plugins {
    pub(super) fn discovery_schema(&self, schemas: &[Value]) -> Value {
        let names = schemas
            .iter()
            .chain(&self.budget_tools)
            .filter_map(|s| s["function"]["name"].as_str())
            .filter(|name| !INITIAL.contains(name))
            .collect::<Vec<_>>();
        json!({"type":"function","function":{"name":"tools",
            "description":"Load one or more listed tools for subsequent calls. No permissions granted.",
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
        if !self.minimal {
            return self.builtins().clone();
        }
        let loaded = self.loaded.lock().unwrap();
        Value::Array(
            INITIAL
                .into_iter()
                .chain(loaded.iter().map(String::as_str))
                .filter_map(|name| self.definition(name).cloned())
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
                !INITIAL.contains(&name) && self.definition(name).is_some(),
                "{usage}"
            );
            names.push(name);
        }
        let mut loaded = self.loaded.lock().unwrap();
        for name in &names {
            if !loaded.iter().any(|s| s == name) {
                loaded.push((*name).to_owned());
            }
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
                    if !INITIAL.contains(&name)
                        && !loaded.iter().any(|s| s == name)
                        && self.definition(name).is_some()
                    {
                        loaded.push(name.to_owned());
                    }
                }
            }
        }
    }
}
