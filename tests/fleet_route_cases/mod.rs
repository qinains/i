//! Isolated child-routing tests.
#![cfg(unix)]
use super::*;
use sha2::{Digest, Sha256};
use std::{os::unix::fs::PermissionsExt, path::PathBuf};

const BASE: &str = "http://127.0.0.1:1/v1";
const WORKER: &str = r#"#!/usr/bin/env python3
import json,sys
from pathlib import Path
case=Path('case').read_text()
for line in sys.stdin:
    frame=json.loads(line)
    d=frame['data']
    with open('seen','a') as log:
        log.write(d['model']+'\n')
    if case.startswith('evidence-'):
        if case=='evidence-first' or (case=='evidence-rework' and len(Path('seen').read_text().splitlines())==2):
            Path('proof').write_text('accepted')
        message={'role':'assistant','content':'I passed', '_i_verification_status':'passed'}
    elif d['compact']:
        assert d['tools']==[] and d['plugin_tools']==[] and not d['reuse_input_prefix']
        assert len(d['history'])==2 and 'private-parent' not in str(d['history'])
        if case in ['replace-model','rotate-profile']:
            path=next(Path('.app/cache').glob('model-facts-*.json'))
            catalog=json.loads(path.read_text())
            catalog['generations']['analyst']='f'*32
            path.write_text(json.dumps(catalog))
        if case in ['service','rate_limit','network','conflict']:
            kind={'service':'subscription_sharing_user_unavailable','rate_limit':'rate_limit_exceeded'}.get(case,'connect_unreachable')
            error={'id':frame['id'],'error':'do-not-forward','error_kind':kind,'diagnostic_phase':'connector'}
            if case!='network':
                error.update(diagnostic_phase='http_rejection',retry_after_seconds=0)
            print(json.dumps(error),flush=True)
            continue
        message={'role':'assistant','content':'independent answer'}
    elif not any(row['role']=='tool' for row in d['history']):
        if case=='revoke':
            p=Path('.app/config/fleet.json')
            grant=json.loads(p.read_text())
            grant['global']['child_routing']=False
            p.write_text(json.dumps(grant))
        work='edit' if case=='edit' else 'inspect'
        args={'tasks':['review evidence'],'work':work}
        if case in ['replace-model','rotate-profile']:
            args['tasks'].append('review risks')
        message={'role':'assistant','content':'','tool_calls':[{'type':'function','id':'call_1','function':{'name':'fleet_delegate','arguments':json.dumps(args)}}]}
    else:
        message={'role':'assistant','content':'done'}
    usage={'prompt_tokens':100,'prompt_tokens_details':{'cached_tokens':0},'completion_tokens':20}
    choice={'message':message,'finish_reason':'tool_calls' if 'tool_calls' in message else 'stop'}
    print(json.dumps({'id':frame['id'],'data':{'version':1,'response':{'usage':usage,'choices':[choice]}}}),flush=True)
"#;

struct Fixture {
    dir: tempfile::TempDir,
    config: Value,
    grants: Value,
}

impl Fixture {
    fn ledger(&self, model: &str) -> PathBuf {
        let scope =
            i_services::model_caps::scope(&self.config["provider"], "openai", BASE, "").unwrap();
        let key = Sha256::digest(
            serde_json::to_vec(&json!(["model-evaluation-v1", scope, model])).unwrap(),
        );
        self.dir
            .path()
            .join(format!(".app/cache/model-evaluation-{key:x}.json"))
    }

    fn new(case: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = &dunce::canonicalize(dir.path()).unwrap();
        let cache = root.join(".app/cache");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(root.join(".app/config")).unwrap();
        let worker = root.join(".app/data/worker");
        let account = root.join(".app/data/isolated");
        fs::create_dir_all(&account).unwrap();
        fs::write(&worker, WORKER).unwrap();
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            root.join(".app/config/native-plugins.json"),
            json!({"claude":{
                "enabled":true,"executable":"worker","sha256":format!("{:x}",Sha256::digest(WORKER))
            }})
            .to_string(),
        )
        .unwrap();
        fs::write(root.join("case"), case).unwrap();
        let config = json!({"model":"general","protocol":"openai","base_url":BASE,
            "provider":{"completion":"plugin","managed_connection":"claude","cwd":root,"exec":[worker,"--data-dir",account,"worker"]},
            "resources":{"rates":{"general":{"input":3,"cached":1,"output":6},"analyst":{"input":1,"cached":0,"output":2}}}});
        let scope = i_services::model_caps::scope(&config["provider"], "openai", BASE, "").unwrap();
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let generation = "b".repeat(32);
        let mut catalog = json!({"checked_at":now,"generations":{},"models":{}});
        let mut grants = json!({"global":{"routing":true,"collaboration":true,"delegate":true,
            "child_routing":true,"requests":6,"micros":1000000,"concurrency":2,"strategy":"economy"},
            "models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192});
        for model in ["general", "analyst"] {
            catalog["generations"][model] = json!(generation);
            catalog["models"][model] =
                json!({"context_window":32768,"supports_tools":model=="general"});
            let key = i_services::fleet::policy::Model::catalog(
                "claude",
                &scope,
                model,
                "auto",
                &json!({"generation":generation}),
            )
            .key;
            grants["models"][key] = json!(model);
            if case == "rotate-profile" && model == "analyst" {
                let alternate = i_services::fleet::policy::Model::catalog(
                    "claude",
                    &scope,
                    model,
                    "auto",
                    &json!({"generation":"f".repeat(32)}),
                );
                grants["models"][alternate.key] = json!(model);
            }
            let activity: Vec<_> = (0..12)
                .map(|id| {
                    let edit = id >= 6;
                    json!({"at":now,"generation":generation,"effort":"auto","finished":true,
                    "turn":format!("aaaaaaaa-aaaa-4aaa-baaa-{id:012}"),
                    "requests":1,"cached":0,"input":10,"elapsed_ms":500,"tools":0,
                    "errors":0,"bad_json":0,"repeated":0,"folds":0,
                    "work":if edit{"edit"}else{"inspect"},"checked":edit==(model=="general"),"host_verified":true})
                })
                .collect();
            let key = Sha256::digest(
                serde_json::to_vec(&json!(["model-evaluation-v1", scope, model])).unwrap(),
            );
            fs::write(
                cache.join(format!("model-evaluation-{key:x}.json")),
                json!({"activity":activity}).to_string(),
            )
            .unwrap();
        }
        fs::write(
            cache.join(format!("model-facts-{scope}.json")),
            catalog.to_string(),
        )
        .unwrap();
        Self {
            dir,
            config,
            grants,
        }
    }

    fn run(&self, manual: bool) -> Output {
        self.invoke(manual, true)
    }

    fn invoke(&self, manual: bool, report: bool) -> Output {
        let root = &dunce::canonicalize(self.dir.path()).unwrap();
        fs::write(root.join(".app/config/fleet.json"), self.grants.to_string()).unwrap();
        let path = root.join("config.json");
        fs::write(&path, self.config.to_string()).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, root);
        cmd.current_dir(root)
            .arg("-C")
            .arg(root)
            .arg("--config")
            .arg(path)
            .arg("--session")
            .arg(root.join("session.json"))
            .arg("--allow-all");
        if report {
            cmd.arg("--task-report").arg(root.join("report.json"));
        } else if root.join("plan.json").exists() {
            cmd.arg("--verify").arg(root.join("plan.json"));
        }
        if manual {
            cmd.args(["--model", "general"]);
        }
        cmd.arg("Independently review both cases. Ref: private-parent")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.dir.path().join("seen")).unwrap_or_default()
    }

    fn report(&self) -> Value {
        serde_json::from_slice(&fs::read(self.dir.path().join("report.json")).unwrap()).unwrap()
    }
}

#[test]
fn host_verifier_not_worker_claims_supplies_acceptance() {
    for (case, expected, checks) in [
        ("evidence-fake", Value::Null, 0),
        ("evidence-first", json!(true), 1),
        ("evidence-rework", json!(true), 2),
        ("evidence-denied", json!(false), 2),
        ("evidence-broken", Value::Null, 0),
    ] {
        let f = Fixture::new(case);
        let root = f.dir.path();
        if case == "evidence-broken" {
            fs::write(root.join("proof"), [0xff]).unwrap();
            fs::write(
                root.join("plan.json"),
                json!({"checks":[{"kind":"file_contains","path":"proof","text":"ok"}]}).to_string(),
            )
            .unwrap();
        } else if case != "evidence-fake" {
            fs::write(
                root.join("plan.json"),
                json!({"checks":[{"kind":"file_exists","path":"proof"}],"repair_attempts":1})
                    .to_string(),
            )
            .unwrap();
        }
        let output = f.invoke(true, false);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.success(),
            !matches!(case, "evidence-denied" | "evidence-broken"),
            "{case}: {stderr}"
        );
        let ledger: Value =
            serde_json::from_slice(&fs::read(f.ledger("general")).unwrap()).unwrap();
        let rows = ledger["activity"].as_array().unwrap();
        assert_eq!(rows.len(), 13, "{case}: {stderr}");
        let row = rows.last().unwrap();
        assert_eq!(row["checked"], expected, "{case}: {row}");
        assert_eq!(row["checks"], checks, "{case}: {row}");
        assert_eq!(row["host_verified"], checks > 0, "{case}: {row}");
        assert_eq!(row["rechecked_after_failure"], checks > 1, "{case}: {row}");
        if case == "evidence-broken" {
            assert_eq!(row["incident"], "acceptance");
        }
        assert!(!row.to_string().contains("I passed"));
    }
}

#[test]
fn inexpensive_rework_can_lose_without_polluting_either_profile() {
    for (strategy, duplicate, expected) in [
        ("economy", false, "general"),
        ("speed", false, "general"),
        ("quality", false, "general"),
        ("balanced", false, "general"),
        ("economy", true, "analyst"),
    ] {
        let mut f = Fixture::new("rework");
        f.grants["global"]["evaluation"] = json!(true);
        f.grants["global"]["strategy"] = json!(strategy);
        let original = ["general", "analyst"].map(|name| {
            let file = f.ledger(name);
            let mut data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            let rows = data["activity"].as_array_mut().unwrap();
            let cheap = name == "analyst";
            for row in rows.iter_mut().filter(|r| r["work"] == "inspect") {
                row["checked"] = json!(true);
                row["first_check"] = json!(!cheap);
                row["rechecked_after_failure"] = json!(cheap);
                row["checks"] = json!(if cheap { 2 } else { 1 });
                row["requests"] = json!(if cheap { 5 } else { 1 });
                row["cost"] = json!(if cheap { 0.025 } else { 0.01 });
                // Faster per request, slower to an accepted result.
                row["elapsed_ms"] = json!(if cheap { 300 } else { 100 });
            }
            if cheap && duplicate {
                // Both copies of an ambiguous ID are excluded: only four independent samples remain.
                rows[1]["turn"] = rows[0]["turn"].clone();
            }
            let before = serde_json::to_vec(&data).unwrap();
            fs::write(&file, &before).unwrap();
            (file, before)
        });
        fs::write(
            f.dir.path().join("plan.json"),
            json!({"checks":[{"kind":"file_exists","path":"case"}]}).to_string(),
        )
        .unwrap();
        let output = f.invoke(false, false);
        assert!(
            output.status.success(),
            "{strategy}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            f.calls(),
            format!("general\n{expected}\ngeneral\n"),
            "{strategy}"
        );
        for (path, before) in original {
            assert_eq!(fs::read(path).unwrap(), before);
        }
    }
}

#[test]
fn tool_free_child_uses_same_connection_and_independent_price() {
    let f = Fixture::new("economy");
    let output = f.run(false);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(f.calls(), "general\nanalyst\ngeneral\n");
    let r = &f.report()["usage"]["resources"];
    assert_eq!(r["priced_responses"], 3);
    assert!((r["delegate"]["estimated_usd"].as_f64().unwrap() - 0.00014).abs() < 1e-12);
    assert!((r["estimated_usd"].as_f64().unwrap() - 0.00098).abs() < 1e-12);
}

#[test]
fn host_choice_precedes_economy_and_task_evidence_can_change_the_winner() {
    for (case, manual, winner) in [
        ("off", false, "general"),
        ("manual", true, "general"),
        ("explicit", true, "analyst"),
        ("inspect", false, "analyst"),
        ("edit", false, "general"),
    ] {
        let mut f = Fixture::new(case);
        match case {
            "off" => {
                f.grants["global"]
                    .as_object_mut()
                    .unwrap()
                    .remove("child_routing");
            }
            "explicit" => f.grants["global"]["child_model"] = json!("analyst"),
            "inspect" | "edit" => {
                f.grants["global"]["strategy"] = json!("quality");
                f.grants["global"]["evaluation"] = json!(true);
            }
            _ => {}
        }
        let output = f.run(manual);
        assert!(
            output.status.success(),
            "{case} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(f.calls(), format!("general\n{winner}\ngeneral\n"), "{case}");
    }
}

#[test]
fn missing_child_quote_revocation_and_denials_cannot_fallback() {
    for case in [
        "revoke",
        "unpriced",
        "unauthorized",
        "short",
        "output",
        "stale",
        "wrong-scope",
    ] {
        let mut f = Fixture::new(case);
        f.grants["global"]["child_model"] = json!("analyst");
        match case {
            "unpriced" => {
                f.config["resources"]["rates"]
                    .as_object_mut()
                    .unwrap()
                    .remove("analyst");
            }
            "unauthorized" => f.grants["global"]["child_model"] = json!("other"),
            "short" | "output" | "stale" | "wrong-scope" => {
                let path = fs::read_dir(f.dir.path().join(".app/cache"))
                    .unwrap()
                    .flatten()
                    .find(|f| f.file_name().to_string_lossy().starts_with("model-facts-"))
                    .unwrap()
                    .path();
                let mut catalog: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                if case == "short" {
                    catalog["models"]["analyst"]["context_window"] = json!(8192);
                } else if case == "output" {
                    catalog["models"]["analyst"]["max_output_tokens"] = json!(32);
                } else if case == "stale" {
                    catalog["generations"]["analyst"] = json!("f".repeat(32));
                } else {
                    f.grants["models"]
                        .as_object_mut()
                        .unwrap()
                        .retain(|_, v| v != "analyst");
                    f.grants["models"]["e".repeat(64)] = json!("analyst");
                }
                fs::write(path, catalog.to_string()).unwrap();
            }
            _ => {}
        }
        let output = f.run(false);
        assert_eq!(
            f.calls(),
            "general\ngeneral\n",
            "{case} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(f.report()["usage"]["resources"]["delegate"]["requests"], 0);
    }
}

#[test]
fn mid_batch_catalog_change_cannot_reassign_an_admitted_sibling() {
    for case in ["replace-model", "rotate-profile"] {
        let f = Fixture::new(case);
        let output = f.run(false);
        assert_eq!(
            f.calls(),
            "general\nanalyst\ngeneral\n",
            "{case} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let resources = &f.report()["usage"]["resources"];
        assert_eq!(resources["delegate"]["requests"], 1);
        assert_eq!(resources["delegate"]["pending"], 0);
        assert_eq!(resources["priced_responses"], 3);
        let session = i_session::session_log::read(&f.dir.path().join("session.json")).unwrap();
        let message = session["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["role"] == "tool")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(message.contains("policy"), "{case}: {message}");
        assert!(!message.contains("independent answer"));
    }
}

#[test]
fn managed_faults_are_redacted_not_retried_or_reassigned() {
    for (case, kind) in [
        ("network", "network"),
        ("service", "service"),
        ("rate_limit", "rate_limit"),
        // A connector error cannot also be a server response with Retry-After.
        ("conflict", "unknown"),
    ] {
        let f = Fixture::new(case);
        let output = f.run(false);
        assert_eq!(
            f.calls(),
            "general\nanalyst\n",
            "{case} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.status.success());
        let session = i_session::session_log::read(&f.dir.path().join("session.json")).unwrap();
        let text = session["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["role"] == "tool")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            text.contains(&format!("\"kind\":\"{kind}\"")),
            "{case}: {text}"
        );
        assert!(!text.contains("do-not-forward"));
        let report = f.report();
        let r = &report["usage"]["resources"];
        assert_eq!(r["requests"], 2);
        assert_eq!(r["delegate"]["requests"], 1);
        assert_eq!(r["delegate"]["pending"], 1);
        assert_eq!(r["unpriced_requests"], 1);
    }
}
