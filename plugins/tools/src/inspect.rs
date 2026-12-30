use super::{Workspace, field, number};
use crate::platform::FileSystem;
use anyhow::{Context, Result, ensure};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf};

const SCAN_BYTES: usize = 64 * 1024 * 1024;
const ENTRIES: usize = 10_000;

#[derive(Default, Clone)]
pub struct ReadVersions(
    std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Version>>>,
    std::sync::Arc<std::sync::Mutex<FileDigests>>,
);
#[derive(Default)]
struct FileDigests {
    recent: std::collections::VecDeque<([u8; 32], [u8; 32])>,
    // Eviction must not turn a stale write into a blind first write. This
    // bounded filter can only cause an extra read; never grant a write.
    evicted: Vec<u8>,
}

impl FileDigests {
    const FILTER_BYTES: usize = 32768;

    fn key(path: &std::path::Path) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::digest(path.as_os_str().as_encoded_bytes()).into()
    }

    fn bits(key: &[u8; 32]) -> [(usize, u8); 4] {
        std::array::from_fn(|i| {
            let n = 3 * i;
            let byte = usize::from(u16::from_le_bytes([key[n], key[n + 1]])) % Self::FILTER_BYTES;
            (byte, 1 << (key[n + 2] & 7))
        })
    }

    fn expected(&self, path: &std::path::Path) -> Result<Option<[u8; 32]>> {
        let key = Self::key(path);
        if let Some((_, digest)) = self.recent.iter().find(|(p, _)| p == &key) {
            return Ok(Some(*digest));
        }
        ensure!(
            self.evicted.is_empty()
                || Self::bits(&key)
                    .iter()
                    .any(|&(byte, bit)| self.evicted[byte] & bit == 0),
            "file read baseline expired; read the current file before editing or overwriting it"
        );
        Ok(None)
    }
}

struct Version {
    id: String,
    lines: Vec<u64>,
}

impl ReadVersions {
    /// Full-file freshness proof only; this does not authorize disclosing any lines.
    pub fn observed_digest(&self, path: &std::path::Path) -> Option<[u8; 32]> {
        self.1
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expected(path)
            .ok()
            .flatten()
    }

    // Opaque per-session baseline: no paths, text or line-delta data.
    pub fn checkpoint(&self, root: &std::path::Path) -> Vec<u8> {
        use sha2::{Digest, Sha256};
        let files = self.1.lock().unwrap_or_else(|e| e.into_inner());
        if files.recent.is_empty() && files.evicted.is_empty() {
            return Vec::new();
        }
        let mut bytes = b"IRV1".to_vec();
        bytes.extend(FileDigests::key(root));
        bytes.extend((files.recent.len() as u16).to_le_bytes());
        for (key, digest) in &files.recent {
            bytes.extend(key);
            bytes.extend(digest);
        }
        bytes.extend(&files.evicted);
        bytes.extend(Sha256::digest(&bytes));
        bytes
    }

    pub fn restore_checkpoint(&self, root: &std::path::Path, data: &[u8]) -> Result<()> {
        use sha2::{Digest, Sha256};
        let mut files = self.1.lock().unwrap_or_else(|e| e.into_inner());
        // A damaged checkpoint must never silently enable blind writes.
        files.recent.clear();
        files.evicted = vec![255; FileDigests::FILTER_BYTES];
        ensure!(
            data.len() >= 70 && data.starts_with(b"IRV1"),
            "invalid read checkpoint"
        );
        let (body, checksum) = data.split_at(data.len() - 32);
        ensure!(
            Sha256::digest(body)[..] == *checksum && body[4..36] == FileDigests::key(root),
            "read checkpoint mismatch"
        );
        let count = usize::from(u16::from_le_bytes([body[36], body[37]]));
        let end = 38 + 64 * count;
        ensure!(
            count <= 512 && (body.len() == end || body.len() == end + FileDigests::FILTER_BYTES),
            "invalid read checkpoint length"
        );
        for entry in body[38..end].as_chunks::<64>().0 {
            files
                .recent
                .push_back((entry[..32].try_into()?, entry[32..].try_into()?));
        }
        files.evicted = body[end..].to_vec();
        Ok(())
    }

    // Independent of the optional line-delta cache: a plain read also establishes
    // the baseline for subsequent mutations in this workspace.
    pub(crate) fn observe(&self, path: &std::path::Path, bytes: &[u8]) {
        self.remember(path, bytes, false);
    }

    fn remember(&self, path: &std::path::Path, bytes: &[u8], snippet: bool) {
        use sha2::{Digest, Sha256};
        if path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return;
        }
        let digest = Sha256::digest(bytes).into();
        let mut files = self.1.lock().unwrap_or_else(|e| e.into_inner());
        // A snippet establishes first sight, but cannot resolve a conflict:
        // changes elsewhere in the file might not have matched the query.
        if snippet && !matches!(files.expected(path), Ok(None)) {
            return;
        }
        let key = FileDigests::key(path);
        files.recent.retain(|(p, _)| p != &key);
        files.recent.push_front((key, digest));
        if files.recent.len() > 512
            && let Some((old, _)) = files.recent.pop_back()
        {
            files.evicted.resize(FileDigests::FILTER_BYTES, 0);
            for (byte, bit) in FileDigests::bits(&old) {
                files.evicted[byte] |= bit;
            }
        }
    }

    pub(crate) fn check(&self, path: &std::path::Path, bytes: Option<&[u8]>) -> Result<()> {
        use sha2::{Digest, Sha256};
        let expected = self
            .1
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expected(path)?;
        if let Some(expected) = expected {
            ensure!(
                bytes.is_some_and(|b| Sha256::digest(b)[..] == expected),
                "file changed since last read; read the current file and reconcile external changes before retrying"
            );
        }
        Ok(())
    }

    fn push_range(
        &self,
        page: &mut Page,
        mut record: Value,
        since: &str,
        text: &str,
        start: usize,
        end: usize,
    ) -> bool {
        use std::hash::{DefaultHasher, Hash, Hasher};
        fn hash(s: impl Hash) -> u64 {
            let mut h = DefaultHasher::new();
            s.hash(&mut h);
            h.finish()
        }
        let scope = format!("{:016x}-", hash((&record["path"], start, end)));
        let old = if since.starts_with(&scope) {
            self.0.lock().ok().and_then(|cache| {
                cache
                    .iter()
                    .find(|row| row.id == since)
                    .map(|row| row.lines.clone())
            })
        } else {
            None
        };
        let mut lines = Vec::new();
        let mut content = String::new();
        for (i, line) in text
            .lines()
            .skip(start - 1)
            .take(end - start + 1)
            .enumerate()
        {
            let fingerprint = hash(line);
            lines.push(fingerprint);
            if old.as_ref().and_then(|v| v.get(i)) == Some(&fingerprint) {
                continue;
            }
            // Fall back to an ordinary page rather than emitting a partial delta.
            if content.len() + line.len() >= page.budget - page.used {
                return false;
            }
            content.push_str(&format!("{}: {line}\n", start + i));
        }
        if let Some(old) = old {
            record["delta"] = json!(true);
            record["unchanged"] = json!(old == lines);
        }
        let id = format!("{scope}{:016x}", hash(&lines));
        record["content"] = Value::String(content);
        record["version"] = json!(id);
        record["range_lines"] = json!(lines.len());
        let Ok(mut cache) = self.0.lock() else {
            return false;
        };
        if !page.push(record) {
            return false;
        }
        // Keep a frequently compared baseline hot even when the delta changes.
        if since != id
            && since.starts_with(&scope)
            && let Some(index) = cache.iter().position(|row| row.id == since)
            && let Some(baseline) = cache.remove(index)
        {
            cache.push_back(baseline);
        }
        if let Some(index) = cache.iter().position(|row| row.id == id) {
            cache.remove(index);
        } else if cache.len() >= 32 {
            cache.pop_front();
        }
        cache.push_back(Version { id, lines });
        true
    }
}

// Reserve space for continuation metadata; the final JSON is never silently clipped.
struct Page {
    results: Vec<Value>,
    used: usize,
    budget: usize,
}
impl Page {
    fn new<F: FileSystem>(ws: &Workspace<F>, args: &Value) -> Result<Self> {
        let budget = number(args, "max_bytes", 12_000)?;
        ensure!(
            (1024..=64_000).contains(&budget),
            "max_bytes must be 1024..64000"
        );
        ensure!(
            ws.limits.output_bytes >= 1024,
            "tool output allowance must be at least 1024 bytes"
        );
        Ok(Self {
            results: Vec::new(),
            used: 0,
            budget: budget.min(ws.limits.output_bytes),
        })
    }
    fn push(&mut self, value: Value) -> bool {
        let size = value.to_string().len();
        if self.used + size >= self.budget - 384 {
            return false;
        }
        self.used += size + 1;
        self.results.push(value);
        true
    }
    fn finish(self, next: Value, skipped: usize) -> Result<Value> {
        let output =
            json!({"results":self.results,"truncated":!next.is_null(),"next":next,"skipped":skipped}).to_string();
        ensure!(
            output.len() <= self.budget,
            "output metadata exceeds budget; narrow the request"
        );
        Ok(json!({"output":output}))
    }
}

fn flag(args: &Value, key: &str, default: bool) -> Result<bool> {
    args.get(key)
        .map(|v| v.as_bool().with_context(|| format!("invalid {key}")))
        .unwrap_or(Ok(default))
}
fn globs(patterns: &[String]) -> Result<GlobSet> {
    ensure!(
        (1..=16).contains(&patterns.len()),
        "provide 1..16 glob patterns"
    );
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        ensure!(
            !pattern.is_empty() && pattern.len() <= 1024,
            "invalid glob length"
        );
        set.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .backslash_escape(false)
                .build()?,
        );
    }
    Ok(set.build()?)
}
fn display(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
fn snippet(line: &str) -> String {
    super::text::clip(line, 400)
}
fn match_snippet(line: &str, start: usize) -> String {
    let begin = line.floor_char_boundary(start.saturating_sub(100));
    let end = line.floor_char_boundary((begin + 400).min(line.len()));
    format!(
        "{}{}{}",
        if begin > 0 { "[truncated] ..." } else { "" },
        &line[begin..end],
        if end < line.len() {
            "... [truncated]"
        } else {
            ""
        }
    )
}

impl<F: FileSystem> Workspace<F> {
    pub(super) async fn list_page(&self, args: &Value) -> Result<Value> {
        let root = self.fs.resolve_path(
            args.get("path")
                .map(|v| v.as_str().context("invalid path"))
                .transpose()?
                .unwrap_or(""),
            true,
        )?;
        let mut entries = self.fs.read_dir(&root).await?;
        entries.sort();
        let cursor = number(args, "cursor", 0)?;
        let limit = number(args, "limit", 100)?;
        ensure!(
            cursor <= entries.len() && (1..=500).contains(&limit),
            "invalid cursor or limit"
        );
        let mut page = Page::new(self, args)?;
        for (i, path) in entries.iter().enumerate().skip(cursor) {
            if page.results.len() == limit {
                return page.finish(json!(i), 0);
            }
            let meta = self
                .fs
                .metadata(path)
                .await?
                .context("entry disappeared during list; retry")?;
            if !page
                .push(json!({"path":display(path),"type":if meta.is_dir {"directory"}else{"file"},"bytes":meta.len}))
            {
                ensure!(!page.results.is_empty(), "path exceeds output budget; increase max_bytes");
                return page.finish(json!(i), 0);
            }
        }
        page.finish(Value::Null, 0)
    }
    async fn scan_files(&self, args: &Value) -> Result<Vec<PathBuf>> {
        let root = self.fs.resolve_path(
            args.get("path")
                .map(|v| v.as_str().context("invalid path"))
                .transpose()?
                .unwrap_or(""),
            true,
        )?;
        let include = flag(args, "include_ignored", false)?;
        let mut dirs = vec![root];
        let mut files = Vec::new();
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            for path in self.fs.read_dir(&dir).await? {
                seen += 1;
                ensure!(seen <= ENTRIES, "scan exceeds 10000 entries; narrow path");
                let meta = self
                    .fs
                    .metadata(&path)
                    .await?
                    .context("entry disappeared during scan; retry")?;
                if meta.is_dir {
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if include || ![".git", "node_modules", "target", ".i"].contains(&name) {
                        dirs.push(path);
                    }
                } else if meta.is_file {
                    files.push(path);
                }
            }
        }
        files.sort();
        Ok(files)
    }
    pub(super) async fn glob(&self, args: &Value) -> Result<Value> {
        let patterns: Vec<String> =
            serde_json::from_value(args["patterns"].clone()).context("patterns must be strings")?;
        let matcher = globs(&patterns)?;
        let files = self.scan_files(args).await?;
        let mut page = Page::new(self, args)?;
        let limit = number(args, "limit", 100)?;
        ensure!((1..=500).contains(&limit), "limit must be 1..500");
        let cursor = number(args, "cursor", 0)?;
        ensure!(cursor <= files.len(), "cursor out of range");
        for (i, path) in files.iter().enumerate().skip(cursor) {
            let path = display(path);
            if matcher.is_match(&path) && (page.results.len() == limit || !page.push(json!(path))) {
                ensure!(
                    !page.results.is_empty(),
                    "path exceeds output budget; increase max_bytes"
                );
                return page.finish(json!(i), 0);
            }
        }
        page.finish(Value::Null, 0)
    }
    pub(super) async fn search(&self, args: &Value) -> Result<Value> {
        let pattern = field(args, "pattern")?;
        ensure!(
            !pattern.is_empty() && pattern.len() <= 1024,
            "pattern must be 1..1024 bytes"
        );
        let pattern = if flag(args, "regex", false)? {
            pattern.to_owned()
        } else {
            regex::escape(pattern)
        };
        let regex: Regex = RegexBuilder::new(&pattern)
            .case_insensitive(!flag(args, "case_sensitive", true)?)
            .size_limit(1024 * 1024)
            .dfa_size_limit(1024 * 1024)
            .build()?;
        let matcher = globs(&[args
            .get("glob")
            .map(|v| v.as_str().context("invalid glob"))
            .transpose()?
            .unwrap_or("**/*")
            .to_owned()])?;
        let mode = args
            .get("mode")
            .map(|v| v.as_str().context("invalid mode"))
            .transpose()?
            .unwrap_or("content");
        ensure!(
            matches!(mode, "content" | "files"),
            "mode must be content or files"
        );
        let context = number(args, "context_lines", 0)?;
        ensure!(context <= 3, "context_lines must be 0..3");
        let limit = number(args, "limit", 50)?;
        ensure!((1..=200).contains(&limit), "limit must be 1..200");
        let cursor = args.get("cursor").cloned().unwrap_or(json!({}));
        ensure!(cursor.is_object(), "invalid cursor");
        let first = number(&cursor, "file_index", 0)?;
        let first_line = number(&cursor, "line", 0)?;
        let files = self.scan_files(args).await?;
        ensure!(first <= files.len(), "cursor out of range");
        let mut page = Page::new(self, args)?;
        let mut scanned = 0;
        let mut skipped = 0;
        for (i, path) in files.iter().enumerate().skip(first) {
            let name = display(path);
            if !matcher.is_match(&name) {
                continue;
            }
            let meta = self
                .fs
                .metadata(path)
                .await?
                .context("file disappeared during search; retry")?;
            if meta.len > self.limits.file_bytes as u64 {
                skipped += 1;
                continue;
            }
            if scanned + meta.len as usize > SCAN_BYTES {
                return page.finish(json!({"file_index":i,"line":0}), skipped);
            }
            let bytes = self
                .fs
                .read_file_limited(path, self.limits.file_bytes)
                .await?;
            scanned += bytes.len();
            if bytes.contains(&0) {
                skipped += 1;
                continue;
            }
            let Ok(contents) = String::from_utf8(bytes) else {
                skipped += 1;
                continue;
            };
            let resume = if i == first { first_line } else { 0 };
            let mut delivered = false;
            let mut lines = contents
                .lines()
                .enumerate()
                .skip(resume.saturating_sub(context));
            let mut before = std::collections::VecDeque::with_capacity(context);
            while let Some((line, text)) = lines.next() {
                let found = (line >= resume).then(|| regex.find(text)).flatten();
                let preceding = (context > 0 && found.is_some())
                    .then(|| before.iter().copied().map(snippet).collect::<Vec<_>>());
                if context > 0 {
                    if before.len() == context {
                        before.pop_front();
                    }
                    before.push_back(text);
                }
                let Some(found) = found else {
                    continue;
                };
                let mut hit = if mode == "files" {
                    json!(name)
                } else {
                    json!({"path":name,"line":line+1,"text":match_snippet(text,found.start())})
                };
                if mode == "content"
                    && let Some(preceding) = preceding
                {
                    hit["before"] = json!(preceding);
                    hit["after"] = json!(
                        lines
                            .clone()
                            .take(context)
                            .map(|(_, s)| snippet(s))
                            .collect::<Vec<_>>()
                    );
                }
                if page.results.len() == limit || !page.push(hit) {
                    ensure!(
                        !page.results.is_empty(),
                        "search hit exceeds output budget; reduce context_lines or increase max_bytes"
                    );
                    return page.finish(json!({"file_index":i,"line":line}), skipped);
                }
                if mode == "files" {
                    break;
                }
                if !delivered {
                    self.read_versions.remember(
                        &self.fs.observation_path(path),
                        contents.as_bytes(),
                        true,
                    );
                    delivered = true;
                }
            }
        }
        page.finish(Value::Null, skipped)
    }
    pub(super) async fn read_batch(&self, args: &Value) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Range {
            path: String,
            start_line: Option<usize>,
            end_line: Option<usize>,
            since: Option<String>,
        }
        let ranges: Vec<Range> = serde_json::from_value(args["files"].clone())
            .context("files must contain file ranges")?;
        ensure!(
            (1..=16).contains(&ranges.len()),
            "read accepts 1..16 ranges"
        );
        // Validate the whole request before performing any reads.
        let mut paths = Vec::with_capacity(ranges.len());
        for range in &ranges {
            paths.push(self.fs.resolve_path(&range.path, false)?);
            if let Some(id) = &range.since {
                ensure!(
                    id == "track"
                        || (id.len() == 33
                            && id.bytes().enumerate().all(|(i, b)| if i == 16 {
                                b == b'-'
                            } else {
                                b.is_ascii_hexdigit()
                            })),
                    "expected track or a read version"
                );
            }
            let start = range.start_line.unwrap_or(1);
            let end = range.end_line.unwrap_or(start.saturating_add(199));
            ensure!(
                start > 0 && end >= start && end - start < 1000,
                "invalid range; maximum 1000 lines"
            );
        }
        let mut page = Page::new(self, args)?;
        let mut cache = HashMap::<PathBuf, Result<(String, usize)>>::new();
        let mut observed = std::collections::HashSet::new();
        let mut scanned = 0;
        for (i, (range, path)) in ranges.iter().zip(&paths).enumerate() {
            let start = range.start_line.unwrap_or(1);
            let end = range.end_line.unwrap_or(start.saturating_add(199));
            let snapshot = match cache.remove(path) {
                Some(saved) => saved,
                None => {
                    async {
                        let remaining = SCAN_BYTES - scanned;
                        ensure!(remaining > 0, "batch exceeds 64 MiB; use fewer files");
                        let bytes = self
                            .fs
                            .read_file_limited(path, self.limits.file_bytes.min(remaining))
                            .await?;
                        ensure!(
                            scanned + bytes.len() <= SCAN_BYTES,
                            "batch exceeds 64 MiB; use fewer files"
                        );
                        scanned += bytes.len();
                        let text = String::from_utf8(bytes).context("expected UTF-8 text")?;
                        let total = text.lines().count();
                        Ok((text, total))
                    }
                    .await
                }
            };
            // Hold a file (or its error) only until the last range using it.
            let snapshot = if paths[i + 1..].contains(path) {
                &*cache.entry(path.clone()).or_insert(snapshot)
            } else {
                &snapshot
            };
            let (text, total) = match snapshot {
                Ok(data) => data,
                Err(error) => {
                    if !page.push(json!({"path":range.path,"error":super::text::clip(&format!("{error:#}"),200)})) {
                        ensure!(!page.results.is_empty(), "path exceeds output budget; increase max_bytes");
                        return page.finish(json!({"file_index":i,"start_line":start}), 0);
                    }
                    continue;
                }
            };
            let mut record = json!({"path":range.path,"total_lines":total,"content":""});
            // Merely fetching a range that does not fit the output page must
            // not authorize overwriting a newer edit the model never saw.
            let mut delivered = || {
                if ((*total == 0 && start == 1) || start <= *total) && observed.insert(path) {
                    self.read_versions
                        .observe(&self.fs.observation_path(path), text.as_bytes());
                }
            };
            if let Some(since) = &range.since
                && self
                    .read_versions
                    .push_range(&mut page, record.clone(), since, text, start, end)
            {
                delivered();
                continue;
            }
            let mut content = String::new();
            // Count each escaped line once, not the entire accumulated JSON on every append.
            let mut used = page.used + record.to_string().len();
            for (index, line) in text
                .lines()
                .enumerate()
                .skip(start - 1)
                .take(end - start + 1)
            {
                let numbered = if line.len() < page.budget - 384 {
                    let row = format!("{}: {line}\n", index + 1);
                    used += serde_json::to_string(&row)?.len() - 2;
                    (used < page.budget - 384).then_some(row)
                } else {
                    None
                };
                if let Some(row) = numbered {
                    content.push_str(&row);
                    continue;
                }
                if !content.is_empty() {
                    record["content"] = Value::String(content);
                    ensure!(page.push(record), "inconsistent read budget");
                    delivered();
                }
                if page.results.is_empty() {
                    ensure!(page.push(json!({"path":range.path,"error":"line exceeds output budget; increase max_bytes or use search for a snippet"})),"path exceeds output budget; increase max_bytes");
                }
                return page.finish(json!({"file_index":i,"start_line":index+1}), 0);
            }
            record["content"] = Value::String(content);
            if !page.push(record) {
                ensure!(
                    !page.results.is_empty(),
                    "path exceeds output budget; increase max_bytes"
                );
                return page.finish(json!({"file_index":i,"start_line":start}), 0);
            }
            delivered();
        }
        page.finish(Value::Null, 0)
    }
}
