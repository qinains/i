use super::*;

// Only project the built-in wire copy. Never synthesize capability-dependent
// fields: the host may have removed them or tightened their limits.
pub(super) fn shorten(function: &mut Value, minimal: bool) {
    let (description, keys): (&str, &[&str]) = match function["name"].as_str().unwrap() {
        "view_image" => ("Send image to model (8 MiB max).", &["path"]),
        "read" => ("UTF-8 lines, 1-based inclusive.", &["files"]),
        "edit" => (
            "Atomic exact replacements in order; approval required.",
            &[],
        ),
        "list" => ("List directory.", &["path", "cursor"]),
        "glob" => ("Recursive file paths.", &["patterns", "path", "cursor"]),
        "search" => (
            "Literal lines by default.",
            &["pattern", "path", "glob", "regex"],
        ),
        "download" => ("ZIP paths or entire workspace.", &["paths"]),
        "shell" => ("Unsandboxed. Host approval; no secrets.", &[]),
        "runtime_status" => (
            "Status. full_schema:true alone restores all options (paging, history, delegation).",
            &[],
        ),
        "read_tool_output" => ("Retained output by byte.", &["id", "offset", "tail"]),
        "context_history" => {
            function["parameters"]["properties"]["action"]["enum"]
                .as_array_mut()
                .unwrap()
                .retain(|a| matches!(a.as_str(), Some("search" | "read" | "list" | "outputs")));
            ("Transcript lookup.", &["action", "query", "index"])
        }
        fleet::delegate::TOOL => {
            let props = function["parameters"]["properties"]
                .as_object_mut()
                .unwrap();
            for key in [
                "background",
                "related",
                "context",
                "evidence",
                "work",
                "proposal",
                "reuse",
                "review",
            ] {
                if let Some(field) = props.get_mut(key) {
                    field.as_object_mut().unwrap().remove("description");
                }
            }
            let help = "Paid tool-free advice. related:true groups shareable tasks. Prior read task:1-based; omit to share. proposal:true + also paths replaces identical lines once. Context+evidence <=8192B. Collect by fleet.";
            if minimal {
                function["description"] = json!(format!(
                    "{help} Load runtime_status via tools for full_schema:true."
                ));
                return;
            }
            (help, &[])
        }
        fleet::delegate::COLLECT => ("Wait for background analysts.", &[]),
        _ => return,
    };
    function["description"] = json!(description);
    if !keys.is_empty() {
        function["parameters"]["properties"]
            .as_object_mut()
            .unwrap()
            .retain(|key, _| keys.contains(&key.as_str()));
    }
}

#[test]
fn restricted_fleet_schema_preserves_host_limits_and_missing_options() {
    let restricted = json!({
        "tasks":{"type":"array","maxItems":2},
        "rounds":{"type":"integer","maximum":2,"description":"Host limit"},
        "goal_task_ids":{"type":"array","description":"Bind ready tasks"}
    });
    let mut function = json!({"name":fleet::delegate::TOOL,"parameters":{"properties":restricted}});
    shorten(&mut function, false);
    assert_eq!(function["parameters"]["properties"], restricted);
}
