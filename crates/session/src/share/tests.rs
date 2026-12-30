use super::*;
use serde_json::json;

#[test]
fn detached_jobs_keep_host_alive_and_only_owner_can_manage_them() {
    struct Alive;
    impl DetachedJobs for Alive {
        fn running(&mut self) -> bool {
            true
        }
        fn command(&mut self, _: &mut Host, command: &str) -> Result<String> {
            Ok(command.into())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut host = Host::open(dir.path().join("journal")).unwrap();
    host.on_wake(true, || {});
    host.last_contact -= std::time::Duration::from_secs(301);
    assert!(!host.idle_expired(false, true));
    assert!(host.idle_expired(false, false));
    assert!(!host.idle_expired(true, false));
    assert!(!host.idle_expired(false, false));
    host.install_jobs(Box::new(Alive));
    host.last_contact -= std::time::Duration::from_secs(301);
    assert!(!host.idle_expired(false, false));
    let request = || Request::OwnerTerminal {
        command: "list".into(),
    };
    for role in [Access::Control, Access::Submit, Access::View] {
        assert!(matches!(
            host.request(role, request()),
            Response::Rejected { .. }
        ));
    }
    assert_eq!(
        host.request(Access::Owner, request()),
        Response::OwnerTerminal {
            text: "list".into()
        }
    );
    host.request(Access::Owner, Request::StopHost);
    assert!(!host.idle_expired(true, false));
    assert!(!host.idle_expired(false, true));
    assert!(host.idle_expired(false, false));
    assert!(matches!(
        host.request(Access::Owner, request()),
        Response::Rejected { .. }
    ));
}

#[test]
fn terminal_is_explicit_control_only_and_input_is_single_use() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = Host::open(dir.path().join("journal")).unwrap();
    assert!(
        host.grant_terminal(1, || Some("test".into()), None)
            .is_err()
    );
    host.foreground_share(Some(Access::Control));
    host.grant_terminal(1, || Some("test".into()), None)
        .unwrap();
    assert!(matches!(
        host.request(Access::Control, Request::TerminalTail),
        Response::Terminal { ticket: None, .. }
    ));
    let (tx, rx) = std::sync::mpsc::channel();
    host.grant_terminal(
        1,
        || Some("test".into()),
        Some(Box::new(move |line| tx.send(line.to_owned()).is_ok())),
    )
    .unwrap();
    let Response::Terminal {
        ticket: Some(ticket),
        ..
    } = host.request(Access::Control, Request::TerminalTail)
    else {
        panic!()
    };
    let send = |line: &str| Request::TerminalInput {
        ticket,
        line: line.to_string(),
    };
    for role in [Access::Owner, Access::Submit, Access::View] {
        assert!(matches!(
            host.request(role, Request::TerminalTail),
            Response::Rejected { .. }
        ));
        assert!(matches!(
            host.request(role, send("bad")),
            Response::Rejected { .. }
        ));
    }
    assert!(matches!(
        host.request(Access::Control, send("bad\nline")),
        Response::Rejected { .. }
    ));
    assert_eq!(
        host.request(Access::Control, send("ok")),
        Response::Accepted
    );
    assert!(matches!(
        host.request(Access::Control, send("twice")),
        Response::Rejected { .. }
    ));
    host.foreground_share(Some(Access::Control));
    assert!(matches!(
        host.request(Access::Control, Request::TerminalTail),
        Response::Rejected { .. }
    ));
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["ok"]);
}

fn input(text: &str, intent: Intent) -> Input {
    Input {
        id: uuid::Uuid::new_v4(),
        text: text.into(),
        png: None,
        model: None,
        intent,
    }
}

#[test]
fn upgrade_drains_only_finished_receipts_and_reopening_never_claims_queued_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let owner = SessionHost::open(dir.path(), None)?;
    let first = input("review", Intent::FollowUp);
    let second = input("hold", Intent::FollowUp);
    for item in [&first, &second] {
        let request = Request::Submit {
            input: item.clone(),
        };
        assert!(matches!(
            owner.dispatch(Access::Owner, request)?,
            Response::Receipt { .. }
        ));
        assert!(!owner.stop_for_upgrade()?);
    }
    assert_eq!(owner.claim_followup()?, Some(first.clone()));
    owner.begin(&first.text, false, Some(first.id))?;
    let turn = owner.state()?.active_turn().unwrap();
    assert!(!owner.stop_for_upgrade()?);
    assert!(matches!(
        owner.dispatch(Access::Submit, Request::WaitTurn { turn })?,
        Response::Rejected { .. }
    ));
    owner.finish(7, &inbox)?;
    assert_eq!(
        owner.dispatch(Access::Owner, Request::WaitTurn { turn })?,
        Response::Turn { status: Some(7) }
    );
    assert!(!owner.stop_for_upgrade()?);
    let lookup = |host: &SessionHost, id| host.dispatch(Access::Owner, Request::Lookup { id });
    let finished = lookup(&owner, first.id)?;
    drop(owner);

    let reopened = SessionHost::open(dir.path(), None)?;
    assert_eq!(lookup(&reopened, first.id)?, finished);
    let held = Response::Receipt {
        receipt: Receipt {
            sequence: 2,
            delivery: Delivery::Interrupted,
        },
    };
    assert_eq!(lookup(&reopened, second.id)?, held);
    assert_eq!(
        reopened.dispatch(Access::Owner, Request::Submit { input: second })?,
        held
    );
    assert!(reopened.claim_followup()?.is_none());
    assert!(reopened.deliver_steering(&inbox)?.is_empty());
    reopened.finish(0, &inbox)?;
    assert!(reopened.stop_for_upgrade()?);
    assert!(!reopened.stop_for_upgrade()?);
    assert!(reopened.begin("late", false, None).is_err());
    assert!(reopened.dispatch(Access::Owner, Request::Status).is_err());
    assert!(!inbox.exists());
    Ok(())
}

#[test]
fn shared_catalog_and_context_follow_visibility_without_claiming_control() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let mut owner = SessionHost::open(dir.path(), Some(&path))?;
    let role = Access::Control;
    owner.state()?.foreground_share(Some(role));
    let rejected = |response: Response| {
        assert!(
            matches!(response, Response::Rejected { .. }),
            "{response:?}"
        )
    };
    for request in [Request::Models, Request::GoalStatus, Request::ContextStatus] {
        rejected(owner.dispatch(role, request)?);
    }
    assert!(owner.state()?.models.is_empty());
    owner.catalog = Some(|source| {
        let session = source.context("no test session")?;
        assert_eq!(session.file_name().unwrap(), "session.json");
        Ok((
            "local".into(),
            vec!["local".into()],
            json!({"local":{"context_window":400},"unknown":{"context_window":0}}),
        ))
    });
    rejected(owner.dispatch(role, Request::Models)?);
    owner
        .state()?
        .attach_history(path.clone(), dir.path().to_owned());
    rejected(owner.dispatch(role, Request::ContextStatus)?);
    let mut writer = crate::session_log::Writer::open(&path, dir.path())?;
    writer.commit(
        &[json!({"role":"user","content":"history row"})],
        &serde_json::Value::Null,
    )?;
    writer.record_usage(&json!({"resources":{"requests":1,"last_usage":{"input":100}}}))?;
    drop(writer);
    let snapshot = crate::session_log::inspect(&path)?;
    let Response::Models {
        current,
        models,
        caps,
    } = owner.dispatch(role, Request::Models)?
    else {
        anyhow::bail!("no model catalog")
    };
    assert_eq!(current, "local");
    assert_eq!(models, ["local"]);
    assert_eq!(caps["local"]["prior_input_percent"], 25);
    assert!(caps["unknown"].get("prior_input_percent").is_none());
    assert!(matches!(
        owner.dispatch(role, Request::ContextStatus)?,
        Response::ContextStatus { .. }
    ));
    assert_eq!(
        owner.dispatch(
            role,
            Request::Image {
                hash: "unlisted".into(),
                original: false,
                offset: 0
            }
        )?,
        Response::HistoryExpired
    );
    assert!(owner.state()?.controller.is_none());
    owner.catalog = Some(|_| anyhow::bail!("synthetic catalog unavailable"));
    rejected(owner.dispatch(role, Request::Models)?);
    assert_eq!(owner.state()?.models, models);
    owner.catalog = Some(|_| panic!("must not load a catalog after access ends"));
    owner.begin("private", true, None)?;
    let turn = owner.state()?.active_turn().unwrap();
    rejected(owner.dispatch(Access::Owner, Request::WaitTurn { turn })?);
    for request in [
        Request::Models,
        Request::ContextStatus,
        Request::History { before: None },
    ] {
        rejected(owner.dispatch(role, request)?);
    }
    owner.finish(0, &dir.path().join("inbox.json"))?;
    owner.state()?.foreground_share(None);
    rejected(owner.dispatch(role, Request::Models)?);
    assert_eq!(crate::session_log::inspect(&path)?, snapshot);
    Ok(())
}

#[test]
fn changing_the_goal_during_a_read_rejects_the_old_result() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let owner = SessionHost::open(dir.path(), None)?;
    let weak = std::sync::Arc::downgrade(&owner.state);
    owner.state()?.goal_reader(move || {
        weak.upgrade()
            .unwrap()
            .lock()
            .unwrap()
            .goal_reader(|| anyhow::bail!("fixture read failed"));
        Ok(None)
    });
    for _ in 0..2 {
        let response = owner.dispatch(Access::Owner, Request::GoalStatus)?;
        assert_eq!(
            response,
            Response::Rejected {
                reason: "session status unavailable".into()
            }
        );
        assert!(owner.state()?.controller.is_none());
    }
    owner.state()?.goal_reader(|| Ok(None));
    assert_eq!(
        owner.dispatch(Access::Owner, Request::GoalStatus)?,
        Response::GoalStatus { goal: None }
    );
    Ok(())
}
#[test]
fn finished_goal_sees_shared_followups_without_claiming_or_reordering_them() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let owner = SessionHost::open(dir.path(), None)?;
    owner.state()?.foreground_share(Some(Access::Control));
    owner.begin("goal", false, None)?;
    owner.state()?.set_goal_running(true);
    for (access, text) in [(Access::Control, "remote"), (Access::Owner, "local")] {
        let request = Request::Submit {
            input: input(text, Intent::FollowUp),
        };
        assert!(matches!(
            owner.dispatch(access, request)?,
            Response::Receipt { .. }
        ));
    }
    let inbox = dir.path().join("inbox");
    owner.finish(0, &inbox)?;
    for expected in ["remote", "local"] {
        assert!(owner.state()?.has_queued(Intent::FollowUp));
        let next = owner.claim_followup()?.unwrap();
        assert_eq!(next.text, expected);
        owner.begin(&next.text, false, Some(next.id))?;
        owner.finish(0, &inbox)?;
    }
    assert!(!owner.state()?.has_queued(Intent::FollowUp));
    Ok(())
}

#[test]
fn concurrent_guests_retry_once_and_claim_in_receipt_order() {
    let dir = tempfile::tempdir().unwrap();
    let host = std::sync::Mutex::new(Host::open(dir.path().join("journal")).unwrap());
    let barrier = std::sync::Barrier::new(8);
    let mut receipts = std::thread::scope(|scope| {
        (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let item = input("same content", Intent::FollowUp);
                    barrier.wait();
                    let first = host.lock().unwrap().submit(item.clone()).unwrap();
                    assert_eq!(host.lock().unwrap().submit(item.clone()).unwrap(), first);
                    (first.sequence, item.id)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    receipts.sort();
    let mut host = host.into_inner().unwrap();
    let claimed = host.claim(Intent::FollowUp, 8).unwrap();
    assert!(
        claimed
            .iter()
            .map(|item| item.id)
            .eq(receipts.iter().map(|(_, id)| *id))
    );
    assert!(host.claim(Intent::FollowUp, 8).unwrap().is_empty());
}

#[test]
fn simultaneous_restarts_grant_one_lease_and_keep_fifo_after_a_torn_append() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    const CHILD: &str = "I_TEST_SHARE_CRASH";
    if let Some(expected) = std::env::var_os(CHILD) {
        let path = std::env::current_dir().unwrap().join("queue");
        let mut host = Host::open(path.clone()).unwrap();
        assert_eq!(
            host.journal.entries[0].input.id.to_string(),
            expected.to_str().unwrap()
        );
        let item = host.claim(Intent::FollowUp, 1).unwrap().pop().unwrap();
        host.begin_turn(Some(item.id), false, "").unwrap();
        OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"partial")
            .unwrap();
        println!("LEASE_HELD");
        std::io::stdout().flush().unwrap();
        let mut release = String::new();
        std::io::stdin().read_line(&mut release).unwrap();
        std::process::exit(42);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue");
    let mut host = Host::open(path.clone()).unwrap();
    let items: Vec<_> = (0..8)
        .map(|i| input(&format!("job-{i}"), Intent::FollowUp))
        .collect();
    for item in &items {
        host.submit(item.clone()).unwrap();
    }
    drop(host);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "share::tests::simultaneous_restarts_grant_one_lease_and_keep_fifo_after_a_torn_append",
            "--nocapture",
        ])
        .env(CHILD, items[0].id.to_string())
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|line| line.unwrap().contains("LEASE_HELD")));
    assert!(Host::open(path.clone()).is_err());
    drop(child.stdin.take());
    assert_eq!(child.wait().unwrap().code(), Some(42));
    let barrier = std::sync::Barrier::new(8);
    let mut owners = std::thread::scope(|s| {
        let jobs: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    barrier.wait();
                    Host::open(path.clone())
                })
            })
            .collect();
        jobs.into_iter()
            .filter_map(|j| j.join().unwrap().ok())
            .collect::<Vec<_>>()
    });
    assert_eq!(owners.len(), 1);
    let mut owner = owners.pop().unwrap();
    assert_eq!(
        owner.submit(items[0].clone()).unwrap().delivery,
        Delivery::Interrupted
    );
    for (n, item) in items.iter().enumerate().skip(1) {
        assert_eq!(owner.submit(item.clone()).unwrap().sequence, n as u64 + 1);
    }
    assert_eq!(owner.claim(Intent::FollowUp, 8).unwrap(), items[1..]);
    drop(owner);
    assert!(
        Host::open(path)
            .unwrap()
            .claim(Intent::FollowUp, 8)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn low_privilege_events_advance_without_tool_details() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = Host::open(dir.path().join("journal")).unwrap();
    let start = host.cursor();
    host.emit(HostEvent::Tool {
        tool: json!({"type":"tool","name":"read","args":"private"}),
    })
    .unwrap();
    let after_call = host.cursor();
    host.emit(HostEvent::Tool {
        tool: json!({"type":"tool_result","text":"private"}),
    })
    .unwrap();
    {
        let access = Access::View;
        for cursor in [start, after_call] {
            let Response::Events {
                page:
                    Events::Page {
                        events,
                        cursor: end,
                    },
            } = host.request(access, Request::Events { cursor })
            else {
                panic!("missing events")
            };
            assert_eq!(end, host.cursor());
            assert_eq!(events.len(), usize::from(cursor == start));
            assert!(!serde_json::to_string(&events).unwrap().contains("private"));
        }
    }
    let Response::Events {
        page: Events::Page { events, .. },
    } = host.request(Access::Submit, Request::Events { cursor: start })
    else {
        panic!("missing control events")
    };
    assert_eq!(events.len(), 2);
    assert!(matches!(events[1].payload.as_ref(), HostEvent::Tool{tool} if tool["text"]=="private"));
}

#[test]
fn wait_turn_is_independent_of_event_retention_and_new_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = Host::open(dir.path().join("journal")).unwrap();
    let turn = host.start_turn().unwrap();
    let wait = || Request::WaitTurn { turn };
    assert_eq!(
        host.request(Access::Owner, wait()),
        Response::Turn { status: None }
    );
    host.finish_turn(turn, 7, &[]).unwrap();
    let cursor = host.cursor();
    for _ in 0..300 {
        host.emit(HostEvent::OutputEnd).unwrap();
    }
    assert!(matches!(
        host.events.page(cursor, Access::Owner),
        Events::SnapshotRequired { .. }
    ));
    host.start_turn().unwrap();
    assert_eq!(
        host.request(Access::Owner, wait()),
        Response::Turn { status: Some(7) }
    );
    assert!(matches!(
        host.request(Access::Control, wait()),
        Response::Rejected { .. }
    ));
}

#[test]
fn remote_steering_cannot_enter_an_unrelated_harness_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let owner = SessionHost::open(dir.path(), None)?;
    let inbox = dir.path().join("inbox.json");
    owner.begin("current", false, None)?;
    let turn = owner.state()?.active_turn().unwrap();
    let item = input("remote text", Intent::Steer { turn });
    let receipt = owner.state()?.submit(item.clone())?;
    crate::steering::start_turn(&inbox, false)?;
    let before = std::fs::read(&inbox)?;
    assert!(owner.deliver_steering(&inbox).is_err());
    assert_eq!(std::fs::read(&inbox)?, before);
    owner.finish(0, &inbox)?;
    assert_eq!(
        owner.state()?.submit(item)?,
        Receipt {
            delivery: Delivery::Interrupted,
            ..receipt
        }
    );
    Ok(())
}

#[test]
fn shared_tickets_bind_events_without_granting_steer_or_recovering_guest_text() -> Result<()> {
    use crate::steering;
    use i_protocol::harness::{Action, Boundary, HarnessEvent};

    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session.json");
    let inbox = steering::session_path(dir.path(), &session)?;
    let other = steering::session_path(dir.path(), &dir.path().join("other.json"))?;
    let owner = SessionHost::open(dir.path(), Some(&session))?;
    owner.state()?.foreground_share(Some(Access::Control));
    let prompt = input("guest follow-up", Intent::FollowUp);
    let receipt = |sequence, delivery| Response::Receipt {
        receipt: Receipt { sequence, delivery },
    };
    let submit = |access, item: &Input| {
        owner.dispatch(
            access,
            Request::Submit {
                input: item.clone(),
            },
        )
    };
    assert!(matches!(
        submit(Access::View, &prompt)?,
        Response::Rejected { .. }
    ));
    let queued = submit(Access::Control, &prompt)?;
    assert_eq!(queued, receipt(1, Delivery::Queued));
    assert_eq!(submit(Access::Control, &prompt)?, queued);
    assert_eq!(owner.claim_followup()?, Some(prompt.clone()));
    let (key, link) = owner
        .begin_linked(&prompt.text, false, Some(prompt.id))?
        .unwrap();
    let turn = owner.state()?.active_turn().unwrap();
    assert!(steering::begin_shared_task(&other, false, None, None, Some(&link)).is_err());
    assert!(!other.exists());
    assert!(
        steering::begin_shared_task(
            &inbox,
            false,
            None,
            Some((&session, &prompt.text)),
            Some(&link)
        )
        .is_err()
    );
    assert!(!inbox.exists());
    let task = steering::begin_shared_task(&inbox, false, None, None, Some(&link))?;
    let steer = input("owner correction", Intent::Steer { turn });
    assert!(matches!(
        submit(Access::Control, &steer)?,
        Response::Rejected { .. }
    ));
    assert_eq!(submit(Access::Owner, &steer)?, receipt(2, Delivery::Queued));
    assert!(owner.deliver_steering(&other).is_err());
    assert!(!other.exists());
    assert_eq!(
        owner.deliver_steering(&inbox)?,
        std::slice::from_ref(&steer)
    );
    assert_eq!(
        submit(Access::Owner, &steer)?,
        receipt(2, Delivery::Applied { turn })
    );
    assert!(owner.deliver_steering(&inbox)?.is_empty());
    let events = steering::timeline(&inbox)?;
    assert_eq!(
        events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [
            HarnessEvent::UserFollowUp,
            HarnessEvent::UserMessage,
            HarnessEvent::UserSteering
        ]
    );
    let session_id = steering::session_id(&session)?;
    assert!(
        events
            .iter()
            .all(|e| e.turn_id == task && e.session_id == session_id)
    );
    assert!(events[0].consumed && !events[2].consumed);
    for (event, item) in [(&events[0], &prompt), (&events[2], &steer)] {
        assert_eq!(
            event.event_id,
            steering_marker(Some(key), item.id).simple().to_string()
        );
    }
    let raw = std::fs::read_to_string(&inbox)?;
    assert!(!raw.contains(&prompt.text) && !raw.contains(&key.to_string()));
    assert_eq!(raw.matches(&steer.text).count(), 1);
    assert_ne!(
        steering::scheduler(&inbox)?.decide(Boundary::BeforeRetry),
        Action::Continue
    );
    owner.finish(0, &inbox)?;
    assert_eq!(
        submit(Access::Control, &prompt)?,
        receipt(1, Delivery::Completed { turn, status: 0 })
    );
    assert_eq!(
        submit(Access::Owner, &steer)?,
        receipt(2, Delivery::Interrupted)
    );
    assert!(steering::settle(&inbox, &session, false)?.is_empty());
    assert!(steering::pending(&inbox)?.is_empty());
    assert!(!std::fs::read_to_string(&inbox)?.contains(&steer.text));
    Ok(())
}

#[test]
fn steering_batch_commits_one_claim_and_one_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let owner = SessionHost::open(dir.path(), None).unwrap();
    let inbox = dir.path().join("inbox.json");
    let journal = dir.path().join("submissions.json");
    let (_, link) = owner.begin_linked("task", false, None).unwrap().unwrap();
    crate::steering::begin_shared_task(&inbox, false, None, None, Some(&link)).unwrap();
    let turn = owner.state().unwrap().active_turn().unwrap();
    let inputs = ["first", "second"].map(|text| input(text, Intent::Steer { turn }));
    for item in &inputs {
        owner.state().unwrap().submit(item.clone()).unwrap();
    }
    let before = std::fs::metadata(&journal).unwrap().len() as usize;
    assert_eq!(owner.deliver_steering(&inbox).unwrap(), inputs);
    assert!(owner.deliver_steering(&inbox).unwrap().is_empty());
    assert_eq!(
        std::fs::read(journal).unwrap()[before..]
            .iter()
            .filter(|&&b| b == b'\n')
            .count(),
        2
    );
    assert_eq!(
        crate::steering::take_pending(&inbox).unwrap(),
        ["first", "second"]
    );
    for item in inputs {
        assert_eq!(
            owner.state().unwrap().submit(item).unwrap().delivery,
            Delivery::Applied { turn }
        );
    }
}

#[test]
fn begin_turn_is_atomic_with_the_claimed_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut host = Host::open(path.clone()).unwrap();
    let prompt = input("first", Intent::FollowUp);
    host.submit(prompt.clone()).unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(host.begin_turn(Some(prompt.id), true, "").is_err());
    assert!(host.can_retry_begin());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!host.private_turn());
    assert_eq!(host.active_turn(), None);
    host.claim(Intent::FollowUp, 1).unwrap();
    let start = std::fs::metadata(&path).unwrap().len() as usize;
    let (turn, key) = host.begin_turn(Some(prompt.id), false, "").unwrap();
    assert!(!host.can_retry_begin());
    assert_eq!(turn, 1);
    assert!(key.is_some());
    assert_eq!(
        std::fs::read(path).unwrap()[start..]
            .iter()
            .filter(|&&b| b == b'\n')
            .count(),
        1
    );
    assert_eq!(
        host.submit(prompt).unwrap().delivery,
        Delivery::Applied { turn }
    );
}

#[cfg(unix)]
#[test]
fn redirected_share_paths_are_refused_without_altering_an_existing_queue() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let journal = dir.path().join("original");
    let entry = input("pending", Intent::FollowUp);
    let mut host = Host::open(journal.clone())?;
    host.submit(entry.clone())?;
    drop(host);
    let before = std::fs::read(&journal)?;
    let other = dir.path().join("other");
    let lock = other.with_extension("share-lock");
    for link in [&lock, &other] {
        std::os::unix::fs::symlink(&journal, link)?;
        let error = Host::open(other.clone())
            .err()
            .context("opened redirected path")?;
        assert_eq!(error.to_string(), "invalid share journal path");
        assert_eq!(std::fs::read(&journal)?, before);
        std::fs::remove_file(link)?;
        assert!(!other.try_exists()?);
        assert!(!lock.try_exists()?);
    }
    let mut original = Host::open(journal)?;
    assert_eq!(original.submit(entry)?.delivery, Delivery::Queued);
    assert_eq!(original.claim(Intent::FollowUp, 2)?.len(), 1);
    Ok(())
}

#[test]
fn uncertain_begin_requires_reopen_and_never_redispatches_the_claim() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("journal");
    let item = input("once", Intent::FollowUp);
    let mut host = Host::open(path.clone())?;
    host.submit(item.clone())?;
    host.claim(Intent::FollowUp, 1)?;
    let bytes = std::fs::read(&path)?;
    let cursor = host.cursor();
    // Simulate a previous append whose durability could not be established.
    host.store.uncertain = true;
    assert!(!host.can_retry_begin());
    let error = host.begin_turn(Some(item.id), false, "").unwrap_err();
    assert!(error.to_string().contains("reopen host"));
    assert_eq!(host.active_turn(), None);
    assert_eq!(host.cursor(), cursor);
    assert_eq!(std::fs::read(&path)?, bytes);
    drop(host);

    let mut reopened = Host::open(path)?;
    assert!(reopened.can_retry_begin());
    assert_eq!(reopened.submit(item)?.delivery, Delivery::Interrupted);
    assert!(reopened.claim(Intent::FollowUp, 1)?.is_empty());
    assert_eq!(reopened.start_turn()?, 1);
    Ok(())
}

#[test]
fn steering_recovery_requires_both_committed_marker_and_turn_key() {
    for applied in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let session = dir.path().join("session.json");
        let mut host = Host::open(journal.clone()).unwrap();
        let (turn, key) = host.begin_turn(None, false, "").unwrap();
        let saved = input("one", Intent::Steer { turn });
        let missing = input("two", Intent::Steer { turn });
        for item in [&saved, &missing] {
            host.submit(item.clone()).unwrap();
        }
        host.claim(Intent::Steer { turn }, 2).unwrap();
        if applied {
            host.commit(|j| j.apply(saved.id, turn, key)).unwrap();
        }
        let marker = steering_marker(key, saved.id);
        let mut writer = crate::session_log::Writer::open(&session, dir.path()).unwrap();
        writer.commit(&[json!({"role":"user","content":"one","_steering_id":marker.simple().to_string()}),
                json!({"role":"user","content":"two","_steering_id":missing.id.simple().to_string()})],&Value::Null).unwrap();
        writer
            .record_turn(
                &json!({"resources":{"requests":1}}),
                Some(&key.unwrap().to_string()),
            )
            .unwrap();
        drop(writer);
        drop(host);
        let mut host = Host::open_session(journal, Some(&session)).unwrap();
        assert_eq!(
            host.submit(saved).unwrap().delivery,
            Delivery::Completed { turn, status: 0 }
        );
        assert_eq!(
            host.submit(missing).unwrap().delivery,
            Delivery::Interrupted
        );
    }
}

#[cfg(unix)]
#[test]
fn host_releases_lock_even_while_a_duplicate_descriptor_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("journal");
    let host = Host::open(journal.clone()).unwrap();
    let duplicate = host._lease.0.try_clone().unwrap();
    assert!(Host::open(journal.clone()).is_err());
    drop(host);
    let next = Host::open(journal.clone()).unwrap();
    drop(duplicate);
    assert!(Host::open(journal).is_err());
    drop(next);
}

#[test]
fn restart_requires_an_exact_durable_completion_key_and_never_redispatches() {
    for matches in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let session = dir.path().join("session.json");
        let mut host = Host::open(journal.clone()).unwrap();
        let item = input("test", Intent::FollowUp);
        host.submit(item.clone()).unwrap();
        host.claim(Intent::FollowUp, 1).unwrap();
        let (turn, key) = host.begin_turn(Some(item.id), false, "").unwrap();
        let key = key.unwrap();
        let mut writer = crate::session_log::Writer::open(&session, dir.path()).unwrap();
        writer
            .commit(
                &[serde_json::json!({"role":"user","content":"test"})],
                &Value::Null,
            )
            .unwrap();
        let saved = if matches { key } else { item.id };
        writer
            .record_turn(
                &serde_json::json!({"resources":{"requests":1}}),
                Some(&saved.to_string()),
            )
            .unwrap();
        drop(writer);
        drop(host);
        let mut host = Host::open_session(journal, Some(&session)).unwrap();
        let expected = if matches {
            Delivery::Completed { turn, status: 0 }
        } else {
            Delivery::Interrupted
        };
        assert_eq!(host.submit(item).unwrap().delivery, expected);
        assert!(host.claim(Intent::FollowUp, 1).unwrap().is_empty());
    }
}

#[cfg(unix)]
#[test]
fn control_requires_live_owner_and_binds_decisions_to_one_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let mut host = Host::open(directory.path().join("journal")).unwrap();
    host.background = true;
    let turn = host.start_turn().unwrap();
    {
        let access = Access::View;
        assert!(matches!(
            host.request(access, Request::Control),
            Response::Rejected { .. }
        ));
        assert!(matches!(
            host.request(access, Request::Interrupt { turn }),
            Response::Rejected { .. }
        ));
    }
    assert!(matches!(
        host.request(Access::Submit, Request::Control),
        Response::Control { gate: None, .. }
    ));
    assert!(host.controller.is_none());
    let prompt = || Some("write".to_string());
    assert_eq!(host.approval(prompt()), Some(false));
    host.request(Access::Owner, Request::Control);
    assert_eq!(host.approval(prompt()), None);
    assert!(host.ask(&json!({"question":"overlap"})).is_err());
    let id = host.gate.as_ref().unwrap().0;
    assert!(matches!(
        host.request(Access::Submit, Request::Control),
        Response::Control { gate: None, .. }
    ));
    let allow = || Request::Decide { id, allow: true };
    assert!(matches!(
        host.request(Access::Submit, allow()),
        Response::Rejected { .. }
    ));
    assert_eq!(host.request(Access::Owner, allow()), Response::Accepted);
    assert!(matches!(
        host.request(Access::Owner, allow()),
        Response::Rejected { .. }
    ));
    assert_eq!(host.approval(None), Some(true));
    assert_eq!(host.approval(prompt()), None);
    assert!(matches!(
        host.request(Access::Owner, allow()),
        Response::Rejected { .. }
    ));
    host.controller = None;
    assert_eq!(host.approval(None), Some(false));
    host.end_turn(turn).unwrap();
    host.start_turn().unwrap();
    assert!(matches!(
        host.request(Access::Owner, Request::Interrupt { turn }),
        Response::Rejected { .. }
    ));
    assert!(!host.take_interrupt());
}

#[test]
fn background_decision_has_one_winner_and_expires_at_turn_end() {
    let directory = tempfile::tempdir().unwrap();
    let mut host = Host::open(directory.path().join("journal")).unwrap();
    host.background = true;
    let turn = host.start_turn().unwrap();
    let spec = json!({"question":"Route?","options":["Short","Scenic"]});
    host.ask(&spec).unwrap();
    let id = serde_json::from_value(host.question.as_ref().unwrap()["id"].clone()).unwrap();
    let reply = || Request::Answer {
        id,
        text: "B: quiet".into(),
    };
    assert!(matches!(
        host.request(Access::View, reply()),
        Response::Rejected { .. }
    ));
    assert_eq!(
        host.request(Access::Submit, reply()),
        Response::AnswerAccepted
    );
    assert!(matches!(
        host.request(Access::Owner, reply()),
        Response::Rejected { .. }
    ));
    assert_eq!(host.take_reply(), Some(json!({"choice":1,"text":"quiet"})));
    host.ask(&spec).unwrap();
    assert!(matches!(
        host.request(Access::Owner, reply()),
        Response::Rejected { .. }
    ));
    host.end_turn(turn).unwrap();
    assert!(matches!(
        host.request(Access::Owner, Request::Status),
        Response::Status { question: None, .. }
    ));
    host.begin_turn(None, true, "").unwrap();
    assert!(host.ask(&spec).is_err());
}

#[test]
fn finished_work_frees_capacity_without_replaying_a_duplicate() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("submissions.json");
    let mut host = Host::open(path.clone()).unwrap();
    host.foreground_share(Some(Access::Submit));
    host.models.push("old".into());
    let mut first = input("first", Intent::FollowUp);
    first.model = Some("old".into());
    host.submit(first.clone()).unwrap();
    host.commit(|journal| {
        journal.entries[0].receipt.delivery = Delivery::Interrupted;
        for _ in 1..MAX_SUBMISSIONS {
            let mut row = journal.entries[0].clone();
            std::sync::Arc::make_mut(&mut row.input).id = uuid::Uuid::new_v4();
            journal.entries.push(row);
        }
        Ok(())
    })
    .unwrap();
    host.foreground_share(None);
    let next = input("next", Intent::FollowUp);
    host.submit(next.clone()).unwrap();
    drop(host);
    let mut host = Host::open(path).unwrap();
    let lookup = || Request::Lookup { id: first.id };
    assert!(matches!(
        host.request(Access::View, lookup()),
        Response::Rejected { .. }
    ));
    assert!(matches!(
        host.request(Access::Submit, lookup()),
        Response::Receipt {
            receipt: Receipt {
                delivery: Delivery::Interrupted,
                ..
            }
        }
    ));
    assert!(
        host.submit(Input {
            model: None,
            ..first.clone()
        })
        .is_err()
    );
    assert_eq!(host.submit(first).unwrap().delivery, Delivery::Interrupted);
    assert_eq!(host.claim(Intent::FollowUp, 2).unwrap(), vec![next]);
}

#[test]
fn restores_waiting_followups_but_never_replays_claimed_work_or_stale_steering() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("submissions.json");
    let mut host = Host::open(path.clone()).unwrap();
    assert!(Host::open(path.clone()).is_err());
    let running = input("first", Intent::FollowUp);
    let waiting = input("second", Intent::FollowUp);
    host.submit(running.clone()).unwrap();
    host.submit(waiting.clone()).unwrap();
    assert_eq!(
        host.claim(Intent::FollowUp, 1).unwrap(),
        std::slice::from_ref(&running)
    );
    let turn = host.start_turn().unwrap();
    let steer = input("old turn only", Intent::Steer { turn });
    host.submit(steer.clone()).unwrap();
    let before = host.cursor();
    drop(host);

    let mut host = Host::open(path).unwrap();
    assert_eq!(
        host.submit(running).unwrap().delivery,
        Delivery::Interrupted
    );
    assert_eq!(host.submit(steer).unwrap().delivery, Delivery::Interrupted);
    assert_eq!(
        host.claim(Intent::FollowUp, 2).unwrap(),
        std::slice::from_ref(&waiting)
    );
    let (later, _) = host.begin_turn(Some(waiting.id), false, "").unwrap();
    assert!(later > turn);
    assert!(
        host.submit(input("too late", Intent::Steer { turn }))
            .is_err()
    );
    assert_eq!(
        host.submit(waiting).unwrap().delivery,
        Delivery::Applied { turn: later }
    );
    assert!(matches!(
        host.events.page(before, Access::Owner),
        Events::SnapshotRequired { .. }
    ));
}

#[test]
fn private_turn_is_absent_from_the_event_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = Host::open(dir.path().join("submissions.json")).unwrap();
    let cursor = host.cursor();
    let (turn, _) = host.begin_turn(None, true, "private prompt").unwrap();
    assert!(matches!(
        host.request(Access::Owner, Request::Status),
        Response::Status {
            active_turn: None,
            question: None,
            ..
        }
    ));
    assert!(matches!(
        host.request(Access::Owner, Request::WaitTurn { turn }),
        Response::Rejected { .. }
    ));
    host.emit(HostEvent::output(b"secret")).unwrap();
    assert_eq!(host.cursor(), cursor);
    host.end_turn(turn).unwrap();
    assert_eq!(host.cursor(), cursor);
    assert_ne!(
        host.emit(HostEvent::User {
            user: "public".into()
        })
        .unwrap(),
        cursor
    );
}

#[test]
fn rejected_submissions_leave_the_next_sequence_and_pending_input_intact() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("journal");
    let mut host = Host::open(path.clone())?;
    let first = input("first", Intent::FollowUp);
    assert_eq!(host.submit(first.clone())?.sequence, 1);
    let turn = host.start_turn()?;
    let saved = std::fs::read(&path)?;
    let mut item = input("second\n\tline", Intent::FollowUp);
    let model = "local-model".to_owned();
    let png = "iVBORw0KGgo=".to_owned();
    host.models.push(model.clone());
    for (model, png) in [(Some(model.clone()), None), (None, Some(png.clone()))] {
        assert!(
            host.submit(Input {
                model,
                png,
                ..item.clone()
            })
            .is_err()
        );
    }
    host.foreground_share(Some(Access::Control));
    host.models.push(model.clone());
    let steer = Intent::Steer { turn };
    for invalid in [
        Input {
            id: uuid::Uuid::nil(),
            ..item.clone()
        },
        Input {
            text: " \n\t".into(),
            ..item.clone()
        },
        Input {
            text: "x".repeat(MAX_INPUT_BYTES + 1),
            ..item.clone()
        },
        Input {
            text: " \t/status".into(),
            ..item.clone()
        },
        Input {
            text: "line\rbreak".into(),
            ..item.clone()
        },
        Input {
            model: Some("not-listed".into()),
            ..item.clone()
        },
        Input {
            model: Some(model.clone()),
            intent: steer,
            ..item.clone()
        },
        Input {
            png: Some(png.clone()),
            intent: steer,
            ..item.clone()
        },
        Input {
            png: Some("!".into()),
            ..item.clone()
        },
        Input {
            png: Some("bm90IFBORw==".into()),
            ..item.clone()
        },
        Input {
            png: Some("x".repeat(360001)),
            ..item.clone()
        },
    ] {
        assert!(host.submit(invalid).is_err());
    }
    assert!(!host.has_queued(steer));
    assert!(host.claim(Intent::FollowUp, 1).is_err());
    assert_eq!(std::fs::read(&path)?, saved);
    host.end_turn(turn)?;
    item.png = Some(png);
    item.model = Some(model);
    let queued = host.submit(item.clone())?;
    assert_eq!(queued.sequence, 2);
    assert!(host.claim(Intent::FollowUp, 0)?.is_empty());
    assert_eq!(
        host.claim(Intent::FollowUp, 1)?,
        std::slice::from_ref(&first)
    );
    drop(host);
    let mut host = Host::open(path)?;
    assert_eq!(host.submit(first)?.delivery, Delivery::Interrupted);
    assert_eq!(host.submit(item)?.delivery, Delivery::Interrupted);
    assert!(host.claim(Intent::FollowUp, 1)?.is_empty());
    assert_eq!(host.submit(input("new", Intent::FollowUp))?.sequence, 3);
    Ok(())
}

#[test]
fn rebind_returns_retired_attachment_receipts_without_restoring_control() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("journal");
    let mut host = Host::open(path.clone())?;
    let mut item = input("preview", Intent::FollowUp);
    item.png = Some("iVBORw0KGgo=".into());
    item.model = Some("local-model".into());
    let submit = |host: &mut Host| {
        host.request(
            Access::Control,
            Request::Submit {
                input: item.clone(),
            },
        )
    };
    host.foreground_share(Some(Access::Control));
    host.models.push("local-model".into());
    assert!(matches!(submit(&mut host), Response::Receipt { .. }));
    host.foreground_share(None);
    assert!(matches!(submit(&mut host), Response::Rejected { .. }));
    host.foreground_share(Some(Access::Control));
    assert!(matches!(submit(&mut host), Response::Receipt { .. }));
    assert!(!host.take_control_task(item.id));
    assert_eq!(host.claim(Intent::FollowUp, 1)?, [item.clone()]);
    let (turn, _) = host.begin_turn(Some(item.id), false, "")?;
    host.finish_turn(turn, 7, &[])?;
    let next = input("next", Intent::FollowUp);
    assert_eq!(host.submit(next)?.sequence, 2);
    assert_eq!(host.journal.recent.len(), 1);
    drop(host);
    let mut host = Host::open(path.clone())?;
    host.foreground_share(Some(Access::Control));
    let saved = std::fs::read(&path)?;
    let receipt = Receipt {
        sequence: 1,
        delivery: Delivery::Completed { turn, status: 7 },
    };
    assert_eq!(submit(&mut host), Response::Receipt { receipt });
    assert!(!host.take_control_task(item.id));
    assert!(
        host.submit(Input {
            png: None,
            ..item.clone()
        })
        .is_err()
    );
    let lookup = || Request::Lookup { id: item.id };
    assert_eq!(
        host.request(Access::Submit, lookup()),
        Response::Receipt { receipt }
    );
    assert!(matches!(
        host.request(Access::View, lookup()),
        Response::Rejected { .. }
    ));
    assert!(host.claim(Intent::FollowUp, 1)?.is_empty());
    assert_eq!(std::fs::read(path)?, saved);
    Ok(())
}

#[test]
fn detached_queue_cannot_cross_into_an_interactive_host() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("submissions.json");
    let mut host = Host::open(path.clone()).unwrap();
    host.background = true;
    let queued = input("remote", Intent::FollowUp);
    host.submit(queued.clone()).unwrap();
    drop(host);
    let mut host = Host::open(path).unwrap();
    assert!(host.claim(Intent::FollowUp, 1).unwrap().is_empty());
    assert_eq!(host.submit(queued).unwrap().delivery, Delivery::Interrupted);
}

#[test]
fn read_only_guest_cannot_submit_and_frames_are_bounded() {
    let directory = tempfile::tempdir().unwrap();
    let mut host = Host::open(directory.path().join("submissions.json")).unwrap();
    let prompt = input("guest message", Intent::FollowUp);
    let request = Request::Submit { input: prompt };
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &request).unwrap();
    assert!(matches!(
        host.request(Access::View, read_frame(&bytes[..]).unwrap()),
        Response::Rejected { .. }
    ));
    assert!(host.claim(Intent::FollowUp, 1).unwrap().is_empty());
    assert!(read_frame::<Request>(&u32::MAX.to_be_bytes()[..]).is_err());
}

#[cfg(unix)]
#[test]
fn killed_host_reconnects_without_replaying_claimed_input() -> Result<()> {
    use std::{fs, process::Command, time::Duration};
    const ROOT: &str = "I_TEST_KILLED_HOST_DIR";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = std::path::PathBuf::from(root);
        let server = host::SessionHost::open(&root.join("share"), None)?;
        let mut host = server.state()?;
        let inputs: Vec<Input> = serde_json::from_slice(&fs::read(root.join("inputs"))?)?;
        host.foreground_share(Some(Access::Control));
        host.models.push("fixture".into());
        for item in inputs {
            host.submit(item)?;
        }
        assert_eq!(host.claim(Intent::FollowUp, 1)?.len(), 1);
        host.start_turn()?;
        fs::write(root.join("ready"), b"")?;
        std::thread::sleep(Duration::from_secs(30));
        panic!("host was not killed");
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("share");
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    let mut inputs = ["running", "second", "third"].map(|s| input(s, Intent::FollowUp));
    inputs[0].model = Some("fixture".into());
    inputs[1].png = Some("iVBORw0KGgo=".into());
    fs::write(dir.path().join("inputs"), serde_json::to_vec(&inputs)?)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("killed_host_reconnects_without_replaying_claimed_input")
        .env(ROOT, dir.path())
        .spawn()?;
    let ready = dir.path().join("ready");
    for _ in 0..500 {
        if ready.exists() || child.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill()?;
    assert!(!child.wait()?.success());
    assert!(ready.exists());
    let restarted = local::LocalHost::bind(&path)?;
    let client = local::LocalClient::discover(&path)?;
    // A restarted console can have different approval settings. Even queued
    // work must remain interrupted when a client retries the old IDs.
    for (index, item) in inputs.into_iter().enumerate() {
        let response = client.request(Request::Submit {
            input: item.clone(),
        })?;
        assert!(
            matches!(response, Response::Receipt { receipt } if receipt.delivery == Delivery::Interrupted && receipt.sequence == index as u64 + 1)
        );
        if index < 2 {
            let mut changed = item.clone();
            changed.model = None;
            changed.png = None;
            assert!(matches!(
                client.request(Request::Submit { input: changed })?,
                Response::Rejected { .. }
            ));
            let fresh = Input {
                id: uuid::Uuid::new_v4(),
                ..item
            };
            assert!(matches!(
                client.request(Request::Submit { input: fresh })?,
                Response::Rejected { .. }
            ));
        }
    }
    assert!(restarted.state()?.claim(Intent::FollowUp, 3)?.is_empty());
    let fresh = input("second", Intent::FollowUp);
    client.request(Request::Submit {
        input: fresh.clone(),
    })?;
    assert_eq!(restarted.state()?.claim(Intent::FollowUp, 3)?, [fresh]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn concurrent_reconnects_share_one_receipt_even_after_claim() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("share");
    let server = local::LocalHost::bind(&path)?;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let wakes = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = wakes.clone();
    server.state()?.on_wake(false, move || {
        counter.fetch_add(1, Ordering::Relaxed);
    });
    let item = input("one logical submission", Intent::FollowUp);
    let send = || -> Result<Receipt> {
        let client = local::LocalClient::discover(&path)?;
        let Response::Receipt { receipt } = client.request(Request::Submit {
            input: item.clone(),
        })?
        else {
            anyhow::bail!("missing receipt")
        };
        Ok(receipt)
    };
    let barrier = std::sync::Barrier::new(4);
    let receipts = std::thread::scope(|scope| {
        let clients = std::array::from_fn::<_, 4, _>(|_| {
            scope.spawn(|| {
                barrier.wait();
                send()
            })
        });
        clients.map(|client| client.join().unwrap().unwrap())
    });
    assert!(receipts.iter().all(|r| *r == receipts[0]));
    assert_eq!(receipts[0].delivery, Delivery::Queued);
    assert_eq!(
        server.state()?.claim(Intent::FollowUp, 4)?,
        std::slice::from_ref(&item)
    );
    let claimed = send()?;
    assert_eq!(claimed.sequence, receipts[0].sequence);
    assert_eq!(claimed.delivery, Delivery::Claimed);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(server.state()?.claim(Intent::FollowUp, 4)?.is_empty());
    Ok(())
}

#[cfg(unix)]
#[test]
fn two_unix_clients_submit_in_host_order_and_read_the_same_event() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("share");
    let server = local::LocalHost::bind(&path).unwrap();
    assert!(local::LocalHost::bind(&path).is_err());
    let cursor = server.state().unwrap().cursor();
    let turn = server.state().unwrap().start_turn().unwrap();
    let a = input("from A", Intent::Steer { turn });
    let b = input("from B", Intent::Steer { turn });
    let submit = |prompt: Input| {
        let client = local::LocalClient::discover(&path).unwrap();
        let request = || Request::Submit {
            input: prompt.clone(),
        };
        let response = client.request(request()).unwrap();
        assert_eq!(client.request(request()).unwrap(), response);
        let Response::Receipt { receipt } = response else {
            panic!("{response:?}")
        };
        receipt.sequence
    };
    let (a_seq, b_seq) = std::thread::scope(|scope| {
        let first = scope.spawn(|| submit(a.clone()));
        let second = scope.spawn(|| submit(b.clone()));
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_ne!(a_seq, b_seq);
    let expected = if a_seq < b_seq { [a, b] } else { [b, a] };
    let mut host = server.state().unwrap();
    assert_eq!(host.claim(Intent::Steer { turn }, 8).unwrap(), expected);
    host.emit(HostEvent::Tool {
        tool: json!({"type":"tool_result","text":"shared result"}),
    })
    .unwrap();
    drop(host);
    let events = || {
        local::LocalClient::discover(&path)
            .unwrap()
            .request(Request::Events { cursor })
            .unwrap()
    };
    let first = events();
    assert_eq!(first, events());
    assert!(
        matches!(first, Response::Events {page: Events::Page { events, .. }} if events.len()==2
                && matches!(&*events[0].payload,HostEvent::Started{start,..} if *start==turn)
                && matches!(&*events[1].payload,HostEvent::Tool{tool} if tool["text"]=="shared result"))
    );
    drop(server);
    assert!(local::LocalClient::discover(&path).is_err());
}

#[cfg(unix)]
#[test]
fn control_task_grant_is_fresh_single_use_and_never_restored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut host = Host::open(path.clone()).unwrap();
    let submit = |host: &mut Host, access, item: &Input| {
        assert!(matches!(
            host.request(
                access,
                Request::Submit {
                    input: item.clone()
                }
            ),
            Response::Receipt { .. }
        ));
    };
    let item = || input("task", Intent::FollowUp);
    let write = item();
    host.foreground_share(Some(Access::Submit));
    submit(&mut host, Access::Submit, &write);
    host.foreground_share(Some(Access::Control));
    submit(&mut host, Access::Control, &write);
    assert!(!host.take_control_task(write.id));
    let control = item();
    submit(&mut host, Access::Control, &control);
    assert!(host.take_control_task(control.id));
    submit(&mut host, Access::Control, &control);
    assert!(!host.take_control_task(control.id));
    let revoked = item();
    submit(&mut host, Access::Control, &revoked);
    host.revoke_control_tasks();
    assert!(!host.take_control_task(revoked.id));
    let pending = item();
    submit(&mut host, Access::Control, &pending);
    drop(host);
    let mut host = Host::open(path).unwrap();
    host.foreground_share(Some(Access::Control));
    assert!(!host.take_control_task(pending.id));
}

#[cfg(unix)]
#[test]
fn foreground_grant_limits_queue_and_preserves_local_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = Host::open(dir.path().join("journal")).unwrap();
    let submit = || Request::Submit {
        input: input("remote", Intent::FollowUp),
    };
    assert!(matches!(
        host.request(Access::Submit, submit()),
        Response::Rejected { .. }
    ));
    host.foreground_share(Some(Access::Submit));
    assert!(matches!(
        host.request(Access::Submit, submit()),
        Response::Receipt { .. }
    ));
    assert!(matches!(
        host.request(Access::Control, Request::Control),
        Response::Rejected { .. }
    ));
    assert!(matches!(
        host.request(Access::Submit, Request::Control),
        Response::Control { gate: None, .. }
    ));
    host.start_turn().unwrap();
    host.ask(&json!({"question":"where?"})).unwrap();
    assert_eq!(
        host.local_reply(json!({"text":"home"})),
        json!({"text":"home"})
    );
    assert!(host.question.is_none());
    assert!(!host.can_offer_approval());
    host.foreground_share(Some(Access::Control));
    assert!(!host.can_offer_approval());
    assert_eq!(host.approval(Some("offline".into())), None);
    assert!(matches!(
        host.request(Access::Control, Request::Control),
        Response::Control { .. }
    ));
    assert!(host.can_offer_approval());
    assert_eq!(host.approval(Some("operation".into())), None);
    let id = host.gate.as_ref().unwrap().0;
    assert!(!host.local_approval(false));
    assert!(matches!(
        host.request(Access::Control, Request::Decide { id, allow: true }),
        Response::Rejected { .. }
    ));
    host.foreground_share(None);
    assert!(matches!(
        host.request(Access::Control, submit()),
        Response::Rejected { .. }
    ));
}
