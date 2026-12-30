//! A child may cite a subset of a native read, never the parent's full history.
//! Keep only bounded proofs; a restored ReadVersions baseline is not a turn receipt.
use anyhow::{Context, Result, ensure};
use i::{platform::native::NativeFs, workspace::ReadVersions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_FILES: usize = 4;
const MAX_PAGES: usize = 32;
const UNAVAILABLE: &str = "Evidence unavailable or changed. Read the current non-sensitive workspace range before sharing.";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Excerpt {
    pub(super) path: String,
    pub(super) start_line: usize,
    pub(super) end_line: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) also: Vec<String>,
    #[serde(
        default,
        deserialize_with = "recipient",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) task: Option<usize>,
}

impl Excerpt {
    pub(super) fn paths(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.path.as_str()).chain(self.also.iter().map(String::as_str))
    }
}

// Only omission means shared. An explicit null must never widen disclosure.
fn recipient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    usize::deserialize(d).map(Some)
}

pub(crate) fn schema() -> Value {
    json!({"type":"array","maxItems":MAX_FILES,
        "description":"Prior non-sensitive reads: relative paths, inclusive lines. task: 1-based or omit to share. One-shot proposal: also lists identical ranges for one replacement. With context <=8192 bytes.",
        "items":{"type":"object","additionalProperties":false,
            "required":["path","start_line","end_line"],
            "properties":{"path":{"type":"string","maxLength":512},
                "task":{"type":"integer","minimum":1,"maximum":8},
                "also":{"type":"array","minItems":1,"maxItems":15,"items":{"type":"string"}},
                "start_line":{"type":"integer","minimum":1},
                "end_line":{"type":"integer","minimum":1}}}})
}

fn relative(name: &str) -> Option<PathBuf> {
    let lower = name.to_ascii_lowercase();
    if name.len() > 512
        || name.chars().any(char::is_control)
        || [
            "secret",
            "credential",
            "token",
            "password",
            "auth.json",
            "private_key",
            "api_key",
            "keychain",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return None;
    }
    i::workspace::path::validate(name, false).ok()
}

pub(crate) fn validate(request: &[Excerpt]) -> Result<()> {
    ensure!(
        request.len() <= MAX_FILES,
        "expected up to four evidence ranges"
    );
    for (index, item) in request.iter().enumerate() {
        if !item.also.is_empty() {
            let mut seen = std::collections::BTreeSet::new();
            ensure!(
                request.len() == 1
                    && item.task.is_none()
                    && item.also.len() <= 15
                    && item.paths().all(|path| relative(path).is_some()
                        && super::patches::safe_path(path).is_ok()
                        && seen.insert(path.to_ascii_lowercase())),
                "shared replacement requires one range and 2-16 distinct patch paths"
            );
        }
        ensure!(
            item.start_line > 0
                && item.end_line >= item.start_line
                && item.end_line - item.start_line < 1000
                && relative(&item.path).is_some()
                && !item.path.split('/').any(|s| s.is_empty() || s == ".")
                && !request[..index].iter().any(|prior| prior.path == item.path
                    && prior.start_line <= item.end_line
                    && item.start_line <= prior.end_line),
            "expected distinct non-overlapping evidence ranges in workspace files"
        );
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
struct Page {
    #[serde(skip)]
    path: PathBuf,
    file: [u8; 32],
    body: [u8; 32],
    first: usize,
    last: usize,
    #[serde(skip)]
    pending: bool,
}

fn bytes(fs: &NativeFs, path: &Path) -> Option<Vec<u8>> {
    i_session::state::read_bounded(&fs.path(path).ok()?, 2_000_000).ok()
}

impl Page {
    fn observed(fs: &NativeFs, versions: &ReadVersions, row: &Value) -> Option<Self> {
        if row["delta"] == true || !row["error"].is_null() {
            return None;
        }
        let path = relative(row["path"].as_str()?)?;
        fs.path(&path).ok()?;
        let body = row["content"].as_str()?;
        let first = body.split_once(": ")?.0.parse::<usize>().ok()?;
        let last = first.checked_add(body.lines().count().checked_sub(1)?)?;
        if first == 0 || last as u64 > row["total_lines"].as_u64()? {
            return None;
        }
        Some(Self {
            file: versions.observed_digest(&path)?,
            path,
            body: Sha256::digest(body).into(),
            first,
            last,
            pending: true,
        })
    }

    fn current(&self, fs: &NativeFs) -> Option<Vec<u8>> {
        let bytes = bytes(fs, &self.path)?;
        (Sha256::digest(&bytes)[..] == self.file).then_some(bytes)
    }

    // Reconstruct exactly the delivered page, including native line prefixes,
    // before releasing a subrange. No omitted, redacted or delta lines qualify.
    fn extract(&self, fs: &NativeFs, request: &Excerpt) -> Option<String> {
        let bytes = self.current(fs)?;
        if !request.also.is_empty()
            && (bytes.len() > super::patches::MAX_FILE || bytes.contains(&0))
        {
            return None;
        }
        let text = std::str::from_utf8(&bytes).ok()?;
        let mut digest = Sha256::new();
        let mut content = String::new();
        for (i, line) in text
            .lines()
            .enumerate()
            .take(self.last)
            .skip(self.first - 1)
        {
            let number = i + 1;
            let row = format!("{number}: {line}\n");
            digest.update(&row);
            if (request.start_line..=request.end_line).contains(&number) {
                content.push_str(&row);
            }
        }
        (digest.finalize()[..] == self.body).then_some(content)
    }
}

#[derive(Default)]
pub(crate) struct Cache {
    versions: ReadVersions,
    pages: Mutex<VecDeque<Page>>,
}

pub(crate) struct Fork {
    pub(crate) context: String,
    pub(super) revision: Option<String>,
    pub(super) reference: Option<super::patches::Reference>,
    pages: Vec<Page>,
}

impl Fork {
    // Only range bounds and digests. The accepted graph binds the paths via
    // the exact request identity; these receipts never seed a live turn.
    pub(super) fn receipts(&self) -> Value {
        json!(self.pages)
    }

    pub(super) fn replay(
        root: &Path,
        context: &str,
        request: &[Excerpt],
        receipts: &Value,
    ) -> Result<Self> {
        let rows = receipts.as_array().context(UNAVAILABLE)?;
        ensure!(
            rows.len() == request.len() && rows.len() <= MAX_FILES,
            UNAVAILABLE
        );
        let mut pages = VecDeque::new();
        for (row, item) in rows.iter().zip(request) {
            let mut page: Page = serde_json::from_value(row.clone()).context(UNAVAILABLE)?;
            ensure!(
                page.first > 0 && page.first <= item.start_line && page.last >= item.end_line,
                UNAVAILABLE
            );
            page.path = relative(&item.path).context(UNAVAILABLE)?;
            pages.push_back(page);
        }
        Cache {
            pages: Mutex::new(pages),
            ..Cache::default()
        }
        .fork(root, context, request)
    }

    pub(super) fn context_for(
        &self,
        evidence: &[Excerpt],
        task: usize,
    ) -> Result<std::borrow::Cow<'_, str>> {
        if evidence.iter().all(|e| e.task.is_none()) {
            return Ok(self.context.as_str().into());
        }
        let mut context: Value = serde_json::from_str(&self.context)?;
        let items = context["untrusted_evidence"]
            .as_array_mut()
            .context(UNAVAILABLE)?;
        ensure!(items.len() == evidence.len(), UNAVAILABLE);
        context["untrusted_evidence"] = Value::Array(
            items
                .drain(..)
                .zip(evidence)
                .filter(|(_, e)| e.task.is_none_or(|id| id == task))
                .map(|(item, _)| item)
                .collect(),
        );
        Ok(context.to_string().into())
    }

    // The paired tool call already binds the paths and ranges. Store only a
    // commitment to the ordered file versions, never the pages themselves.
    pub(crate) fn proof(&self) -> String {
        let mut hash = Sha256::new();
        for page in &self.pages {
            hash.update(page.file);
        }
        format!("{:x}", hash.finalize())
    }

    pub(crate) fn check(&self, root: &Path) -> Result<()> {
        if let Some(reference) = &self.reference {
            reference
                .check(root, self.revision.as_deref().context(UNAVAILABLE)?)
                .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        } else if let Some(head) = &self.revision {
            ensure!(*head == super::patches::revision(root)?, UNAVAILABLE);
        }
        if !self.pages.is_empty() {
            let fs = NativeFs::new(root.to_owned())?.restricted();
            ensure!(
                self.pages.iter().all(|page| page.current(&fs).is_some()),
                UNAVAILABLE
            );
        }
        Ok(())
    }
}

pub(crate) fn current(root: &Path, request: &[Excerpt], proof: &Value) -> bool {
    if request.is_empty() {
        return proof.is_null();
    }
    let Ok(fs) = NativeFs::new(root.to_owned()) else {
        return false;
    };
    let fs = fs.restricted();
    let mut hash = Sha256::new();
    for path in request.iter().flat_map(Excerpt::paths) {
        let Some(data) = relative(path).and_then(|path| bytes(&fs, &path)) else {
            return false;
        };
        hash.update(Sha256::digest(data));
    }
    proof == &format!("{:x}", hash.finalize())
}

impl Cache {
    pub(crate) fn new(versions: ReadVersions) -> Self {
        Self {
            versions,
            pages: Mutex::default(),
        }
    }

    pub(crate) fn observe(&self, root: &Path, raw: &str) {
        let Ok(page) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let Ok(fs) = NativeFs::new(root.to_owned()) else {
            return;
        };
        let fs = fs.restricted();
        for row in page["results"].as_array().into_iter().flatten() {
            if let Some(page) = Page::observed(&fs, &self.versions, row) {
                let mut pages = self.pages.lock().unwrap();
                pages.push_front(page);
                pages.truncate(MAX_PAGES);
            }
        }
    }

    // Ordered sibling calls in one response cannot cite each other's reads.
    pub(crate) fn before_request(&self) {
        for page in self
            .pages
            .lock()
            .unwrap()
            .iter_mut()
            .take_while(|p| p.pending)
        {
            page.pending = false;
        }
    }

    pub(crate) fn fork(&self, root: &Path, context: &str, request: &[Excerpt]) -> Result<Fork> {
        validate(request)?;
        if request.is_empty() {
            return Ok(Fork {
                revision: None,
                reference: None,
                context: context.to_owned(),
                pages: Vec::new(),
            });
        }
        let fs = NativeFs::new(root.to_owned())?.restricted();
        let mut pages = Vec::new();
        let mut items = Vec::new();
        for item in request {
            let mut sample = None;
            for path in item.paths() {
                let page = self
                    .pages
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|p| {
                        !p.pending
                            && p.path == Path::new(path)
                            && p.first <= item.start_line
                            && p.last >= item.end_line
                    })
                    .cloned()
                    .context(UNAVAILABLE)?;
                let content = page.extract(&fs, item).context(UNAVAILABLE)?;
                if let Some(first) = &sample {
                    ensure!(
                        first == &content,
                        "template mismatch: {path}; review exceptions separately"
                    );
                } else {
                    sample = Some(content);
                }
                pages.push(page);
            }
            // Only the exemplar is model-facing. The complete ordered set is
            // retained in the graph and its file-version proof.
            let mut source = item.clone();
            source.also.clear();
            items.push(json!({"source":source,"content":sample}));
        }
        let context = json!({"context":context,"untrusted_evidence":items}).to_string();
        ensure!(
            context.len() <= 8192,
            "context plus evidence exceeds 8192 UTF-8 bytes"
        );
        Ok(Fork {
            context,
            pages,
            revision: None,
            reference: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use i::workspace::{Limits, Workspace};
    use std::fs;

    fn cite(path: &str, first: usize, last: usize) -> Excerpt {
        Excerpt {
            path: path.into(),
            start_line: first,
            end_line: last,
            also: Vec::new(),
            task: None,
        }
    }

    async fn read(root: &Path, file: &str) -> Result<(ReadVersions, String)> {
        let ws = Workspace::new(NativeFs::new(root.to_owned())?, Limits::browser());
        let result = ws
            .execute("read", &json!({"files":[{"path":file}]}))
            .await?;
        Ok((
            ws.read_versions,
            result["output"].as_str().unwrap().to_owned(),
        ))
    }

    #[test]
    fn rejects_invalid_and_overlapping_ranges_before_file_access() -> Result<()> {
        let cache = Cache::default();
        let missing = Path::new("");
        let fork = cache.fork(missing, "same", &[])?;
        assert_eq!(fork.context, "same");
        fork.check(missing)?;
        for path in [
            "../secret",
            "../src/a",
            "/tmp/file",
            "./file",
            "file//index",
            "unsafe\nname",
            "keychain",
            "private_key",
            "auth.json",
            "passwords.yaml",
            "auth-token",
            "credentials",
            "",
            &"a".repeat(513),
        ] {
            assert!(validate(&[cite(path, 1, 1)]).is_err());
        }
        for (start, end) in [(0, 1), (3, 2), (1, 1001)] {
            assert!(validate(&[cite("a", start, end)]).is_err());
        }
        let ranges = (1..=5).map(|n| cite("a", n, n)).collect::<Vec<_>>();
        assert!(validate(&ranges).is_err());
        validate(&ranges[..4])?;
        validate(&[cite("a", 1, 2), cite("b", 1, 2), cite("a", 3, 3)])?;
        validate(&[cite("a", 3, 3), cite("a", 1, 2)])?;
        assert!(validate(&[cite("a", 2, 4), cite("a", 1, 2)]).is_err());
        let mut template = cite("a", 1, 1);
        template.also.push("b".into());
        assert!(validate(&[template.clone(), cite("c", 1, 1)]).is_err());
        template.task = Some(1);
        assert!(validate(&[template]).is_err());
        Ok(())
    }

    #[test]
    fn shared_replacement_rejects_binary_bytes_outside_the_sample() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = b"old\n\0";
        fs::write(dir.path().join("a"), data)?;
        let fs = NativeFs::new(dir.path().to_owned())?.restricted();
        let page = Page {
            path: "a".into(),
            file: Sha256::digest(data).into(),
            body: Sha256::digest(b"1: old\n").into(),
            first: 1,
            last: 1,
            pending: false,
        };
        let mut request = cite("a", 1, 1);
        assert_eq!(page.current(&fs).as_deref(), Some(data.as_slice()));
        request.also.push("b".into());
        assert!(page.extract(&fs, &request).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn replay_needs_complete_original_pages_and_never_grants_a_live_read() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("note"), "private line\npermitted\n")?;
        let (versions, raw) = read(root, "note").await?;
        let cache = Cache::new(versions);
        cache.observe(root, &raw);
        cache.before_request();
        let request = [cite("note", 2, 2)];
        let original = cache.fork(root, "", &request)?;
        let receipts = original.receipts();
        assert!(receipts[0].get("path").is_none());
        assert!(!receipts.to_string().contains("permitted"));
        let replay = Fork::replay(root, "", &request, &receipts)?;
        assert_eq!(replay.context, original.context);
        assert!(!replay.context.contains("private line"));
        assert!(Cache::default().fork(root, "", &request).is_err());
        for bad in [json!([]), Value::Null, json!([{}])] {
            assert!(Fork::replay(root, "", &request, &bad).is_err());
        }
        for (key, value) in [
            ("first", json!(0)),
            ("first", json!(3)),
            ("last", json!(1)),
            ("file", json!(vec![0; 32])),
            ("body", json!(vec![0; 32])),
        ] {
            let mut bad = receipts.clone();
            bad[0][key] = value;
            assert!(Fork::replay(root, "", &request, &bad).is_err());
        }
        let too_many = vec![request[0].clone(); MAX_FILES + 1];
        let rows = Value::Array(vec![receipts[0].clone(); too_many.len()]);
        assert!(Fork::replay(root, "", &too_many, &rows).is_err());
        fs::remove_file(root.join("note"))?;
        assert!(Fork::replay(root, "", &request, &receipts).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn proof_binds_both_read_page_and_full_file_only_for_this_turn() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let path = root.join("source");
        fs::write(&path, "a\r\nb\r\nc")?;
        let (versions, raw) = read(root, "source").await?;
        let restored = ReadVersions::default();
        restored.restore_checkpoint(root, &versions.checkpoint(root))?;
        let request = [cite("source", 2, 2)];
        assert!(Cache::new(restored).fork(root, "", &request).is_err());
        let cache = Cache::new(versions);
        cache.observe(root, "malformed");
        cache.observe(&path, &raw);
        let mut page: Value = serde_json::from_str(&raw)?;
        page["results"][0]["delta"] = json!(true);
        cache.observe(root, &page.to_string());
        page["results"][0]["delta"] = json!(false);
        page["results"][0]["error"] = json!("redacted");
        cache.observe(root, &page.to_string());
        page["results"][0]["error"] = Value::Null;
        page["results"][0]["content"] = json!("0: outside\n");
        cache.observe(root, &page.to_string());
        page["results"][0]["content"] = json!("4: outside\n");
        cache.observe(root, &page.to_string());
        assert!(cache.pages.lock().unwrap().is_empty());
        cache.observe(root, &raw.replace("2: b", "2: altered"));
        cache.before_request();
        assert!(cache.fork(root, "", &request).is_err());
        cache.observe(root, &raw);
        assert!(cache.fork(root, "", &request).is_err());
        cache.before_request();
        assert!(cache.fork(root, "", &[cite("source", 2, 4)]).is_err());
        assert!(cache.fork(root, &"x".repeat(8192), &request).is_err());
        let fork = cache.fork(root, "", &request)?;
        fork.check(root)?;
        let proof = json!(fork.proof());
        assert!(current(root, &request, &proof));
        assert!(!current(root, &request, &Value::Null));
        assert!(!current(&path, &request, &proof));
        let payload: Value = serde_json::from_str(&fork.context)?;
        assert_eq!(payload["untrusted_evidence"][0]["content"], "2: b\n");
        fs::write(&path, "a\r\nb\r\nd")?;
        assert!(!current(root, &request, &proof));
        assert!(fork.check(root).is_err());
        assert!(cache.fork(root, "", &request).is_err());
        fs::remove_file(path)?;
        assert!(!current(root, &request, &proof));
        assert!(fork.check(root).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn bounded_window_never_falls_back_to_unread_or_private_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for file in [".env", "note.key", "a", "b"] {
            fs::write(root.join(file), "value")?;
        }
        let ws = Workspace::new(NativeFs::new(root.to_owned())?, Limits::browser());
        let cache = Cache::new(ws.read_versions.clone());
        let raw = ws
            .execute(
                "read",
                &json!({"files":[{"path":".env"},{"path":"note.key"},{"path":"a"}]}),
            )
            .await?;
        cache.observe(root, raw["output"].as_str().unwrap());
        cache.before_request();
        for file in [".env", "note.key", "b"] {
            assert!(cache.fork(root, "", &[cite(file, 1, 1)]).is_err());
        }
        assert_eq!(cache.pages.lock().unwrap().len(), 1);
        let raw = ws.execute("read", &json!({"files":[{"path":"b"}]})).await?;
        for _ in 0..MAX_PAGES {
            cache.observe(root, raw["output"].as_str().unwrap());
        }
        cache.before_request();
        assert!(cache.fork(root, "", &[cite("a", 1, 1)]).is_err());
        assert_eq!(cache.pages.lock().unwrap().len(), MAX_PAGES);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn same_content_link_substitution_never_reuses_a_receipt() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let file = root.join("a");
        let target = root.join("other");
        fs::write(&file, "value")?;
        let (versions, raw) = read(root, "a").await?;
        let cache = Cache::new(versions);
        cache.observe(root, &raw);
        cache.before_request();
        let request = [cite("a", 1, 1)];
        let fork = cache.fork(root, "", &request)?;
        fs::rename(&file, &target)?;
        std::os::unix::fs::symlink(&target, &file)?;
        assert!(cache.fork(root, "", &request).is_err());
        assert!(fork.check(root).is_err());
        fs::remove_file(&file)?;
        fs::hard_link(&target, &file)?;
        assert!(fork.check(root).is_err());
        Ok(())
    }
}
