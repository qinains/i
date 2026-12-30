use super::{
    Path, Result, Value, approval, console_sessions, ensure, json, question_response, queue::Queue,
    steering,
};
use i_protocol::question::{Kind, kind};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Questions {
    pending: Vec<(Uuid, Value)>,
    announced: usize,
    replies: Vec<String>,
}

#[derive(Debug)]
pub(super) struct ReviewUnavailable;

impl std::fmt::Display for ReviewUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cannot inspect saved questions; input not sent")
    }
}

fn short(id: Uuid) -> String {
    id.simple().to_string()[..8].to_owned()
}

pub(super) fn review(
    session: &Path,
    workspace: &Path,
    queue: &Queue,
    ask_on_reopen: Option<&Path>,
) -> Result<(Option<String>, Questions)> {
    let report = console_sessions::recovery_notice(session, workspace)?;
    let mut questions = Questions::default();
    for spec in report.questions {
        if spec["id"].as_str().is_some_and(|id| !queue.holds_input(id)) {
            questions.publish(spec);
        }
    }
    let mut lines = report.summary.into_iter().collect::<Vec<_>>();
    if questions.count() > 0 {
        if questions.requires_answer()
            && let Some(mode) = ask_on_reopen
            && approval::mode(mode)? != "ask"
        {
            approval::set_mode(mode, "ask")?;
            lines.push(
                "[Recovery · approval set to ask for this session; saved preference unchanged]"
                    .into(),
            );
        }
        lines.push("[Unanswered questions · drafts only; /restore, review, Enter]".into());
        lines.push(questions.list());
    }
    if queue.has_held() {
        lines.push(super::queue::held_notice(None));
    }
    Ok(((!lines.is_empty()).then(|| lines.join("\n")), questions))
}

pub(super) fn recovered_reply(
    line: &str,
    session: &Path,
    workspace: &Path,
    inbox: &Path,
    queue: &mut Queue,
) -> Result<String> {
    use anyhow::Context;
    ensure!(
        !queue.ready() && !steering::has_pending(inbox).context(ReviewUnavailable)?,
        "another task is queued"
    );
    let report =
        console_sessions::reviewable_questions(session, workspace).context(ReviewUnavailable)?;
    queue
        .settle(inbox, session, false)
        .context(ReviewUnavailable)?;
    let mut questions = Questions::default();
    for spec in report.questions {
        if spec["id"].as_str().is_some_and(|id| !queue.holds_input(id)) {
            questions.add(spec, i_session::dialogue::MAX_REVIEW);
        }
    }
    if line == "/questions" {
        let mut message = questions.list();
        if questions.count() > 0 {
            message.push_str("\n[Includes earlier turns · drafts only; /restore to review]");
        }
        if report.partial {
            message.push_str("\n[Partial scan · check /history for older questions]");
        }
        return Ok(message);
    }
    ensure!(
        matches!(line.split_whitespace().next(), Some("/reply" | "/skip")),
        "usage: /questions"
    );
    questions.submit(line, inbox, true)?;
    // No worker is active here. Keep this explicit answer alongside other
    // interrupted drafts; only the user can restore and submit them.
    if let Err(error) = queue.settle(inbox, session, false) {
        return Ok(format!(
            "[Response held locally; cannot refresh: {error:#}. Use /restore, do not resend.]"
        ));
    }
    Ok("[Response held locally · /restore to review, then Enter to send. No task started.]".into())
}

impl Questions {
    pub fn publish(&mut self, spec: Value) {
        self.add(spec, i_session::dialogue::MAX_PENDING);
    }

    fn add(&mut self, spec: Value, limit: usize) {
        let Some(id) = spec["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else {
            return;
        };
        if self.pending.len() < limit
            && !self.pending.iter().any(|(key, _)| *key == id)
            && i_session::dialogue::question_prompt(&spec).is_some()
        {
            self.pending.push((id, spec));
        }
    }

    pub fn count(&self) -> usize {
        self.pending.len()
    }

    pub fn requires_answer(&self) -> bool {
        self.pending
            .iter()
            .any(|(_, spec)| kind(spec) != Kind::Optional)
    }

    pub fn notice(&mut self) -> Option<String> {
        let fresh = &self.pending[self.announced..];
        self.announced = self.pending.len();
        let mut lines = std::mem::take(&mut self.replies);
        if !fresh.is_empty() {
            lines.push(Self::describe(fresh));
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    pub fn contains(&self, id: Uuid) -> bool {
        self.pending.iter().any(|(key, _)| *key == id)
    }

    // A locally answered question has already been removed by submit.
    pub fn included(&mut self, id: Uuid, choice: u64) {
        let Some(index) = self.pending.iter().position(|(key, _)| *key == id) else {
            return;
        };
        let answer = json!({"type":"question_answered","choice":choice});
        let Some(reply) = i_session::dialogue::question_reply(&self.pending[index].1, &answer)
        else {
            return;
        };
        let (_, spec) = self.pending.remove(index);
        if index < self.announced {
            self.announced -= 1;
        } else if let Some(prompt) = i_session::dialogue::question_prompt(&spec) {
            self.replies.push(prompt);
        }
        self.replies.push(reply);
    }

    pub fn open(&self, ui: &mut super::Ui) -> Result<()> {
        if ui.is_interactive()
            && let Some((id, spec)) = self.pending.first()
            && let Some(prompt) = i_session::dialogue::question_prompt(spec)
        {
            ui.open_async_question(*id, &prompt, format!("/skip {}", short(*id)))?;
        } else {
            ui.choice_note(&self.list())?;
        }
        Ok(())
    }

    pub fn list(&self) -> String {
        Self::describe(&self.pending)
    }

    fn describe(pending: &[(Uuid, Value)]) -> String {
        if pending.is_empty() {
            return "[No pending questions]".into();
        }
        let mut lines = Vec::new();
        for (id, spec) in pending {
            if let Some(prompt) = i_session::dialogue::question_prompt(spec) {
                let id = short(*id);
                let hint = match kind(spec) {
                    Kind::Optional => "Optional · ",
                    Kind::Decision => "",
                    Kind::Blocking => "Blocking · ",
                };
                lines.push(format!(
                    "{prompt}\n[{hint}/reply {id} 1 or TEXT · /skip {id}]"
                ));
            }
        }
        lines.join("\n")
    }

    pub fn reply(&mut self, line: &str, inbox: &Path) -> Result<(String, String)> {
        self.submit(line, inbox, false)
    }

    fn submit(&mut self, line: &str, inbox: &Path, recovered: bool) -> Result<(String, String)> {
        let mut words = line.trim().splitn(2, char::is_whitespace);
        let skip = words.next() == Some("/skip");
        let rest = words.next().unwrap_or_default().trim();
        let (key, text) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let mut matches = self
            .pending
            .iter()
            .enumerate()
            .filter(|(_, (id, _))| short(*id) == key);
        let Some((index, _)) = matches.next() else {
            anyhow::bail!("unknown question; use /questions");
        };
        ensure!(
            matches.next().is_none(),
            "ambiguous question ID; send a new instruction"
        );
        let (id, spec) = &self.pending[index];
        let mut event = json!({"question_id":id.simple().to_string()});
        if skip {
            ensure!(text.is_empty(), "usage: /skip ID");
            event["type"] = json!("question_skipped");
        } else {
            let response = question_response(spec, text.trim())
                .ok_or_else(|| anyhow::anyhow!("usage: /reply ID 1 or TEXT"))?;
            event["type"] = json!("question_answered");
            if let Some(choice) = response["choice"].as_u64() {
                event["choice"] = json!(choice + 1);
            }
            if let Some(text) = response["text"].as_str() {
                event["text"] = json!(text);
            }
        }
        let label = i_session::dialogue::question_reply(spec, &event)
            .ok_or_else(|| anyhow::anyhow!("invalid question response"))?;
        // Never promote model-authored questions or option text to a user instruction.
        if recovered {
            steering::hold_answer(inbox, *id, &event)?;
        } else {
            steering::answer(inbox, *id, &event, kind(spec) == Kind::Optional)?;
        }
        if index < self.announced {
            self.announced -= 1;
        }
        Ok((self.pending.remove(index).0.simple().to_string(), label))
    }
}

#[test]
fn recovery_scopes_answers_to_the_interrupted_task_and_persists_only_a_draft() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let workspace = dir.path();
    let session = workspace.join("task.json");
    let inbox = steering::session_path(workspace, &session)?;
    let mode = workspace.join("mode.json");
    approval::set_mode(&mode, "auto")?;
    let id = i_session::dialogue::question_id();
    let key = &id[..8];
    let call = |label: &str| {
        json!({"role":"assistant","tool_calls":[
            {"id":"q","function":{"name":"ask_user_async",
                "arguments":json!({"question":label,"options":["One","Two"]}).to_string()}}
        ]})
    };
    let ack = |id: &str| {
        json!({"role":"tool","tool_call_id":"q",
        "content":json!({"accepted":true,"question_id":id,"status":"pending"}).to_string()})
    };
    let answered = i_session::dialogue::question_id();
    let mut snapshot = json!({"version":1,"workspace":workspace,"messages":[
        {"role":"user","content":"previous task"},
        call("Old?"),ack(&i_session::dialogue::question_id()),
        {"role":"user","content":"new task"},
        call("Answered?"),ack(&answered),
        {"role":"user","content":"answer","_i_local_input":true,"_steering_id":answered},
        call("Current?"),ack(&id),
        {"role":"assistant","tool_calls":[{"id":"other","function":{"name":"read","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"other","content":"private".repeat(160000)}
    ]});
    i_session::state::atomic(&session, &snapshot)?;
    let mut queue = Queue::default();
    let (notice, pending) = review(&session, workspace, &queue, Some(&mode))?;
    let notice = notice.unwrap();
    assert_eq!(pending.count(), 1);
    assert!(notice.contains("Current?") && notice.contains("/restore"));
    assert!(
        !notice.contains("Old?") && !notice.contains("Answered?") && !notice.contains("private")
    );
    assert_eq!(approval::mode(&mode)?, "ask");
    let (again, _) = review(&session, workspace, &queue, Some(&mode))?;
    assert!(!again.unwrap().contains("approval set to ask"));
    let reply = format!("/reply {key} B:offline");
    queue.push("other task".into());
    let blocked = recovered_reply(&reply, &session, workspace, &inbox, &mut queue).unwrap_err();
    assert_eq!(blocked.to_string(), "another task is queued");
    assert_eq!(queue.next().unwrap().text, "other task");
    assert!(!queue.holds_input(&id));
    assert!(steering::timeline(&inbox)?.is_empty());
    recovered_reply(&reply, &session, workspace, &inbox, &mut queue)?;
    assert!(!queue.ready() && queue.holds_input(&id));
    assert!(!steering::has_pending(&inbox)?);
    assert!(recovered_reply(&reply, &session, workspace, &inbox, &mut queue).is_err());
    let mut restarted = Queue::default();
    assert_eq!(restarted.settle(&inbox, &session, false)?, 1);
    assert_eq!(review(&session, workspace, &restarted, None)?.1.count(), 0);
    let held = steering::settle(&inbox, &session, false)?;
    assert_eq!(
        serde_json::from_str::<Value>(held[0]["text"].as_str().unwrap())?,
        json!({"type":"question_answered","question_id":id,"choice":2,"text":"offline"})
    );
    assert_eq!(i_session::session_log::inspect(&session)?, snapshot);
    // /restore transfers the held item to the editor. Its eventual submission
    // is a new user turn, even if the answer was edited before Enter.
    steering::reviewing(&inbox, std::slice::from_ref(&id))?;
    // Crash after /restore but before Enter: the same ID is still recoverable.
    let mut before_enter = Queue::default();
    assert_eq!(before_enter.settle(&inbox, &session, false)?, 1);
    assert!(before_enter.holds_input(&id));
    assert!(!before_enter.ready());
    let edited = held[0]["text"]
        .as_str()
        .unwrap()
        .replace("offline", "edited");
    let (_, admission) = steering::begin_console_task(
        &inbox,
        false,
        None,
        Some((&session, &edited)),
        None,
        std::slice::from_ref(&id),
    )?;
    snapshot["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","_i_local_input":true,"_i_admission_id":admission,"_i_reviewed_inputs":[id],"content":edited}));
    i_session::state::atomic(&session, &snapshot)?;
    let mut again = Queue::default();
    assert_eq!(again.settle(&inbox, &session, false)?, 0);
    assert_eq!(review(&session, workspace, &again, None)?.1.count(), 0);
    assert!(recovered_reply(&reply, &session, workspace, &inbox, &mut again).is_err());
    snapshot["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"assistant","content":"done"}));
    i_session::state::atomic(&session, &snapshot)?;
    assert!(
        review(&session, workspace, &Queue::default(), None)?
            .0
            .is_none()
    );
    Ok(())
}

#[test]
fn partial_review_never_accepts_an_older_answer_outside_the_visible_window() -> Result<()> {
    use i_session::dialogue::MAX_REVIEW;
    let dir = tempfile::tempdir()?;
    let workspace = dir.path();
    let session = workspace.join("task.json");
    let inbox = steering::session_path(workspace, &session)?;
    let mut rows = vec![json!({"role":"user","content":"task"})];
    for id in 0..=MAX_REVIEW {
        let question = json!({"question":format!("Question {id}?")});
        rows.push(
            json!({"role":"assistant","tool_calls":[{"id":id.to_string(),
            "function":{"name":"ask_user_async","arguments":question.to_string()}}]}),
        );
        let ack = json!({"accepted":true,"status":"pending","question_id":format!("{id:08x}000040008000000000000001")});
        rows.push(json!({"role":"tool","tool_call_id":id.to_string(),"content":ack.to_string()}));
    }
    let snapshot = json!({"version":1,"workspace":workspace,"messages":rows});
    i_session::state::atomic(&session, &snapshot)?;
    let mut queue = Queue::default();
    let mut run = |cmd| recovered_reply(cmd, &session, workspace, &inbox, &mut queue);
    let page = run("/questions")?;
    assert!(page.contains("Partial scan"));
    assert_eq!(page.matches("/reply ").count(), MAX_REVIEW);
    assert!(page.contains(&format!("Question {MAX_REVIEW}?")));
    assert!(!page.contains("Question 0?"));
    let err = run("/skip 00000000").unwrap_err();
    assert!(err.to_string().contains("unknown question"));
    assert_eq!(run("/questions")?, page);
    assert!(!queue.busy());
    assert!(steering::timeline(&inbox)?.is_empty());
    assert_eq!(i_session::session_log::read(&session)?, snapshot);
    Ok(())
}

#[test]
fn idle_review_can_answer_one_question_without_losing_another_after_a_new_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let workspace = dir.path();
    let session = workspace.join("task.json");
    let inbox = steering::session_path(workspace, &session)?;
    let mode = workspace.join("mode.json");
    approval::set_mode(&mode, "auto")?;
    let first = i_session::dialogue::question_id();
    let last = i_session::dialogue::question_id();
    let ask = |id, question| {
        json!({"id":id,"function":{"name":"ask_user_async",
        "arguments":json!({"question":question,"kind":"optional"}).to_string()}})
    };
    let ack = |call: &str, id: &str| {
        json!({"role":"tool","tool_call_id":call,
        "content":json!({"accepted":true,"question_id":id,"status":"pending"}).to_string()})
    };
    let mut snapshot = json!({"version":1,"workspace":workspace,"messages":[
        {"role":"user","content":"task"},
        {"role":"assistant","tool_calls":[ask("f","First?"),ask("l","Last?")]},
        ack("f",&first),ack("l",&last),
    ]});
    i_session::state::atomic(&session, &snapshot)?;
    let mut queue = Queue::default();
    let (_, questions) = review(&session, workspace, &queue, Some(&mode))?;
    assert_eq!(questions.count(), 2);
    assert_eq!(approval::mode(&mode)?, "auto");
    snapshot["messages"].as_array_mut().unwrap().extend([
        json!({"role":"user","_i_local_input":true,"_i_reviewed_inputs":[first],
            "content":json!({"type":"question_skipped", "question_id":first}).to_string()}),
        json!({"role":"assistant","content":"done"}),
        json!({"role":"user","content":"next task"}),
        json!({"role":"assistant","content":"done"}),
    ]);
    i_session::state::atomic(&session, &snapshot)?;
    assert_eq!(review(&session, workspace, &queue, None)?.1.count(), 0);
    let run = |line: &str, q: &mut Queue| recovered_reply(line, &session, workspace, &inbox, q);
    std::fs::write(&inbox, b"broken")?;
    let reply = format!("/reply {} edits", &last[..8]);
    let error = run(&reply, &mut queue).unwrap_err();
    let mut ui = crate::console_ui::tests::decoder();
    queue.rejected_live_input(&mut ui, &reply, vec![], error)?;
    assert_eq!(ui.draft_text(), reply);
    assert!(!queue.busy());
    std::fs::remove_file(&inbox)?;
    let list = run("/questions", &mut queue)?;
    assert!(!list.contains("First?") && list.contains("Last?"), "{list}");
    assert!(run(&format!("/skip {}", &first[..8]), &mut queue).is_err());
    for cmd in ["/approve", "/questions extra", "/reply-all"] {
        let error = run(&format!("{cmd} {} yes", &last[..8]), &mut queue).unwrap_err();
        assert!(error.to_string().contains("usage: /questions"));
        assert!(!queue.busy() && steering::timeline(&inbox)?.is_empty());
        assert_eq!(run("/questions", &mut queue)?, list);
    }
    run(&format!("/skip {}", &last[..8]), &mut queue)?;
    assert!(queue.holds_input(&last));
    assert!(!queue.ready() && !steering::has_pending(&inbox)?);
    steering::reviewing(&inbox, std::slice::from_ref(&last))?;
    assert_eq!(steering::discard_reviewed(&inbox)?, 1);
    run(&format!("/reply {} later", &last[..8]), &mut queue)?;
    let rows = steering::timeline(&inbox)?;
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|e| e.consumed && e.question_id.as_deref() == Some(last.as_str()))
    );
    assert_ne!(rows[0].event_id, rows[1].event_id);
    assert!(queue.holds_input(&last));
    assert_eq!(i_session::session_log::inspect(&session)?, snapshot);
    Ok(())
}

#[test]
fn recovery_uses_only_finished_question_ack_and_never_renders_arguments() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session.json");
    let ask = |id: &str| {
        json!({"id":id,"function":{"name":"ask_user_async",
        "arguments":json!({"question":format!("Question {id}?")}).to_string()}})
    };
    let snapshot = json!({"version":1,"workspace":dir.path(),"messages":[
    {"role":"user","content":"private input"}],
    "journal":{"assistant":{"tool_calls":[ask("asked"),ask("skipped"),ask("denied"),
        {"id":"s","function":{"name":"shell","arguments":"private shell"}}]},
        "calls":[
            {"id":"asked","status":"finished","result":{"output":json!({
                "accepted":true,"question_id":i_session::dialogue::question_id(),"status":"pending"
            }).to_string()}},
            {"id":"skipped","status":"finished","result":{"output":"SKIPPED: new input"}},
            {"id":"denied","status":"finished","result":{"output":"ERROR: denied"}},
            {"id":"s","status":"executing"}
        ]}});
    i_session::state::atomic(&session, &snapshot)?;
    let (notice, pending) = review(&session, dir.path(), &Queue::default(), None)?;
    let notice = notice.unwrap();
    assert_eq!(pending.count(), 1);
    assert!(notice.contains("Question asked?"));
    assert!(notice.contains("shell: unknown outcome"));
    assert!(notice.contains("2 result(s) saved, 1 not executed, 1 outcome(s) unknown"));
    assert!(
        !notice.contains("private")
            && !notice.contains("Question skipped?")
            && !notice.contains("Question denied?")
    );
    Ok(())
}

#[test]
fn answers_are_scoped_and_decisions_interrupt_only_after_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.json");
    let mut questions = Questions::default();
    let spec =
        json!({"id":i_session::dialogue::question_id(),"question":"DB?", "options":["one","two"]});
    let key = &spec["id"].as_str().unwrap()[..8];
    questions.publish(spec.clone());
    questions.publish(spec.clone());
    assert_eq!(questions.count(), 1);
    let prompt = questions.notice().unwrap();
    assert!(prompt.contains("? DB?\n  A. one\n  B. two"));
    assert!(prompt.contains(&format!("/reply {key}")));
    assert!(questions.notice().is_none());
    for bad in [
        "/reply old hello".to_string(),
        format!("/reply {key}"),
        format!("/skip {key} no"),
    ] {
        assert!(questions.reply(&bad, &path).is_err());
    }
    let line = format!("/reply {key} B:details");
    assert!(questions.reply(&line, dir.path()).is_err());
    let (saved, label) = questions.reply(&line, &path).unwrap();
    assert_eq!(saved, spec["id"]);
    assert_eq!(label, "↪ Re: DB?\n  two · details");
    assert!(questions.reply(&line, &path).is_err());
    assert!(steering::has_interrupting(&path).unwrap());
    let rows = steering::pending(&path).unwrap();
    let event: Value = serde_json::from_str(rows[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        event,
        json!({"type":"question_answered","question_id":spec["id"],"choice":2,"text":"details"})
    );
    let id = i_session::dialogue::question_id();
    questions.publish(json!({"id":id,"question":"Other?"}));
    let (_, label) = questions
        .reply(&format!("/skip {}", &id[..8]), &path)
        .unwrap();
    assert_eq!(label, "↪ Re: Other?\n  [Skipped]");
    assert!(
        steering::pending(&path).unwrap()[1]["text"]
            .as_str()
            .unwrap()
            .contains("question_skipped")
    );
    assert!(questions.list().contains("No pending"));
}

#[test]
fn only_optional_answers_allow_continuing_the_old_tool_batch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (name, needs_answer) in [("optional", false), ("decision", true), ("blocking", true)] {
        let path = dir.path().join(name);
        let mut questions = Questions::default();
        let id = i_session::dialogue::question_id();
        questions.publish(json!({"id":id,"question":"Next?","kind":name}));
        assert_eq!(questions.requires_answer(), needs_answer);
        assert_eq!(questions.list().contains("Optional"), !needs_answer);
        let command = if needs_answer {
            format!("/skip {}", &id[..8])
        } else {
            format!("/reply {} later", &id[..8])
        };
        questions.reply(&command, &path)?;
        assert!(steering::has_pending(&path)?);
        assert_eq!(steering::has_interrupting(&path)?, needs_answer);
        assert!(!questions.requires_answer());
    }
    Ok(())
}

#[test]
fn ambiguous_short_ids_never_consume_or_cross_answer_pending_questions() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("inbox.json");
    let mut questions = Questions::default();
    let id = |suffix: u128| Uuid::from_u128(0x01234567_0000_4000_8000_000000000000 + suffix);
    let spec = |id: Uuid, title: &str| json!({"id":id.simple().to_string(),"question":title,"options":["allow","deny"]});
    questions.publish(json!({"id":"invalid","question":"invalid?"}));
    questions.publish(json!({"question":"missing?"}));
    questions.included(id(1), 1);
    assert_eq!(questions.list(), "[No pending questions]");
    assert!(questions.notice().is_none());

    questions.publish(spec(id(1), "First?"));
    questions.publish(spec(id(2), "Second?"));
    let other = Uuid::from_u128(0x76543210_0000_4000_8000_000000000003);
    let mut required = spec(other, "Third?");
    required["kind"] = json!("blocking");
    questions.publish(required);
    questions.publish(spec(id(4), "Overflow?"));
    let snapshot = questions.list();
    assert_eq!(questions.count(), i_session::dialogue::MAX_PENDING);
    assert!(questions.requires_answer() && snapshot.contains("Blocking · /reply 76543210"));
    assert!(!snapshot.contains("Overflow?"));
    assert_eq!(questions.notice().as_deref(), Some(snapshot.as_str()));
    for input in ["/skip 01234567", "/reply 01234567 1"] {
        let err = questions.reply(input, &path).unwrap_err();
        assert!(err.to_string().contains("ambiguous question ID"));
        assert_eq!(questions.list(), snapshot);
        assert!(!path.exists() && questions.notice().is_none());
    }
    // An authoritative, full-ID receipt disambiguates only its own question.
    questions.included(id(2), 2);
    assert_eq!(questions.notice().as_deref(), Some("↪ Re: Second?\n  deny"));
    let (answered, _) = questions.reply("/reply 01234567 1", &path)?;
    assert_eq!(answered, id(1).simple().to_string());
    let rows = steering::timeline(&path)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].question_id.as_deref(), Some(answered.as_str()));
    assert!(questions.contains(other) && questions.count() == 1);
    assert!(questions.notice().is_none());
    Ok(())
}

#[test]
fn committed_host_selection_is_shown_once_even_if_it_beats_the_prompt() {
    for visible in [false, true] {
        let mut q = Questions::default();
        let id = Uuid::new_v4();
        q.publish(json!({"id":id.simple().to_string(),"question":"DB?", "options":["one","two"]}));
        if visible {
            assert!(q.notice().unwrap().contains("DB?"));
        }
        q.included(id, 3);
        assert!(q.contains(id));
        q.included(id, 2);
        q.included(id, 2);
        assert!(!q.contains(id));
        let notice = q.notice().unwrap();
        assert_eq!(notice.matches("Re: DB?").count(), 1);
        assert!(notice.ends_with("two"));
        assert_eq!(notice.contains("A. one"), !visible);
        assert!(q.notice().is_none());
    }
}

#[test]
fn notices_only_add_new_questions_and_literal_answers_are_not_choices() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("inbox.json");
    let mut questions = Questions::default();
    for (id, title) in [("11111111", "First?"), ("22222222", "Next?")] {
        questions.publish(json!({"id":format!("{id}000000000000000000000000"),
            "question":title, "options":["one","two"]}));
        let notice = questions.notice().unwrap();
        assert_eq!(notice.matches("? ").count(), 1);
        assert!(notice.contains(title));
    }
    let (_, reply) = questions.reply("/reply 11111111 /answer 2", &path)?;
    assert_eq!(reply, "↪ Re: First?\n  2");
    assert!(questions.notice().is_none());
    assert!(questions.list().contains("Next?"));
    assert!(!questions.list().contains("First?"));
    questions.publish(json!({"id":i_session::dialogue::question_id(),"question":"bad\x1b[0m"}));
    assert!(questions.notice().is_none());
    Ok(())
}
