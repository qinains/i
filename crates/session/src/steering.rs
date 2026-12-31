use super::{session_log::index::Index, state};
use anyhow::{Context, Result, ensure};
use i_protocol::harness::HarnessEvent as E;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    path::{Path, PathBuf},
};

pub const INBOX_ENV: &str = "I_CONSOLE_STEERING_INBOX";
pub const EXPECTED_TURN: &str = "_i_expected_turn";
pub const EXPECTED_EPOCH: &str = "_i_expected_epoch";
pub const EPOCH_ENV: &str = "I_HARNESS_WORKER_EPOCH";

#[derive(Debug)]
pub struct TurnFinishing;

impl std::fmt::Display for TurnFinishing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("turn is finishing; input not sent, retry after completion or use /queue")
    }
}

impl std::error::Error for TurnFinishing {}

/// A local input failed to reach a confirmed inbox commit. Not a review ID:
/// only persisted held rows can be transferred into a later admission.
#[derive(Debug)]
pub struct UnconfirmedInput(String);

impl std::fmt::Display for UnconfirmedInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "input @{:.8} not confirmed", self.0)
    }
}

#[cfg(unix)]
pub fn wake_path(turn: &str) -> Option<PathBuf> {
    let id = uuid::Uuid::parse_str(turn).ok()?.simple();
    Some(std::env::temp_dir().join(format!("i-{id}.wake")))
}

#[cfg(unix)]
fn retire_wake(turn: uuid::Uuid) {
    use std::os::unix::{fs::FileTypeExt, net::UnixDatagram};
    // Drop cannot run after SIGKILL. Never unlink a live socket or a replacement file.
    if let Some(path) = wake_path(&turn.to_string())
        && fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket())
        && let Ok(probe) = UnixDatagram::unbound()
        && probe
            .connect(&path)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)
    {
        let _ = fs::remove_file(path);
    }
}

mod events;
pub mod host;
pub use events::{
    TURN_ENV, ToolAdmission, begin_console_task, begin_shared_task, begin_task, begin_turn,
    begin_worker, commit_goal, confirm_current, current_scheduler, publish, record_async_question,
    record_current, record_fleet, record_question, scheduler, seal_current_reply, stamp_current,
    timeline,
};
pub mod followups;
pub use events::saved_tool_event;

const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Inbox {
    #[serde(default)]
    host: host::Ledger,
    events: events::Timeline,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    admission: Option<Value>,
    items: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    held: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    followups: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_epoch: Option<u64>,
    #[serde(default)]
    sealed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    share_turn: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<uuid::Uuid>,
}

impl Inbox {
    fn admit_input(&self) -> Result<()> {
        ensure!(!self.sealed, TurnFinishing);
        Ok(())
    }

    fn check_turn(&self) -> Result<()> {
        let expected = json!(self.turn);
        ensure!(
            (self.revision.is_none() || self.revision == self.turn)
                && self.items.iter().all(|item| item["turn"] == expected),
            "steering belongs to a different turn"
        );
        Ok(())
    }
}

pub fn session_id(session: &Path) -> Result<String> {
    let path = std::path::absolute(session)?;
    let parent = path.parent().context("missing session directory")?;
    let resolved = dunce::canonicalize(parent)
        .unwrap_or_else(|_| parent.to_owned())
        .join(path.file_name().context("missing session name")?);
    Ok(format!(
        "{:x}",
        Sha256::digest(resolved.as_os_str().as_encoded_bytes())
    ))
}

/// Keep prompts outside the workspace even for an explicit --session path.
pub fn session_path(store: &Path, session: &Path) -> Result<PathBuf> {
    let key = session_id(session)?;
    let dir = state::workspace_state(store, "steering")?;
    state::storage::stage(|| Ok(fs::create_dir_all(&dir)?))?;
    let path = dir.join(format!("{key}.json"));
    ensure!(!path.is_symlink(), "invalid steering inbox");
    Ok(path)
}

/// Claim only after Share has decided that this console is an owner, not a guest.
pub fn claim(path: &Path) -> Result<File> {
    let lease = path.with_extension("owner");
    ensure!(!lease.is_symlink(), "invalid steering lease");
    let file = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lease)?;
    file.try_lock().context("session already has a console")?;
    Ok(file)
}

/// Only an explicit continuation may inherit live input from the preceding worker.
pub fn start_turn(path: &Path, continuation: bool) -> Result<()> {
    begin_turn(path, continuation, None).map(drop)
}

fn load(path: &Path) -> Result<Inbox> {
    let mut inbox: Inbox = if path.try_exists()? {
        serde_json::from_slice(&state::read_bounded(path, MAX_BYTES)?)?
    } else {
        Inbox::default()
    };
    inbox.bind_events(path)?;
    if std::env::var_os(INBOX_ENV).as_deref() == Some(path.as_os_str())
        && let Some(turn) = std::env::var_os(TURN_ENV)
    {
        let expected = turn.to_str().context("invalid worker turn")?.parse()?;
        inbox.check_worker(expected, current_epoch()?)?;
    }
    Ok(inbox)
}

pub fn current_epoch() -> Result<Option<u64>> {
    std::env::var_os(EPOCH_ENV)
        .map(|s| Ok(s.to_str().context("invalid worker epoch")?.parse()?))
        .transpose()
}

// Hold only during a local journal mutation. Cancellation may still save
// receipts, but retirement and the next launch must serialize with the write.
pub(crate) fn checkpoint_guard() -> Result<Option<state::Lock>> {
    let (Some(path), Some(_)) = (std::env::var_os(INBOX_ENV), std::env::var_os(TURN_ENV)) else {
        return Ok(None);
    };
    let path = Path::new(&path);
    let guard = state::Lock::acquire(&path.with_extension("lock"))?;
    live(path)?;
    Ok(Some(guard))
}

/// The requirements database owns the revision. This is only a wake-up for
/// the old worker; it is not user text, an approval, or a request to resume.
pub fn mark_revision(path: &Path) -> Result<()> {
    change(path, |inbox| {
        inbox.check_turn()?;
        let turn = inbox.turn.context("no active goal turn")?;
        let changed = inbox.revision.replace(turn).is_none();
        if changed {
            inbox.amend_goal(None)?;
        }
        Ok(((), changed))
    })
}

pub fn mark_goal_revision(path: &Path, goal_id: String, revision: i64) -> Result<()> {
    change(path, |inbox| {
        inbox.check_turn()?;
        let turn = inbox.turn.context("no active goal turn")?;
        if let Some((id, previous)) = &inbox.events.goal {
            ensure!(
                *id == goal_id && revision >= *previous,
                "stale goal revision"
            );
            if revision == *previous && inbox.revision.is_some() {
                return Ok(((), false));
            }
        }
        inbox.events.goal = Some((goal_id, revision));
        inbox.revision = Some(turn);
        inbox.amend_goal(Some(revision))?;
        Ok(((), true))
    })
}

fn live(path: &Path) -> Result<Inbox> {
    let inbox = load(path)?;
    inbox.check_turn()?;
    Ok(inbox)
}

pub fn revision_pending(path: &Path) -> Result<bool> {
    Ok(live(path)?.revision.is_some())
}

pub fn has_pending(path: &Path) -> Result<bool> {
    let state = scheduler(path)?;
    Ok(state.pending_input || state.goal_changed || state.cancelled)
}

pub fn has_interrupting(path: &Path) -> Result<bool> {
    let state = scheduler(path)?;
    Ok(state.steering || state.goal_changed || state.cancelled)
}

pub fn pending(path: &Path) -> Result<Vec<Value>> {
    // Writers replace the whole file, so a reader only needs one snapshot.
    Ok(live(path)?.items)
}

/// Check a single read-only snapshot before releasing a session's in-memory
/// draft copies. Never settle, mark reviewed or enqueue work just to switch.
pub fn can_leave<'a>(
    path: &Path,
    drafts: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<bool> {
    let inbox = live(path)?;
    if !inbox.items.is_empty() || !inbox.followups.is_empty() || inbox.admission.is_some() {
        return Ok(false);
    }
    let saved = inbox
        .held
        .iter()
        .map(|row| (row["id"].as_str(), row["text"].as_str()))
        .collect::<HashSet<_>>();
    Ok(drafts
        .into_iter()
        .all(|(id, text)| saved.contains(&(Some(id), Some(text)))))
}

fn update<T>(path: &Path, edit: impl FnOnce(&mut Vec<Value>) -> Result<(T, bool)>) -> Result<T> {
    change(path, |inbox| edit(&mut inbox.items))
}

fn save_input(
    path: &Path,
    id: &str,
    edit: impl FnOnce(&mut Inbox) -> Result<bool>,
) -> Result<usize> {
    let mut staged = None;
    let result = change(path, |inbox| {
        staged = Some(false);
        let changed = edit(inbox)?;
        staged = Some(changed);
        Ok((inbox.items.len(), changed))
    });
    // Never reinterpret a validation error as a successful duplicate.
    if staged == Some(false) {
        return result;
    }
    if let Err(error) = result {
        return confirm_input(path, id, staged.is_some(), error);
    }
    result
}

fn confirm_input(path: &Path, id: &str, staged: bool, error: anyhow::Error) -> Result<usize> {
    if staged
        && let Ok(inbox) = load(path)
        && inbox.events.rows.iter().any(|e| e.event_id == id)
    {
        return Ok(inbox.items.len());
    }
    Err(error.context(UnconfirmedInput(id.to_owned())))
}

#[test]
fn input_commit_failure_checks_exact_event_before_offering_review() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("input.json");
    let (id, _) = enqueue_local(&inbox, "same text")?;
    let full = || std::io::Error::from(std::io::ErrorKind::StorageFull).into();
    assert_eq!(confirm_input(&inbox, &id, true, full())?, 1);
    acknowledge(&inbox, &HashSet::from([id.clone()]))?;
    assert_eq!(confirm_input(&inbox, &id, true, full())?, 0);
    for (key, staged) in [
        (id, false),
        (uuid::Uuid::new_v4().simple().to_string(), true),
    ] {
        let error = confirm_input(&inbox, &key, staged, full()).unwrap_err();
        assert_eq!(error.downcast_ref::<UnconfirmedInput>().unwrap().0, key);
        assert!(state::storage::full(&error));
    }
    let queued = uuid::Uuid::new_v4().simple().to_string();
    let error = save_input(&inbox, &queued, |inbox| {
        inbox.publish(E::UserFollowUp, Some(&queued), None, None)?;
        inbox.followups.push(Value::String("x".repeat(MAX_BYTES)));
        Ok(true)
    })
    .unwrap_err();
    assert!(error.is::<UnconfirmedInput>());
    assert!(timeline(&inbox)?.iter().all(|e| e.event_id != queued));
    assert!(pending(&inbox)?.is_empty());
    Ok(())
}

fn change<T>(path: &Path, change: impl FnOnce(&mut Inbox) -> Result<(T, bool)>) -> Result<T> {
    use std::io::Write;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let mut inbox = load(path)?;
    let (result, changed) = change(&mut inbox)?;
    if changed {
        if let Some(turn) = inbox.turn {
            for item in &mut inbox.items {
                ensure!(item.is_object(), "invalid steering item");
                if item["turn"].is_null() {
                    item["turn"] = json!(turn);
                }
            }
        }
        inbox.sync_events()?;
        inbox.host.retain_questions(&inbox.events.rows);
        let bytes = serde_json::to_vec(&inbox)?;
        ensure!(bytes.len() <= MAX_BYTES, "steering inbox too large");
        state::storage::stage(|| {
            let mut temp =
                tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
            temp.write_all(&bytes)?;
            state::commit_temp(temp, path)
        })?;
        // The socket carries no input or authority. Wake only after the atomic replace.
        #[cfg(unix)]
        if let Some(turn) = inbox.turn
            && (!inbox.items.is_empty()
                || inbox.revision.is_some()
                || inbox
                    .events
                    .rows
                    .last()
                    .is_some_and(|e| e.kind == E::CancellationRequested))
            && let Some(address) = wake_path(&turn.to_string())
            && let Ok(socket) = std::os::unix::net::UnixDatagram::unbound()
            && socket.set_nonblocking(true).is_ok()
        {
            let _ = socket.send_to(&[1], address);
        }
    }
    Ok(result)
}

/// Complete Share delivery first. Unconsumed shared messages belong to the old
/// turn's receipt, never to the local user's draft or the next model request.
pub fn settle(path: &Path, session: &Path, continue_local: bool) -> Result<Vec<Value>> {
    let mode = if continue_local {
        Settlement::Continue
    } else {
        Settlement::Hold
    };
    settle_inputs(path, session, mode)
}

/// The owning console has stopped scheduling follow-ups. Recover the interrupted
/// turn and then its independent queue in a single inbox replacement.
pub fn recover_inputs(path: &Path, session: &Path) -> Result<Vec<Value>> {
    settle_inputs(path, session, Settlement::Recover)
}

enum Settlement {
    Continue,
    Hold,
    Recover,
}

fn settle_inputs(path: &Path, session: &Path, mode: Settlement) -> Result<Vec<Value>> {
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    change(path, |inbox| {
        inbox.reconcile_tools(session)?;
        let revised = inbox.revision.take().is_some();
        let mut changed =
            inbox.admission.is_some() || revised || !inbox.items.is_empty() || inbox.turn.is_some();
        if let Some(row) = inbox.admission.take() {
            let id = i_protocol::field(&row, "id")?;
            inbox.consume(id);
            if !committed(
                session,
                id,
                row["start"].as_u64().context("missing admission offset")?,
            )? {
                inbox.held.push(row);
            }
        }
        if !inbox.items.is_empty() {
            inbox.items.retain(|row| row["local"] == true);
            // A crash can land between the session commit and the after_save hook.
            if !inbox.items.is_empty() && session.try_exists()? {
                let saved = crate::session_log::inspect(session)?;
                let seen = saved["messages"]
                    .as_array()
                    .context("missing saved messages")?
                    .iter()
                    .filter_map(|row| row["_steering_id"].as_str())
                    .collect::<HashSet<_>>();
                inbox
                    .items
                    .retain(|row| !row["id"].as_str().is_some_and(|id| seen.contains(id)));
            }
            if revised || !matches!(mode, Settlement::Continue) {
                inbox.held.append(&mut inbox.items);
            }
        }
        if matches!(mode, Settlement::Recover) {
            changed |= followups::close_pending(inbox, false)?;
        }
        inbox.share_turn = None;
        inbox.worker_epoch = None;
        #[cfg(unix)]
        if let Some(turn) = inbox.turn {
            retire_wake(turn);
        }
        if inbox.items.is_empty() {
            inbox.turn = None;
            inbox.sealed = false;
        }
        Ok((inbox.held.clone(), changed))
    })
}

fn matches_admission(row: &Value, id: &str) -> bool {
    row["role"] == "user" && row["_i_local_input"] == true && row["_i_admission_id"] == id
}

fn committed(session: &Path, id: &str, start: u64) -> Result<bool> {
    if session.try_exists()? {
        let index = Index::shared(session, None)?;
        let positions = index.user_positions();
        let offset = positions.partition_point(|&n| u64::from(n) < start);
        for &pos in &positions[offset..] {
            let user = index.read(pos as usize)?;
            if matches_admission(&user, id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Copying into the editor does not acknowledge the draft. Only an explicit
/// discard or an atomic handoff to a new admission can retire these rows.
pub fn reviewing(path: &Path, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    change(path, |inbox| {
        let mut changed = false;
        for id in ids {
            let row = inbox
                .held
                .iter_mut()
                .find(|row| row["id"] == *id)
                .context("missing held input")?;
            if row["reviewed"] != true {
                row["reviewed"] = json!(true);
                changed = true;
            }
        }
        Ok(((), changed))
    })
}

pub fn discard_reviewed(path: &Path) -> Result<usize> {
    change(path, |inbox| {
        let before = inbox.held.len();
        inbox.held.retain(|row| row["reviewed"] != true);
        let count = before - inbox.held.len();
        Ok((count, count != 0))
    })
}

/// Preserve the original input IDs across edits, merges and repeated crashes.
pub fn source_ids(row: &Value) -> Result<Vec<String>> {
    if let Some(sources) = row.get("sources") {
        return Ok(serde_json::from_value(sources.clone())?);
    }
    Ok(vec![i_protocol::field(row, "id")?.to_owned()])
}

fn transfer_held(inbox: &mut Inbox, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut pending = ids.iter().collect::<HashSet<_>>();
    ensure!(pending.len() == ids.len(), "duplicate reviewed input");
    let mut keep = Vec::new();
    for row in inbox.held.drain(..) {
        let sources = source_ids(&row)?;
        if sources.iter().any(|id| pending.contains(id)) {
            ensure!(
                row["reviewed"] == true || row["dispatched"] == true,
                "input not reviewed"
            );
            ensure!(
                sources.iter().all(|id| pending.remove(id)),
                "incomplete reviewed input"
            );
        } else {
            keep.push(row);
        }
    }
    ensure!(pending.is_empty(), "missing held input");
    inbox.held = keep;
    Ok(())
}

pub fn enqueue(path: &Path, text: &str) -> Result<(String, usize)> {
    let id = uuid::Uuid::new_v4();
    let count = enqueue_batch(path, [(id, text)])?;
    Ok((id.simple().to_string(), count))
}

/// Only host-typed directions may become constraints on a local goal.
pub fn enqueue_local(path: &Path, text: &str) -> Result<(String, usize)> {
    local(path, text, uuid::Uuid::new_v4(), E::UserSteering, false)
}

pub fn supplement(path: &Path, text: &str) -> Result<()> {
    supplement_with_id(path, text, uuid::Uuid::new_v4())
}

pub fn supplement_with_id(path: &Path, text: &str, id: uuid::Uuid) -> Result<()> {
    local(path, text, id, E::UserSupplement, true).map(drop)
}

fn answer_kind(id: uuid::Uuid, answer: &Value) -> Result<E> {
    ensure!(
        answer["question_id"] == id.simple().to_string(),
        "question ID mismatch"
    );
    match answer["type"].as_str() {
        Some("question_answered") => Ok(E::QuestionAnswered),
        Some("question_skipped") => Ok(E::QuestionSkipped),
        _ => anyhow::bail!("invalid question response"),
    }
}

pub fn answer(path: &Path, id: uuid::Uuid, response: &Value, optional: bool) -> Result<()> {
    local(
        path,
        &response.to_string(),
        id,
        answer_kind(id, response)?,
        optional,
    )
    .map(drop)
}

/// An answer reviewed without an active worker must never enter live input.
/// A separate receipt lets the user discard a draft and answer the same ID again.
pub fn hold_answer(path: &Path, id: uuid::Uuid, answer: &Value) -> Result<()> {
    let kind = answer_kind(id, answer)?;
    let id = id.simple().to_string();
    let receipt = uuid::Uuid::new_v4().simple().to_string();
    save_input(path, &receipt, |inbox| {
        ensure!(
            inbox.turn.is_none() && inbox.items.is_empty(),
            "another task is active"
        );
        for row in &inbox.held {
            ensure!(!source_ids(row)?.contains(&id), "answer already held");
        }
        inbox.publish(kind, Some(&receipt), None, Some(&id))?;
        inbox.consume(&receipt);
        inbox
            .held
            .push(json!({"id":id,"text":answer.to_string(),"local":true}));
        Ok(true)
    })
    .map(drop)
}

fn local(
    path: &Path,
    text: &str,
    id: uuid::Uuid,
    kind: E,
    supplement: bool,
) -> Result<(String, usize)> {
    let id = id.simple().to_string();
    let count = save_input(path, &id, |inbox| {
        ensure!(!text.trim().is_empty(), "empty steering input");
        if matches!(kind, E::QuestionAnswered | E::QuestionSkipped) {
            ensure!(
                !inbox.host.answered(&id),
                "question already answered by host"
            );
        }
        if inbox.accepted(&id, text, true)? {
            return Ok(false);
        }
        inbox.push_local(&id, text, kind, supplement)?;
        Ok(true)
    })?;
    Ok((id, count))
}

impl Inbox {
    fn push_local(&mut self, id: &str, text: &str, kind: E, supplement: bool) -> Result<()> {
        self.admit_input()?;
        let question = matches!(kind, E::QuestionAnswered | E::QuestionSkipped).then_some(id);
        self.publish(kind, Some(id), None, question)?;
        self.events.rows.last_mut().unwrap().interrupts = !supplement;
        let mut item = json!({"id":id,"text":text,"local":true});
        if supplement {
            item["supplement"] = json!(true);
        }
        self.items.push(item);
        Ok(())
    }
}

pub fn acknowledge(path: &Path, ids: &HashSet<String>) -> Result<()> {
    acknowledge_for(path, ids, None)
}

fn acknowledge_for(
    path: &Path,
    ids: &HashSet<String>,
    turn: Option<(uuid::Uuid, Option<u64>)>,
) -> Result<()> {
    change(path, |inbox| {
        if turn.is_some() {
            inbox.check_turn()?;
            if !inbox.worker_active(turn)? {
                // A cancelled tool may still save its result. Do not consume new input.
                return Ok(((), false));
            }
        }
        let before = inbox.items.len();
        inbox
            .items
            .retain(|item| !item["id"].as_str().is_some_and(|id| ids.contains(id)));
        Ok(((), before != inbox.items.len()))
    })
}

pub fn enqueue_batch<'a>(
    path: &Path,
    inputs: impl IntoIterator<Item = (uuid::Uuid, &'a str)>,
) -> Result<usize> {
    enqueue_shared_batch(path, None, inputs)
}

pub(crate) fn enqueue_shared_batch<'a>(
    path: &Path,
    share_turn: Option<uuid::Uuid>,
    inputs: impl IntoIterator<Item = (uuid::Uuid, &'a str)>,
) -> Result<usize> {
    change(path, |inbox| {
        if share_turn.is_some() {
            inbox.check_turn()?;
            ensure!(
                inbox.turn.is_some() && inbox.share_turn == share_turn,
                "stale Share turn"
            );
        }
        let before = inbox.items.len();
        for (id, text) in inputs {
            ensure!(!text.trim().is_empty(), "empty steering input");
            let id = id.simple().to_string();
            if !inbox.accepted(&id, text, false)? {
                inbox.admit_input()?;
                inbox.publish(E::UserSteering, Some(&id), None, None)?;
                inbox.items.push(json!({"id":id,"text":text}));
            }
        }
        Ok((inbox.items.len(), before != inbox.items.len()))
    })
}

pub fn take_pending(path: &Path) -> Result<Vec<String>> {
    update(path, |items| {
        let text = items
            .iter()
            .map(|item| i_protocol::field(item, "text").map(str::to_owned))
            .collect::<Result<_>>()?;
        let changed = !items.is_empty();
        items.clear();
        Ok((text, changed))
    })
}
pub fn handle(event: &str, mut data: Value, path: &Path) -> Result<Value> {
    if !["before_turn", "after_save"].contains(&event) {
        return Ok(data);
    }
    let frame = data.as_object_mut().context("missing messages")?;
    let epoch = frame
        .remove(EXPECTED_EPOCH)
        .map(serde_json::from_value)
        .transpose()?;
    let turn = frame
        .remove(EXPECTED_TURN)
        .map(serde_json::from_value)
        .transpose()?
        .map(|id| (id, epoch));
    ensure!(
        turn.is_some() || epoch.is_none(),
        "worker epoch without turn"
    );
    let messages = data["messages"]
        .as_array_mut()
        .context("missing messages")?;
    let seen: HashSet<String> = messages
        .iter()
        .filter_map(|m| m["_steering_id"].as_str().map(str::to_owned))
        .collect();
    if event == "before_turn" {
        let inbox = live(path)?;
        ensure!(inbox.worker_active(turn)?, "worker turn cancelled");
        for item in inbox.items {
            if !seen.contains(i_protocol::field(&item, "id")?) {
                let mut row =
                    json!({"role":"user","content":item["text"],"_steering_id":item["id"]});
                if item["local"] == true {
                    row["_i_local_input"] = json!(true);
                }
                messages.push(row);
            }
        }
    } else if !seen.is_empty() {
        acknowledge_for(path, &seen, turn)?;
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn settling_a_killed_worker_removes_only_its_socket() -> Result<()> {
        use std::{env, os::unix::net::UnixDatagram, process::Command, time::Duration};
        const CHILD: &str = "I_TEST_ABANDONED_WAKE";
        if let Ok(turn) = env::var(CHILD) {
            let _socket = UnixDatagram::bind(wake_path(&turn).unwrap())?;
            std::thread::sleep(Duration::from_secs(10));
            anyhow::bail!("worker was not killed");
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let session = dir.path().join("history.json");
        let turn = begin_turn(&path, false, None)?;
        let socket = wake_path(&turn).unwrap();
        let mut child = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "steering::tests::settling_a_killed_worker_removes_only_its_socket",
            ])
            .env(CHILD, &turn)
            .spawn()?;
        // A directory entry is not a readiness signal. Verify that the
        // worker is reachable both before and after probing the live turn.
        let reachable = || UnixDatagram::unbound()?.connect(&socket);
        let ready = (0..1000).any(|_| {
            if reachable().is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
            false
        });
        retire_wake(turn.parse()?);
        let still_live = reachable();
        child.kill()?;
        child.wait()?;
        assert!(ready, "worker socket never became reachable");
        still_live?;
        assert!(socket.exists());
        settle(&path, &session, false)?;
        assert!(!socket.exists());
        let file = wake_path(&begin_turn(&path, false, None)?).unwrap();
        fs::write(&file, "preserve")?;
        settle(&path, &session, false)?;
        assert_eq!(fs::read_to_string(&file)?, "preserve");
        fs::remove_file(file)?;
        Ok(())
    }

    #[test]
    fn async_safety_worker_cannot_commit_after_handoff() -> Result<()> {
        use crate::session_log::{Writer, read};
        const MODE: &str = "I_TEST_WORKER_HANDOFF";
        if let Ok(mode) = std::env::var(MODE) {
            let root = std::env::current_dir()?;
            let mut writer = Writer::open(&root.join("session.json"), &root)?;
            let commit = writer.commit(&[json!({"role":"system","content":mode})], &Value::Null);
            let receipt = record_current(E::ToolFinished, Some("same"), None);
            let capture = ToolAdmission::capture();
            if mode == "live" {
                commit?;
                receipt?;
                capture?;
            } else {
                assert!(commit.is_err() && receipt.is_err() && capture.is_err());
                assert!(current_scheduler().is_err());
            }
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let (turn, _, old) = begin_worker(&path, false, None, None, None, &[])?;
        let (_, _, active) = begin_worker(&path, true, None, None, None, &[])?;
        let session = dir.path().join("session.json");
        let run = |epoch: &str, mode: &str| -> Result<()> {
            assert!(
                std::process::Command::new(std::env::current_exe()?)
                    .current_dir(dir.path())
                    .arg("async_safety_worker_cannot_commit_after_handoff")
                    .env(MODE, mode)
                    .env(INBOX_ENV, &path)
                    .env(TURN_ENV, &turn)
                    .env(EPOCH_ENV, epoch)
                    .status()?
                    .success()
            );
            Ok(())
        };
        run(&active.to_string(), "live")?;
        let before = fs::read(&path)?;
        run(&old.to_string(), "old")?;
        run("invalid", "invalid")?;
        assert_eq!(fs::read(&path)?, before);
        assert_eq!(read(&session)?["messages"][0]["content"], "live");
        Ok(())
    }

    #[test]
    fn resumed_turn_rejects_retired_hook_receipts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let (turn, _, epoch) = begin_worker(&path, false, None, None, None, &[])?;
        let (id, _) = enqueue_local(&path, "carry this forward")?;
        let frame = json!({"_i_expected_turn":turn, "_i_expected_epoch":epoch,
            "messages":[{"_steering_id":id}]});
        settle(&path, &dir.path().join("missing"), true)?;
        assert!(handle("before_turn", frame.clone(), &path).is_err());
        let (next, _, active) = begin_worker(&path, true, None, None, None, &[])?;
        assert_eq!(next, turn);
        assert!(active > epoch);
        assert!(handle("after_save", frame.clone(), &path).is_err());
        assert!(handle("before_turn", frame, &path).is_err());
        assert_eq!(pending(&path)?[0]["id"], id);
        let mut current =
            json!({"_i_expected_turn":turn, "_i_expected_epoch":active,"messages":[]});
        let staged = handle("before_turn", current.clone(), &path)?;
        assert!(staged.get(EXPECTED_EPOCH).is_none());
        current["messages"] = staged["messages"].clone();
        handle("after_save", current, &path)?;
        assert!(pending(&path)?.is_empty());
        Ok(())
    }

    #[test]
    fn scoped_hooks_never_read_or_ack_another_turn_or_cancelled_input() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let old = begin_turn(&path, false, None)?;
        let current = begin_turn(&path, false, None)?;
        let (id, _) = enqueue_local(&path, "only the active worker may see this")?;
        let frame = |turn: &str| json!({"_i_expected_turn":turn, "messages":[]});
        let stale_save = json!({"_i_expected_turn":old, "messages":[{"_steering_id":id}]});
        let before = fs::read(&path)?;
        assert!(handle("before_turn", frame(&old), &path).is_err());
        assert!(handle("after_save", stale_save, &path).is_err());
        assert!(handle("before_turn", frame("bad"), &path).is_err());
        assert_eq!(fs::read(&path)?, before);

        let mut saved = handle("before_turn", frame(&current), &path)?;
        assert!(saved.get("_i_expected_turn").is_none());
        assert_eq!(saved["messages"][0]["_steering_id"], id);
        saved["_i_expected_turn"] = json!(current);
        handle("after_save", saved, &path)?;
        assert!(pending(&path)?.is_empty());

        let (late, _) = enqueue_local(&path, "review after cancellation")?;
        publish(
            &path,
            i_protocol::harness::HarnessEvent::CancellationRequested,
        )?;
        let before = fs::read(&path)?;
        assert!(handle("before_turn", frame(&current), &path).is_err());
        let checkpoint = json!({"_i_expected_turn":current, "messages":[{"_steering_id":late}]});
        handle("after_save", checkpoint, &path)?;
        assert_eq!(fs::read(&path)?, before);
        assert_eq!(
            settle(&path, &dir.path().join("missing"), false)?[0]["id"],
            late
        );
        Ok(())
    }

    #[test]
    fn goal_revision_is_scoped_to_one_worker_and_never_injected_as_text() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        assert!(mark_revision(&path).is_err());
        start_turn(&path, false)?;
        mark_revision(&path)?;
        mark_revision(&path)?;
        assert!(revision_pending(&path)? && has_pending(&path)? && has_interrupting(&path)?);
        assert!(pending(&path)?.is_empty());
        assert!(start_turn(&path, true).is_err());
        supplement(&path, "late")?;
        let rows = settle(&path, &dir.path().join("missing"), true)?;
        assert_eq!(rows[0]["text"], "late");
        start_turn(&path, false)?;
        assert!(!has_pending(&path)? && !revision_pending(&path)?);
        let mut old = load(&path)?;
        old.revision = Some(uuid::Uuid::new_v4());
        state::atomic(&path, &json!(old))?;
        assert!(has_interrupting(&path).is_err());
        settle(&path, &dir.path().join("missing"), false)?;
        assert!(!has_pending(&path)?);
        Ok(())
    }

    #[test]
    fn stale_turn_can_only_be_recovered_as_a_draft() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        start_turn(&path, false)?;
        enqueue_local(&path, "stale")?;
        let mut inbox = json!(load(&path)?);
        inbox["turn"] = json!(uuid::Uuid::new_v4());
        state::atomic(&path, &inbox)?;
        assert!(start_turn(&path, true).is_err());
        assert!(handle("before_turn", json!({"messages":[]}), &path).is_err());
        let held = settle(&path, &dir.path().join("session.json"), false)?;
        assert_eq!(json!(held), inbox["items"].take());
        assert!(!has_pending(&path)?);
        Ok(())
    }

    #[test]
    fn supplements_wait_without_skipping_and_retry_ids_are_idempotent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        start_turn(&path, false)?;
        let answer = uuid::Uuid::new_v4();
        supplement_with_id(&path, "answer", answer)?;
        supplement_with_id(&path, "answer", answer)?;
        supplement(&path, "additional detail")?;
        assert!(has_pending(&path)?);
        assert!(!has_interrupting(&path)?);
        let first = handle("before_turn", json!({"messages":[]}), &path)?;
        assert_eq!(first["messages"].as_array().unwrap().len(), 2);
        assert_eq!(first["messages"][0]["_i_local_input"], true);
        assert_eq!(
            first["messages"][0]["_steering_id"],
            answer.simple().to_string()
        );
        assert_eq!(first["messages"][1]["content"], "additional detail");
        assert_eq!(handle("before_turn", first.clone(), &path)?, first);
        let (id, count) = enqueue_local(&path, "change direction")?;
        assert_eq!(count, 3);
        assert!(has_interrupting(&path)?);
        handle("after_save", first, &path)?;
        let live = pending(&path)?;
        assert_eq!(live.len(), 1);
        assert_eq!(live[0]["id"], id);
        assert!(has_interrupting(&path)?);
        Ok(())
    }

    #[test]
    fn restart_holds_only_uncommitted_local_input_from_that_session() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let session = dir.path().join("session.json");
        let inbox = session_path(dir.path(), &session)?;
        let other = session_path(dir.path(), &dir.path().join("different.json"))?;
        assert_ne!(inbox, other);
        let owner = claim(&inbox)?;
        assert!(claim(&inbox).is_err());
        start_turn(&inbox, false)?;
        enqueue_local(&inbox, "committed before crash")?;
        let saved = handle("before_turn", json!({"version":1,"messages":[]}), &inbox)?;
        state::atomic(&session, &saved)?;
        let (pending_id, _) = enqueue_local(&inbox, "keep for review")?;
        enqueue(&inbox, "shared only")?;
        supplement(&inbox, "local notes")?;
        assert!(start_turn(&inbox, false).is_err());
        drop(owner);
        let _restart = claim(&inbox)?;
        let held = settle(&inbox, &session, false)?;
        assert_eq!(held.len(), 2);
        assert_eq!(held[0]["id"], pending_id);
        assert_eq!(held[1]["text"], "local notes");
        assert!(held[0]["turn"].is_string());
        assert_eq!(held[0]["turn"], held[1]["turn"]);
        assert!(settle(&other, &session, false)?.is_empty());
        assert!(!has_pending(&inbox)?);
        start_turn(&inbox, false)?;
        assert_eq!(handle("before_turn", saved.clone(), &inbox)?, saved);
        enqueue_local(&inbox, "next task")?;
        assert_ne!(pending(&inbox)?[0]["turn"], held[0]["turn"]);
        reviewing(&inbox, &[pending_id])?;
        assert_eq!(discard_reviewed(&inbox)?, 1);
        let left = settle(&inbox, &session, true)?;
        assert_eq!(left, held[1..]);
        assert_eq!(pending(&inbox)?[0]["text"], "next task");
        Ok(())
    }

    #[test]
    fn restored_text_is_not_delivered_by_an_unrelated_local_checkpoint() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let session = dir.path().join("task.json");
        let (a, _) = enqueue_local(&path, "first")?;
        let (b, _) = enqueue_local(&path, "second")?;
        let (c, _) = enqueue_local(&path, "unsent")?;
        assert_eq!(settle(&path, &session, false)?.len(), 3);
        let mut state = json!({"workspace":dir.path(),"version":1,"messages":[
            {"role":"user","_i_local_input":true,"content":"first"}
        ]});
        state::atomic(&session, &state)?;
        assert!(reviewing(&path, &["wrong".into()]).is_err());
        reviewing(&path, &[a, b])?;
        assert_eq!(settle(&path, &session, false)?.len(), 3);
        let push = |state: &mut Value, row| {
            state["messages"].as_array_mut().unwrap().push(row);
            state::atomic(&session, state)
        };
        push(
            &mut state,
            json!({"role":"user","_i_shared_input":true,"content":"first"}),
        )?;
        push(
            &mut state,
            json!({"role":"user","_i_local_input":true,"content":"first unrelated"}),
        )?;
        assert_eq!(settle(&path, &session, false)?.len(), 3);
        push(
            &mut state,
            json!({"role":"user","_i_local_input":true,"content":"first\n\nsecond\n\nunsent"}),
        )?;
        assert_eq!(settle(&path, &session, false)?.len(), 3);
        assert_eq!(discard_reviewed(&path)?, 2);
        assert_eq!(settle(&path, &session, false)?[0]["id"], c);
        assert_eq!(discard_reviewed(&path)?, 0);
        Ok(())
    }

    #[test]
    fn reviewed_inputs_transfer_once_and_only_the_matching_receipt_can_retire_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let session = dir.path().join("session.json");
        let (a, _) = enqueue_local(&path, "same")?;
        let (b, _) = enqueue_local(&path, "same")?;
        let ids = [a.clone(), b.clone()];
        let submit = |sources: &[String], text: &str| {
            begin_console_task(&path, false, None, Some((&session, text)), None, sources)
        };
        assert_eq!(settle(&path, &session, false)?.len(), 2);
        assert!(submit(&ids, "same").is_err());
        reviewing(&path, &ids)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let open = File::open(&path)?;
            reviewing(&path, &ids)?;
            assert_eq!(open.metadata()?.ino(), fs::metadata(&path)?.ino());
        }
        let saved = fs::read(&path)?;
        assert!(submit(&[a.clone(), a], "same").is_err());
        assert!(submit(&[b, "stale".into()], "same").is_err());
        assert!(begin_console_task(&path, false, None, None, None, &ids).is_err());
        assert_eq!(fs::read(&path)?, saved);
        let (_, first) = submit(&ids, "same\n\nsame edited")?;
        let held = settle(&path, &session, false)?;
        assert_eq!(held.len(), 1);
        assert_eq!(held[0]["text"], "same\n\nsame edited");
        assert_eq!(source_ids(&held[0])?, ids);
        assert_eq!(discard_reviewed(&path)?, 0);
        reviewing(&path, &[first.clone().unwrap()])?;
        assert!(submit(&ids[..1], "partial").is_err());
        let (_, second) = submit(&ids, "edited again")?;
        let before = fs::read(&path)?;
        fs::write(&session, "bad log")?;
        assert!(settle(&path, &session, false).is_err());
        assert_eq!(fs::read(&path)?, before);
        let mut snapshot = json!({"workspace":dir.path(),"version":1,"messages":[
            {"role":"user","content":"edited again","_i_local_input":true,"_i_admission_id":first},
            {"role":"user","content":"edited again","_i_shared_input":true,"_i_admission_id":second}
        ]});
        state::atomic(&session, &snapshot)?;
        let held = settle(&path, &session, true)?;
        assert_eq!(held.len(), 1);
        assert_eq!(held[0]["id"], second.clone().unwrap());
        assert_eq!(held[0]["text"], "edited again");
        reviewing(&path, &[second.unwrap()])?;
        let (_, third) = submit(&ids, "edited again")?;
        snapshot["messages"].as_array_mut().unwrap().push(
            json!({"role":"user","content":"rewritten by hook","_i_local_input":true,"_i_admission_id":third,"_i_reviewed_inputs":ids})
        );
        state::atomic(&session, &snapshot)?;
        assert!(settle(&path, &session, false)?.is_empty());
        assert!(settle(&path, &session, false)?.is_empty());
        assert!(timeline(&path)?.iter().all(|e| e.consumed));
        Ok(())
    }

    #[test]
    fn late_input_cannot_leak_to_an_unrelated_turn_or_be_lost_to_a_bad_checkpoint() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let session = dir.path().join("session.json");
        start_turn(&path, false)?;
        enqueue(&path, "not a local draft")?;
        enqueue_local(&path, "too late")?;
        let live = pending(&path)?;
        fs::write(&session, "broken")?;
        assert!(settle(&path, &session, false).is_err());
        assert_eq!(pending(&path)?, live);
        fs::remove_file(&session)?;
        assert!(settle(&path, &session, true)?.is_empty());
        assert_eq!(pending(&path)?, live[1..]);
        assert!(start_turn(&path, false).is_err());
        start_turn(&path, true)?;
        assert_eq!(pending(&path)?, live[1..]);
        assert_eq!(settle(&path, &session, false)?, live[1..]);
        assert!(!has_pending(&path)?);
        Ok(())
    }

    #[test]
    fn reads_and_unmatched_saves_leave_inbox_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inbox.json");
        assert!(pending(&path).unwrap().is_empty());
        assert!(!path.exists());
        start_turn(&path, false).unwrap();
        let original = std::fs::read(&path).unwrap();
        handle(
            "after_save",
            json!({"messages":[{"_steering_id":"old"}]}),
            &path,
        )
        .unwrap();
        assert!(take_pending(&path).unwrap().is_empty());
        assert_eq!(std::fs::read(path).unwrap(), original);
    }

    #[test]
    fn batch_is_fifo_and_never_partially_visible() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inbox.json");
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        assert!(enqueue_batch(&path, [(a, "one"), (b, " ")]).is_err());
        assert!(!path.exists());
        enqueue_batch(&path, [(a, "one"), (b, "two")]).unwrap();
        let data = handle("before_turn", json!({"messages":[]}), &path).unwrap();
        assert_eq!(
            data["messages"],
            json!([
                {"role":"user","content":"one","_steering_id":a.simple().to_string()},
                {"role":"user","content":"two","_steering_id":b.simple().to_string()}
            ])
        );
        handle("after_save", data, &path).unwrap();
        assert!(!has_pending(&path).unwrap());
    }
}
