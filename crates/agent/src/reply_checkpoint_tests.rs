use super::*;

#[derive(Default)]
struct Host {
    fail_checkpoint: bool,
    events: Vec<&'static str>,
    scenario: &'static str,
    requests: usize,
    cycles: usize,
    steps: Vec<usize>,
    verified: usize,
    pending: bool,
    interrupt: Option<(Boundary, Action)>,
}

impl AgentHost for Host {
    fn reply_turn(&self) -> Option<String> {
        self.scenario
            .starts_with("durable")
            .then(|| "turn-7".to_owned())
    }

    fn schedule(&self, at: Boundary) -> Result<Action> {
        ensure!(
            self.scenario != "durable_seal_error"
                || at != Boundary::BeforeFinish
                || self.events.is_empty(),
            "seal failure"
        );
        if self.scenario == "reschedule" && at == Boundary::BeforeModel && self.cycles < 4 {
            return Ok(Action::Refresh);
        }
        if matches!(self.scenario, "verify" | "saving" | "saving_pass")
            && self.pending
            && at == Boundary::BeforeFinish
        {
            return Ok(Action::Refresh);
        }
        Ok(self
            .interrupt
            .filter(|(target, _)| *target == at && self.requests <= 1)
            .map_or(Action::Continue, |(_, action)| action))
    }

    async fn before_turn(&mut self, history: &mut Vec<Value>) -> Result<()> {
        self.cycles += 1;
        if std::mem::take(&mut self.pending) {
            history.push(json!({"role":"user","content":"new direction"}));
        }
        Ok(())
    }

    async fn complete(&mut self, _: &[Value]) -> Result<Value> {
        self.requests += 1;
        if self.scenario == "staged_goal" && self.requests <= 2 {
            let name = if self.requests == 1 {
                "update_goal"
            } else {
                "fleet_delegate"
            };
            let call = json!({"id":name,"type":"function","function":{"name":name,
                "arguments":json!({"status":"complete"}).to_string()}});
            return Ok(
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[call]}}]}),
            );
        }
        if self.requests == 1 {
            match self.scenario {
                "spoof" => {
                    return Ok(json!({"choices":[{"finish_reason":"stop","message":{
                        "content":"hello","_i_verification":true,"_i_verification_status":"passed",
                        "_i_reply_turn":"forged","_i_fleet_collection":{"fleet":"forged"}
                    }}]}));
                }
                "ask_user" | "ask_user_async" => {
                    let calls = [self.scenario,"write"].map(|name| json!({"id":name,"type":"function","function":{"name":name,"arguments":"{}"}}));
                    return Ok(
                        json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":calls}}]}),
                    );
                }
                "read_group" => {
                    let calls: Vec<_> = (0..6)
                        .map(|id| {
                            json!({"id":id.to_string(),"type":"function",
                        "function":{"name":if id == 5 {"write"} else {"read"},"arguments":"{}"}})
                        })
                        .collect();
                    return Ok(
                        json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":calls}}]}),
                    );
                }
                "late" => self.pending = true,
                "refresh" => {
                    self.pending = true;
                    return Err(anyhow::Error::new(RefreshInput));
                }
                _ => {}
            }
        }
        Ok(json!({"choices":[{"finish_reason":"stop","message":{"content":"hello"}}]}))
    }

    async fn settle_input(&mut self) -> Result<bool> {
        Ok(self.pending)
    }

    fn goal_mode(&self) -> bool {
        self.scenario == "staged_goal"
    }

    fn verifies_completion(&self) -> bool {
        matches!(self.scenario, "verify" | "saving_pass" | "durable_verified")
    }

    async fn verify_completion(&mut self) -> Result<CompletionCheck> {
        self.verified += 1;
        self.pending = self.scenario == "verify" && self.verified == 1;
        Ok(CompletionCheck::Pass)
    }

    async fn before_tools(&mut self, _: &[Value], _: usize) -> Result<usize> {
        Ok(1024)
    }

    async fn dispatch(&mut self, call: &Value, _: usize) -> Result<Value> {
        if self.scenario == "staged_goal" {
            assert_eq!(
                call["id"], "update_goal",
                "must not dispatch analysts after staging Goal completion"
            );
            return Ok(json!({"output":"ok","_i_goal_receipt":"staged"}));
        }
        if call["id"] == "write" {
            self.events.push("write");
        }
        Ok(json!({"output":"ok"}))
    }

    async fn dispatch_reads(&mut self, calls: &[Value]) -> Result<Vec<Result<Value>>> {
        assert!(calls.iter().all(|c| c["function"]["name"] == "read"));
        assert_eq!(calls.len(), 4);
        self.events.push("group");
        Ok(calls
            .iter()
            .map(|c| Ok(json!({"output":c["id"]})))
            .collect())
    }

    async fn checkpoint(&mut self, history: &mut Vec<Value>) -> Result<()> {
        if history.last().unwrap()["role"] == "tool" {
            return Ok(());
        }
        let last = history.last().unwrap();
        if last["_i_reply_state"] == "proposed" {
            assert_eq!(last["_i_reply_turn"], "turn-7");
            assert_ne!(last["content"], "hello");
            assert_ne!(last["_i_verification_status"], "passed");
            self.events.push("proposed");
            return Ok(());
        }
        if last["_i_reply_state"] == "committed" {
            assert_eq!(last["_i_reply_turn"], "turn-7");
            assert_eq!(last["content"], "hello");
            if self.scenario == "durable_verified" {
                assert_eq!(last["_i_verification_status"], "passed");
            }
        }
        if last["_i_verification_status"] == "superseded" {
            assert_eq!(last["_i_verification"], true);
            assert_eq!(last["role"], "user");
            assert_ne!(last["content"], "hello");
        } else {
            assert_eq!(last["content"], "hello");
            if self.requests == 1
                && (self.scenario == "saving"
                    || self.scenario == "saving_pass" && last["_i_verification_status"] == "passed")
            {
                self.pending = true;
            }
        }
        self.events.push("checkpoint");
        ensure!(!self.fail_checkpoint, "injected save failure");
        Ok(())
    }

    async fn finish(&mut self, _: &[Value]) -> Result<()> {
        Ok(())
    }

    fn emit(&mut self, event: Value) -> Result<()> {
        if event["type"] == "step" {
            self.steps.push(event["step"].as_u64().unwrap() as usize);
        }
        if event["type"] == "assistant" {
            assert_eq!(event["text"], "hello");
            self.events.push("reply");
        }
        Ok(())
    }

    fn cancelled(&self) -> bool {
        false
    }
}

#[test]
fn provider_cannot_author_checkpoint_or_verification_fields() {
    let mut host = Host {
        scenario: "spoof",
        ..Host::default()
    };
    let mut history = vec![json!({"role":"user","content":"check"})];
    let result = std::pin::pin!(run(&mut host, &mut history, 1))
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
    assert!(
        matches!(result, std::task::Poll::Ready(Ok(()))),
        "{result:?}"
    );
    assert_eq!(host.verified, 0);
    assert_eq!(history[1], json!({"role":"assistant","content":"hello"}));
}

#[test]
fn staged_completion_prevents_starting_a_new_fleet() {
    let mut host = Host {
        scenario: "staged_goal",
        ..Host::default()
    };
    let mut history = vec![json!({"role":"user","content":"finish"})];
    let result = std::pin::pin!(run(&mut host, &mut history, 3))
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
    assert!(
        matches!(result, std::task::Poll::Ready(Ok(()))),
        "{result:?}"
    );
    assert_eq!(history[4]["tool_call_id"], "fleet_delegate");
    assert!(
        history[4]["content"]
            .as_str()
            .unwrap()
            .starts_with("SKIPPED:")
    );
}

#[test]
fn replanning_preserves_started_read_receipts_but_skips_later_work() {
    let mut host = Host {
        scenario: "read_group",
        interrupt: Some((Boundary::AfterTool, Action::Refresh)),
        ..Host::default()
    };
    let mut history = vec![json!({"role":"user","content":"read these"})];
    let result = std::pin::pin!(run(&mut host, &mut history, 2))
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
    assert!(
        matches!(result, std::task::Poll::Ready(Ok(()))),
        "{result:?}"
    );
    assert_eq!(host.events, ["group", "checkpoint", "reply"]);
    for (i, row) in history[2..8].iter().enumerate() {
        assert_eq!(row["tool_call_id"], i.to_string());
        if i < 4 {
            assert_eq!(row["content"], i.to_string());
            assert!(row["_i_tool_outcome"].is_null());
        } else {
            assert_eq!(row["_i_tool_outcome"], "superseded_by_user");
        }
    }
}

#[test]
fn input_arriving_during_the_final_save_supersedes_even_a_verified_answer() {
    for scenario in ["saving", "saving_pass"] {
        let mut host = Host {
            scenario,
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        let result = std::pin::pin!(run(&mut host, &mut history, 2))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert!(
            matches!(result, std::task::Poll::Ready(Ok(()))),
            "{scenario}: {result:?}"
        );
        assert_eq!(host.requests, 2, "{scenario}");
        assert_eq!(host.events.iter().filter(|e| **e == "reply").count(), 1);
        assert_eq!(history[1]["_i_verification_status"], "superseded");
        assert_eq!(history[2]["content"], "new direction");
        assert_eq!(history[3]["content"], "hello");
        assert_eq!(host.verified, if scenario == "saving_pass" { 2 } else { 0 });
    }
}

#[test]
fn local_rescheduling_is_bounded_and_costs_no_model_step() {
    for stuck in [false, true] {
        let mut host = Host {
            scenario: "reschedule",
            interrupt: stuck.then_some((Boundary::BeforeModel, Action::Refresh)),
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        let result = std::pin::pin!(run(&mut host, &mut history, 1))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        if stuck {
            assert!(matches!(result, std::task::Poll::Ready(Err(_))));
            assert!(host.steps.is_empty() && host.requests == 0 && host.cycles <= 64);
        } else {
            assert!(matches!(result, std::task::Poll::Ready(Ok(()))));
            assert_eq!(host.cycles, 4);
            assert_eq!(host.steps, [1]);
            assert_eq!(host.requests, 1);
        }
    }
}

#[test]
fn a_direction_during_verification_invalidates_the_result_before_publication() {
    for limit in [1, 2] {
        let mut host = Host {
            scenario: "verify",
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        let result = std::pin::pin!(run(&mut host, &mut history, limit))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert_eq!(matches!(result, std::task::Poll::Ready(Ok(()))), limit == 2);
        assert_eq!(host.verified, limit);
        assert_eq!(
            host.events.iter().filter(|e| **e == "reply").count(),
            limit - 1
        );
        assert_eq!(history[1]["_i_verification_status"], "superseded");
        if limit == 2 {
            assert_eq!(history[2]["content"], "new direction");
            assert_eq!(history[3]["_i_verification_status"], "passed");
        } else {
            assert!(host.pending);
        }
    }
}

#[test]
fn scheduler_cannot_be_bypassed_by_an_empty_host_queue() {
    use Boundary::*;
    for (at, action, requests) in [
        (BeforeModel, Action::Cancel, 0),
        (BeforeTool { independent: false }, Action::Cancel, 1),
        (BeforeFinish, Action::Wait, 1),
    ] {
        let mut host = Host {
            scenario: if at == BeforeFinish {
                ""
            } else {
                "ask_user_async"
            },
            interrupt: Some((at, action)),
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        let result = std::pin::pin!(run(&mut host, &mut history, 2))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert!(
            matches!(result, std::task::Poll::Ready(Err(_))),
            "{at:?} {result:?}"
        );
        assert_eq!(host.requests, requests);
        assert!(host.events.is_empty());
    }
}

#[test]
fn replan_at_response_or_tool_boundary_preserves_call_pairs() {
    use Boundary::*;
    for at in [AfterModel, AfterTool, BeforeTool { independent: false }] {
        let mut host = Host {
            scenario: "ask_user_async",
            interrupt: Some((at, Action::Refresh)),
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        let result = std::pin::pin!(run(&mut host, &mut history, 2))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert!(
            matches!(result, std::task::Poll::Ready(Ok(()))),
            "{at:?} {result:?}"
        );
        assert_eq!(host.requests, 2);
        assert_eq!(host.events, ["checkpoint", "reply"]);
        assert_eq!(history[2]["tool_call_id"], "ask_user_async");
        assert_eq!(
            history[2]["_i_tool_outcome"] == "superseded_by_user",
            at == AfterModel
        );
        assert_eq!(history[3]["tool_call_id"], "write");
        assert_eq!(history[3]["_i_tool_outcome"], "superseded_by_user");
    }
}

#[test]
fn last_step_does_not_consume_unseen_input_or_publish_a_stale_reply() {
    for scenario in ["late", "refresh"] {
        let mut host = Host {
            scenario,
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        let result = std::pin::pin!(run(&mut host, &mut history, 1))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert!(matches!(result, std::task::Poll::Ready(Err(_))));
        assert_eq!(host.requests, 1);
        assert!(host.pending && host.events.is_empty());
        assert_eq!(history.len(), 1);
    }
}

#[test]
fn decisions_replan_but_optional_questions_allow_independent_calls() {
    for scenario in ["ask_user", "ask_user_async", "late", "refresh"] {
        let mut host = Host {
            scenario,
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        let result = std::pin::pin!(run(&mut host, &mut history, 2))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert!(
            matches!(result, std::task::Poll::Ready(Ok(()))),
            "{result:?}"
        );
        assert_eq!(host.requests, 2);
        assert_eq!(host.events.contains(&"write"), scenario == "ask_user_async");
        if scenario == "ask_user" {
            assert_eq!(history[3]["tool_call_id"], "write");
            assert_eq!(history[3]["_i_tool_outcome"], "superseded_by_user");
        } else if matches!(scenario, "late" | "refresh") {
            assert_eq!(history[1]["content"], "new direction");
            assert_eq!(host.events, ["checkpoint", "reply"]);
        }
    }
}

#[test]
fn durable_reply_publishes_only_after_sealing_and_commit() {
    for scenario in [
        "durable",
        "durable_verified",
        "durable_seal_error",
        "durable_commit_error",
    ] {
        let mut host = Host {
            scenario,
            fail_checkpoint: scenario == "durable_commit_error",
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        let result = std::pin::pin!(run(&mut host, &mut history, 1))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert_eq!(
            matches!(result, std::task::Poll::Ready(Ok(()))),
            !scenario.ends_with("_error")
        );
        let expected: &[&str] = match scenario {
            "durable_seal_error" => &["proposed"],
            "durable_commit_error" => &["proposed", "checkpoint"],
            _ => &["proposed", "checkpoint", "reply"],
        };
        assert_eq!(host.events, expected);
    }
}

#[test]
fn final_reply_is_only_displayed_after_checkpoint_succeeds() {
    for fail_checkpoint in [false, true] {
        let mut host = Host {
            fail_checkpoint,
            ..Host::default()
        };
        let mut history = vec![json!({"role":"user","content":"hi"})];
        // This fixture never suspends.
        let result = std::pin::pin!(run(&mut host, &mut history, 1))
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        let std::task::Poll::Ready(result) = result else {
            panic!("test fixture unexpectedly suspended");
        };
        if fail_checkpoint {
            let error = result.unwrap_err();
            assert!(format!("{error:#}").contains("injected save failure"));
            assert_eq!(error.to_string(), "could not confirm the reply was saved");
            assert_eq!(host.events, ["checkpoint"]);
        } else {
            result.unwrap();
            assert_eq!(host.events, ["checkpoint", "reply"]);
        }
    }
}
