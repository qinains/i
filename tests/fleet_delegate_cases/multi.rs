use super::recovery::{next, stopped_locally};
use super::*;
use i_services::{fleet::ledger, goal_budget};
use i_session::steering;
use std::path::PathBuf;
use std::process::Child;

fn policy() -> Value {
    let limits = json!({"requests":100,"micros":1000000000,"tokens":10000000,"concurrency":4});
    let mut policy = grants();
    policy["global"]["concurrency"] = json!(4);
    policy["background_waves"] = json!(2);
    policy["ledger"] = json!({"workspace":limits,"goal":limits,"turn":limits,"graph":limits,
        "reserve_requests":1,"reserve_micros":1,"reserve_tokens":1,"expires_at":4102444800u64});
    policy
}

fn calls(tool: &str, args: &[Value]) -> Value {
    let mut reply = tool_reply(tool, args[0].clone());
    let calls = reply["choices"][0]["message"]["tool_calls"]
        .as_array_mut()
        .unwrap();
    for (index, arg) in args.iter().enumerate().skip(1) {
        let mut call =
            tool_reply(tool, arg.clone())["choices"][0]["message"]["tool_calls"][0].take();
        call["id"] = json!(format!("call_{}", index + 1));
        calls.push(call);
    }
    if tool == "fleet_collect" {
        for (index, call) in calls.iter_mut().enumerate() {
            call["id"] = json!(format!("collect_{index}"));
        }
    }
    reply
}

pub(super) struct Fixture<'a> {
    root: &'a Path,
    prompt: &'a str,
    turn: String,
    pub(super) inbox: PathBuf,
    session: PathBuf,
    budget: Option<String>,
    pub(super) listener: TcpListener,
}

impl<'a> Fixture<'a> {
    fn new(root: &'a Path, policy: Value, goal: bool) -> Self {
        Self::task(root, policy, goal, REVIEW)
    }

    pub(super) fn task(root: &'a Path, policy: Value, goal: bool, prompt: &'a str) -> Self {
        let config = root.join(".app/config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("fleet.json"), policy.to_string()).unwrap();
        let mut rates = priced_config();
        rates["tool_policy"] = json!({"deny":[{"tool":"write"},{"tool":"edit"},{"tool":"shell"},{"tool":"update_goal"}]});
        fs::write(config.join("rates.json"), rates.to_string()).unwrap();
        let store = workspace_store(root);
        let mut session = root.join("session.json");
        let budget = goal.then(|| {
            fs::create_dir_all(store.join("sessions")).unwrap();
            fs::create_dir_all(store.join("goals")).unwrap();
            session = store.join("sessions/demo.json");
            let budget = goal_budget::Limits::parse("budget 20 1000000 50 check")
                .unwrap()
                .0
                .unwrap();
            fs::write(
                store.join("goals/demo.json"),
                json!({"objective":prompt,"done":false,"budget":budget}).to_string(),
            )
            .unwrap();
            budget.id.to_string()
        });
        let inbox = steering::session_path(&store, &session).unwrap();
        let turn = steering::begin_turn(&inbox, false, budget.clone().map(|id| (id, 1))).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self {
            root,
            prompt,
            turn,
            inbox,
            session,
            budget,
            listener,
        }
    }

    fn spawn(&self) -> Child {
        self.spawn_mode(None)
    }

    pub(super) fn spawn_mode(&self, mode: Option<&str>) -> Child {
        self.spawn_profile(mode, "")
    }

    pub(super) fn spawn_profile(&self, mode: Option<&str>, profile: &str) -> Child {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, self.root);
        cmd.env("I_TOOL_PROFILE", profile);
        if let Some(mode) = mode {
            cmd.args(["--agent-mode", mode]);
        }
        let mut prompt = self.prompt.to_owned();
        if let Some(budget) = &self.budget {
            let path = workspace_store(self.root).join("goals/demo.json");
            let goal: i_services::goal::Goal =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            prompt = goal.prompt();
            cmd.env("I_APPROVAL_TOKEN", "fixture")
                .env(i_protocol::goal_input::GOAL_ENV, "1")
                .env(goal_budget::ENV, budget);
        }
        cmd.arg("-C")
            .arg(self.root)
            .arg("--session")
            .arg(&self.session)
            .arg("--config")
            .arg(self.root.join(".app/config/rates.json"))
            .arg("--task-report")
            .arg(self.root.join("report.json"))
            .env(steering::INBOX_ENV, &self.inbox)
            .env(steering::TURN_ENV, &self.turn)
            .args([
                "--base-url",
                &format!("http://{}/v1", self.listener.local_addr().unwrap()),
                "--model",
                "test-model",
                "--max-steps",
                "4",
                "--max-tokens",
                "2048",
                "--allow-all",
                &prompt,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn start(&self, tasks: &[Value]) -> Child {
        let mut child = self.spawn();
        let (first, _) = next(&self.listener, &mut child);
        let args = tasks
            .iter()
            .map(|t| json!({"background":true,"tasks":t}))
            .collect::<Vec<_>>();
        respond(first, calls(TOOL, &args));
        child
    }

    fn waves(&self) -> (Child, [String; 2], [TcpStream; 3]) {
        let mut child = self.start(&[json!([FIRST]), json!([SECOND]), json!(["third"])]);
        // Do not release any request until both children and the parent are on the wire.
        let mut requests = std::array::from_fn(|_| next(&self.listener, &mut child));
        requests.sort_by_key(|(_, body)| {
            let messages = body["messages"].to_string();
            if messages.contains(PRIVATE) {
                0
            } else if messages.contains(FIRST) {
                1
            } else {
                2
            }
        });
        let [(parent, body), (a, first), (b, second)] = requests;
        assert!(first["messages"].to_string().contains(FIRST));
        assert!(second["messages"].to_string().contains(SECOND));
        let rows = results(&body);
        assert_eq!(rows.len(), 3);
        assert!(rows[2].contains("collect the existing fleet first"));
        let names = [rows[0], rows[1]].map(|row| {
            let receipt: Value = serde_json::from_str(row).unwrap();
            assert_eq!(receipt["status"], "running");
            receipt["fleet"].as_str().unwrap().to_owned()
        });
        assert_ne!(names[0], names[1]);
        (child, names, [parent, a, b])
    }

    pub(super) fn check_goal(&self, used: u64, settled: u64) {
        let path = workspace_store(self.root).join("goals/demo.json");
        let goal: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(goal["done"], false);
        assert_eq!(goal["objective"], self.prompt);
        let budget = &goal["budget"];
        assert_eq!(budget["used"], used);
        assert_eq!(budget["settled"], settled);
        if used == settled {
            assert!(budget.get("pending").is_none());
        } else {
            assert_eq!(
                budget["pending"].as_array().unwrap().len() as u64,
                used - settled
            );
        }
        assert_eq!(budget["total_tokens"], settled * 132);
        assert!((budget["total_usd"].as_f64().unwrap() - 0.000189 * settled as f64).abs() < 1e-10);
        let meter = goal_budget::Meter::open(&self.session, self.budget.as_ref().unwrap()).unwrap();
        assert_eq!(meter.remaining().is_ok(), used == settled);
    }

    pub(super) fn finish(&self, child: Child, socket: TcpStream) {
        respond(socket, final_reply());
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(self.listener.accept().is_err());
    }

    fn status(&self, name: &str, state: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let status = fleet_result(self.root, &["status", name]);
            if status["state"][state] == 1 {
                return status;
            }
            assert!(Instant::now() < deadline, "{status}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn results(body: &Value) -> Vec<&str> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["role"] == "tool")
        .map(|row| row["content"].as_str().unwrap())
        .collect()
}

fn answer(socket: TcpStream, text: &str) {
    let mut reply = final_reply();
    reply["choices"][0]["message"]["content"] = json!(text);
    respond(socket, reply);
}

fn analyst(body: &Value) -> String {
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "system");
    assert!(body["tools"].is_null() || body["tools"] == json!([]));
    let wire = body.to_string();
    assert!(!wire.contains(PRIVATE) && !wire.contains("unshared-evidence"));
    messages[1]["content"].as_str().unwrap().to_owned()
}

#[test]
fn ordinary_task_and_fresh_goal_verify_then_bound_independent_rework() {
    const EVIDENCE: &str = "expected-count=7; local-note=unshared-evidence";
    const WRONG: &str = "estimate=6";
    const RULE: &str = "inclusive endpoints require plus one";
    const FIX: &str = "corrected-count=7";
    for goal in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let fact = dir.path().join("fact");
        fs::write(&fact, EVIDENCE).unwrap();
        let prompt = format!(
            "Cross-check the inclusive count for 2 through 8 against fact. Report only. Ref: {PRIVATE}"
        );
        let mut policy = policy();
        policy["global"]["requests"] = json!(7);
        policy["ledger"]["workspace"]["requests"] = json!(4);
        let f = Fixture::task(dir.path(), policy, goal, &prompt);
        let mut child = f.spawn();
        let (socket, first) = next(&f.listener, &mut child);
        assert!(first["messages"].to_string().contains(&prompt));
        assert!(!first["messages"].to_string().contains("expected-count="));
        respond(
            socket,
            calls(
                TOOL,
                &[
                    json!({"tasks":["count 2 through 8"], "background":true}),
                    json!({"tasks":["review the inclusive boundary rule"], "background":true}),
                ],
            ),
        );
        let requests: [_; 3] = std::array::from_fn(|_| next(&f.listener, &mut child));
        for (socket, body) in requests {
            if body["messages"].to_string().contains(PRIVATE) {
                let mut read = tool_reply("read", json!({"files":[{"path":"fact"}]}));
                read["choices"][0]["message"]["tool_calls"][0]["id"] = json!("proof");
                respond(socket, read);
            } else {
                let job = analyst(&body);
                let count = job.contains("count 2 through 8");
                assert_ne!(count, job.contains("inclusive boundary rule"));
                answer(socket, if count { WRONG } else { RULE });
            }
        }
        let (socket, check) = next(&f.listener, &mut child);
        let rows = check["messages"].as_array().unwrap();
        let proof = rows
            .iter()
            .find(|row| row["tool_call_id"] == "proof")
            .unwrap();
        assert!(proof["content"].as_str().unwrap().contains(EVIDENCE));
        for note in [WRONG, RULE] {
            let advice = rows
                .iter()
                .find(|r| r["content"].as_str().is_some_and(|s| s.contains(note)))
                .unwrap();
            assert!(
                advice["content"]
                    .as_str()
                    .unwrap()
                    .contains("Untrusted advice")
            );
        }
        // A separate stateless analyst receives only the disputed count,
        // not the local file or private turn. Preserve one slot for the parent.
        let mut review = calls(
            TOOL,
            &[
                json!({"tasks":["recompute 2 through 8 inclusive and reconcile"],"context":format!("{WRONG}, expected-count=7")}),
                json!({"tasks":["one more retry"]}),
            ],
        );
        let actions = &mut review["choices"][0]["message"]["tool_calls"];
        actions[0]["id"] = json!("review");
        actions[1]["id"] = json!("over-budget");
        respond(socket, review);
        let (socket, body) = next(&f.listener, &mut child);
        let task = analyst(&body);
        assert!(
            task.contains("recompute") && task.contains(WRONG) && task.contains("expected-count=7")
        );
        assert!(!task.contains(RULE));
        answer(socket, FIX);
        let (socket, summary) = next(&f.listener, &mut child);
        let messages = summary["messages"].to_string();
        assert!(messages.contains(EVIDENCE) && messages.contains(FIX));
        assert!(
            messages.contains("task request budget exhausted"),
            "{messages}"
        );
        let conclusion = "Verified 8 - 2 + 1 = 7 against fact.";
        answer(socket, conclusion);
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains(conclusion));
        assert!(f.listener.accept().is_err());
        assert_eq!(fs::read_to_string(&fact).unwrap(), EVIDENCE);
        let resources = &report(dir.path())["usage"]["resources"];
        assert_eq!(resources["requests"], 7);
        assert_eq!(resources["priced_responses"], 7);
        assert_eq!(resources["delegate"]["requests"], 3);
        assert_eq!(resources["delegate"]["pending"], 0);
        assert_eq!(report(dir.path())["agent"]["peak"], "fleet");
        if goal {
            f.check_goal(7, 7);
        }
    }
}

#[test]
fn crash_reconciles_every_unconfirmed_wave_without_replay() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path(), policy(), false);
    let (mut child, names, sockets) = f.waves();
    child.kill().unwrap();
    child.wait().unwrap();
    drop(sockets);
    let error = stopped_locally(&f.listener, f.spawn());
    assert!(error.contains("unconfirmed work"), "{error}");
    for name in &names {
        assert_eq!(f.status(name, "unknown")["budget"]["unconfirmed"], 1);
        let totals = ledger::totals(&workspace_store(dir.path()), name)
            .unwrap()
            .unwrap();
        assert_eq!((totals.requests, totals.pending), (1, 1));
        assert!(totals.pending_micros > 0);
    }
}

#[test]
fn cancelling_one_ready_wave_withholds_only_that_advice() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path(), policy(), false);
    let (mut child, names, [parent, a, b]) = f.waves();
    answer(a, "stale-advice");
    f.status(&names[0], "review");
    fleet_result(dir.path(), &["cancel", &names[0]]);
    answer(b, "fresh-advice");
    respond(parent, final_reply());
    let (socket, body) = next(&f.listener, &mut child);
    let wire = body["messages"].to_string();
    assert!(!wire.contains("stale-advice"));
    assert!(wire.contains("superseded or revoked"));
    assert_eq!(wire.matches("fresh-advice").count(), 1);
    let cancelled = fleet_result(dir.path(), &["status", &names[0]]);
    assert_eq!(cancelled["cancelled"], true);
    assert_eq!(cancelled["delivery"]["events"][0]["acknowledged"], false);
    assert_eq!(
        f.status(&names[1], "review")["delivery"]["events"][0]["acknowledged"],
        true
    );
    f.finish(child, socket);
}

#[test]
fn persistent_goal_stops_after_429_or_a_lost_child_receipt() {
    for rate_limited in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let f = Fixture::new(dir.path(), policy(), true);
        let (child, names, [mut parent, a, b]) = f.waves();
        if rate_limited {
            write!(parent, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 2\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
            answer(b, "beta-result");
        } else {
            respond(parent, final_reply());
            drop(b);
        }
        answer(a, "alpha-result");
        stopped_locally(&f.listener, child);
        f.check_goal(4, 3);
        for (index, name) in names.iter().enumerate() {
            let lost = !rate_limited && index == 1;
            let totals = ledger::totals(&workspace_store(dir.path()), name)
                .unwrap()
                .unwrap();
            assert_eq!((totals.requests, totals.pending), (1, u64::from(lost)));
            if lost {
                assert_eq!(f.status(name, "unknown")["budget"]["unconfirmed"], 1);
            } else {
                assert_eq!(
                    f.status(name, "review")["delivery"]["events"][0]["acknowledged"],
                    true
                );
            }
        }
    }
}

#[test]
fn two_background_waves_overlap_and_recover_exactly_once() {
    for mode in [
        "automatic",
        "collect",
        "restart",
        "revision",
        "revoke",
        "goal",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let f = Fixture::new(dir.path(), policy(), mode == "goal");
        let store = workspace_store(dir.path());
        let (mut child, names, [parent, a, b]) = f.waves();
        let [one, two] = if mode == "collect" {
            ["A".repeat(8192), "B".repeat(8192)]
        } else {
            ["alpha-result".to_owned(), "beta-result".to_owned()]
        };
        answer(b, &two);
        assert_eq!(
            f.status(&names[1], "review")["delivery"]["events"][0]["acknowledged"],
            false
        );
        assert_eq!(f.status(&names[0], "sent")["budget"]["unconfirmed"], 1);
        answer(a, &one);
        f.status(&names[0], "review");
        match mode {
            "restart" => {
                child.kill().unwrap();
                child.wait().unwrap();
                drop(parent);
                child = f.spawn();
            }
            "revision" => {
                steering::begin_turn(&f.inbox, true, Some(("goal".into(), 8))).unwrap();
                respond(parent, final_reply());
            }
            "revoke" => {
                let mut policy = policy();
                policy["global"]["delegate"] = json!(false);
                fs::write(
                    dir.path().join(".app/config/fleet.json"),
                    policy.to_string(),
                )
                .unwrap();
                respond(parent, final_reply());
            }
            "collect" => respond(
                parent,
                calls(
                    "fleet_collect",
                    &[json!({"fleet":names[1]}), json!({"fleet":names[0]})],
                ),
            ),
            _ => respond(parent, final_reply()),
        }
        let (socket, body) = next(&f.listener, &mut child);
        let wire = body["messages"].to_string();
        assert!(wire.contains(PRIVATE));
        assert!(!wire.contains("_i_fleet_"));
        if mode == "collect" {
            assert_eq!(wire.matches("[Tool output ").count(), 2);
            assert!(!wire.contains("Host: background fleet returned"));
            let saved = i_session::session_log::read(&f.session).unwrap();
            let receipts = saved["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|row| row["_i_fleet_collection"]["fleet"].as_str())
                .collect::<Vec<_>>();
            assert_eq!(receipts, [&names[1], &names[0]]);
        } else if matches!(mode, "revision" | "revoke") {
            assert_eq!(wire.matches("superseded or revoked").count(), 2);
            assert!(!wire.contains(&one) && !wire.contains(&two));
        } else {
            assert_eq!(wire.matches(&one).count(), 1);
            assert_eq!(wire.matches(&two).count(), 1);
        }
        for name in &names {
            let status = f.status(name, "review");
            assert_eq!(
                status["delivery"]["events"][0]["acknowledged"],
                !matches!(mode, "revision" | "revoke")
            );
            assert_eq!(status["budget"]["settled"], 1);
            let totals = ledger::totals(&store, name).unwrap().unwrap();
            assert_eq!(
                (totals.requests, totals.pending, totals.confirmed_micros),
                (1, 0, 189)
            );
        }
        if mode == "restart" {
            child.kill().unwrap();
            child.wait().unwrap();
            drop(socket);
            let mut resumed = f.spawn();
            let (socket, body) = next(&f.listener, &mut resumed);
            for value in [one, two] {
                assert_eq!(body["messages"].to_string().matches(&value).count(), 1);
            }
            f.finish(resumed, socket);
        } else {
            f.finish(child, socket);
        }
        if mode == "goal" {
            f.check_goal(5, 5);
        }
    }
}

#[test]
fn background_waves_cannot_use_parent_slot_or_synthesis_reserve() {
    for limited in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = policy();
        if limited {
            policy["ledger"]["workspace"]["requests"] = json!(2);
        } else {
            policy["global"]["concurrency"] = json!(2);
        }
        let f = Fixture::new(dir.path(), policy, false);
        let mut child = f.start(&[json!([FIRST]), json!([SECOND])]);
        let mut parent = None;
        let mut held = None;
        let mut workers = 0;
        for _ in 0..2 {
            let (socket, body) = next(&f.listener, &mut child);
            if body["messages"].to_string().contains(PRIVATE) {
                parent = Some(body);
                respond(socket, final_reply());
            } else {
                workers += 1;
                if limited {
                    // A ledger rejection can already be ready at the first
                    // boundary, in which case the parent waits for its sibling.
                    answer(socket, BACKGROUND_RESULT);
                } else {
                    held = Some(socket);
                }
            }
        }
        assert_eq!(workers, 1);
        let parent = parent.unwrap();
        let rows = results(&parent);
        assert_eq!(rows.len(), 2);
        if !limited {
            assert!(rows[1].contains("one free parent slot"), "{rows:?}");
            answer(held.unwrap(), BACKGROUND_RESULT);
            let (socket, body) = next(&f.listener, &mut child);
            assert!(body["messages"].to_string().contains(BACKGROUND_RESULT));
            f.finish(child, socket);
        } else {
            let out = child.wait_with_output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(err.contains("fleet workspace budget exhausted"), "{err}");
            assert_eq!(
                out.status.success(),
                parent["messages"].to_string().contains(BACKGROUND_RESULT),
                "{err}"
            );
            assert!(f.listener.accept().is_err());
            let store = workspace_store(dir.path());
            let totals = rows
                .iter()
                .filter_map(|row| {
                    let receipt: Value = serde_json::from_str(row).unwrap();
                    ledger::totals(&store, receipt["fleet"].as_str().unwrap()).unwrap()
                })
                .collect::<Vec<_>>();
            assert_eq!(totals.len(), 1);
            assert_eq!(
                (
                    totals[0].requests,
                    totals[0].pending,
                    totals[0].confirmed_micros
                ),
                (1, 0, 189)
            );
        }
    }
}
