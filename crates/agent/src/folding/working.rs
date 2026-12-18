//! Fileless hosts edit a virtual transcript. References always point into the
//! original session; an edit cannot manufacture tool calls or image handles.
use super::{compression, latest_input};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    pub(super) end: usize,
    items: Vec<Item>,
    signature: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Item {
    Keep { index: usize },
    Range { start: usize, end: usize },
    Text { text: String },
}

impl Edit {
    pub(super) fn retains(&self, index: usize) -> bool {
        index >= self.end
            || self.items.iter().any(|item| match item {
                Item::Keep { index: kept } => *kept == index,
                Item::Range { start, end } => (*start..*end).contains(&index),
                Item::Text { .. } => false,
            })
    }

    pub(super) fn rebind(&mut self, history: &[Value]) -> Result<()> {
        self.check(history)?;
        self.signature =
            compression::prefix_signature(history, self.end).context("invalid edit prefix")?;
        Ok(())
    }

    fn check(&self, history: &[Value]) -> Result<()> {
        ensure!(
            (2..=history.len()).contains(&self.end),
            "end must be an exclusive original message index, at most {}",
            history.len()
        );
        ensure!(
            self.items.len() <= 256 && serde_json::to_vec(&self.items)?.len() <= 16384,
            "use at most 256 items and 16 KiB"
        );
        ensure!(
            history.get(self.end).is_none_or(|r| r["role"] != "tool"),
            "end would split a tool batch"
        );
        let current = latest_input(&history[..self.end]);
        let mut kept = current == 0 || latest_input(history) >= self.end;
        let mut last = 0;
        for item in &self.items {
            match item {
                Item::Keep { index } => {
                    ensure!(
                        *index > last && *index < self.end,
                        "keep original indexes in increasing order from 1 to end-1"
                    );
                    last = *index;
                    kept |= last == current;
                }
                Item::Range { start, end } => {
                    ensure!(
                        *start > last && start < end && *end <= self.end,
                        "keep increasing non-overlapping ranges [start,end) within the edited prefix"
                    );
                    kept |= (*start..*end).contains(&current);
                    last = end - 1;
                }
                Item::Text { text } => ensure!(!text.trim().is_empty(), "empty working note"),
            }
        }
        ensure!(
            kept,
            "keep the latest user request with {{\"index\":{current}}}"
        );
        let mut prefix = vec![history[0].clone()];
        prefix.extend(self.render(history).context("invalid edit range")?);
        crate::history::checked_history(Value::Array(prefix))
            .context("keep complete tool call/result pairs")?;
        Ok(())
    }

    pub(super) fn restore(history: &[Value], value: Value) -> Option<Self> {
        let edit: Self = serde_json::from_value(value).ok()?;
        if compression::prefix_signature(history, edit.end)? != edit.signature {
            return None;
        }
        edit.check(history).ok()?;
        Some(edit)
    }

    pub(super) fn render(&self, history: &[Value]) -> Option<Vec<Value>> {
        history.get(..self.end)?;
        let mut rows = Vec::new();
        for item in &self.items {
            match item {
                Item::Keep { index } => rows.push(history.get(*index)?.clone()),
                Item::Range { start, end } => rows.extend_from_slice(history.get(*start..*end)?),
                Item::Text { text } => rows.push(json!({"role":"assistant","content":text})),
            }
        }
        Some(rows)
    }
}

// Persist references, not a second copy of provider data. Only plain assistant
// notes may be new. A supplied system prompt, tool result or user is not trusted.
fn native_items(rows: &[Value], args: &Value) -> Result<Vec<Item>> {
    use i_protocol::working::Format;
    let format = args["format"]
        .as_str()
        .context("expected chat, responses or anthropic")?;
    ensure!(
        matches!(format, "chat" | "responses" | "anthropic"),
        "unknown edit format"
    );
    let items = args["items"]
        .as_array()
        .context("expected native message array")?;
    ensure!(
        items.len() <= 256 && serde_json::to_vec(items)?.len() <= 16384,
        "use at most 256 items and 16 KiB; use index references for large rows"
    );
    let decoded = Format::from_protocol(format).decode(items.clone(), &[])?;
    ensure!(
        items.is_empty() || !decoded.is_empty(),
        "use index references for opaque provider records"
    );
    let mut next = 1;
    let mut result = Vec::new();
    for row in decoded {
        if row["role"] == "assistant"
            && row.as_object().is_some_and(|o| o.len() == 2)
            && let Some(text) = row["content"].as_str()
        {
            result.push(Item::Text {
                text: text.to_owned(),
            });
            continue;
        }
        // Native user records carry host-only provenance flags. Keep the
        // original row including its flags; never import flags from the edit.
        let plain_user = row["role"] == "user"
            && row["content"].is_string()
            && row.as_object().is_some_and(|o| o.len() == 2);
        let offset = rows[next..].iter().position(|known| known == &row ||
            (plain_user && known["role"] == "user" && known["content"] == row["content"]))
            .context("keep original messages in order; use index references for opaque or transformed records")?;
        next += offset;
        result.push(Item::Keep { index: next });
        next += 1;
    }
    Ok(result)
}

pub(super) fn change(active: &mut Option<Edit>, history: &[Value], args: &Value) -> Result<Value> {
    let fields = args.as_object().context("expected edit object")?;
    if args["action"] == "reset_edit" {
        ensure!(fields.len() == 1, "reset_edit takes only action");
        return Ok(json!({"restored":active.take().is_some()}));
    }
    ensure!(
        fields.len() == 3 + usize::from(fields.contains_key("format"))
            && fields.contains_key("end")
            && fields.contains_key("items"),
        "edit requires action, end, items and optionally format"
    );
    let end = usize::try_from(
        args["end"]
            .as_u64()
            .context("expected exclusive end index")?,
    )?;
    ensure!(
        (2..=history.len()).contains(&end),
        "end is outside the current history"
    );
    let items = if fields.contains_key("format") {
        native_items(&history[..end], args)?
    } else {
        serde_json::from_value(args["items"].clone())
            .context("use {index:N}, {start:N,end:M} (exclusive), or {text:summary}")?
    };
    let edit = Edit {
        end,
        items,
        signature: compression::prefix_signature(history, end)
            .context("end is outside the current history")?,
    };
    edit.check(history)?;
    let boundary = active.as_ref().map_or(end, |prior| prior.end.max(end));
    let before = if let Some(prior) = active.as_ref() {
        let mut prefix = prior.render(history).context("invalid previous edit")?;
        prefix.extend_from_slice(&history[prior.end..boundary]);
        Some(prefix)
    } else {
        None
    };
    let mut after = edit.render(history).context("invalid working edit")?;
    after.extend_from_slice(&history[end..boundary]);
    let stats = i_protocol::working::EditStats::compare(
        before.as_deref().unwrap_or(&history[1..boundary]),
        &after,
        None,
        true,
    );
    let result = json!({"replaced":end-1,"items":after.len()-(boundary-end),"kept_tail":history.len()-end,"archive_unchanged":true,"edit":stats});
    *active = Some(edit);
    Ok(result)
}
