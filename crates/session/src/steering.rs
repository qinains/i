use super::state;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};

pub const INBOX_ENV: &str = "I_CONSOLE_STEERING_INBOX";

const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Inbox {
    items: Vec<Value>,
}

fn load(path: &Path) -> Result<Inbox> {
    if !path.try_exists()? {
        return Ok(Inbox::default());
    }
    Ok(serde_json::from_slice(&state::read_bounded(
        path, MAX_BYTES,
    )?)?)
}

pub fn has_pending(path: &Path) -> Result<bool> {
    Ok(!pending(path)?.is_empty())
}

pub fn pending(path: &Path) -> Result<Vec<Value>> {
    // Writers replace the whole file, so a reader only needs one snapshot.
    Ok(load(path)?.items)
}

fn update<T>(path: &Path, change: impl FnOnce(&mut Vec<Value>) -> Result<(T, bool)>) -> Result<T> {
    use std::io::Write;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let mut inbox = load(path)?;
    let (result, changed) = change(&mut inbox.items)?;
    if changed {
        let bytes = serde_json::to_vec(&inbox)?;
        ensure!(bytes.len() <= MAX_BYTES, "steering inbox too large");
        state::storage::stage(|| {
            let mut temp =
                tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
            temp.write_all(&bytes)?;
            state::commit_temp(temp, path)
        })?;
    }
    Ok(result)
}

pub fn enqueue(path: &Path, text: &str) -> Result<(String, usize)> {
    let id = uuid::Uuid::new_v4();
    let count = enqueue_batch(path, [(id, text)])?;
    Ok((id.simple().to_string(), count))
}

/// Only host-typed directions may become constraints on a local goal.
pub fn enqueue_local(path: &Path, text: &str) -> Result<(String, usize)> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    update(path, |items| {
        ensure!(!text.trim().is_empty(), "empty steering input");
        items.push(json!({"id":id,"text":text,"local":true}));
        Ok(((id, items.len()), true))
    })
}

pub fn enqueue_batch<'a>(
    path: &Path,
    inputs: impl IntoIterator<Item = (uuid::Uuid, &'a str)>,
) -> Result<usize> {
    update(path, |items| {
        let before = items.len();
        for (id, text) in inputs {
            ensure!(!text.trim().is_empty(), "empty steering input");
            items.push(json!({"id":id.simple().to_string(),"text":text}));
        }
        Ok((items.len(), before != items.len()))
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
    let messages = data["messages"]
        .as_array_mut()
        .context("missing messages")?;
    let seen: HashSet<String> = messages
        .iter()
        .filter_map(|m| m["_steering_id"].as_str().map(str::to_owned))
        .collect();
    if event == "before_turn" {
        for item in pending(path)? {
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
        update(path, |items| {
            let before = items.len();
            items.retain(|item| !item["id"].as_str().is_some_and(|id| seen.contains(id)));
            Ok(((), before != items.len()))
        })?;
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_unmatched_saves_leave_inbox_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inbox.json");
        assert!(pending(&path).unwrap().is_empty());
        assert!(!path.exists());
        let original = b"{ \"items\": [] }";
        std::fs::write(&path, original).unwrap();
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
