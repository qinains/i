//! Split large, invisible text out of a working history. Keep message
//! indexes and tool pairing stable; never use the split copy as evidence.
use super::*;

const HIDDEN: &str = "[Archived text]";

fn placeholder(row: &Value) -> Option<String> {
    let text = row["content"].as_str()?;
    if text.len() < 2048 {
        return None;
    }
    match row["role"].as_str()? {
        "tool" if !text.starts_with("ERROR:") && !text.starts_with("INTERRUPTED:") => {
            // Batch folding checks a byte saving of 192 bytes/result plus
            // up to 512 bytes for a note. Keep the durable output pointer.
            let prefix = &text[..text.floor_char_boundary(768)];
            (durable_tool_address(prefix) == durable_tool_address(text))
                .then(|| format!("{prefix}\n{HIDDEN}"))
        }
        "assistant" => Some(HIDDEN.to_owned()),
        _ => None,
    }
}

impl Folds {
    fn rebind(mut self, history: &[Value], expected: &[Value]) -> Result<Value> {
        if let Some(edit) = &mut self.edit {
            edit.rebind(history)?;
        }
        if let Some(old) = self.summary.take() {
            self.summary =
                Some(Summary::new(history, old.cut, old.note).context("invalid summary")?);
        }
        for (&start, fold) in &mut self.attempts {
            fold.signature = attempt_signature(history, start, fold.end)
                .context("invalid attempt")?
                .1;
        }
        let snapshot = self.snapshot();
        let checked = Self::restore(history, snapshot.clone());
        ensure!(
            checked.snapshot() == snapshot && checked.project(history).as_ref() == expected,
            "detached history changed model input"
        );
        Ok(snapshot)
    }

    pub(crate) fn pack(history: &mut [Value], snapshot: Value) -> Result<(Value, Value)> {
        let folds = Self::restore(history, snapshot.clone());
        ensure!(folds.snapshot() == snapshot, "invalid saved folds");
        let cut = folds.summary.as_ref().map_or(0, |s| s.cut);
        let mut hidden = BTreeSet::new();
        for (&start, fold) in &folds.items {
            hidden.extend(start + 1..=start + fold.ids.len());
        }
        let mut working = history.to_vec();
        let mut evidence = serde_json::Map::new();
        for (index, row) in working.iter_mut().enumerate().skip(1) {
            let removed = match &folds.edit {
                Some(edit) if edit.end > cut && index < edit.end => !edit.retains(index),
                _ => index < cut || hidden.contains(&index),
            };
            if !removed || folds.inputs.contains_key(&index) || folds.replies.contains_key(&index) {
                continue;
            }
            if let Some(text) = placeholder(row) {
                evidence.insert(index.to_string(), row["content"].take());
                row["content"] = Value::String(text);
            }
        }
        if evidence.is_empty() {
            return Ok((snapshot, Value::Null));
        }
        let expected = folds.project(history).into_owned();
        let snapshot = folds.rebind(&working, &expected)?;
        history.swap_with_slice(&mut working);
        Ok((snapshot, Value::Object(evidence)))
    }

    pub(crate) fn unpack(history: &mut [Value], snapshot: Value, evidence: Value) -> Result<Value> {
        let folds = Self::restore(history, snapshot.clone());
        ensure!(folds.snapshot() == snapshot, "invalid working folds");
        let Value::Object(entries) = evidence else {
            anyhow::bail!("missing archived text")
        };
        let mut restored = history.to_vec();
        for (key, value) in entries {
            let index = key.parse::<usize>()?;
            ensure!(
                index > 0 && key == index.to_string(),
                "invalid archive index"
            );
            let row = restored
                .get_mut(index)
                .context("archive index out of bounds")?;
            let stub = row["content"].take();
            row["content"] = value;
            let expected = placeholder(row).context("invalid archived text")?;
            ensure!(
                stub.as_str() == Some(expected.as_str()),
                "changed working row"
            );
        }
        let expected = folds.project(history).into_owned();
        let snapshot = folds.rebind(&restored, &expected)?;
        history.swap_with_slice(&mut restored);
        Ok(snapshot)
    }
}
