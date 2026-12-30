//! Model-editable request history. Never use these rows for execution, approvals,
//! recovery, billing, or the user's transcript.
use super::*;
use i_protocol::working::{EditStats, Format};
use i_session::state::{atomic, read_bounded, replace_snapshot};
mod pages;

#[derive(serde::Serialize)]
struct Working<'a> {
    items: &'a [Value],
    #[serde(skip_serializing_if = "Option::is_none")]
    edit: Option<&'a Value>,
}

#[derive(serde::Serialize)]
struct Accepted<'a> {
    items: &'a [Value],
    format: Format,
    detached: bool,
    cursor: usize,
    anchor: String,
    published: &'a str,
}

const MAX: usize = 48 * 1024 * 1024;

use i_context_budget::rejection::Rejection;

pub(super) struct Transcript {
    format: Format,
    target: Format,
    hidden: usize,
    detached: bool,
    file: PathBuf,
    good: PathBuf,
    rows: Vec<Value>,
    cursor: usize,
    published: String,
    // Cold and interrupted opens may need to rebuild without importing
    // the old projection. Pin its identity before preparing the new one.
    initial_base: String,
    deferred: bool,
    disk_failure: bool,
    pending: bool,
    // Debug metadata only; never part of the working or accepted snapshot.
    pending_trace: Option<Value>,
    backup: Option<Vec<Value>>,
    edit: Option<Value>,
}

#[cfg(test)]
thread_local! {
    static SIMULATE_FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Only derived snapshots can lag the journal. Retry the atomic file write,
// never the provider response, plugin hook, or tool that produced the rows.
fn snapshot_write<T>(mut write: impl FnMut() -> Result<T>) -> Result<(Option<T>, bool)> {
    #[cfg(test)]
    if SIMULATE_FULL.get() {
        return recover_snapshot(
            || Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into()),
            || false,
        );
    }
    if !storage_wait::local() {
        return Ok((Some(write()?), false));
    }
    recover_snapshot(write, storage_wait::release)
}

fn recover_snapshot<T>(
    mut write: impl FnMut() -> Result<T>,
    release: impl FnOnce() -> bool,
) -> Result<(Option<T>, bool)> {
    let mut result = write();
    let failed = result.as_ref().is_err_and(storage_wait::full);
    if failed && release() {
        result = write();
    }
    if result.as_ref().is_err_and(storage_wait::full) {
        eprintln!("[{}]", storage_wait::deferred_save());
        return Ok((None, true));
    }
    Ok((Some(result?), failed))
}

fn edit_status(before: usize, after: usize, kept: usize, zh: bool) -> String {
    if zh {
        format!("[上下文已更新：{before} → {after} 条，另保留新增的 {kept} 条]")
    } else {
        format!("[Context updated: {before} → {after} items; new items kept: {kept}]")
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}

fn anchor(history: &[Value], count: usize) -> Option<String> {
    if count < 2 || count > history.len() {
        return None;
    }
    Some(digest(&serde_json::to_vec(&history[count - 1]).ok()?))
}

fn read(path: &Path) -> Result<Vec<u8>> {
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "not a regular transcript"
    );
    read_bounded(path, MAX)
}

fn parse(raw: &[u8], system: &Value) -> Result<Vec<Value>> {
    parse_view(raw, system, Format::Chat, &[])
}

fn parse_view(raw: &[u8], system: &Value, format: Format, known: &[Value]) -> Result<Vec<Value>> {
    decode_view(serde_json::from_slice(raw)?, system, format, known)
}

fn decode_view(
    mut value: Value,
    system: &Value,
    format: Format,
    known: &[Value],
) -> Result<Vec<Value>> {
    let mut items = if value.is_array() {
        value
    } else {
        value
            .get_mut("items")
            .context("missing transcript items")?
            .take()
    };
    let items = items.as_array_mut().context("expected an items array")?;
    ensure!(items.len() <= 100_000, "too many working items");
    let mut rows = format.decode(std::mem::take(items), known)?;
    ensure!(rows.len() <= 100_000, "too many working messages");
    for row in rows.iter() {
        ensure!(
            matches!(row["role"].as_str(), Some("user" | "assistant" | "tool")),
            "invalid working role"
        );
        if let Some(parts) = row["content"].as_array() {
            for part in parts {
                ensure!(
                    part["type"] == "text" && part["text"].is_string()
                        || part["type"] == "image_url"
                            && part
                                .pointer("/image_url/url/_i_image_blob")
                                .is_some_and(Value::is_string),
                    "use text or a session image reference"
                );
            }
        } else {
            ensure!(
                row["content"].is_string() || row["content"].is_null(),
                "invalid working content"
            );
        }
    }
    rows.insert(0, system.clone());
    i::agent::history::checked_working_history(rows)
}

impl Transcript {
    fn directory(path: &Path) -> PathBuf {
        let mut dir = path.as_os_str().to_owned();
        dir.push(".context");
        dir.into()
    }

    pub fn sealed_sizes(path: &Path, workspace: &Path, history: &[Value]) -> Option<Value> {
        let dir = Self::directory(path);
        if !fs::symlink_metadata(&dir).ok()?.is_dir() {
            return None;
        }
        let raw = pages::load(&dir.join("transcript.last_good.json")).ok()?;
        let writer = i_session::session_log::Writer::resume_suffix(path, workspace, &digest(&raw))?;
        if writer.hidden_rows() + 1 != history.len() {
            return None;
        }
        let rows = parse(&raw, history.first()?).ok()?;
        let (bytes, images, roles) = i::agent::session_ops::context_sizes(&rows);
        Some(json!({"text_bytes":bytes,"by_role":roles,"images":images,"messages":rows.len()}))
    }

    pub fn resume(path: &Path, workspace: &Path) -> Option<(Self, i_session::session_log::Writer)> {
        // An existing inbox may contain a delivered but unacknowledged ID.
        // Reconcile it against real inputs, never the editable transcript.
        if env::var_os(i_session::steering::INBOX_ENV)
            .is_some_and(|p| i_session::steering::has_pending(Path::new(&p)).unwrap_or(true))
        {
            return None;
        }
        let dir = Self::directory(path);
        if !fs::symlink_metadata(&dir).ok()?.is_dir() {
            return None;
        }
        let good = dir.join("transcript.last_good.json");
        let raw = pages::load(&good).ok()?;
        let writer = i_session::session_log::Writer::resume_suffix(path, workspace, &digest(&raw))?;
        let meta: Value = serde_json::from_slice(&raw).ok()?;
        let hidden = writer.hidden_rows();
        if meta["cursor"].as_u64()? != (hidden + 1) as u64 {
            return None;
        }
        let format = serde_json::from_value(meta["format"].clone()).unwrap_or_default();
        let published = meta["published"].as_str()?.to_owned();
        let rows = decode_view(meta, &writer.state()["messages"][0], Format::Chat, &[]).ok()?;
        let mut work = Self {
            format,
            target: Format::Chat,
            hidden,
            detached: true,
            file: dir.join("transcript.json"),
            good,
            rows,
            cursor: 1,
            published,
            initial_base: String::new(),
            deferred: false,
            disk_failure: false,
            pending: false,
            pending_trace: None,
            backup: None,
            edit: None,
        };
        work.check_interrupted_publish();
        Some((work, writer))
    }

    pub fn open(
        path: &Path,
        history: &[Value],
        projected: impl FnOnce() -> Vec<Value>,
    ) -> Result<Self> {
        let dir = Self::directory(path);
        if !dir.try_exists()? {
            let builder = &mut fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&dir)?;
        }
        ensure!(
            fs::symlink_metadata(&dir)?.is_dir(),
            "invalid context directory"
        );
        let mut this = Self {
            format: Format::Chat,
            target: Format::Chat,
            hidden: 0,
            detached: false,
            file: dir.join("transcript.json"),
            good: dir.join("transcript.last_good.json"),
            rows: Vec::new(),
            cursor: history.len(),
            published: String::new(),
            initial_base: String::new(),
            deferred: false,
            disk_failure: false,
            pending: false,
            pending_trace: None,
            backup: None,
            edit: None,
        };
        if let Ok(raw) = pages::load(&this.good)
            && let Ok(meta) = serde_json::from_slice::<Value>(&raw)
            && let Some(n) = meta["cursor"].as_u64().map(|n| n as usize)
            && let Some(expected) = anchor(history, n)
            && meta["anchor"] == expected
            && let Ok(rows) = parse(&raw, &history[0])
        {
            this.cursor = n;
            this.format = serde_json::from_value(meta["format"].clone()).unwrap_or_default();
            this.detached = meta["detached"].as_bool().unwrap_or(true);
            this.rows = rows;
            this.published = meta["published"].as_str().unwrap_or_default().into();
            this.check_interrupted_publish();
        }
        if this.published.is_empty() && this.initial_base.is_empty() && this.file.try_exists()? {
            this.initial_base = digest(&read(&this.file)?);
        }
        // A fold undo invalidates the fast-resume seal. On a full open the
        // journal wins over a clean projection cache, never over a user edit.
        if this.rows.is_empty()
            || (!this.detached
                && !this.published.is_empty()
                && read(&this.file).is_ok_and(|bytes| digest(&bytes) == this.published))
        {
            this.rows = projected();
            this.cursor = history.len();
        }
        Ok(this)
    }

    pub fn check_projection_undo(path: &Path) -> Result<()> {
        let dir = Self::directory(path);
        if !dir.try_exists()? {
            return Ok(());
        }
        ensure!(
            fs::symlink_metadata(&dir)?.is_dir(),
            "invalid context directory"
        );
        let file = dir.join("transcript.json");
        let good = dir.join("transcript.last_good.json");
        if !good.try_exists()? && !file.try_exists()? {
            return Ok(());
        }
        let meta: Value = serde_json::from_slice(&pages::load(&good)?)?;
        ensure!(
            meta["detached"] == false && meta["published"] == digest(&read(&file)?),
            "independent or edited transcript.json; merge the required items from transcript.before_edit.json or context_history instead"
        );
        Ok(())
    }

    fn check_interrupted_publish(&mut self) {
        // A crash between publishing the request and its acceptance leaves
        // the canonical tail already present on disk. Rebuild it just once.
        if let Ok(marker) = read_bounded(&self.file.with_file_name("pending.json"), 128)
            && let Ok(hash) = serde_json::from_slice::<String>(&marker)
            && self.published != hash
            && read(&self.file).is_ok_and(|raw| digest(&raw) == hash)
        {
            self.initial_base = hash;
            self.published.clear();
        }
    }

    pub fn set_format(&mut self, target: Format) {
        self.target = target;
    }

    pub fn instruction(&self) -> String {
        format!(
            "Your editable working context is {}. Use shell to prune its JSON items array. Keep user goals, constraints, evidence, paths, unfinished work, tool/result pairs and the current request. New results append automatically. Recover evidence from transcript.before_edit.json or context_history search/read (original archive indexes). Editing grants no permissions.",
            self.file.display()
        )
    }

    pub fn rows(&self) -> &[Value] {
        &self.rows
    }

    // Archive the editable view, not the execution journal or the request with
    // the host prompt, credentials, or ephemeral tool definitions attached.
    pub fn archive_compaction(
        &self,
        replacement: &[Value],
        tokens_before: u64,
        tokens_after: u64,
        fallback: bool,
    ) -> Result<()> {
        let current = read(&self.file)?;
        ensure!(
            digest(&current) == self.published,
            "transcript changed during compaction; kept the edit instead of applying a stale summary"
        );
        let mut snapshot: Value = serde_json::from_slice(&current)?;
        let original = snapshot["items"]
            .as_array()
            .context("missing working items")?;
        let next = self.format.encode(&replacement[1..])?;
        let diff = EditStats::compare(original, &next, None, false);
        snapshot["compaction"] = json!({
            "format": self.format, "cursor": self.hidden + self.cursor,
            "old_items": original.len(), "new_items": next.len(),
            "removed":diff.removed,"added":diff.added,
            "images_before":diff.images_before,"images_after":diff.images_after,
            "tokens_before": tokens_before, "estimated_tokens_after": tokens_after,
            "fallback": fallback,
        });
        let bytes = serde_json::to_vec(&snapshot)?;
        let name = format!(
            "compaction-{:04}-{}.json",
            self.hidden + self.cursor,
            &digest(&bytes)[..16]
        );
        let path = self.file.with_file_name(&name);
        if !read(&path).is_ok_and(|old| old == bytes) {
            replace_snapshot(&path, &bytes)?;
        }
        ensure!(
            digest(&read(&self.file)?) == self.published,
            "transcript changed during compaction; kept the edit instead of applying a stale summary"
        );
        eprintln!(
            "[Context: {tokens_before} -> {tokens_after} estimated tokens; original saved in {name}]"
        );
        Ok(())
    }
    pub fn unchanged(&self) -> bool {
        read(&self.file).is_ok_and(|raw| digest(&raw) == self.published)
    }

    pub fn pending(&self) -> bool {
        self.pending
    }

    pub fn take_disk_failure(&mut self) -> bool {
        std::mem::take(&mut self.disk_failure)
    }

    pub fn deferred(&self) -> bool {
        self.deferred
    }

    pub fn detached(&self) -> bool {
        self.detached || self.pending
    }

    pub fn refresh(&mut self, history: &[Value], run: &lean::Run) -> Result<()> {
        if !self.detached() && read(&self.file).is_ok_and(|raw| digest(&raw) == self.published) {
            let projected = run.project_for_storage(history);
            if self.rows[1..] == projected[1..] && self.cursor == history.len() {
                return Ok(());
            }
            self.rows = projected.into_owned();
            self.cursor = history.len();
            self.publish()?;
        }
        Ok(())
    }

    pub fn sync(&mut self, history: &[Value]) -> Result<()> {
        self.sync_with_usage(history, None, false, |_| false)
    }

    pub fn sync_with_usage(
        &mut self,
        history: &[Value],
        tokens: Option<u64>,
        mid_turn: bool,
        archived: impl Fn(&str) -> bool,
    ) -> Result<()> {
        ensure!(self.cursor <= history.len(), "invalid transcript boundary");
        if self.deferred {
            // A stale editor view does not include the in-memory tail. Never
            // silently import it as a deletion or overwrite a concurrent edit.
            self.check_base(&self.published)?;
        }
        let mut edit_note = None;
        let was_published = !self.published.is_empty();
        self.rows[0] = history[0].clone();
        if !self.deferred && !self.published.is_empty() && self.file.try_exists()? {
            let raw = read(&self.file)?;
            let observed = digest(&raw);
            let edit = (|| -> Result<_> {
                if observed == self.published {
                    return Ok(None);
                }
                let mut rows = parse_view(&raw, &history[0], self.format, &self.rows)?;
                // Provider replay fields can override visible content. Retain them only
                // for exact copies of the previous working messages.
                let known = self.rows[1..]
                    .iter()
                    .collect::<std::collections::HashSet<_>>();
                for row in &mut rows[1..] {
                    if !known.contains(&*row) {
                        row.as_object_mut()
                            .context("expected a message")?
                            .retain(|key, _| {
                                matches!(
                                    key.as_str(),
                                    "role" | "content" | "tool_calls" | "tool_call_id" | "name"
                                )
                            });
                    }
                }
                let images = history
                    .iter()
                    .chain(&self.rows)
                    .flat_map(|m| m["content"].as_array().into_iter().flatten())
                    .filter(|p| p["type"] == "image_url")
                    .collect::<std::collections::HashSet<_>>();
                for part in rows
                    .iter()
                    .flat_map(|m| m["content"].as_array().into_iter().flatten())
                    .filter(|p| p["type"] == "image_url")
                {
                    if images.contains(part) {
                        continue;
                    }
                    // A sealed warm open skips the archive prefix. Only allow
                    // its own plain blob handles, never a new URL or payload.
                    let id = part
                        .pointer("/image_url/url/_i_image_blob")
                        .and_then(Value::as_str)
                        .context("invalid image reference")?;
                    ensure!(
                        self.hidden > 0
                            && part
                                == &json!({"type":"image_url","image_url":{"url":{"_i_image_blob":id}}})
                            && archived(id),
                        "unknown image"
                    );
                }
                Ok(Some((rows, raw.len())))
            })();
            self.published = observed;
            match edit {
                Ok(Some((rows, bytes))) => {
                    let old = self.format.encode(&self.rows[1..])?;
                    let new = self.format.encode(&rows[1..])?;
                    let stats = EditStats::compare(&old, &new, tokens, mid_turn);
                    let (before, after) = (stats.items_before, stats.items_after);
                    let tail = self.format.encode(&history[self.cursor..])?;
                    let kept = tail.len();
                    self.pending_trace =
                        debug_enabled().then(|| fold_trace::compare("edit", &old, &new, &tail));
                    let mut edit = json!(stats);
                    edit["tail"] = json!(kept);
                    edit["format"] = json!(self.format);
                    edit["bytes_after"] = json!(bytes);
                    edit["bytes_before"] = json!(
                        serde_json::to_vec_pretty(&Working {
                            items: &old,
                            edit: None
                        })?
                        .len()
                    );
                    crate::support::net_sample(
                        "metrics.compaction",
                        &json!({"event":"edit","delta":edit}),
                    );
                    self.edit = Some(edit);
                    let estimate = stats
                        .tokens_before
                        .zip(stats.tokens_after_est)
                        .map(|(old, new)| {
                            format!(
                                " Edited prefix: {old} -> ~{new} tokens (excluding appended items)."
                            )
                        })
                        .unwrap_or_default();
                    edit_note = Some(format!(
                        "[harness] Loaded edited transcript.json ({before} -> {after} items; {kept} new items appended).{estimate}"
                    ));
                    self.backup = Some(std::mem::replace(&mut self.rows, rows));
                    self.pending = true;
                    if let Some(count) = stats.viewed_images {
                        eprintln!("[Context: viewed {count} image(s)]");
                    } else {
                        eprintln!("{}", edit_status(before, after, kept, prefers_chinese()));
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    self.detached = true;
                    self.rows.push(json!({"role":"user","content":"[harness] Ignored invalid transcript edit. Use an items array with user, assistant or tool messages, matched calls and existing image references. Previous history retained."}));
                    eprintln!("[Context: invalid transcript edit; previous context retained]");
                }
            }
        }
        if self.format != self.target {
            let previous = self.format;
            self.format = self.target;
            if self.rows.len() > 1 && was_published {
                self.detached = true;
                let note = json!({"role":"user","content":format!("[harness] Switched API from {previous:?} to {:?}. Converted transcript.json; earlier reasoning was not carried over.",self.target)});
                for rows in std::iter::once(&mut self.rows).chain(self.backup.iter_mut()) {
                    Format::clear_replay(rows);
                    rows.push(note.clone());
                }
            }
        }
        if let Some(backup) = &mut self.backup {
            backup.extend_from_slice(&history[self.cursor..]);
        }
        self.rows.extend_from_slice(&history[self.cursor..]);
        if let Some(content) = edit_note {
            self.rows.push(json!({"role":"user","content":content}));
        }
        self.cursor = history.len();
        self.publish()
    }

    fn check_base(&self, expected: &str) -> Result<()> {
        ensure!(
            if self.file.try_exists()? {
                digest(&read(&self.file)?) == expected
            } else {
                expected.is_empty()
            },
            "working context changed during publication; kept concurrent edit"
        );
        Ok(())
    }

    fn publish(&mut self) -> Result<()> {
        let native = self.format.encode(&self.rows[1..])?;
        let data = Working {
            items: &native,
            edit: None,
        };
        let bytes = serde_json::to_vec_pretty(&data)?;
        if bytes.len() > MAX && self.pending {
            self.reject_limit()?;
            return Ok(());
        }
        ensure!(bytes.len() <= MAX, "working transcript too large");
        let hash = digest(&bytes);
        if self.published != hash || !self.file.try_exists()? || self.pending || self.deferred {
            let expected = if self.deferred {
                self.published.clone()
            } else if self.published.is_empty() {
                self.initial_base.clone()
            } else if !self.file.try_exists()? {
                String::new()
            } else {
                self.published.clone()
            };
            let (written, failed) = snapshot_write(|| {
                i_session::state::replace_snapshot_checked(&self.file, &bytes, || {
                    self.check_base(&expected)?;
                    atomic(&self.file.with_file_name("pending.json"), &json!(hash))
                })
            })?;
            self.disk_failure |= failed;
            if written.is_none() {
                self.published = expected;
                self.deferred = true;
                return Ok(());
            }
        }
        self.deferred = false;
        self.initial_base.clear();
        self.published = hash;
        Ok(())
    }

    pub fn reject_limit(&mut self) -> Result<bool> {
        self.reject("[harness] The local context limit rejected your transcript edit. Restored the previous history with new results. Continue without repeating tools.")
    }

    fn reject(&mut self, note: &str) -> Result<bool> {
        let Some(backup) = self.backup.take() else {
            return Ok(false);
        };
        self.rows = backup;
        self.rows.push(json!({"role":"user","content":note}));
        self.edit = None;
        self.pending_trace = None;
        self.detached = true;
        self.pending = false;
        self.publish()?;
        eprintln!("[Context: rejected edit; restored previous context]");
        Ok(true)
    }

    pub fn repair(&mut self, reason: i_context_budget::rejection::Detail) -> Result<bool> {
        if !read(&self.file).is_ok_and(|raw| digest(&raw) == self.published) {
            // A concurrent edit must not be overwritten with a stale repair.
            return Ok(false);
        }
        if self.pending {
            return self.reject(&reason.note(Rejection::Transcript));
        }
        if !reason.kind.repair(&mut self.rows) {
            return Ok(false);
        }
        self.detached = true;
        self.rows
            .push(json!({"role":"user","content":reason.note(reason.kind)}));
        self.publish()?;
        Ok(true)
    }

    pub fn finish(&mut self, history: &[Value], api: &Api) -> Result<()> {
        if self.pending
            || (!self.deferred && !read(&self.file).is_ok_and(|raw| digest(&raw) == self.published))
        {
            return Ok(());
        }
        let run = api.turn.lean_run.lock().unwrap();
        let can_seal = self.detached()
            || run
                .fold_snapshot()
                .as_object()
                .is_some_and(|o| o.is_empty() || o.contains_key("prefix_summary"));
        if !self.detached() {
            self.refresh(history, &run)?;
        } else if let std::borrow::Cow::Owned(projected) = run.project_for_storage(&self.rows) {
            self.rows = projected;
        }
        drop(run);
        self.sync(history)?;
        if !self.pending {
            let hash = self.accept(history)?;
            if can_seal
                && let Some(hash) = hash
                && let Some(writer) = api.session_writer.lock().unwrap().as_mut()
            {
                writer.seal_working_copy(hash);
            }
        }
        Ok(())
    }

    pub fn accept(&mut self, history: &[Value]) -> Result<Option<String>> {
        let hash = if self.deferred {
            None
        } else {
            let (hash, failed) = snapshot_write(|| self.save_accepted(history))?;
            self.disk_failure |= failed;
            hash
        };
        self.detached |= self.pending;
        if let Some(trace) = self.pending_trace.take() {
            fold_trace::emit(&trace);
        }
        self.pending = false;
        if hash.is_some() {
            self.backup = None;
            self.edit = None;
        }
        Ok(hash)
    }

    fn save_accepted(&self, history: &[Value]) -> Result<String> {
        let key = anchor(history, self.cursor).context("invalid transcript checkpoint")?;
        let raw = serde_json::to_vec(&Accepted {
            format: self.format,
            detached: self.detached(),
            cursor: self.hidden + self.cursor,
            anchor: key,
            published: &self.published,
            items: &self.rows[1..],
        })?;
        if let Some(previous) = &self.backup {
            let before = self.format.encode(&previous[1..])?;
            let snapshot = serde_json::to_vec(&Working {
                items: &before,
                edit: self.edit.as_ref(),
            })?;
            if snapshot.len() <= MAX {
                replace_snapshot(
                    &self.file.with_file_name("transcript.before_edit.json"),
                    &snapshot,
                )?;
            }
        }
        pages::save(&self.good, &raw)?;
        Ok(digest(&raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_status_distinguishes_the_updated_prefix_from_new_items() {
        assert_eq!(
            edit_status(213, 111, 2, true),
            "[上下文已更新：213 → 111 条，另保留新增的 2 条]"
        );
        assert_eq!(
            edit_status(7, 9, 0, false),
            "[Context updated: 7 → 9 items; new items kept: 0]"
        );
    }

    #[test]
    fn full_working_copy_keeps_tail_and_does_not_seal_stale_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut history = vec![
            json!({"role":"system","content":"host"}),
            json!({"role":"user","content":"goal"}),
        ];
        let mut work = Transcript::open(&dir.path().join("session.json"), &history, || {
            history.clone()
        })?;
        work.sync(&history)?;
        work.accept(&history)?;
        let good = read(&work.good)?;
        for fail_publish in [true, false] {
            history.push(json!({"role":"user","content":format!("tail {fail_publish}")}));
            SIMULATE_FULL.set(fail_publish);
            work.sync(&history)?;
            SIMULATE_FULL.set(true);
            let result = work.accept(&history);
            SIMULATE_FULL.set(false);
            assert!(result?.is_none());
            assert_eq!(work.deferred(), fail_publish);
            assert!(work.take_disk_failure());
            assert!(!work.take_disk_failure());
            assert_eq!(read(&work.good)?, good);
            assert_eq!(work.rows(), history);
        }
        work.sync(&history)?;
        assert!(work.accept(&history)?.is_some());
        assert_eq!(parse(&read(&work.good)?, &history[0])?, history);
        Ok(())
    }

    #[test]
    fn first_and_interrupted_publications_pin_the_file_before_sync() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut history = vec![
            json!({"role":"system","content":"host"}),
            json!({"role":"user","content":"goal"}),
        ];
        let mut work = Transcript::open(&path, &history, || history.clone())?;
        fs::write(&work.file, "new external file")?;
        assert!(
            work.sync(&history)
                .unwrap_err()
                .to_string()
                .contains("concurrent edit")
        );
        assert_eq!(read(&work.file)?, b"new external file");
        fs::remove_file(&work.file)?;
        work.sync(&history)?;
        work.accept(&history)?;
        history.push(json!({"role":"assistant","content":"not accepted yet"}));
        work.sync(&history)?;
        drop(work);
        let mut resumed = Transcript::open(&path, &history, || history.clone())?;
        assert!(resumed.published.is_empty());
        fs::write(&resumed.file, "changed after resume")?;
        assert!(
            resumed
                .sync(&history)
                .unwrap_err()
                .to_string()
                .contains("concurrent edit")
        );
        assert_eq!(read(&resumed.file)?, b"changed after resume");
        Ok(())
    }

    #[test]
    fn deferred_first_write_never_overwrites_a_new_editor_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let history = vec![
            json!({"role":"system","content":"host"}),
            json!({"role":"user","content":"goal"}),
        ];
        let mut work = Transcript::open(&dir.path().join("session.json"), &history, || {
            history.clone()
        })?;
        SIMULATE_FULL.set(true);
        let result = work.sync(&history);
        SIMULATE_FULL.set(false);
        result?;
        fs::write(&work.file, "external")?;
        assert!(work.sync(&history).is_err());
        assert_eq!(read(&work.file)?, b"external");
        Ok(())
    }

    #[test]
    fn reserve_retries_only_the_write_and_propagates_other_errors() -> Result<()> {
        let mut attempts = 0;
        let result = recover_snapshot(
            || {
                attempts += 1;
                if attempts == 1 {
                    return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
                }
                Ok(42)
            },
            || true,
        )?;
        assert_eq!(result, (Some(42), true));
        assert_eq!(attempts, 2);
        assert!(recover_snapshot::<()>(|| bail!("editor conflict"), || panic!()).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "offline archive scale measurement"]
    fn measure_sealed_working_resume() -> Result<()> {
        for calls in [4800, 50_000] {
            let tmp = tempfile::tempdir()?;
            let path = tmp.path().join("session.json");
            let mut writer = i_session::session_log::Writer::open_for_turn(&path, tmp.path())?;
            let system = json!({"role":"system","content":"host"});
            let mut original = vec![system.clone(), json!({"role":"user","content":"goal"})];
            for n in 0..calls {
                original.push(json!({"role":"assistant","tool_calls":[{"id":n.to_string(),"type":"function","function":{"name":"read","arguments":"{}"}}]}));
                original.push(
                    json!({"role":"tool","tool_call_id":n.to_string(),"content":"data".repeat(32)}),
                );
            }
            original.push(json!({"role":"assistant","content":"done"}));
            writer.commit(&original, &Value::Null)?;
            let mut work = Transcript::open(&path, &original, || {
                vec![
                    system.clone(),
                    json!({"role":"user","content":"goal summary"}),
                ]
            })?;
            work.sync(&original)?;
            writer.seal_working_copy(work.accept(&original)?.unwrap());
            writer.record_turn(&json!({"resources":{"requests":1}}), None)?;
            assert_eq!(
                Transcript::sealed_sizes(&path, tmp.path(), &original).unwrap()["messages"],
                2
            );
            drop((writer, work, original));
            let mut times = vec![];
            for _ in 0..25 {
                let start = std::time::Instant::now();
                let (work, writer) =
                    Transcript::resume(&path, tmp.path()).context("fast resume unavailable")?;
                assert_eq!(writer.hidden_rows(), 2 * calls + 2);
                assert_eq!(work.rows.len(), 2);
                times.push(start.elapsed());
            }
            times.sort();
            eprintln!(
                "calls={calls} archive={} bytes resume p95={:?}",
                fs::metadata(path)?.len(),
                times[23]
            );
        }
        Ok(())
    }

    #[test]
    fn incomplete_edits_preserve_known_results_and_only_fill_missing_slots() -> Result<()> {
        let system = json!({"role":"system","content":"trusted"});
        let call = |id: &str| json!({"id":id,"type":"function","function":{"name":"shell","arguments":"{}"}});
        let edit = json!([
            {"role":"assistant","tool_calls":[call("a"),call("b")]},
            {"role":"tool","tool_call_id":"b","content":"existing"},
            {"role":"user","content":"continue"},
            {"role":"assistant","tool_calls":[call("c")]}
        ]);
        let rows = parse(&serde_json::to_vec(&edit)?, &system)?;
        assert_eq!(rows[2]["content"], "existing");
        assert_eq!(rows[3]["tool_call_id"], "a");
        assert_eq!(rows[6]["tool_call_id"], "c");
        assert!(rows[6]["content"].as_str().unwrap().contains("unknown"));
        assert_eq!(parse(&serde_json::to_vec(&rows[1..])?, &system)?, rows);
        Ok(())
    }

    #[test]
    fn local_limit_restores_tail_and_publishes_one_notice() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut history = vec![
            json!({"role":"system","content":"host"}),
            json!({"role":"user","content":"original"}),
        ];
        let mut work = Transcript::open(&dir.path().join("session.json"), &history, || {
            history.clone()
        })?;
        work.sync(&history)?;
        work.accept(&history)?;
        fs::write(&work.file, r#"[{"role":"user","content":"edit"}]"#)?;
        history.push(json!({"role":"user","content":"tail"}));
        work.sync(&history)?;
        assert!(work.reject_limit()?);
        assert!(!work.reject_limit()?);
        work.sync(&history)?;
        assert_eq!(&work.rows()[..3], history);
        assert_eq!(work.rows().len(), 4);
        assert!(
            work.rows()[3]["content"]
                .as_str()
                .unwrap()
                .contains("local context limit")
        );
        Ok(())
    }

    #[test]
    fn stale_working_projection_cannot_replace_an_external_edit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let history = vec![
            json!({"role":"system","content":"host"}),
            json!({"role":"user","content":"original"}),
        ];
        let mut work = Transcript::open(&dir.path().join("session.json"), &history, || {
            history.clone()
        })?;
        work.sync(&history)?;
        work.accept(&history)?;
        let edited = json!({"items":[{"role":"assistant","content":"external edit"}]}).to_string();
        fs::write(&work.file, &edited)?;
        work.rows
            .push(json!({"role":"assistant","content":"stale snapshot"}));
        assert!(
            work.publish()
                .unwrap_err()
                .to_string()
                .contains("concurrent edit")
        );
        assert_eq!(fs::read_to_string(&work.file)?, edited);
        Ok(())
    }

    #[test]
    fn sealed_image_edit_counts_only_the_changed_prefix() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut history = vec![
            json!({"role":"system","content":"host"}),
            json!({"role":"user","content":"inspect"}),
        ];
        let mut work = Transcript::open(&dir.path().join("session.json"), &history, || {
            history.clone()
        })?;
        work.sync(&history)?;
        work.accept(&history)?;
        work.hidden = 4;
        let edited = json!({"items":[{"role":"user","content":[{"type":"text","text":"inspect"},{"type":"image_url","image_url":{"url":{"_i_image_blob":"known"}}}]}]});
        fs::write(&work.file, edited.to_string())?;
        history.push(json!({"role":"assistant","content":"new tail"}));
        work.sync_with_usage(&history, Some(500), true, |id| id == "known")?;
        assert!(work.pending());
        work.accept(&history)?;
        let snapshot: Value = serde_json::from_slice(&read(
            &work.file.with_file_name("transcript.before_edit.json"),
        )?)?;
        assert_eq!(snapshot["edit"]["viewed_images"], 1);
        assert_eq!(snapshot["edit"]["tail"], 1);
        assert_eq!(snapshot["edit"]["items_before"], 1);
        assert_eq!(snapshot["edit"]["items_after"], 1);
        assert_eq!(snapshot["items"][1]["content"], "new tail");
        Ok(())
    }

    #[test]
    fn clean_cache_follows_restored_projection_but_edits_block_undo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"original"}),
        ];
        let mut folded = history.clone();
        folded[1]["content"] = json!("short");
        let mut work = Transcript::open(&path, &history, || folded)?;
        work.sync(&history)?;
        work.accept(&history)?;
        Transcript::check_projection_undo(&path)?;
        let mut restored = Transcript::open(&path, &history, || history.clone())?;
        restored.sync(&history)?;
        assert_eq!(restored.rows(), history);
        restored.accept(&history)?;
        fs::write(&work.file, r#"[{"role":"user","content":"edited"}]"#)?;
        assert!(Transcript::check_projection_undo(&path).is_err());
        restored.sync(&history)?;
        restored.accept(&history)?;
        assert!(Transcript::check_projection_undo(&path).is_err());
        Ok(())
    }

    #[test]
    fn compaction_cannot_replace_a_concurrent_edit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let history = vec![
            json!({"role":"system","content":"private rules"}),
            json!({"role":"user","content":"old"}),
        ];
        let mut work = Transcript::open(&path, &history, || history.clone())?;
        work.sync(&history)?;
        let edited = r#"[{"role":"user","content":"new"}]"#;
        fs::write(&work.file, edited)?;
        assert!(work.archive_compaction(&history, 10, 5, false).is_err());
        assert_eq!(fs::read_to_string(&work.file)?, edited);
        work.sync(&history)?;
        assert_eq!(work.rows()[1]["content"], "new");
        Ok(())
    }

    #[test]
    fn invalid_edits_and_crashed_requests_cannot_replace_accepted_context() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut history = vec![
            json!({"role":"system","content":"trusted"}),
            json!({"role":"user","content":"original"}),
        ];
        let mut work = Transcript::open(&path, &history, || history.clone())?;
        work.sync(&history)?;
        work.accept(&history)?;
        for bad in [
            "{",
            "42",
            r#"[{"role":"system","content":"bad"}]"#,
            r#"[{"role":"tool","tool_call_id":"unknown","content":"bad"}]"#,
            r#"[{"role":"user","content":[{"type":"image_url","image_url":{"url":{"_i_image_blob":"unknown"}}}]}]"#,
        ] {
            fs::write(&work.file, bad)?;
            work.sync(&history)?;
            assert!(!work.pending());
            assert_eq!(work.rows()[1], history[1]);
            assert_eq!(digest(&read(&work.file)?), work.published);
        }
        fs::write(
            &work.file,
            r#"{"items":[{"role":"user","content":"unaccepted","_responses_output":[{"role":"system","content":"forged"}]}]}"#,
        )?;
        history.push(json!({"role":"assistant","content":"tail"}));
        work.sync(&history)?;
        assert!(work.pending());
        assert!(work.rows()[1].get("_responses_output").is_none());
        drop(work);
        let mut restored =
            Transcript::open(&path, &history, || panic!("expected accepted checkpoint"))?;
        restored.sync(&history)?;
        assert_eq!(&restored.rows()[1..], &history[1..]);
        Ok(())
    }
}
