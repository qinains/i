//! Only the owning console may schedule a follow-up. Unclaimed entries from a
//! previous process are reviewable drafts, never work for a new worker.
use super::{Inbox, change};
use anyhow::{Context, Result, ensure};
use i_protocol::harness::HarnessEvent;
use serde_json::json;
use std::path::Path;

pub fn enqueue(path: &Path, text: &str) -> Result<String> {
    ensure!(!text.trim().is_empty(), "empty follow-up");
    let id = uuid::Uuid::new_v4().simple().to_string();
    super::save_input(path, &id, |inbox| {
        inbox.publish(HarnessEvent::UserFollowUp, Some(&id), None, None)?;
        inbox
            .followups
            .push(json!({"id":id,"text":text,"local":true}));
        Ok(true)
    })?;
    Ok(id)
}

fn position(inbox: &Inbox, id: &str) -> Result<usize> {
    inbox
        .followups
        .iter()
        .position(|row| row["id"] == id)
        .context("follow-up is no longer queued")
}

pub enum Edit<'a> {
    Replace(&'a str),
    Before(&'a str),
    Drop,
}

pub fn edit(path: &Path, id: &str, action: Edit<'_>) -> Result<()> {
    let receipt = uuid::Uuid::new_v4().simple().to_string();
    super::save_input(path, &receipt, |inbox| {
        let index = position(inbox, id)?;
        let kind = match action {
            Edit::Replace(text) => {
                ensure!(!text.trim().is_empty(), "empty follow-up");
                inbox.followups[index]["text"] = json!(text);
                HarnessEvent::UserFollowUpEdited
            }
            Edit::Before(other) => {
                let target = position(inbox, other)?;
                let row = inbox.followups.remove(index);
                inbox
                    .followups
                    .insert(target - usize::from(index < target), row);
                HarnessEvent::UserFollowUpEdited
            }
            Edit::Drop => {
                inbox.followups.remove(index);
                inbox.consume(id);
                HarnessEvent::UserFollowUpDropped
            }
        };
        inbox.publish(kind, Some(&receipt), Some(id), None)?;
        Ok(true)
    })
    .map(drop)
}

/// Keep the in-flight task recoverable across the gap between spawn and
/// checkpoint. A committed request is not an invitation to replay it.
pub fn dispatch(path: &Path, id: &str, text: &str) -> Result<()> {
    change(path, |inbox| {
        let index = position(inbox, id)?;
        ensure!(
            index == 0 && inbox.followups[index]["text"] == text,
            "queued request changed"
        );
        let mut row = inbox.followups.remove(index);
        row["dispatched"] = json!(true);
        inbox.held.push(row);
        inbox.consume(id);
        Ok(((), true))
    })
}

/// Only an explicit /exit may discard waiting follow-ups. A failure, crash
/// or interruption must leave them in the same order for manual review.
pub fn close(path: &Path, discard: bool) -> Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    change(path, |inbox| Ok(((), close_pending(inbox, discard)?)))
}

pub(super) fn close_pending(inbox: &mut Inbox, discard: bool) -> Result<bool> {
    let rows = std::mem::take(&mut inbox.followups);
    let changed = !rows.is_empty();
    for row in rows {
        let id = row["id"].as_str().context("missing queued request ID")?;
        inbox.consume(id);
        if discard {
            inbox.publish(HarnessEvent::UserFollowUpDropped, None, Some(id), None)?;
        } else {
            inbox.held.push(row);
        }
    }
    Ok(changed)
}

#[test]
fn committed_and_held_followups_survive_an_interrupted_dispatch_without_replay() -> Result<()> {
    use super::{has_pending, settle, timeline};
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let session = dir.path().join("session.json");
    close(&inbox, false)?;
    assert!(!inbox.exists());
    assert!(enqueue(&inbox, "  ").is_err());
    let first = enqueue(&inbox, "first")?;
    let second = enqueue(&inbox, "second")?;
    let dropped = enqueue(&inbox, "drop me")?;
    edit(&inbox, &second, Edit::Before(&first))?;
    edit(&inbox, &second, Edit::Replace("now first"))?;
    edit(&inbox, &dropped, Edit::Drop)?;
    let saved = std::fs::read(&inbox)?;
    assert!(edit(&inbox, &first, Edit::Before(&dropped)).is_err());
    assert!(edit(&inbox, &first, Edit::Replace(" ")).is_err());
    assert!(dispatch(&inbox, &first, "first").is_err());
    assert!(dispatch(&inbox, &second, "stale").is_err());
    assert_eq!(std::fs::read(&inbox)?, saved);
    dispatch(&inbox, &second, "now first")?;
    assert!(dispatch(&inbox, &second, "now first").is_err());
    assert!(!has_pending(&inbox)?);
    let pending = settle(&inbox, &session, false)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["id"], second);
    let (_, admission) = super::begin_console_task(
        &inbox,
        false,
        None,
        Some((&session, "now first")),
        None,
        &[second],
    )?;
    crate::state::atomic(
        &session,
        &json!({
            "workspace":dir.path(),"version":1,"messages":[
                {"role":"user","_i_local_input":true,"_i_admission_id":admission,"content":"now first"}
            ]
        }),
    )?;
    assert!(settle(&inbox, &session, false)?.is_empty());
    dispatch(&inbox, &first, "first")?;
    let unstarted = enqueue(&inbox, "next")?;
    close(&inbox, false)?;
    close(&inbox, false)?;
    let held = settle(&inbox, &session, false)?;
    assert_eq!(held.len(), 2);
    assert_eq!(held[0]["id"], first);
    assert_eq!(held[1]["id"], unstarted);
    let last = enqueue(&inbox, "private text must never appear in timeline")?;
    close(&inbox, true)?;
    let events = timeline(&inbox)?;
    assert!(events.iter().all(|e| e.consumed));
    assert!(!serde_json::to_string(&events)?.contains("private text"));
    let event = events.last().unwrap();
    assert_eq!(event.kind, HarnessEvent::UserFollowUpDropped);
    assert_eq!(event.call_id.as_deref(), Some(last.as_str()));
    assert_eq!(held, settle(&inbox, &session, false)?);
    Ok(())
}

#[test]
fn recovery_commits_the_turn_and_followups_together_or_neither() -> Result<()> {
    use super::{begin_console_task, enqueue_local, recover_inputs, timeline};
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let session = dir.path().join("session.json");
    assert!(recover_inputs(&inbox, &session)?.is_empty());
    assert!(!inbox.exists());
    let (_, admission) =
        begin_console_task(&inbox, false, None, Some((&session, "original")), None, &[])?;
    let (change, _) = enqueue_local(&inbox, "amend")?;
    let first = enqueue(&inbox, "first")?;
    let second = enqueue(&inbox, "second")?;
    edit(&inbox, &second, Edit::Before(&first))?;
    let before = std::fs::read(&inbox)?;
    std::fs::write(&session, b"broken")?;
    assert!(recover_inputs(&inbox, &session).is_err());
    assert_eq!(std::fs::read(&inbox)?, before);
    crate::state::atomic(
        &session,
        &json!({
            "version":1,"workspace":dir.path(),"messages":[
                {"role":"user","_i_local_input":true,"_i_admission_id":admission,"content":"original"}
            ]
        }),
    )?;
    let rows = recover_inputs(&inbox, &session)?;
    let ids: Vec<_> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [change, second, first]);
    let events = timeline(&inbox)?;
    let consumed: Vec<_> = events
        .iter()
        .filter(|e| e.kind == HarnessEvent::UserFollowUp)
        .map(|e| e.consumed)
        .collect();
    assert_eq!(consumed, [true, true]);
    assert_eq!(recover_inputs(&inbox, &session)?, rows);
    let last = enqueue(&inbox, "after restart")?;
    let again = recover_inputs(&inbox, &session)?;
    assert_eq!(again.len(), 4);
    assert_eq!(again[3]["id"], last);
    assert_eq!(recover_inputs(&inbox, &session)?, again);
    Ok(())
}
