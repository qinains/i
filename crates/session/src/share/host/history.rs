//! Page tokens point into pinned, read-only snapshot generations. No cache writes.
use super::Response;
use crate::{
    dialogue::{DialogueEntry, dialogue_entries},
    session_log::index::Index,
};
use anyhow::Result;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

type ImageHandle = std::sync::Arc<std::sync::Mutex<crate::session_images::VerifiedImage>>;
const VERSIONS: usize = 3;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Position {
    end: usize,
    skip: usize,
}

struct Snapshot {
    last_read: Instant,
    session: PathBuf,
    workspace: PathBuf,
    index: Index,
    images: HashMap<String, ImageHandle>,
    tokens: HashMap<Uuid, Position>,
    ids: HashMap<Position, Uuid>,
}

impl Snapshot {
    fn token(&mut self, position: Position) -> Uuid {
        let id = *self.ids.entry(position).or_insert_with(Uuid::new_v4);
        self.tokens.insert(id, position);
        id
    }

    fn fetch(&mut self, before: Option<Uuid>) -> Result<Response> {
        self.last_read = Instant::now();
        let Position { mut end, mut skip } =
            before.map(|id| self.tokens[&id]).unwrap_or(Position {
                end: self.index.dialogue_len(),
                skip: 0,
            });
        let mut results = HashMap::new();
        let mut group_end = end;
        let mut remaining = Index::DIALOGUE_PAGE_BYTES;
        let mut bytes = 0;
        let mut items = Vec::new();
        let mut next = None;
        'scan: while end > 0 {
            let size = self.index.record_bytes(end - 1).unwrap_or_default();
            if size > remaining && !items.is_empty() {
                // Re-read any pending results with their call on the next page.
                next = Some(self.token(Position {
                    end: group_end,
                    skip,
                }));
                break;
            }
            remaining = remaining.saturating_sub(size);
            end -= 1;
            let message = self.index.dialogue_row(end)?;
            let images: Vec<_> = message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "image_url")
                .filter_map(|part| part.pointer("/image_url/url/_i_image_blob")?.as_str())
                .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                .take(32)
                .map(str::to_owned)
                .collect();
            let entries = dialogue_entries(message, &mut results);
            if entries.is_empty() {
                continue;
            }
            for (n, entry) in entries.into_iter().enumerate().skip(skip) {
                let start = items.len();
                match entry {
                    DialogueEntry::Message(message) if message.is_user => {
                        let mut item = json!({"user":message.text.strip_prefix("> ").unwrap_or(&message.text)});
                        if !images.is_empty() {
                            item["images"] = json!(images);
                        }
                        items.push(item);
                    }
                    DialogueEntry::Message(message) => {
                        items.push(json!({"output":format!("{}\n",message.text)}))
                    }
                    DialogueEntry::Tool { call, result } => {
                        for event in result.into_iter().chain([call]) {
                            let mut item = json!({});
                            item["tool"] = event;
                            items.push(item);
                        }
                    }
                }
                for item in &mut items[start..] {
                    let base = match self.index.message_id(end) {
                        Some(id) => id,
                        None => {
                            let digest = Sha256::digest(serde_json::to_vec(item)?);
                            format!("{end}:{digest:x}")
                        }
                    };
                    let kind = item["tool"]["type"].as_str().unwrap_or("message");
                    item["messageId"] = json!(format!("{base}:{n}:{kind}"));
                    bytes += item.to_string().len();
                }
                if start > 0 && (bytes > 128 * 1024 || items.len() > 32) {
                    items.truncate(start);
                    next = Some(self.token(Position {
                        end: group_end,
                        skip: n,
                    }));
                    break 'scan;
                }
            }
            group_end = end;
            skip = 0;
        }
        for item in &items {
            if let Some(images) = item["images"].as_array() {
                for hash in images.iter().filter_map(|v| v.as_str()) {
                    self.images.entry(hash.to_owned()).or_default();
                }
            }
        }
        items.reverse();
        Ok(Response::History { items, next })
    }
}

#[derive(Default)]
pub(super) struct History(VecDeque<Snapshot>);

impl History {
    pub fn expire_idle(&mut self, now: Instant) {
        self.0.retain(|snapshot| {
            now.saturating_duration_since(snapshot.last_read) < Duration::from_secs(600)
        });
    }

    pub fn image_handle(
        &mut self,
        session: &Path,
        workspace: &Path,
        hash: &str,
    ) -> Option<ImageHandle> {
        self.expire_idle(Instant::now());
        let snapshot = self.0.iter_mut().find(|s| {
            s.session == session && s.workspace == workspace && s.images.contains_key(hash)
        })?;
        snapshot.last_read = Instant::now();
        snapshot.images.get(hash).cloned()
    }

    pub fn image(
        handle: Option<ImageHandle>,
        session: &Path,
        hash: &str,
        original: bool,
        offset: usize,
    ) -> Result<Response> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let Some(handle) = handle else {
            return Ok(Response::HistoryExpired);
        };
        let (payload, more) = handle
            .lock()
            .map_err(|_| anyhow::anyhow!("image unavailable"))?
            .read(session, hash, offset, original)?;
        if original {
            return Ok(Response::Image {
                data: payload,
                more,
            });
        }
        let bytes = STANDARD.decode(payload)?;
        let mut reader =
            image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        let thumb = reader.decode()?.thumbnail(160, 160).to_rgba8();
        let mut out = std::io::Cursor::new(Vec::new());
        thumb.write_to(&mut out, image::ImageFormat::Png)?;
        Ok(Response::Image {
            data: STANDARD.encode(out.into_inner()),
            more: false,
        })
    }

    pub fn page(
        &mut self,
        session: &Path,
        workspace: &Path,
        before: Option<Uuid>,
    ) -> Result<Response> {
        self.expire_idle(Instant::now());
        if !session.try_exists()? {
            self.0.clear();
            return Ok(if before.is_some() {
                Response::HistoryExpired
            } else {
                Response::History {
                    items: Vec::new(),
                    next: None,
                }
            });
        }
        anyhow::ensure!(
            std::fs::symlink_metadata(session)?.is_file(),
            "expected a regular session file"
        );
        if let Some(snapshot) = self.0.iter_mut().find(|s| {
            s.workspace == workspace
                && s.session == session
                && match before {
                    Some(id) => s.tokens.contains_key(&id),
                    None => s
                        .index
                        .revision
                        .as_ref()
                        .is_some_and(|r| r.current(session)),
                }
        }) {
            return snapshot.fetch(before);
        }
        if before.is_some() {
            return Ok(Response::HistoryExpired);
        }
        let index = Index::build(session, workspace)?;
        self.0.truncate(VERSIONS - 1);
        self.0.push_front(Snapshot {
            last_read: Instant::now(),
            session: session.into(),
            workspace: workspace.into(),
            index,
            images: HashMap::new(),
            ids: HashMap::new(),
            tokens: HashMap::new(),
        });
        self.0[0].fetch(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    #[test]
    fn two_readers_traverse_one_hundred_thousand_messages() {
        use crate::share::{Access, Request, SessionHost};
        use std::{
            fs::File,
            io::{BufWriter, Write},
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let generation = Uuid::new_v4().simple().to_string();
        File::create(
            dir.path()
                .join(format!("session.json.journal-{generation}")),
        )
        .unwrap();
        let mut file = BufWriter::new(File::create(&path).unwrap());
        write!(
            file,
            r#"{{"version":1,"workspace":{},"log_generation":"{generation}","messages":["#,
            json!(dir.path())
        )
        .unwrap();
        let padding = "x".repeat(150);
        for i in 0..100_000 {
            if i > 0 {
                file.write_all(b",").unwrap();
            }
            write!(file, r#"{{"role":"user","content":"{i}:{padding}"}}"#).unwrap();
        }
        file.write_all(b"]}").unwrap();
        file.flush().unwrap();
        drop(file);
        assert!(path.metadata().unwrap().len() > 16 * 1024 * 1024);
        let host = SessionHost::open(dir.path(), None).unwrap();
        {
            let mut state = host.state().unwrap();
            state.background = true;
            state.history_source = Some((path, dir.path().into()));
        }
        let read = || {
            let mut before = None;
            let mut remaining = 100_000;
            let mut page_ids = Vec::new();
            loop {
                let Response::History { items, next } = host
                    .dispatch(Access::Control, Request::History { before })
                    .unwrap()
                else {
                    panic!()
                };
                assert!(!items.is_empty());
                for item in items.iter().rev() {
                    remaining -= 1;
                    assert_eq!(item["user"], format!("{remaining}:{padding}"));
                }
                let Some(id) = next else { break };
                page_ids.push(id);
                before = next;
            }
            assert_eq!(remaining, 0);
            page_ids
        };
        std::thread::scope(|s| {
            let other = s.spawn(read);
            assert_eq!(read(), other.join().unwrap());
        });
        let mut history = host.history.lock().unwrap();
        let snapshot = &history.0[0];
        assert_eq!(snapshot.index.len(), 100_000);
        // Track the resident index cost, not flaky wall-clock timings.
        assert!(snapshot.index.retained_span_bytes() <= 4 * 1024 * 1024);
        assert!(snapshot.tokens.len() <= 100_000 / 32);
        let last = snapshot.last_read;
        history.expire_idle(last + Duration::from_secs(599));
        assert_eq!(history.0.len(), 1);
        history.expire_idle(last + Duration::from_secs(600));
        assert!(history.0.is_empty());
    }

    #[test]
    fn independent_readers_pin_pages_across_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = crate::session_log::Writer::open(&path, dir.path()).unwrap();
        let mut messages: Vec<_> = (0..100)
            .map(|i| json!({"role":"user","content":i.to_string()}))
            .collect();
        writer.commit(&messages, &Value::Null).unwrap();
        let mut history = History::default();
        let first = history.page(&path, dir.path(), None).unwrap();
        assert_eq!(history.page(&path, dir.path(), None).unwrap(), first);
        let Response::History { next, .. } = first else {
            panic!()
        };
        let token = next.unwrap();
        messages.push(json!({"role":"user","content":"new"}));
        writer.commit(&messages, &Value::Null).unwrap();
        let second = history.page(&path, dir.path(), next).unwrap();
        assert_eq!(history.page(&path, dir.path(), next).unwrap(), second);
        let Response::History { items, .. } = second else {
            panic!()
        };
        assert_eq!(items[0]["user"], "36");
        assert_eq!(
            history
                .page(&path, &dir.path().join("other"), next)
                .unwrap(),
            Response::HistoryExpired
        );
        let Response::History { items, .. } = history.page(&path, dir.path(), None).unwrap() else {
            panic!()
        };
        assert_eq!(items.last().unwrap()["user"], "new");
        let stable = items[0]["messageId"].clone();
        for n in 0..2 {
            messages.pop();
            messages.push(json!({"role":"user","content":format!("replaced-{n}")}));
            writer.commit(&messages, &Value::Null).unwrap();
            let Response::History { items, .. } = history.page(&path, dir.path(), None).unwrap()
            else {
                panic!()
            };
            assert_eq!(items[0]["messageId"], stable);
            assert_eq!(items.last().unwrap()["user"], format!("replaced-{n}"));
            let previous = history.page(&path, dir.path(), Some(token)).unwrap();
            assert_eq!(matches!(previous, Response::HistoryExpired), n == 1);
        }
    }

    #[test]
    fn image_reads_require_visible_user_attachments_and_explicit_original() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = crate::session_log::Writer::open(&path, dir.path()).unwrap();
        let mut image = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(320, 64)
            .write_to(&mut image, image::ImageFormat::Png)
            .unwrap();
        let payload = STANDARD.encode(image.into_inner());
        let messages = vec![
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/png;base64,{payload}")}}]}),
        ];
        writer.commit(&messages, &Value::Null).unwrap();
        let mut h = History::default();
        let Response::History { items, .. } = h.page(&path, dir.path(), None).unwrap() else {
            panic!()
        };
        assert!(!items[0].to_string().contains(&payload));
        let hash = items[0]["images"][0].as_str().unwrap();
        assert!(
            h.image_handle(&path, &dir.path().join("other"), hash)
                .is_none()
        );
        assert!(
            h.image_handle(&dir.path().join("copy.json"), dir.path(), hash)
                .is_none()
        );
        assert_eq!(
            History::image(
                h.image_handle(&path, dir.path(), "unknown"),
                &path,
                "unknown",
                true,
                0
            )
            .unwrap(),
            Response::HistoryExpired
        );
        let Response::Image { data, .. } = History::image(
            h.image_handle(&path, dir.path(), hash),
            &path,
            hash,
            false,
            0,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            image::load_from_memory(&STANDARD.decode(data).unwrap())
                .unwrap()
                .width(),
            160
        );
        assert_eq!(
            History::image(
                h.image_handle(&path, dir.path(), hash),
                &path,
                hash,
                true,
                0
            )
            .unwrap(),
            Response::Image {
                data: payload,
                more: false
            }
        );
    }

    #[test]
    fn disappearing_checkpoint_expires_pinned_pages_without_recreating_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let path = root.join("session.json");
        let other = root.join("other.json");
        // Each message fits the 16 KiB preview, but nine exceed the 128 KiB page.
        let large = "旧".repeat(5000);
        let messages: Vec<_> = (0..9)
            .map(|n| json!({"role":"user","content":format!("{n}:{large}")}))
            .collect();
        crate::session_log::Writer::open(&path, root)?.commit(&messages, &Value::Null)?;
        let mut history = History::default();
        let Response::History { items, next } = history.page(&path, root, None)? else {
            panic!("expected a page")
        };
        assert_eq!(items.len(), 8);
        for (item, message) in items.iter().zip(&messages[1..]) {
            assert_eq!(item["user"], message["content"]);
        }
        let token = Some(next.expect("older page"));
        crate::session_log::Writer::open(&other, root)?.commit(&[], &Value::Null)?;
        assert_eq!(history.page(&other, root, token)?, Response::HistoryExpired);
        let Response::History { items, next } = history.page(&path, root, token)? else {
            panic!("other session must not spend the original cursor")
        };
        assert!(next.is_none());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["user"], messages[0]["content"]);
        let moved = root.join("held.json");
        std::fs::rename(&path, &moved)?;
        assert_eq!(history.page(&path, root, token)?, Response::HistoryExpired);
        assert_eq!(
            history.page(&path, root, None)?,
            Response::History {
                items: Vec::new(),
                next: None
            }
        );
        assert!(!path.try_exists()?);
        std::fs::rename(&moved, &path)?;
        assert_eq!(history.page(&path, root, token)?, Response::HistoryExpired);
        let Response::History { next, .. } = history.page(&path, root, None)? else {
            panic!("restored checkpoint must open normally")
        };
        assert!(next.is_some());
        assert_ne!(next, token);
        history.expire_idle(Instant::now() + Duration::from_secs(600));
        assert_eq!(history.page(&path, root, next)?, Response::HistoryExpired);
        Ok(())
    }

    #[test]
    fn source_budget_rewinds_the_whole_pending_group() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = crate::session_log::Writer::open(&path, dir.path()).unwrap();
        writer
            .commit(
                &[
                    json!({"role":"assistant","tool_calls":[
                {"id":"a","function":{"name":"read","arguments":"{}"}}
            ],"padding":"x".repeat(Index::DIALOGUE_PAGE_BYTES)}),
                    json!({"role":"tool","tool_call_id":"a","content":"answer"}),
                    json!({"role":"assistant","content":"latest"}),
                ],
                &Value::Null,
            )
            .unwrap();
        let mut history = History::default();
        let Response::History { items, next } = history.page(&path, dir.path(), None).unwrap()
        else {
            panic!()
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["output"], "latest\n");
        assert!(next.is_some());
        let Response::History { items, next } = history.page(&path, dir.path(), next).unwrap()
        else {
            panic!()
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["tool"]["id"], "a");
        assert_eq!(items[1]["tool"]["text"], "answer");
        assert!(next.is_none());
    }

    #[test]
    fn pages_never_split_a_tool_from_its_result() {
        use serde_json::json;
        let mut messages = vec![
            json!({"role":"user","content":"start"}),
            json!({"role":"assistant","tool_calls":[
                {"id":"a","function":{"name":"shell","arguments":"{}"}},
                {"id":"b","function":{"name":"read","arguments":"{}"}}
            ]}),
            json!({"role":"tool","tool_call_id":"b","content":"answer"}),
        ];
        messages.extend((0..31).map(|i| json!({"role":"assistant","content":i.to_string()})));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = crate::session_log::Writer::open(&path, dir.path()).unwrap();
        writer.commit(&messages, &Value::Null).unwrap();
        let mut history = History::default();
        let Response::History { items, next } = history.page(&path, dir.path(), None).unwrap()
        else {
            panic!()
        };
        assert!(next.is_some());
        assert_eq!(items.len(), 31);
        assert_eq!(items[0]["output"], "0\n");
        let Response::History { items, next } = history.page(&path, dir.path(), next).unwrap()
        else {
            panic!()
        };
        assert!(next.is_none());
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["user"], "start");
        assert_eq!(items[1]["tool"]["id"], "a");
        assert_eq!(items[2]["tool"]["id"], "b");
        assert_eq!(items[3]["tool"]["text"], "answer");
    }
}
