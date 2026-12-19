use super::{Path, Result, Task, Ui, VecDeque, activity::QueueFeedback, restore_drafts, steering};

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
    pub fn busy(&self) -> bool {
        self.ready() || self.has_held()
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
    pub fn discard_ready(&mut self) {
        self.ready.clear();
    }
    pub fn followup(&mut self, text: &str) {
        self.last_id += 1;
        let mut task = Task::from(text);
        task.followup_id = Some(self.last_id);
        self.push(task);
        self.feedback.followup();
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
                "--edit" if !value.trim().is_empty() => self.ready[index].text = value.to_owned(),
                "--drop" if value.is_empty() => {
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
                            .all(|t| t.followup_id.is_some()),
                        "Cannot reorder across other queued work"
                    );
                    if index != target {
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
        if !active && !self.ready() {
            self.continue_pending();
        }
        Ok(())
    }
    pub fn continue_pending(&mut self) {
        self.ready
            .push_front("Continue with the queued steering instructions.".into());
    }
    pub fn interrupt(&mut self, inbox: &Path) -> Result<()> {
        self.held
            .extend(steering::take_pending(inbox)?.into_iter().map(Task::from));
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
    pub fn restore_unsent(&mut self, ui: &mut Ui, task: Task) -> Result<()> {
        let mut draft = VecDeque::from([task]);
        restore_drafts(ui, &mut draft)?;
        self.held.append(&mut draft);
        Ok(())
    }
}
#[test]
fn queue_management_never_retargets_a_started_turn() {
    let mut q = Queue::default();
    q.followup("first");
    q.followup("second");
    q.followup("third");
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
    q.followup("fourth");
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
    q.followup("second");
    q.interrupt(&inbox).unwrap();
    assert!(!q.ready());
    assert_eq!(q.counts(&inbox).unwrap(), (0, 2));
    q.followup("later");
    q.reject(VecDeque::from(["rejected".into()]));
    assert!(q.next().is_none());
    assert_eq!(
        q.held.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        ["rejected", "later", "first", "second"]
    );
}
