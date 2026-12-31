use super::{Path, Result, Task, Ui, VecDeque, activity::QueueFeedback, restore_drafts, steering};
use steering::followups::{self, Edit};

// A held input can be the original task. Its presence says nothing about
// whether the provider received the request, only what /restore will do.
pub(super) fn held_notice(count: Option<usize>) -> String {
    match (crate::labels::UI.timing.goal.starts_with('目'), count) {
        (true, Some(n)) => format!("[已暂存 {n} 条本地输入；/restore 只恢复到草稿，不会发送]"),
        (true, None) => "[已暂存本地输入；/restore 只恢复到草稿，不会发送]".into(),
        (false, Some(n)) => {
            format!("[{n} unconsumed local input(s) held; /restore only copies to draft]")
        }
        (false, None) => "[Saved local input · /restore only copies to draft]".into(),
    }
}

#[derive(Default)]
pub(super) struct Queue {
    last_id: u64,
    ready: VecDeque<Task>,
    held: VecDeque<Task>,
    pub feedback: QueueFeedback,
}
impl Queue {
    pub fn new(initial: Option<String>) -> Self {
        Self {
            ready: initial.into_iter().map(Task::from).collect(),
            ..Self::default()
        }
    }
    pub fn ready(&self) -> bool {
        !self.ready.is_empty()
    }
    pub fn front(&self) -> Option<&Task> {
        self.ready.front()
    }
    #[cfg(unix)]
    pub fn only_goal(&self, next: &Task) -> bool {
        self.held.is_empty()
            && self.ready.len() == 1
            && self.ready[0].text == next.text
            && self.ready[0].goal_budget == next.goal_budget
            && self.ready[0].submission.is_none()
    }
    pub fn has_held(&self) -> bool {
        !self.held.is_empty()
    }
    pub fn held_notice(&self) -> Option<String> {
        self.has_held().then(|| {
            format!(
                "{} held · not queued · /restore when idle to review",
                self.held.len()
            )
        })
    }
    pub fn holds_input(&self, id: &str) -> bool {
        self.held
            .iter()
            .any(|task| task.review_ids.iter().any(|key| key == id))
    }
    pub fn busy(&self) -> bool {
        self.ready() || self.has_held()
    }
    pub fn can_resume(&self, inbox: &Path) -> Result<bool> {
        if self.ready() {
            return Ok(false);
        }
        let mut drafts = Vec::with_capacity(self.held.len());
        for task in &self.held {
            let Some((path, id)) = &task.held_input else {
                return Ok(false);
            };
            if path != inbox
                || !task.images.is_empty()
                || !task.unstaged_images.is_empty()
                || !task.memory.is_empty()
            {
                return Ok(false);
            }
            drafts.push((id.as_str(), task.text.as_str()));
        }
        steering::can_leave(inbox, drafts)
    }
    pub fn counts(&self, inbox: &Path) -> Result<(usize, usize)> {
        Ok((
            self.ready.len() + steering::pending(inbox)?.len(),
            self.held.len(),
        ))
    }
    pub fn push(&mut self, task: Task) {
        self.ready.push_back(task);
    }
    pub fn next(&mut self) -> Option<Task> {
        self.ready.pop_front()
    }
    pub fn dispatch(&mut self, inbox: &Path) -> Result<Option<Task>> {
        if let Some(task) = self.front()
            && let Some((path, key)) = &task.held_input
        {
            anyhow::ensure!(path == inbox, "queued task belongs to another session");
            followups::dispatch(inbox, key, &task.text)?;
        }
        Ok(self.next())
    }
    pub fn discard_ready(&mut self, inbox: &Path) -> Result<()> {
        followups::close(inbox, true)?;
        self.ready.clear();
        Ok(())
    }
    pub fn followup(&mut self, text: &str, inbox: Option<&Path>) -> Result<()> {
        let mut task = Task::from(text);
        if let Some(inbox) = inbox {
            let id = followups::enqueue(inbox, text)?;
            task.review_ids.push(id.clone());
            task.held_input = Some((inbox.to_owned(), id));
        }
        self.last_id += 1;
        task.followup_id = Some(self.last_id);
        self.push(task);
        self.feedback.followup();
        Ok(())
    }
    fn position(&self, id: &str) -> Result<usize> {
        let id = id.trim_start_matches('#').parse::<u64>()?;
        self.ready
            .iter()
            .position(|t| t.followup_id == Some(id))
            .ok_or_else(|| anyhow::anyhow!("No pending local follow-up #{id}"))
    }
    pub fn manage(&mut self, args: &str) -> Result<String> {
        fn split(s: &str) -> Option<(&str, &str)> {
            s.split_once(char::is_whitespace)
        }
        if !args.is_empty() {
            let Some((action, rest)) = split(args) else {
                anyhow::bail!("Expected --edit ID TEXT, --drop ID or --before ID TARGET");
            };
            let rest = rest.trim_start();
            let (id, value) = split(rest).unwrap_or((rest, ""));
            let index = self.position(id)?;
            match action {
                "--edit" if !value.trim().is_empty() => {
                    if let Some((path, key)) = &self.ready[index].held_input {
                        followups::edit(path, key, Edit::Replace(value))?;
                    }
                    self.ready[index].text = value.to_owned();
                }
                "--drop" if value.is_empty() => {
                    if let Some((path, key)) = &self.ready[index].held_input {
                        followups::edit(path, key, Edit::Drop)?;
                    }
                    self.ready.remove(index);
                    if !self.ready.iter().any(|t| t.followup_id.is_some()) {
                        self.feedback.finished();
                    }
                }
                "--before" => {
                    let target = self.position(value.trim())?;
                    // Never move local work across an internal or remote submission.
                    anyhow::ensure!(
                        self.ready
                            .range(index.min(target)..=index.max(target))
                            .all(|t| t.followup_id.is_some()
                                && t.held_input.is_some()
                                    == self.ready[index].held_input.is_some()),
                        "Cannot reorder across other queued work"
                    );
                    if index != target {
                        if let Some((path, key)) = &self.ready[index].held_input {
                            let (_, other) = self.ready[target].held_input.as_ref().unwrap();
                            followups::edit(path, key, Edit::Before(other))?;
                        }
                        let task = self.ready.remove(index).unwrap();
                        self.ready
                            .insert(target - usize::from(index < target), task);
                    }
                }
                _ => anyhow::bail!("Expected --edit ID TEXT, --drop ID or --before ID TARGET"),
            }
        }
        let mut lines = Vec::new();
        for task in &self.ready {
            if let Some(id) = task.followup_id {
                let preview: String = task
                    .text
                    .chars()
                    .take(120)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                lines.push(format!("#{id}  {preview}"));
            }
        }
        self.feedback.input_summary(&mut lines);
        lines.extend(self.held_notice());
        if lines.is_empty() {
            lines.push(
                "No pending local follow-ups. Steering and Share tickets are separate.".into(),
            );
        }
        lines.push(
            "/queue TEXT · /queue --edit ID TEXT · /queue --drop ID · /queue --before ID TARGET"
                .into(),
        );
        Ok(lines.join("\n"))
    }
    pub fn steer(&mut self, inbox: &Path, text: &str, active: bool) -> Result<()> {
        let (id, _) = steering::enqueue_local(inbox, text)?;
        self.feedback.queued(id);
        if !active && !self.front().is_some_and(|task| task.continue_steering) {
            self.continue_pending();
        }
        Ok(())
    }
    pub fn rejected_live_input(
        &mut self,
        ui: &mut Ui,
        line: &str,
        ids: Vec<String>,
        error: anyhow::Error,
    ) -> Result<()> {
        let reason = if error.is::<steering::TurnFinishing>() {
            "Turn finishing · input not sent".to_owned()
        } else if error.is::<steering::UnconfirmedInput>() {
            format!("{error:#} · inspect /events before resending")
        } else if error.is::<super::questions::ReviewUnavailable>() {
            format!("{error:#}")
        } else {
            ui.note(&format!("[Input not sent: {error}]"))?;
            return Ok(());
        };
        let mut draft = Task::from(line);
        draft.review_ids = ids;
        self.keep_unsent(ui, draft, &reason)
    }

    pub fn keep_unsent(&mut self, ui: &mut Ui, draft: Task, reason: &str) -> Result<()> {
        if ui.draft_text().is_empty()
            && ui.restore_draft(
                &draft.text,
                draft.unstaged_images.clone(),
                &draft.image_markers,
            )?
        {
            ui.bind_review(&draft.review_ids);
            ui.note(&format!("[{reason}; restored to draft for review]"))?;
        } else {
            // A question picker may have restored an unrelated draft.
            self.held.push_back(draft);
            ui.note(&format!("[{reason}; held in memory · /restore when idle]"))?;
        }
        Ok(())
    }
    pub fn continue_pending(&mut self) {
        let mut task = Task::from("Continue with the queued steering instructions.");
        task.continue_steering = true;
        self.ready.push_front(task);
    }
    pub fn settle(&mut self, inbox: &Path, session: &Path, continue_local: bool) -> Result<usize> {
        let saved = if !continue_local && !self.ready.iter().any(|task| task.held_input.is_some()) {
            steering::recover_inputs(inbox, session)?
        } else {
            steering::settle(inbox, session, continue_local)?
        };
        self.held.retain(|task| {
            task.held_input
                .as_ref()
                .is_none_or(|(path, id)| path == inbox && saved.iter().any(|row| row["id"] == *id))
        });
        let mut known = self
            .held
            .iter()
            .filter_map(|task| task.held_input.as_ref().map(|(_, id)| id.clone()))
            .collect::<std::collections::HashSet<_>>();
        let before = self.held.len();
        for item in saved {
            let id = i_protocol::field(&item, "id")?;
            if known.insert(id.to_owned()) {
                let mut task = Task::from(i_protocol::field(&item, "text")?);
                task.held_input = Some((inbox.to_owned(), id.to_owned()));
                task.review_ids = steering::source_ids(&item)?;
                self.held.push_back(task);
            }
        }
        Ok(self.held.len() - before)
    }
    pub fn recover(&mut self, ui: &mut Ui, inbox: &Path, session: &Path) -> Result<()> {
        let count = self.settle(inbox, session, false)?;
        self.feedback = Default::default();
        if count > 0 {
            ui.note(&held_notice(Some(count)))?;
        }
        Ok(())
    }
    // Leave the durable rows in place until Share delivery and turn settlement.
    pub fn release_followups(&mut self) {
        self.ready.retain(|task| task.held_input.is_none());
    }
    pub fn interrupt(&mut self, inbox: &Path, session: &Path) -> Result<()> {
        self.release_followups();
        self.settle(inbox, session, false)?;
        self.feedback = Default::default();
        self.held.append(&mut self.ready);
        Ok(())
    }
    pub fn reject(&mut self, mut rejected: VecDeque<Task>) {
        rejected.append(&mut self.ready);
        rejected.append(&mut self.held);
        self.held = rejected;
    }
    pub fn restore(&mut self, ui: &mut Ui) -> Result<()> {
        restore_drafts(ui, &mut self.held)
    }
    pub fn rejected_draft(&mut self, draft: Task) -> Option<Task> {
        if draft.held_input.is_none() {
            return Some(draft);
        }
        let index = self
            .held
            .iter()
            .position(|task| task.held_input == draft.held_input)?;
        self.held.remove(index)
    }
    pub fn restore_unsent(&mut self, ui: &mut Ui, task: Task) -> Result<()> {
        let mut draft = VecDeque::from([task]);
        restore_drafts(ui, &mut draft)?;
        self.held.append(&mut draft);
        Ok(())
    }
}
#[cfg(test)]
pub(super) fn seal_inbox(path: &Path) -> Result<()> {
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    state["sealed"] = true.into();
    i_session::state::atomic(path, &state)?;
    Ok(())
}

#[test]
fn rejected_attachments_do_not_overwrite_drafts_or_enter_dispatch() -> Result<()> {
    let mut queue = Queue::default();
    let mut ui = crate::console_ui::tests::decoder();
    let png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let draft = || Task {
        unstaged_images: vec![png.clone()],
        image_markers: vec![super::Marker {
            offset: 1,
            number: 1,
        }],
        ..Task::from("AB")
    };
    queue.keep_unsent(&mut ui, draft(), "storage full")?;
    assert_eq!(ui.draft_text(), "A[Image #1]B");
    queue.keep_unsent(&mut ui, draft(), "approval pending")?;
    assert_eq!(ui.draft_text(), "A[Image #1]B");
    assert_eq!(queue.held[0].unstaged_images, [png]);
    assert!(!queue.ready());
    let mut fresh = crate::console_ui::tests::decoder();
    queue.restore(&mut fresh)?;
    assert!(!queue.busy());
    assert_eq!(fresh.draft_text(), "A[Image #1]B");
    Ok(())
}

#[test]
fn failed_writes_return_live_input_for_manual_review_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("blocked").join("inbox.json");
    std::fs::write(inbox.parent().unwrap(), b"not a directory")?;
    let mut queue = Queue::default();
    let mut questions = super::questions::Questions::default();
    let id = i_session::dialogue::question_id();
    questions.publish(serde_json::json!({"id":id,"question":"Choose?","options":["A","B"]}));
    let reply = format!("/reply {} 2", &id[..8]);
    let failed = [
        (
            "  new direction",
            queue.steer(&inbox, "  new direction", true).unwrap_err(),
        ),
        (
            "/queue later",
            queue.followup("later", Some(&inbox)).unwrap_err(),
        ),
        (
            "/supplement note",
            steering::supplement(&inbox, "note").unwrap_err(),
        ),
        (reply.as_str(), questions.reply(&reply, &inbox).unwrap_err()),
    ];
    for (line, error) in failed {
        let mut ui = crate::console_ui::tests::decoder();
        queue.rejected_live_input(&mut ui, line, vec![], error)?;
        assert_eq!(ui.draft_text(), line);
        assert!(!queue.busy());
    }
    let mut ui = crate::console_ui::tests::decoder();
    assert!(ui.restore_draft("do not replace", vec![], &[])?);
    let error = queue.steer(&inbox, "other draft", true).unwrap_err();
    queue.rejected_live_input(&mut ui, "other draft", vec![], error)?;
    assert_eq!(ui.draft_text(), "do not replace");
    assert!(!queue.ready());
    assert!(queue.has_held());
    assert_eq!(questions.count(), 1);
    assert_eq!(std::fs::read(inbox.parent().unwrap())?, b"not a directory");
    Ok(())
}

#[test]
fn late_local_input_remains_editable_without_overwriting_another_draft() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    steering::start_turn(&inbox, false)?;
    seal_inbox(&inbox)?;
    let mut ui = crate::console_ui::tests::decoder();
    let mut queue = Queue::default();
    let error = queue.steer(&inbox, "  correct this", true).unwrap_err();
    queue.rejected_live_input(&mut ui, "  correct this", vec![], error)?;
    assert_eq!(ui.draft_text(), "  correct this");
    let error = steering::supplement(&inbox, "notes").unwrap_err();
    queue.rejected_live_input(&mut ui, "/supplement notes", vec![], error)?;
    assert_eq!(ui.draft_text(), "  correct this");
    assert_eq!(queue.counts(&inbox)?, (0, 1));
    let mut fresh = crate::console_ui::tests::decoder();
    queue.restore(&mut fresh)?;
    assert_eq!(fresh.draft_text(), "/supplement notes");
    assert_eq!(queue.counts(&inbox)?, (0, 0));
    let mut questions = super::questions::Questions::default();
    let id = i_session::dialogue::question_id();
    questions.publish(serde_json::json!({"id":id,"question":"Choose?","options":["A","B"]}));
    let line = format!("/reply {} 2", &id[..8]);
    let error = questions.reply(&line, &inbox).unwrap_err();
    let mut ui = crate::console_ui::tests::decoder();
    queue.rejected_live_input(&mut ui, &line, vec![], error)?;
    assert_eq!(questions.count(), 1);
    assert_eq!(ui.draft_text(), line);
    let invalid = "/reply unknown 2";
    let error = questions.reply(invalid, &inbox).unwrap_err();
    queue.rejected_live_input(&mut ui, invalid, vec![], error)?;
    assert_eq!(ui.draft_text(), line);
    assert!(!queue.busy());
    assert_eq!(steering::timeline(&inbox)?.len(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn upgrade_handoff_requires_a_single_matching_unsubmitted_goal_and_no_drafts() {
    let mut next = Task::from("finish the checks");
    next.goal_budget = Some(uuid::Uuid::new_v4());
    let mut q = Queue::default();
    assert!(!q.only_goal(&next));
    q.push(Task::from("other work"));
    assert!(!q.only_goal(&next));
    q.ready[0].text.clone_from(&next.text);
    assert!(!q.only_goal(&next));
    q.ready[0].goal_budget = Some(uuid::Uuid::new_v4());
    assert!(!q.only_goal(&next));
    q.ready[0].goal_budget = next.goal_budget;
    assert!(q.only_goal(&next));
    q.ready[0].submission = Some(uuid::Uuid::new_v4());
    assert!(!q.only_goal(&next));
    q.ready[0].submission = None;
    q.push(Task::from("follow-up"));
    assert!(!q.only_goal(&next));
    q.held.push_back(q.ready.pop_back().unwrap());
    assert!(!q.only_goal(&next));
    assert_eq!(q.held[0].text, "follow-up");
    assert_eq!(q.next().unwrap().goal_budget, next.goal_budget);
    assert!(!q.ready());
}

#[test]
fn queue_controls_reject_mixed_storage_and_bad_edits_without_mutating_either_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let other = dir.path().join("other.json");
    let mut q = Queue::default();
    assert!(q.manage("")?.starts_with("No pending local follow-ups."));
    q.followup("saved", Some(&inbox))?;
    q.followup("one\ntwo", None)?;
    q.followup("three", None)?;
    let before = q.manage("")?;
    assert!(before.contains("#2  one two"));
    let saved = std::fs::read(&inbox)?;
    for input in [
        "--edit",
        "--edit 1   ",
        "--edit x bad",
        "--before 1",
        "--before 1 #3",
        "--before 2 #1",
        "--drop 1 ignored",
        "--unknown 1",
    ] {
        assert!(q.manage(input).is_err(), "{input}");
        assert_eq!(q.manage("")?, before);
        assert_eq!(std::fs::read(&inbox)?, saved);
    }
    assert!(q.dispatch(&other).is_err());
    assert!(!other.try_exists()?);
    assert_eq!(q.manage("--before 1 #1")?, before);
    assert_eq!(std::fs::read(&inbox)?, saved);
    q.manage("--before 3 2")?;
    assert_eq!(q.dispatch(&inbox)?.unwrap().text, "saved");
    assert_eq!(q.next().unwrap().text, "three");
    assert_eq!(q.next().unwrap().text, "one\ntwo");
    assert!(!q.busy());
    Ok(())
}

#[test]
fn queue_management_never_retargets_a_started_turn() {
    let mut q = Queue::default();
    q.followup("first", None).unwrap();
    q.followup("second", None).unwrap();
    q.followup("third", None).unwrap();
    assert_eq!(q.next().unwrap().text, "first");
    assert!(q.manage("--drop 1").is_err());
    q.manage("--edit 2 new  text").unwrap();
    q.manage("--before 3 2").unwrap();
    assert!(
        q.manage("")
            .unwrap()
            .starts_with("#3  third\n#2  new  text")
    );
    q.push(Task::from("host"));
    q.followup("fourth", None).unwrap();
    assert!(q.manage("--before 4 2").is_err());
    q.manage("--drop #3").unwrap();
    assert_eq!(q.next().unwrap().text, "new  text");
    assert_eq!(q.next().unwrap().text, "host");
}
#[test]
fn interrupted_and_rejected_work_requires_explicit_restore() {
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path().join("inbox.json");
    let mut q = Queue::default();
    q.steer(&inbox, "first", true).unwrap();
    q.followup("second", None).unwrap();
    q.interrupt(&inbox, &dir.path().join("session.json"))
        .unwrap();
    assert!(!q.ready());
    assert_eq!(q.counts(&inbox).unwrap(), (0, 2));
    let report = q.manage("").unwrap();
    assert!(report.contains("2 held") && report.contains("/restore"));
    assert!(!report.contains("first") && !report.contains("second"));
    q.followup("later", None).unwrap();
    q.reject(VecDeque::from(["rejected".into()]));
    assert!(q.next().is_none());
    assert_eq!(
        q.held.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        ["rejected", "later", "first", "second"]
    );
}

#[test]
fn durable_followups_are_fifo_drafts_after_restart_and_never_steer_the_worker() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session.json");
    let inbox = steering::session_path(dir.path(), &session)?;
    let other = steering::session_path(dir.path(), &dir.path().join("other.json"))?;
    steering::start_turn(&inbox, false)?;
    let mut q = Queue::default();
    assert!(q.followup("invalid", Some(dir.path())).is_err());
    assert!(!q.ready());
    for text in ["first", "second", "third", "discard"] {
        q.followup(text, Some(&inbox))?;
    }
    q.manage("--edit 1 revised")?;
    q.manage("--before 3 2")?;
    q.manage("--drop 4")?;
    use i_protocol::harness::HarnessEvent;
    let timeline = steering::timeline(&inbox)?;
    let queued = timeline
        .iter()
        .filter(|e| e.kind == HarnessEvent::UserFollowUp)
        .collect::<Vec<_>>();
    assert_eq!(queued.len(), 4);
    assert!(queued[3].consumed && !queued[0].consumed);
    assert_eq!(
        timeline.last().unwrap().kind,
        HarnessEvent::UserFollowUpDropped
    );
    assert_eq!(
        timeline.last().unwrap().call_id.as_deref(),
        Some(queued[3].event_id.as_str())
    );
    assert_eq!(
        timeline
            .iter()
            .filter(|e| e.kind == HarnessEvent::UserFollowUpEdited)
            .count(),
        2
    );
    assert!(q.dispatch(&other).is_err());
    assert_eq!(q.front().unwrap().text, "revised");
    assert!(!steering::has_pending(&inbox)?);
    let dispatched = q.dispatch(&inbox)?.unwrap();
    assert_eq!(dispatched.text, "revised");
    assert!(q.manage("--drop 1").is_err());
    assert_eq!(q.settle(&inbox, &session, false)?, 1);
    let (_, admission) = steering::begin_console_task(
        &inbox,
        false,
        None,
        Some((&session, &dispatched.text)),
        None,
        &dispatched.review_ids,
    )?;
    i_session::state::atomic(
        &session,
        &serde_json::json!({"workspace":dir.path(),"version":1,"messages":[
            {"role":"user","_i_local_input":true,"_i_admission_id":admission,"content":"revised"}
        ]}),
    )?;
    assert_eq!(q.settle(&inbox, &session, false)?, 0);
    assert!(!q.has_held());
    drop(q);
    let mut restarted = Queue::default();
    assert_eq!(restarted.settle(&inbox, &session, false)?, 2);
    assert!(steering::timeline(&inbox)?.iter().all(|e| e.consumed));
    assert_eq!(
        restarted
            .held
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>(),
        ["third", "second"]
    );
    assert!(!restarted.ready());
    assert!(steering::settle(&other, &session, false)?.is_empty());
    assert!(!steering::has_pending(&inbox)?);
    Ok(())
}

#[test]
fn dispatch_without_checkpoint_interruption_and_exit_have_distinct_outcomes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("task.json");
    let inbox = steering::session_path(dir.path(), &session)?;
    let mut q = Queue::default();
    q.followup("dispatched", Some(&inbox))?;
    q.followup("queued", Some(&inbox))?;
    q.followup("private", None)?;
    assert!(q.manage("--before 3 1").is_err());
    assert_eq!(q.dispatch(&inbox)?.unwrap().text, "dispatched");
    q.interrupt(&inbox, &session)?;
    assert!(!q.ready());
    assert_eq!(q.held.len(), 3);
    let snapshot = steering::settle(&inbox, &session, false)?;
    assert_eq!(snapshot.len(), 2);
    assert_eq!(snapshot[0]["text"], "dispatched");
    assert_eq!(snapshot[1]["text"], "queued");
    q.followup("discard at exit", Some(&inbox))?;
    q.discard_ready(&inbox)?;
    assert!(!q.ready());
    assert_eq!(steering::recover_inputs(&inbox, &session)?, snapshot);
    Ok(())
}

#[test]
fn resume_requires_matching_durable_drafts_and_no_runnable_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session.json");
    let inbox = steering::session_path(dir.path(), &session)?;
    let other = steering::session_path(dir.path(), &dir.path().join("other.json"))?;
    let mut queue = Queue::default();
    assert!(queue.can_resume(&inbox)?);
    queue.followup("review later", Some(&inbox))?;
    assert!(!queue.can_resume(&inbox)?);
    drop(queue);
    let mut queue = Queue::default();
    assert!(!queue.can_resume(&inbox)?);
    queue.settle(&inbox, &session, false)?;
    let saved = std::fs::read(&inbox)?;
    assert!(queue.busy());
    assert!(queue.can_resume(&inbox)?);
    assert!(!queue.can_resume(&other)?);
    queue.held.push_back("only in memory".into());
    assert!(!queue.can_resume(&inbox)?);
    queue.held.pop_back();
    queue.held[0].unstaged_images.push(vec![1]);
    assert!(!queue.can_resume(&inbox)?);
    queue.held[0].unstaged_images.clear();
    queue.held[0].images.push((
        tempfile::NamedTempFile::new_in(dir.path())?,
        "preview".into(),
    ));
    assert!(!queue.can_resume(&inbox)?);
    assert!(queue.held[0].images[0].0.path().is_file());
    queue.held[0].images.clear();
    queue.held[0].memory.push("unsubmitted reference".into());
    assert!(!queue.can_resume(&inbox)?);
    queue.held[0].memory.clear();
    queue.held[0].text.push('!');
    assert!(!queue.can_resume(&inbox)?);
    queue.held[0].text.pop();
    assert_eq!(std::fs::read(&inbox)?, saved);
    std::fs::write(&inbox, b"bad snapshot")?;
    assert!(queue.can_resume(&inbox).is_err());
    assert_eq!(queue.held[0].text, "review later");
    std::fs::write(&inbox, &saved)?;
    assert!(queue.can_resume(&inbox)?);
    queue.settle(&other, &dir.path().join("other.json"), false)?;
    assert!(!queue.busy());
    queue.settle(&inbox, &session, false)?;
    assert_eq!(queue.held.len(), 1);
    assert_eq!(queue.held[0].text, "review later");
    assert!(queue.dispatch(&inbox)?.is_none());
    Ok(())
}

#[test]
fn restart_recovers_only_unowned_followups_and_restore_survives_editor_loss() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session.json");
    let inbox = steering::session_path(dir.path(), &session)?;
    let mut ui = crate::console_ui::tests::decoder();
    let mut owner = Queue::new(Some("initial task".into()));
    owner.followup("review later", Some(&inbox))?;
    owner.recover(&mut ui, &inbox, &session)?;
    assert!(!owner.has_held());
    assert_eq!(owner.dispatch(&inbox)?.unwrap().text, "initial task");
    drop(owner);

    let mut reopened = Queue::default();
    reopened.recover(&mut ui, &inbox, &session)?;
    assert!(reopened.dispatch(&inbox)?.is_none());
    reopened.restore_unsent(&mut ui, "unsent edit".into())?;
    reopened.restore(&mut ui)?;
    assert_eq!(ui.draft_text(), "unsent edit\n\nreview later");
    assert!(!reopened.busy());
    drop((ui, reopened));

    let mut ui = crate::console_ui::tests::decoder();
    let mut restarted = Queue::default();
    restarted.recover(&mut ui, &inbox, &session)?;
    restarted.recover(&mut ui, &inbox, &session)?;
    assert_eq!(restarted.counts(&inbox)?, (0, 1));
    assert!(ui.draft_text().is_empty());
    restarted.restore(&mut ui)?;
    assert_eq!(ui.draft_text(), "review later");
    assert_eq!(steering::discard_reviewed(&inbox)?, 1);
    restarted.recover(&mut ui, &inbox, &session)?;
    assert!(!restarted.busy());
    Ok(())
}

#[test]
fn rejected_admission_reuses_its_own_held_copy_not_an_identical_older_draft() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let session = dir.path().join("session.json");
    let mut q = Queue::default();
    let mut ui = crate::console_ui::tests::decoder();
    let (older, _) = steering::enqueue_local(&inbox, "same")?;
    assert!(!q.can_resume(&inbox)?);
    q.settle(&inbox, &session, false)?;
    assert!(q.can_resume(&inbox)?);
    let (_, admission) =
        steering::begin_console_task(&inbox, false, None, Some((&session, "same")), None, &[])?;
    let admission = admission.unwrap();
    assert!(!q.can_resume(&inbox)?);
    q.recover(&mut ui, &inbox, &session)?;
    let rejected = || {
        let mut task = Task::from("same");
        task.held_input = Some((inbox.clone(), admission.clone()));
        task
    };
    let task = q.rejected_draft(rejected()).unwrap();
    assert_eq!(task.review_ids, std::slice::from_ref(&admission));
    assert!(q.rejected_draft(rejected()).is_none());
    assert!(q.rejected_draft(Task::from("attachments")).is_some());
    restore_drafts(&mut ui, &mut VecDeque::from([task]))?;
    assert_eq!(ui.draft_text(), "same");
    assert!(q.holds_input(&older));
    assert_eq!(steering::discard_reviewed(&inbox)?, 1);
    assert_eq!(steering::settle(&inbox, &session, false)?[0]["id"], older);
    Ok(())
}

#[test]
fn failed_queue_edit_never_mutates_the_runnable_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let mut q = Queue::default();
    q.followup("old", Some(&inbox))?;
    q.followup("later", Some(&inbox))?;
    std::fs::write(&inbox, b"broken")?;
    let error = q.manage("--edit 1 new").unwrap_err();
    let mut ui = crate::console_ui::tests::decoder();
    q.rejected_live_input(&mut ui, "/queue --edit 1 new", vec![], error)?;
    assert_eq!(ui.draft_text(), "/queue --edit 1 new");
    assert!(q.manage("--before 2 1").is_err());
    assert!(q.manage("--drop 1").is_err());
    assert!(q.discard_ready(&inbox).is_err());
    assert!(q.dispatch(&inbox).is_err());
    assert_eq!(q.ready.len(), 2);
    assert_eq!(q.front().unwrap().text, "old");
    Ok(())
}

#[test]
fn failed_turn_retains_unconsumed_input_without_steering_the_next_task() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session.json");
    let inbox = steering::session_path(dir.path(), &session)?;
    let mut q = Queue::default();
    steering::start_turn(&inbox, false)?;
    q.steer(&inbox, "original correction", true)?;
    steering::supplement(&inbox, "supporting notes")?;
    steering::enqueue(&inbox, "old shared input")?;
    q.followup("different job", None)?;
    assert_eq!(q.settle(&inbox, &session, false)?, 2);
    assert_eq!(q.settle(&inbox, &session, false)?, 0);
    assert_eq!(q.counts(&inbox)?, (1, 2));
    let next = q.next().unwrap();
    assert!(!next.continue_steering);
    steering::start_turn(&inbox, next.continue_steering)?;
    assert!(!steering::has_pending(&inbox)?);
    drop(q);
    let mut recovered = Queue::default();
    assert_eq!(recovered.settle(&inbox, &session, false)?, 2);
    assert_eq!(
        recovered
            .held
            .iter()
            .map(|task| task.text.as_str())
            .collect::<Vec<_>>(),
        ["original correction", "supporting notes"]
    );
    assert!(recovered.next().is_none());
    recovered.steer(&inbox, "new task", false)?;
    recovered.steer(&inbox, "additional detail", false)?;
    assert!(recovered.next().unwrap().continue_steering);
    assert!(recovered.next().is_none());
    Ok(())
}

#[test]
fn review_keeps_the_current_turn_before_unstarted_work_across_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for interrupt in [true, false] {
        let session = dir.path().join(format!("case-{interrupt}.json"));
        let inbox = steering::session_path(dir.path(), &session)?;
        let mut q = Queue::default();
        steering::begin_console_task(&inbox, false, None, Some((&session, "current")), None, &[])?;
        q.followup("later", Some(&inbox))?;
        q.steer(&inbox, "correction", true)?;
        steering::enqueue(&inbox, "remote")?;
        let mut ui = crate::console_ui::tests::decoder();
        if interrupt {
            q.interrupt(&inbox, &session)?;
        } else {
            q = Queue::default();
        }
        q.recover(&mut ui, &inbox, &session)?;
        assert_eq!(q.counts(&inbox)?, (0, 3));
        q.restore(&mut ui)?;
        assert_eq!(ui.draft_text(), "current\n\ncorrection\n\nlater");
        let mut reopened = Queue::default();
        reopened.recover(&mut ui, &inbox, &session)?;
        assert_eq!(reopened.counts(&inbox)?, (0, 3));
        assert!(reopened.dispatch(&inbox)?.is_none());
    }
    Ok(())
}
