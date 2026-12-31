use super::super::{
    AtomicBool, Duration, Ordering, Path, Result, TurnTiming, Ui, Write, background, goal,
    lifecycle::Lifecycle, queue::Queue, steering,
};
#[cfg(unix)]
use super::super::{Context, approval, policy::LaunchPolicy, share_requires_ask};
#[cfg(unix)]
use crate::share::{commands::Bridge, local::LocalHost};
use i_protocol::harness::{Event, HarnessEvent};

fn event_filter(arg: &str) -> Option<fn(HarnessEvent) -> bool> {
    use HarnessEvent::*;
    match arg {
        "" => Some(|_| true),
        "tool" | "tools" => Some(|e| {
            matches!(
                e,
                ToolStarted | ToolFinished | ToolFailed | ToolSkipped | ToolCancelled | ToolUnknown
            )
        }),
        "network" => Some(|e| matches!(e, NetworkLost | NetworkRestored)),
        "fleet" => Some(HarnessEvent::is_fleet),
        "question" | "questions" => {
            Some(|e| matches!(e, QuestionCreated | QuestionAnswered | QuestionSkipped))
        }
        "approval" | "approvals" => Some(|e| {
            matches!(
                e,
                ApprovalRequested | ApprovalGranted | ApprovalDenied | ApprovalSuperseded
            )
        }),
        "goal" => Some(|e| matches!(e, GoalAmended | GoalPaused | GoalResumed | GoalCompleted)),
        _ => None,
    }
}

fn event_report(rows: &[Event], include: fn(HarnessEvent) -> bool) -> String {
    use HarnessEvent::*;
    let mut lines = Vec::new();
    let mut last_turn = None;
    let mut resolved = std::collections::HashSet::new();
    for row in rows.iter().rev().filter(|row| include(row.kind)) {
        if last_turn != Some(&row.turn_id) {
            lines.push(format!("Turn · #{}", row.sequence));
            last_turn = Some(&row.turn_id);
        }
        let mut line = format!("#{}  {:?}", row.sequence, row.kind);
        if let Some(name) = fleet_id(row) {
            line.push_str(&format!("  {name}"));
        }
        if let Some(name) = row.tool_name.as_deref().filter(|s| {
            s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        }) {
            line.push_str(&format!("  {name}"));
        }
        if let Some(id) = row.question_id.as_deref()
            && let Some(prefix) = id.get(..8)
            && prefix.bytes().all(|b| b.is_ascii_hexdigit())
        {
            line.push_str(&format!("  ?{prefix}"));
            match row.kind {
                QuestionAnswered | QuestionSkipped => {
                    resolved.insert(id);
                    if row.turn_id.starts_with("idle-") {
                        line.push_str("  draft");
                    }
                }
                QuestionCreated if !resolved.contains(id) => {
                    line.push_str(if row.consumed {
                        "  expired"
                    } else {
                        "  pending"
                    });
                }
                _ => {}
            }
        }
        if let Some(version) = row.goal_revision {
            line.push_str(&format!("  v{version}"));
        }
        if matches!(
            row.kind,
            UserSteering
                | UserFollowUp
                | UserFollowUpEdited
                | UserFollowUpDropped
                | UserSupplement
                | QuestionAnswered
                | QuestionSkipped
        ) && let Some(prefix) = row.event_id.get(..8)
            && prefix.bytes().all(|b| b.is_ascii_hexdigit())
        {
            line.push_str(&format!("  @{prefix}"));
        }
        if row.kind == ToolUnknown {
            line.push_str("  ! /recover");
        } else if !row.consumed {
            line.push_str("  …");
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return "No recent events.".into();
    }
    lines.join("\n")
}

fn fleet_id(row: &Event) -> Option<&str> {
    let name = row.fleet_id.as_deref()?;
    (row.kind.is_fleet() && i_protocol::harness::valid_fleet_id(name)).then_some(name)
}

fn batch_report(store: &Path, name: &str, session: &str) -> Result<String> {
    let mut report = i_services::fleet::graph::Graph::session_summary(store, name, session)?;
    match i_services::fleet::ledger::totals(store, name) {
        Ok(Some(t)) => report.push_str(&format!(
            "\nLedger: {} requests · confirmed {} micro-USD · pending {} ({} micro-USD held)",
            t.requests, t.confirmed_micros, t.pending, t.pending_micros
        )),
        Ok(None) => report.push_str("\nNo durable cost receipt"),
        Err(_) => report.push_str("\nCost ledger unavailable"),
    }
    Ok(report)
}

pub(in crate::console) fn agent_preference(session: &Path, args: &[&str], sharing: bool) -> String {
    use i_services::fleet::mode::Preference;
    const USAGE: &str = "/agent auto|solo|parallel|fleet";
    match args {
        [] => match Preference::load(Some(session)) {
            Ok(mode) => format!("[Session agent mode: {} · {USAGE}]", mode.as_str()),
            Err(_) => "[Cannot read this session's agent mode]".into(),
        },
        _ if sharing => "[Stop Share before changing agent mode]".into(),
        [arg] => {
            let Ok(mode) = arg.parse::<Preference>() else {
                return format!("[Usage: {USAGE}]");
            };
            match mode.save(session) {
                Ok(()) => format!(
                    "[Session agent mode: {} · effective next turn · permissions and budget unchanged]",
                    mode.as_str()
                ),
                Err(_) => "[Cannot save this session's agent mode]".into(),
            }
        }
        _ => format!("[Usage: {USAGE}]"),
    }
}

#[test]
fn agent_preference_is_local_and_changes_only_the_selected_session() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("first.json");
    let other = dir.path().join("other.json");
    let command = |args: &[&str], sharing| agent_preference(&session, args, sharing);
    assert!(command(&[], false).contains("mode: auto"));
    assert!(command(&["invalid"], false).contains("Usage:"));
    assert!(command(&["fleet", "extra"], false).contains("Usage:"));
    assert!(command(&["fleet"], true).contains("Stop Share"));
    assert!(dir.path().read_dir()?.next().is_none());
    assert!(command(&["solo"], false).contains("effective next turn"));
    assert!(command(&["auto"], true).contains("Stop Share"));
    assert!(command(&[], true).contains("mode: solo"));
    assert!(agent_preference(&other, &[], false).contains("mode: auto"));
    assert!(command(&["auto"], false).contains("mode: auto"));
    assert!(dir.path().read_dir()?.next().is_none());
    let sidecar = session.with_added_extension("agent-mode");
    std::fs::write(&sidecar, "bad")?;
    assert!(command(&[], false).contains("Cannot read"));
    assert!(command(&["parallel"], false).contains("Cannot save"));
    assert_eq!(std::fs::read_to_string(sidecar)?, "bad");
    Ok(())
}

fn agents_report(store: &Path, rows: &[Event], args: &[&str]) -> String {
    let target = match args {
        [] => None,
        ["inspect", name] => Some(*name),
        _ => return "Usage: /agents [inspect NAME [ID]] · /agents pause|resume|cancel|steer|fork NAME ID EPOCH [TEXT]".into(),
    };
    let mut seen = std::collections::HashSet::new();
    let mut lines = Vec::new();
    // Bound SQLite work per UI action. Never enumerate workspace or private sessions.
    for row in rows.iter().rev() {
        let Some(name) = fleet_id(row) else { continue };
        if target.is_some_and(|t| t != name) || !seen.insert(name) {
            continue;
        }
        let summary = batch_report(store, name, &row.session_id)
            .unwrap_or_else(|_| format!("Fleet {name} · unavailable"));
        lines.push(format!("#{} {:?}\n{summary}", row.sequence, row.kind));
        if target.is_some() || lines.len() == 5 {
            break;
        }
    }
    if lines.is_empty() {
        return "No matching recent agents in this session.".into();
    }
    let mut resolved = std::collections::HashSet::new();
    let mut pending = 0;
    for row in rows.iter().rev() {
        if let Some(id) = &row.question_id {
            match row.kind {
                HarnessEvent::QuestionAnswered | HarnessEvent::QuestionSkipped => {
                    resolved.insert(id);
                }
                HarnessEvent::QuestionCreated if !row.consumed && resolved.insert(id) => {
                    pending += 1
                }
                _ => {}
            }
        }
    }
    format!(
        "Parent · {pending} pending questions\n{}",
        lines.join("\n\n")
    )
}

#[test]
fn agent_inspection_is_scoped_read_only_and_keeps_only_the_latest_state() -> Result<()> {
    use i_services::fleet::graph::Graph;
    use serde_json::json;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("session.json");
    steering::begin_turn(&path, false, None)?;
    let mut row = steering::timeline(&path)?.remove(0);
    let auto = format!("auto-{}", "3".repeat(32));
    std::fs::create_dir(root.join("fleets"))?;
    let g = Graph::create(
        &root.join(format!("fleets/{auto}.sqlite")),
        serde_json::from_value(json!({"version":1,"context":"private instructions",
            "tasks":[{"id":1,"op":"agent","instruction":"private task"}],"budget":1,"concurrency":1}))?,
        &json!({"delegate":true,"session_id":row.session_id,"routes":[{"quote_micros":42}]}),
    )?;
    let before = g.status()?;
    let mut rows = vec![row.clone()];
    assert!(agents_report(root, &rows, &[]).contains("No matching"));
    row.fleet_id = Some(auto.clone());
    row.kind = HarnessEvent::FleetStarted;
    rows.push(row.clone());
    row.kind = HarnessEvent::FleetReady;
    row.sequence += 1;
    rows.push(row.clone());
    let report = agents_report(root, &rows, &[]);
    assert_eq!(report, agents_report(root, &rows, &["inspect", &auto]));
    assert_eq!(report.matches(&auto).count(), 1);
    assert!(report.contains("Parent · 0 pending questions"));
    assert!(report.contains("|- #1 @0 ready"));
    let mut question = row.clone();
    question.kind = HarnessEvent::QuestionCreated;
    question.question_id = Some("test".into());
    question.consumed = false;
    rows.push(question.clone());
    assert!(agents_report(root, &rows, &[]).contains("1 pending"));
    question.kind = HarnessEvent::QuestionAnswered;
    rows.push(question);
    assert!(agents_report(root, &rows, &[]).contains("0 pending"));
    assert!(
        report.contains("FleetReady")
            && report.contains("42 micro-USD")
            && report.contains("1 ready")
    );
    assert!(!report.contains("private") && !report.contains("FleetStarted"));
    assert!(event_report(&rows, event_filter("fleet").unwrap()).contains(&auto));
    assert!(agents_report(root, &rows, &["inspect", "other"]).contains("No matching"));
    assert!(agents_report(root, &rows, &["replay"]).contains("Usage:"));
    row.session_id = "other".into();
    assert!(agents_report(root, &[row.clone()], &[]).contains("unavailable"));
    for i in 0..6 {
        row.fleet_id = Some(format!("auto-{i:032x}"));
        rows.push(row.clone());
    }
    assert_eq!(
        agents_report(root, &rows, &[])
            .matches("unavailable")
            .count(),
        5
    );
    row.fleet_id = Some("auto-\x1bprivate".into());
    assert!(!event_report(&[row], event_filter("").unwrap()).contains("private"));
    assert_eq!(g.status()?, before);
    Ok(())
}

#[test]
fn recent_events_are_local_newest_first_and_hide_payloads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("test.json");
    let all = event_filter("").unwrap();
    assert_eq!(event_report(&[], all), "No recent events.");
    steering::begin_turn(&path, false, Some(("not-for-display".into(), 7)))?;
    steering::enqueue_local(&path, "sensitive prompt")?;
    let mut rows = steering::timeline(&path)?;
    rows[0].tool_name = Some("read".into());
    rows[0].call_id = Some("sensitive provider ID".into());
    rows[1].tool_name = Some("sensitive\x1b[2J".into());
    rows[1].question_id = Some("1234abcdsecret".into());
    rows[1].kind = i_protocol::harness::HarnessEvent::ToolUnknown;
    let text = event_report(&rows, all);
    assert!(
        text.contains("UserSteering  v7")
            && text.contains("?1234abcd")
            && text.contains("/recover")
    );
    assert!(text.contains("read") && text.find("#3").unwrap() < text.find("#1").unwrap());
    assert!(
        !text.contains("sensitive")
            && !text.contains("not-for-display")
            && !text.contains("secret")
    );
    rows[2].turn_id = "filtered turn".into();
    let tools = event_report(&rows, event_filter("tools").unwrap());
    assert_eq!(
        tools,
        "Turn · #2\n#2  ToolUnknown  ?1234abcd  v7  ! /recover"
    );
    assert_eq!(
        event_report(&rows, event_filter("network").unwrap()),
        "No recent events."
    );
    Ok(())
}

#[test]
fn question_history_distinguishes_closed_and_pending_without_text() -> Result<()> {
    use HarnessEvent::*;
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("history.json");
    steering::start_turn(&inbox, false)?;
    let mut row = steering::timeline(&inbox)?.remove(0);
    row.kind = QuestionCreated;
    row.question_id = Some("abcdef01private".into());
    row.consumed = true;
    let include = event_filter("question").unwrap();
    assert!(event_report(std::slice::from_ref(&row), include).contains("expired"));
    let mut open = row.clone();
    open.consumed = false;
    open.question_id = Some("01234567private".into());
    open.sequence += 1;
    let mut answer = row.clone();
    answer.sequence += 2;
    for kind in [QuestionSkipped, QuestionAnswered] {
        answer.kind = kind;
        let report = event_report(&[row.clone(), open.clone(), answer.clone()], include);
        assert!(report.contains("01234567  pending"));
        assert!(report.contains(&format!("{kind:?}  ?abcdef01")));
        assert!(!report.contains("private") && !report.contains("expired"));
    }
    answer.turn_id = "idle-3".into();
    assert!(event_report(&[answer], include).contains("draft"));
    Ok(())
}

#[test]
fn event_filters_only_match_explicit_kinds() {
    use HarnessEvent::*;
    let groups: &[(&str, &[HarnessEvent])] = &[
        (
            "tool",
            &[
                ToolStarted,
                ToolFinished,
                ToolFailed,
                ToolSkipped,
                ToolCancelled,
                ToolUnknown,
            ],
        ),
        ("network", &[NetworkLost, NetworkRestored]),
        (
            "fleet",
            &[FleetStarted, FleetReady, FleetFailed, FleetDelivered],
        ),
        (
            "question",
            &[QuestionCreated, QuestionAnswered, QuestionSkipped],
        ),
        (
            "approval",
            &[
                ApprovalRequested,
                ApprovalGranted,
                ApprovalDenied,
                ApprovalSuperseded,
            ],
        ),
        (
            "goal",
            &[GoalAmended, GoalPaused, GoalResumed, GoalCompleted],
        ),
    ];
    for (name, kinds) in groups {
        let matches = event_filter(name).unwrap();
        for (_, others) in groups {
            for kind in *others {
                assert_eq!(matches(*kind), kinds.contains(kind));
            }
        }
        assert!(!matches(UserMessage));
    }
    assert!(event_filter("approvals").unwrap()(ApprovalRequested));
    assert!(event_filter("goal network").is_none());
    assert!(event_filter("net").is_none());
}

#[test]
fn idle_inspection_does_not_consume_or_send_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let inbox = root.join("inbox.json");
    let session = root.join("session.json");
    let mut queue = Queue::default();
    queue.steer(&inbox, "held", true)?;
    queue.interrupt(&inbox, &session)?;
    queue.followup("queued", Some(&inbox))?;
    let original = std::fs::read(&inbox)?;
    let mut ui = crate::console_ui::tests::decoder();
    let work = Work {
        workspace: root,
        current_session: &session,
        store: root,
        inbox: &inbox,
        lifecycle: &Lifecycle::new(),
        queue: &mut queue,
        #[cfg(unix)]
        shared: &None,
    };
    work.events(&mut ui, "")?;
    work.events(&mut ui, "tool")?;
    work.events(&mut ui, "invalid")?;
    work.jobs(
        &mut ui,
        &mut background::Terminals::default(),
        &AtomicBool::new(false),
        Duration::ZERO,
        None,
    )?;
    assert_eq!(work.queue.counts(&inbox)?, (1, 1));
    assert_eq!(std::fs::read(&inbox)?, original);
    assert!(!session.exists());
    std::fs::write(&inbox, b"broken")?;
    work.events(&mut ui, "")?;
    assert_eq!(std::fs::read(&inbox)?, b"broken");
    Ok(())
}
pub(in crate::console) fn poll_terminals(
    ui: &mut Ui,
    terminals: &mut background::Terminals,
    lifecycle: &mut Lifecycle,
    workspace: &Path,
) -> Result<()> {
    for event in terminals.poll()? {
        ui.note(&event)?;
    }
    let request = lifecycle.current().and_then(|task| {
        task.signals
            .terminal
            .lock()
            .unwrap()
            .take_if(|args| lifecycle.exiting || !terminals.model_waiting(args))
    });
    let exiting = lifecycle.exiting;
    if let Some(args) = request
        && let Some(task) = lifecycle.current_mut()
        && let Some(stdin) = task.child.inner().stdin.as_mut()
    {
        let reply = if task.draft.as_ref().is_some_and(|t| t.terminal) && !exiting {
            terminals
                .model_request(workspace, &args)
                .unwrap_or_else(|e| format!("ERROR: {e}"))
        } else {
            "ERROR: terminal not enabled for this task".into()
        };
        if let Err(error) = writeln!(stdin, "{}", serde_json::to_string(&reply)?) {
            ui.note(&format!(
                "[terminal result unavailable: {error}; check /bg before retrying]"
            ))?;
        }
    }

    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::console) enum GoalEffect {
    KeepDraft,
    DiscardDraft,
    Started,
}

pub(in crate::console) struct Work<'a> {
    pub workspace: &'a Path,
    pub current_session: &'a Path,
    pub store: &'a Path,
    pub inbox: &'a Path,
    pub lifecycle: &'a Lifecycle,
    pub queue: &'a mut Queue,
    #[cfg(unix)]
    pub shared: &'a Option<LocalHost>,
}
impl Work<'_> {
    pub fn events(&self, ui: &mut Ui, arg: &str) -> Result<()> {
        let Some(include) = event_filter(arg) else {
            return Ok(ui.note("[usage: /events [tool|network|approval|goal|question|fleet]]")?);
        };
        match steering::timeline(self.inbox) {
            Ok(rows) => ui.inspect("Harness events", &event_report(&rows, include))?,
            Err(error) => ui.note(&format!("[events unavailable: {error}]"))?,
        }
        Ok(())
    }

    pub fn agents(&self, ui: &mut Ui, config: &Path, args: &[&str]) -> Result<()> {
        let report = || -> Result<String> {
            let session = steering::session_id(self.current_session)?;
            match args {
                ["inspect", name] => batch_report(self.store, name, &session),
                ["inspect", name, id] => {
                    let task = i_services::fleet::graph::Graph::session_task(
                        self.store,
                        name,
                        &session,
                        id.parse()?,
                    )?;
                    // JSON escaping keeps untrusted worker responses out of terminal controls.
                    Ok(serde_json::to_string_pretty(&task)?)
                }
                ["pause" | "resume" | "cancel" | "steer" | "fork", ..] => {
                    let result = i_services::fleet::coordinator::act(
                        self.workspace,
                        config,
                        self.store,
                        self.current_session,
                        args,
                    )?;
                    Ok(result.to_string())
                }
                _ => {
                    let mut rows = steering::timeline(self.inbox)?;
                    rows.retain(|row| row.session_id == session);
                    Ok(agents_report(self.store, &rows, args))
                }
            }
        };
        match report() {
            Ok(body) => ui.inspect("Recent agent batches", &body)?,
            Err(_) => ui.note(
                "[Agent unavailable · check this session, permissions and epoch · /agents help]",
            )?,
        }
        Ok(())
    }

    pub fn jobs(
        &self,
        ui: &mut Ui,
        terminals: &mut background::Terminals,
        approval: &AtomicBool,
        session_elapsed: Duration,
        last_turn: Option<TurnTiming>,
    ) -> Result<()> {
        let Self {
            lifecycle,
            inbox,
            workspace,
            current_session,
            queue,
            ..
        } = self;
        let mut lines = Vec::new();
        let (queued_count, held_count) = queue.counts(inbox)?;
        if terminals.count() > 0 {
            lines.push(terminals.command(workspace, "list")?);
        }
        if let Some(task) = lifecycle.current() {
            let pending = approval.load(Ordering::Acquire);
            let (status, model_wait, _) = task.status(pending, ui.tool_log());
            let timing = task.timing();
            let mut timings = timing.phase_labels(session_elapsed, model_wait);
            timings[2] = task.phase_label(pending, timing, model_wait).1;
            lines.push(format!(
                "{} · {} · {} queued · {} held",
                status,
                timings.join(" · "),
                queued_count,
                held_count
            ));
            let questions = task.signals.questions.lock().unwrap().count();
            if questions > 0 {
                lines.push(format!(
                    "? {questions} · Ctrl+O / Shift+Enter · /questions · /events question"
                ));
            }
            queue.feedback.input_summary(&mut lines);
            lines.push("/events · recent activity".into());
        } else {
            let interrupted = crate::session_log::inspect(current_session)
                .is_ok_and(|state| !state["journal"].is_null());
            lines.push(
                if interrupted {
                    "[No live job; interrupted checkpoint exists. Execution is not reattached. Inspect /recover.]"
                } else if last_turn.is_some() && lifecycle.status != 0 {
                    "[No live job; last task stopped or failed.]"
                } else if last_turn.is_some() {
                    "[No live job; last task finished.]"
                } else {
                    "[No live job.]"
                }
                .to_owned(),
            );
            if let Some(timing) = last_turn {
                lines.push(timing.labels(session_elapsed).join(" · "));
            }
            if queued_count > 0 {
                lines.push(format!("{queued_count} queued · /queue"));
            }
            lines.extend(queue.held_notice());
        }
        ui.inspect("Jobs", &lines.join("\n"))?;

        Ok(())
    }

    pub fn background(
        &self,
        ui: &mut Ui,
        line: &str,
        terminals: &mut background::Terminals,
        #[cfg(unix)] bridge: &Bridge,
    ) -> Result<()> {
        let Self {
            lifecycle,
            workspace,
            queue,
            #[cfg(unix)]
            shared,
            ..
        } = self;
        let arg = line.trim_start()["/bg".len()..].trim();
        if !ui.is_interactive() {
            ui.note("[background commands require a local interactive terminal]")?;
        } else {
            if arg == "model off" {
                terminals.disable_model();
                ui.note("[model terminals disabled; existing jobs remain local]")?;
                return Ok(());
            }
            if arg == "model on" {
                #[cfg(unix)]
                if bridge.access().is_some() {
                    ui.note("[stop writable sharing before enabling model terminals]")?;
                    return Ok(());
                }
                if lifecycle.active() || queue.ready() {
                    ui.note("[enable model terminals only while idle]")?;
                } else {
                    terminals.enable_model();
                    ui.note("[model terminals enabled for local tasks: unsandboxed, shell policy applies; /bg model off revokes access]")?;
                }
                return Ok(());
            }
            #[cfg(unix)]
            if let Some(args) = arg.strip_prefix("share ") {
                let grant = shared
                    .as_ref()
                    .context("no Share host")
                    .and_then(|host| terminals.share(&mut *host.state()?, args));
                match grant {
                    Ok(message) => ui.note(&message)?,
                    Err(error) => ui.note(&format!("[background: {error:#}]"))?,
                }
                return Ok(());
            }
            match terminals.command(workspace, arg) {
                Ok(message) => ui.note(&message)?,
                Err(error) => ui.note(&format!("[background: {error:#}]"))?,
            }
        }

        Ok(())
    }

    pub fn goal(
        &mut self,
        ui: &mut Ui,
        line: &str,
        command: &[&str],
        promotion: Option<&str>,
        private: bool,
        goal_running: bool,
    ) -> Result<GoalEffect> {
        let Self {
            lifecycle,
            workspace,
            current_session,
            store,
            queue,
            inbox,
            #[cfg(unix)]
            shared,
        } = self;
        let mut effect = GoalEffect::KeepDraft;
        if promotion.is_some() && (private || queue.busy() || steering::has_pending(inbox)?) {
            ui.note("[goal: resolve queued work or private attachments before promoting a task]")?;
        } else {
            let draft = lifecycle
                .current()
                .and_then(|r| r.draft.as_ref().map(|task| (task, &r.cancel_file)));
            let request = match (promotion, draft) {
                (Some(""), Some((task, cancel))) => goal::Request::Adopt(task, cancel),
                (Some(text), _) => goal::Request::Promote(text),
                (None, _) => goal::Request::Command(line.trim_start()["/goal".len()..].trim()),
            };
            #[cfg(unix)]
            let resolved;
            #[cfg(unix)]
            let request = if let ["/goal", action @ ("accept" | "reject"), rest @ ..] = command {
                if lifecycle.active() || queue.busy() || private || steering::has_pending(inbox)? {
                    ui.note("[goal: resolve active and pending work first]")?;
                    return Ok(GoalEffect::KeepDraft);
                }
                let result = (|| -> Result<_> {
                    let [id] = rest else {
                        anyhow::bail!("usage: /goal accept|reject ID")
                    };
                    let host = shared.as_ref().context("no Share host")?;
                    host.state()?
                        .resolve_goal_proposal(id.parse()?, *action == "accept")
                })();
                match result {
                    Ok(Some(pair)) => {
                        resolved = pair;
                        goal::Request::Confirmed(&resolved.0, &resolved.1)
                    }
                    Ok(None) => {
                        ui.note("[goal proposal rejected]")?;
                        return Ok(GoalEffect::KeepDraft);
                    }
                    Err(error) => {
                        ui.note(&format!("[goal: {error:#}]"))?;
                        return Ok(GoalEffect::KeepDraft);
                    }
                }
            } else {
                request
            };
            // Never derive clickable actions from displayed (untrusted) requirement text.
            let page = match command {
                ["/goal", op @ ("requirements" | "history")] => Some((*op, 0)),
                ["/goal", op @ ("requirements" | "history"), n] => {
                    n.parse::<i64>().ok().map(|c| (*op, c))
                }
                _ => None,
            }
            .filter(|_| promotion.is_none() && ui.is_interactive());
            if let Some((op, cursor)) = page {
                match goal::document_view(store, current_session, op == "history", cursor) {
                    Ok(view) => {
                        ui.note(&view.body)?;
                        ui.open_goal_page(view.buttons, view.index, view.pages)?;
                    }
                    Err(error) => ui.note(&format!("[goal: {error:#}]"))?,
                }
                return Ok(GoalEffect::KeepDraft);
            }
            match goal::command_with_inbox(
                store,
                current_session,
                workspace,
                request,
                lifecycle.active() || queue.ready(),
                (goal_running && lifecycle.active()).then_some(*inbox),
            ) {
                Ok((message, task)) => {
                    if goal_running
                        && lifecycle.active()
                        && matches!(command, ["/goal", "append" | "append-doc", ..])
                        && let Ok(rows) = steering::timeline(inbox)
                    {
                        queue.feedback.revision = rows
                            .iter()
                            .rev()
                            .find(|e| {
                                !e.consumed
                                    && e.kind == i_protocol::harness::HarnessEvent::GoalAmended
                            })
                            .and_then(|e| e.goal_revision);
                    }
                    if promotion.is_none() && matches!(command, ["/goal"] | ["/goal", "status"]) {
                        ui.inspect("Goal", &message)?;
                    } else {
                        ui.note(&message)?;
                    }
                    if task.is_some() || (promotion.is_some() && lifecycle.active()) {
                        effect = GoalEffect::Started;
                    } else if matches!(command, ["/goal", "clear" | "edit" | "--paused", ..]) {
                        effect = GoalEffect::DiscardDraft;
                    }
                    if let Some(task) = task {
                        queue.push(task);
                    }
                }
                Err(error) => ui.note(&format!("[goal: {error:#}]"))?,
            }
        }

        Ok(effect)
    }

    #[cfg(unix)]
    pub fn share(
        &self,
        ui: &mut Ui,
        command: &[&str],
        bridge: &mut Bridge,
        policy: &LaunchPolicy,
        mode: &Path,
        terminals: &mut background::Terminals,
    ) -> Result<()> {
        let Self {
            shared,
            store,
            current_session,
            ..
        } = self;
        let allow_all = policy.allow_all;
        let Some(host) = shared.as_ref() else {
            ui.note("[Share requires an interactive workspace session]")?;
            return Ok(());
        };
        let args = &command[1..];
        let requested = match args {
            [] => Some(crate::share::Access::Control),
            _ => None,
        };
        if policy.needs_gate(requested) {
            approval::set_mode(mode, "ask")?;
            ui.note("[Share switched to ask mode. Shell commands require approval.]")?;
        }
        if matches!(args, [] | ["view" | "stop"] | ["revoke" | "untrust", ..]) {
            approval::set_mode(mode, &approval::mode(mode)?)?;
            host.state()?.revoke_control_tasks();
        }
        let previous = bridge.access();
        let result = bridge.control(store, current_session, args);
        if previous != bridge.access() {
            if bridge.access().is_some() {
                terminals.disable_model();
            }
            host.state()?.foreground_share(bridge.access());
            if allow_all && bridge.access() == Some(crate::share::Access::Control) {
                ui.note("[--allow-all: auto pre-approves tools for Control link holders. Shared sandbox and denials still apply. /approval ask restores prompts.]")?;
            } else if allow_all && share_requires_ask(bridge.access()) {
                ui.note(
                    "[Write tasks still require approval. --allow-all applies to local tasks.]",
                )?;
            } else if bridge.access().is_none() && approval::mode(mode)? == "ask" {
                ui.note(
                    "[Approval stays in ask mode. Review queued work before using /approval auto.]",
                )?;
            }
        }
        ui.note(&result.unwrap_or_else(|e| format!("[share: {e:#}]")))?;

        Ok(())
    }
}

#[cfg(unix)]
#[test]
fn work_goal_requires_local_confirmation_after_guarded_input_is_resolved() -> Result<()> {
    use i_session::share::{Access, GoalAction, Request, Response};
    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let session = crate::console::new_session(&root)?;
    let inbox = steering::session_path(&root, &session)?;
    let host = LocalHost::bind(&root.join("share"))?;
    host.state()?.foreground_share(Some(Access::Control));
    let (store, path) = (root.clone(), session.clone());
    host.state()?
        .goal_reader(move || goal::shared_status(&store, &path));
    let shared = Some(host);
    let mut work = Work {
        workspace: &root,
        current_session: &session,
        store: &root,
        inbox: &inbox,
        lifecycle: &Lifecycle::new(),
        queue: &mut Queue::default(),
        shared: &shared,
    };
    let mut ui = crate::console_ui::tests::decoder();
    let propose = || -> Result<String> {
        let host = shared.as_ref().unwrap();
        let Response::GoalStatus { goal: Some(info) } = host
            .session()
            .dispatch(Access::Control, Request::GoalStatus)?
        else {
            anyhow::bail!("missing goal status")
        };
        let action = Request::GoalAction {
            ticket: info.ticket.unwrap(),
            action: GoalAction::Resume,
        };
        assert!(matches!(
            host.session().dispatch(Access::Control, action)?,
            Response::Accepted
        ));
        let notice = host.state()?.goal_notice().unwrap();
        Ok(notice
            .split_once("/goal accept ")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap()
            .into())
    };
    assert_eq!(
        work.goal(&mut ui, "", &[], Some("inspect"), true, false)?,
        GoalEffect::KeepDraft
    );
    assert!(goal::saved(&root, &session)?.is_none());
    let line = "/goal --paused budget 2 - - inspect";
    assert_eq!(
        work.goal(&mut ui, line, &["/goal", "--paused"], None, false, false)?,
        GoalEffect::DiscardDraft
    );
    let before = goal::shared_status(&root, &session)?.unwrap();
    let id = propose()?;
    let accept = ["/goal", "accept", &id];
    assert_eq!(
        work.goal(&mut ui, &accept.join(" "), &accept, None, true, false)?,
        GoalEffect::KeepDraft
    );
    work.queue.followup("keep this", None)?;
    assert_eq!(
        work.goal(&mut ui, &accept.join(" "), &accept, None, false, false)?,
        GoalEffect::KeepDraft
    );
    assert_eq!(
        work.goal(&mut ui, "", &[], Some("replace"), false, false)?,
        GoalEffect::KeepDraft
    );
    assert_eq!(work.queue.next().unwrap().text, "keep this");
    assert_eq!(
        work.goal(&mut ui, "/goal accept", &accept[..2], None, false, false)?,
        GoalEffect::KeepDraft
    );
    let reject = ["/goal", "reject", &id];
    assert_eq!(
        work.goal(&mut ui, &reject.join(" "), &reject, None, false, false)?,
        GoalEffect::KeepDraft
    );
    assert_eq!(
        work.goal(&mut ui, &accept.join(" "), &accept, None, false, false)?,
        GoalEffect::KeepDraft
    );
    assert!(!work.queue.busy());
    assert_eq!(
        goal::shared_status(&root, &session)?.unwrap().revision,
        before.revision
    );
    let id = propose()?;
    let accept = ["/goal", "accept", &id];
    assert_eq!(
        work.goal(&mut ui, &accept.join(" "), &accept, None, false, false)?,
        GoalEffect::Started
    );
    let task = work.queue.next().unwrap();
    assert!(task.goal_tools);
    assert_eq!(
        task.goal_budget,
        goal::saved(&root, &session)?.unwrap().budget.map(|b| b.id)
    );
    assert_eq!(
        work.goal(&mut ui, &accept.join(" "), &accept, None, false, false)?,
        GoalEffect::KeepDraft
    );
    assert!(!work.queue.busy());
    assert_eq!(
        goal::shared_status(&root, &session)?.unwrap().budget,
        before.budget
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn work_inspection_keeps_interrupted_history_and_untrusted_requirements_read_only() -> Result<()> {
    crate::console::flow_tests::isolated(
        None,
        || {
            let root = std::env::current_dir()?;
            let session = crate::console::new_session(&root)?;
            let inbox = steering::session_path(&root, &session)?;
            let mut ui = Ui::new(crate::statusline::ScreenMode::Fullscreen)?;
            let mut lifecycle = Lifecycle::new();
            let mut queue = Queue::default();
            let timing = TurnTiming {
                elapsed: Duration::from_secs(3),
                tool: None,
                tool_running: false,
            };
            for (status, interrupted) in [(0, false), (1, false), (1, true)] {
                lifecycle.status = status;
                let mut work = Work {
                    workspace: &root,
                    current_session: &session,
                    store: &root,
                    inbox: &inbox,
                    lifecycle: &lifecycle,
                    queue: &mut queue,
                    shared: &None,
                };
                if status == 0 {
                    for (line, expected) in [
                        ("/goal --paused inspect", GoalEffect::DiscardDraft),
                        (
                            "/goal append-doc /goal clear\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk",
                            GoalEffect::KeepDraft,
                        ),
                    ] {
                        assert_eq!(
                            work.goal(
                                &mut ui,
                                line,
                                &line.split_whitespace().collect::<Vec<_>>(),
                                None,
                                false,
                                false
                            )?,
                            expected
                        );
                    }
                    let before = goal::shared_status(&root, &session)?.unwrap();
                    for arg in [
                        "requirements",
                        "requirements 10",
                        "requirements -1",
                        "history",
                    ] {
                        let line = format!("/goal {arg}");
                        assert_eq!(
                            work.goal(
                                &mut ui,
                                &line,
                                &line.split_whitespace().collect::<Vec<_>>(),
                                None,
                                false,
                                false
                            )?,
                            GoalEffect::KeepDraft
                        );
                        ui.close_picker()?;
                    }
                    assert_eq!(
                        goal::shared_status(&root, &session)?.unwrap().revision,
                        before.revision
                    );
                    work.queue.followup("keep queued", Some(&inbox))?;
                }
                if interrupted {
                    let lock = i_session::session_lock::SessionLock::acquire(&session)?;
                    i_session::session_log::Writer::open(lock.path(), &root)?
                        .begin(&serde_json::json!({"calls":[{"id":"check","status":"pending"}]}))?;
                }
                let original = std::fs::read(&inbox)?;
                work.jobs(
                    &mut ui,
                    &mut background::Terminals::default(),
                    &AtomicBool::new(false),
                    Duration::ZERO,
                    Some(timing),
                )?;
                ui.close_picker()?;
                assert_eq!(std::fs::read(&inbox)?, original);
                assert_eq!(work.queue.front().unwrap().text, "keep queued");
            }
            assert!(!crate::session_log::inspect(&session)?["journal"].is_null());
            Ok(())
        },
        |output| {
            assert!(output.contains("last task finished"));
            assert!(output.contains("last task stopped or failed"));
            assert!(output.contains("interrupted checkpoint exists"));
            assert!(output.contains("#1  /goal clear"));
            assert!(output.contains("#11  k"));
        },
    )
}

#[cfg(unix)]
#[test]
fn work_terminal_revocation_keeps_the_job_local_and_preserves_queued_input() -> Result<()> {
    crate::console::flow_tests::isolated(
        None,
        || {
            let root = std::env::current_dir()?;
            let session = crate::console::new_session(&root)?;
            let inbox = steering::session_path(&root, &session)?;
            let mut ui = Ui::new(crate::statusline::ScreenMode::Fullscreen)?;
            let mut bridge = Bridge::default();
            let mut jobs = background::Terminals::default();
            let work = Work {
                workspace: &root,
                current_session: &session,
                store: &root,
                inbox: &inbox,
                lifecycle: &Lifecycle::new(),
                queue: &mut Queue::new(Some("queued".into())),
                shared: &None,
            };
            work.background(&mut ui, "/bg model on", &mut jobs, &bridge)?;
            assert!(!jobs.model_enabled());
            assert_eq!(work.queue.next().unwrap().text, "queued");
            work.background(&mut ui, "/bg model on", &mut jobs, &bridge)?;
            assert!(jobs.model_enabled());
            let request = serde_json::json!({"action":"start","command":"read -r line"});
            jobs.model_request(&root, &request)?;
            let wait = serde_json::json!({"action":"wait","job":1});
            assert!(jobs.model_waiting(&wait));
            work.queue.followup("do not submit", Some(&inbox))?;
            let original = std::fs::read(&inbox)?;
            work.jobs(
                &mut ui,
                &mut jobs,
                &AtomicBool::new(false),
                Duration::ZERO,
                None,
            )?;
            work.background(&mut ui, "/bg share 1 input", &mut jobs, &bridge)?;
            let mode = root.join("mode");
            work.share(
                &mut ui,
                &["/share"],
                &mut bridge,
                &LaunchPolicy::from_args(&[]),
                &mode,
                &mut jobs,
            )?;
            assert!(!mode.exists() && bridge.access().is_none());
            work.background(&mut ui, "/bg model off", &mut jobs, &bridge)?;
            assert!(!jobs.model_waiting(&wait));
            assert!(jobs.model_request(&root, &request).is_err());
            assert_eq!(jobs.count(), 1);
            jobs.enable_model();
            assert!(jobs.model_request(&root, &wait).is_err());
            work.background(&mut ui, "/bg stop 99", &mut jobs, &bridge)?;
            work.background(&mut ui, "/bg send 1 done", &mut jobs, &bridge)?;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut lifecycle = Lifecycle::new();
            while jobs.count() > 0 {
                assert!(std::time::Instant::now() < deadline);
                poll_terminals(&mut ui, &mut jobs, &mut lifecycle, &root)?;
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(std::fs::read(&inbox)?, original);
            assert_eq!(work.queue.front().unwrap().text, "do not submit");
            Ok(())
        },
        |text| {
            assert!(text.contains("only while idle"));
            assert!(text.contains("existing jobs remain local"));
            assert!(text.contains("no Share host"));
        },
    )
}

#[test]
fn agent_costs_require_a_matching_session_and_do_not_confuse_holds_with_charges() -> Result<()> {
    use i_services::fleet::{
        graph::Graph,
        ledger::{self, Config, Limits, Scope},
    };
    use serde_json::json;
    let temp = tempfile::tempdir()?;
    let store = temp.path();
    let fleets = store.join("fleets");
    std::fs::create_dir(&fleets)?;
    Graph::create(
        &fleets.join("demo.sqlite"),
        serde_json::from_value(json!({"version":1,"concurrency":2,"budget":2,"tasks":[
            {"id":1,"op":"agent","instruction":"first"},
            {"id":2,"op":"agent","instruction":"second"}]}))?,
        &json!({"delegate":true,"session_id":"owner"}),
    )?;
    let limit = Limits {
        requests: 4,
        micros: 1000,
        tokens: 1000,
        concurrency: 2,
    };
    let config = Config {
        workspace: limit,
        goal: limit,
        turn: limit,
        graph: limit,
        reserve_requests: 1,
        reserve_micros: 1,
        reserve_tokens: 1,
        expires_at: 4102444800,
    };
    let scope = Scope {
        goal: None,
        turn: "turn",
        graph: "demo",
    };
    ledger::reserve(store, &config, scope, "one", 40, 50)?.settle(13, 20)?;
    drop(ledger::reserve(store, &config, scope, "two", 42, 51)?);
    assert!(batch_report(store, "demo", "other").is_err());
    let report = batch_report(store, "demo", "owner")?;
    assert!(
        report.contains("2 requests")
            && report.contains("confirmed 13 micro-USD")
            && report.contains("pending 1 (42 micro-USD held)")
    );
    std::fs::write(store.join("fleet-budget.sqlite3"), b"invalid")?;
    assert!(batch_report(store, "demo", "owner")?.contains("Cost ledger unavailable"));
    Ok(())
}
