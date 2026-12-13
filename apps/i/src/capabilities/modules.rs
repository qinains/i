//! Resolve declarations at task start. The host owns the executable and grants;
//! declarations can neither replace them nor lower the risk of a tool.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    declaration: String,
    exec: Vec<String>,
    grants: BTreeSet<String>,
    #[serde(default)]
    disabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Module {
    id: String,
    version: u32,
    #[serde(default)]
    requires: BTreeMap<String, u32>,
    #[serde(default)]
    tools: Vec<Tool>,
    #[serde(default)]
    events: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    name: String,
    description: String,
    parameters: Value,
}

pub(super) fn expand(manifest: &mut Value, dir: &Path) -> Result<()> {
    let Some(bindings) = manifest.get("modules") else {
        return Ok(());
    };
    let bindings: BTreeMap<String, Binding> = serde_json::from_value(bindings.clone())?;
    ensure!(bindings.len() <= 32, "too many modules");
    let mut pending = BTreeMap::new();
    for (id, binding) in bindings {
        if binding.disabled {
            continue;
        }
        ensure!(
            valid_name(&id)
                && binding
                    .exec
                    .first()
                    .is_some_and(|s| Path::new(s).is_absolute()),
            "invalid module binding: {id}"
        );
        let module: Module = serde_json::from_str(&read_text(&dir.join(&binding.declaration))?)?;
        ensure!(
            module.id == id && module.version > 0,
            "invalid module identity: {id}"
        );
        ensure!(
            !module.tools.is_empty() || !module.events.is_empty(),
            "module has no capability: {id}"
        );
        ensure!(
            module
                .events
                .iter()
                .all(|e| valid_name(e) && binding.grants.contains(&format!("hook:{e}")))
                && module
                    .tools
                    .iter()
                    .all(|t| valid_name(&t.name)
                        && binding.grants.contains(&format!("tool:{}", t.name))),
            "ungranted capability in module: {id}"
        );
        pending.insert(id, (binding, module));
    }
    let mut ready = BTreeMap::new();
    while !pending.is_empty() {
        let id = pending
            .iter()
            .find(|(_, (_, m))| {
                m.requires
                    .iter()
                    .all(|(dep, version)| ready.get(dep) == Some(version))
            })
            .map(|(id, _)| id.clone())
            .with_context(|| {
                format!(
                    "missing, disabled, incompatible or cyclic module dependencies: {:?}",
                    pending.keys()
                )
            })?;
        let (binding, module) = pending.remove(&id).unwrap();
        let mut contribute = |section: &str, mut entry: Value| -> Result<()> {
            entry["module"] = json!(id);
            entry["module_version"] = json!(module.version);
            entry["exec"] = json!(binding.exec);
            let rows = manifest
                .as_object_mut()
                .context("manifest must be an object")?
                .entry(section)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .context("invalid module section")?;
            ensure!(rows.len() < 32, "too many entries in {section}");
            rows.push(entry);
            Ok(())
        };
        for tool in module.tools {
            contribute(
                "tools",
                json!({"name":tool.name,"description":tool.description,"parameters":tool.parameters,"risk":"high"}),
            )?;
        }
        if !module.events.is_empty() {
            contribute("hooks", json!({"events":module.events}))?;
        }
        ready.insert(id, module.version);
    }
    Ok(())
}

#[test]
fn modules_are_fail_closed_and_sorted_before_launch() {
    let dir = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut manifest = json!({"tools":[],"modules":{
        "a":{"exec":[exe],"declaration":"a","grants":["tool:example"]},
        "b":{"exec":[exe],"declaration":"b","grants":["hook:finish"]}}});
    std::fs::write(
        dir.path().join("a"),
        json!({"id":"a","version":1,"requires":{"b":2},
        "tools":[{"name":"example","description":"Example","parameters":{"type":"object"}}]})
        .to_string(),
    )
    .unwrap();
    let update = |version, requires: Value| {
        std::fs::write(
            dir.path().join("b"),
            json!({"id":"b","version":version,"requires":requires,"events":["finish"]}).to_string(),
        )
        .unwrap()
    };
    update(1, json!({}));
    assert!(expand(&mut manifest.clone(), dir.path()).is_err());
    update(2, json!({"a":1}));
    assert!(expand(&mut manifest.clone(), dir.path()).is_err());
    update(2, json!({}));
    let mut disabled = manifest.clone();
    disabled["modules"]["b"]["disabled"] = json!(true);
    assert!(expand(&mut disabled, dir.path()).is_err());
    let mut denied = manifest.clone();
    denied["modules"]["a"]["grants"] = json!([]);
    assert!(expand(&mut denied, dir.path()).is_err());
    expand(&mut manifest, dir.path()).unwrap();
    assert_eq!(manifest["tools"][0]["risk"], "high");
    assert_eq!(manifest["hooks"][0]["module_version"], 2);
}
