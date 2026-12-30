use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const LIMIT: usize = 8 * 1024 * 1024;

fn fixture(ws: &Workspace) -> Result<Plugins> {
    let worker = r#"import json, sys
for line in sys.stdin.buffer:
    event = json.loads(line)
    with open('dispatches', 'a', encoding='utf-8', newline='\n') as log:
        print(event['event'], file=log)
    print(json.dumps({'id': event['id'], 'data': event['data']}), flush=True)
"#;
    let mut plugins = validate(
        &json!({"tools":[{"name":"bundle","description":"test binding",
            "parameters":{"type":"object"},"archive_inputs":true,
            "exec":["python3","-I","-S","-B","-c",worker]}]}),
        None,
    )?;
    plugins.dir = ws.root.clone();
    plugins.allow_all = true;
    Ok(plugins)
}

#[tokio::test]
async fn plugin_receives_only_bound_outputs_once_and_charges_utf8_bytes() -> Result<()> {
    let (_dir, ws) = workspace();
    let plugins = fixture(&ws)?;
    fs::write(ws.root.join("note.txt"), "not an output")?;
    let args = json!({"files":[{"path":"note.txt"},{"output_id":"a"},
        {"output_id":"a"},{"output_id":"b"}]});
    let loads = Mutex::new(Vec::new());
    let result = ws
        .dispatch_tool(
            "bundle",
            &args,
            &plugins,
            8,
            ToolLifecycle {
                api: None,
                parallel_read: false,
                record: None,
                waiting: &|| panic!("no confirmation required"),
                executing: &|| Ok(()),
                cancelled: &|| false,
                load_output: &|id, left| {
                    loads.lock().unwrap().push((id.to_owned(), left));
                    Ok(match id {
                        "a" => "归档",
                        "b" => "two",
                        _ => panic!("unexpected source"),
                    }
                    .to_owned())
                },
            },
        )
        .await?;
    assert_eq!(
        loads.into_inner().unwrap(),
        [("a".into(), LIMIT), ("b".into(), LIMIT - "归档".len())]
    );
    assert_eq!(
        result,
        json!({"name":"bundle", "arguments":args, "inputs":{"a":"归档","b":"two"}})
    );
    assert_eq!(fs::read_to_string(ws.root.join("dispatches"))?, "tool\n");
    Ok(())
}

#[tokio::test]
async fn each_archive_source_requires_permission_even_under_auto_approval() -> Result<()> {
    let (_dir, ws) = workspace();
    let mut plugins = fixture(&ws)?;
    let args = json!({"files":[{"output_id":"result"},{"path":"protected"}]});
    for rule in [
        json!({"tool":"bundle"}),
        json!({"tool":"read","when":{"path":"protected","destination":"bundle"}}),
        json!({"tool":"read_tool_output","when":{"id":"result","complete":true,"destination":"bundle"}}),
    ] {
        plugins.tool_policy = serde_json::from_value(json!({"deny":[rule]}))?;
        let err = ws
            .dispatch_tool(
                "bundle",
                &args,
                &plugins,
                8,
                ToolLifecycle {
                    api: None,
                    parallel_read: false,
                    record: None,
                    waiting: &|| panic!("denial cannot be overridden"),
                    executing: &|| panic!("must not start plugin"),
                    cancelled: &|| false,
                    load_output: &|_, _| panic!("must not read retained output"),
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<blockers::Kind>(),
                Some(blockers::Kind::PolicyDenied)
            ),
            "{rule}: {err:#}"
        );
        assert!(!ws.root.join("dispatches").try_exists()?);
    }
    Ok(())
}

#[tokio::test]
async fn malformed_or_excessive_inputs_do_not_load_outputs_or_start_a_worker() -> Result<()> {
    let (_dir, ws) = workspace();
    let plugins = fixture(&ws)?;
    for (files, message) in [
        (vec![json!({"path":"x"}); 9], "input binding unavailable"),
        (
            vec![json!({"output_id":"a"}); 5],
            "output inputs unavailable or too many IDs",
        ),
        (vec![json!({"output_id":""})], "invalid output ID"),
        (vec![json!({"output_id":42})], "invalid output ID"),
        (
            vec![json!({"output_id":"x".repeat(129)})],
            "invalid output ID",
        ),
    ] {
        let err = ws
            .tool("bundle", &json!({"files":files}), &plugins, 8, &|| false)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), message);
        assert!(!ws.root.join("dispatches").try_exists()?);
    }
    Ok(())
}

#[tokio::test]
async fn partial_bindings_never_reach_the_worker_on_error_cancellation_or_overflow() -> Result<()> {
    let (_dir, ws) = workspace();
    let plugins = fixture(&ws)?;
    let args = json!({"files":[{"output_id":"a"},{"output_id":"b"},{"output_id":"c"}]});
    for expected in ["missing output", "cancelled", "output inputs exceed 8 MiB"] {
        let cancelled = AtomicBool::new(false);
        let err = ws
            .dispatch_tool(
                "bundle",
                &args,
                &plugins,
                8,
                ToolLifecycle {
                    api: None,
                    parallel_read: false,
                    record: None,
                    waiting: &|| panic!("unexpected approval"),
                    executing: &|| panic!("partial binding was dispatched"),
                    cancelled: &|| cancelled.load(Ordering::Relaxed),
                    load_output: &|id, remaining| {
                        if id == "a" {
                            return Ok("first".to_owned());
                        }
                        assert_eq!(id, "b");
                        assert_eq!(remaining, LIMIT - 5);
                        match expected {
                            "missing output" => bail!("missing output"),
                            "cancelled" => {
                                cancelled.store(true, Ordering::Relaxed);
                                Ok("second".to_owned())
                            }
                            _ => Ok("x".repeat(remaining + 1)),
                        }
                    },
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), expected);
        assert!(!ws.root.join("dispatches").try_exists()?);
    }
    Ok(())
}
