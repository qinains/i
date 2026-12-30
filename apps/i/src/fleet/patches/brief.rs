//! Lossless model-facing rendering only. Git and approvals always use change.patch.
use super::safe_path;
use std::fmt::Write;

const GUIDE: &str = "Git diff (a/ b/). For each file, fill each ? line in order with one line after its index. Check every variant.\n";
const EXCEPTIONS: &str = "Only 'file' uses the template. 'full' has its own complete diff body.\n";

struct File<'a> {
    path: &'a str,
    index: &'a str,
    body: Vec<&'a str>,
}

fn parse(section: &str) -> Option<File<'_>> {
    let mut lines = section.split('\n');
    let (path, target) = lines.next()?.strip_prefix("a/")?.split_once(" b/")?;
    safe_path(path).ok()?;
    let index = lines.next()?;
    if target != path
        || !index.starts_with("index ")
        || lines.next()?.strip_prefix("--- a/")? != path
        || lines.next()?.strip_prefix("+++ b/")? != path
    {
        return None;
    }
    // Git body prefixes cannot collide with '?', 'file ' or 'full '.
    let body: Vec<_> = lines.collect();
    if !body.first()?.starts_with("@@ ")
        || !body
            .iter()
            .all(|line| line.starts_with([' ', '-', '+', '@', '\\']))
    {
        return None;
    }
    Some(File { path, index, body })
}

pub(in crate::fleet) fn compact(patch: &str) -> Option<String> {
    let sections = patch.strip_prefix("diff --git ")?.strip_suffix('\n')?;
    let mut files = Vec::new();
    for section in sections.split("\ndiff --git ") {
        if files.len() == 16 {
            return None;
        }
        files.push(parse(section)?);
    }
    // Keep outliers in place rather than letting one extra line expand the
    // entire patch. Only equal-length bodies can share positional slots.
    let len = files
        .iter()
        .map(|f| f.body.len())
        .max_by_key(|n| files.iter().filter(|f| f.body.len() == *n).count())?;
    let group: Vec<_> = files.iter().filter(|f| f.body.len() == len).collect();
    if group.len() < 2 {
        return None;
    }
    let first = &group[0].body;
    let mut out = String::from(GUIDE);
    if group.len() != files.len() {
        let mut seen = std::collections::BTreeSet::new();
        if files
            .iter()
            .any(|f| !seen.insert(f.path.to_ascii_lowercase()))
        {
            return None;
        }
        out.push_str(EXCEPTIONS);
    }
    let mut slots = Vec::new();
    let mut shared_edit = false;
    for (i, &line) in first.iter().enumerate() {
        if group.iter().all(|f| f.body[i] == line) {
            shared_edit |= line.starts_with(['-', '+']);
            writeln!(out, "{line}").ok()?;
        } else {
            slots.push(i);
            out.push_str("?\n");
        }
    }
    for file in files {
        if file.body.len() != len {
            writeln!(out, "full {}\n{}", file.path, file.index).ok()?;
            for line in file.body {
                writeln!(out, "{line}").ok()?;
            }
            continue;
        }
        writeln!(out, "file {}\n{}", file.path, file.index).ok()?;
        for &i in &slots {
            writeln!(out, "{}", file.body[i]).ok()?;
        }
    }
    (shared_edit && out.len() < patch.len()).then_some(out)
}

// An incremental review can follow either the raw diff or our own brief.
// Only accept canonical, reversible briefs, never arbitrary placeholders.
fn expand(text: &str) -> Option<String> {
    let entries = text.strip_prefix(GUIDE)?;
    let mut rows = entries
        .strip_prefix(EXCEPTIONS)
        .unwrap_or(entries)
        .split_terminator('\n')
        .peekable();
    let header = |line: &str| line.starts_with("file ") || line.starts_with("full ");
    let mut body = Vec::new();
    while !header(rows.peek()?) {
        body.push(rows.next()?);
    }
    let mut patch = String::new();
    let mut count = 0;
    while let Some(entry) = rows.next() {
        count += 1;
        if count > 16 {
            return None;
        }
        let (kind, path) = entry.split_once(' ')?;
        let index = rows.next()?;
        writeln!(
            patch,
            "diff --git a/{path} b/{path}\n{index}\n--- a/{path}\n+++ b/{path}"
        )
        .ok()?;
        if kind == "full" {
            while rows.peek().is_some_and(|line| !header(line)) {
                writeln!(patch, "{}", rows.next()?).ok()?;
            }
            continue;
        }
        for line in &body {
            let value = if *line == "?" { rows.next()? } else { line };
            writeln!(patch, "{value}").ok()?;
        }
    }
    (compact(&patch)?.as_str() == text).then_some(patch)
}

pub(in crate::fleet) fn review_files(text: &str) -> Option<Vec<(String, String)>> {
    let raw;
    let patch = if text.starts_with(GUIDE) {
        raw = expand(text)?;
        &raw
    } else {
        text
    };
    let sections = patch.strip_prefix("diff --git ")?.strip_suffix('\n')?;
    let mut seen = std::collections::BTreeSet::new();
    let mut files = Vec::new();
    for section in sections.split("\ndiff --git ") {
        let file = parse(section)?;
        if files.len() == 16 || !seen.insert(file.path.to_ascii_lowercase()) {
            return None;
        }
        files.push((file.path.to_owned(), format!("diff --git {section}\n")));
    }
    Some(files)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn section(path: &str, body: &str) -> String {
        format!(
            "diff --git a/{path} b/{path}\nindex aaa..bbb 100644\n--- a/{path}\n+++ b/{path}\n@@ -1,2 +1,2 @@\n{body}"
        )
    }

    pub(in crate::fleet::patches) fn restore(text: &str) -> String {
        expand(text).unwrap()
    }

    #[test]
    fn patch_review_round_trips_every_byte_including_exceptions() {
        for identical in [true, false] {
            let patch: String = (0..16)
                .map(|id| {
                    let n = if identical { 0 } else { id };
                    section(
                        &format!("pkg{}/api.rs", id),
                        &format!(
                            " context{n}\r\n-old\r\n+file {n}\r\n\\ No newline at end of file\n"
                        ),
                    )
                })
                .collect();
            let brief = compact(&patch).unwrap();
            assert_eq!(restore(&brief), patch);
            assert_eq!(review_files(&brief).unwrap(), review_files(&patch).unwrap());
            assert!(review_files(&format!("{brief}file extra\n")).is_none());
            assert!(review_files(brief.trim_end()).is_none());
            assert!(compact(&brief).is_none());
        }
    }

    #[test]
    fn patch_review_keeps_length_exceptions_in_order() {
        for outlier in [0, 2, 5] {
            let raw: String = (0..6)
                .map(|id| {
                    let extra = if id == outlier { "+extra\r\n" } else { "" };
                    section(
                        &format!("module{id}/api.rs"),
                        &format!(" context{id}\n-old\n+shared\n{extra}"),
                    )
                })
                .collect();
            let brief = compact(&raw).expect("mixed length brief");
            assert!(brief.len() < raw.len());
            assert_eq!(brief.matches("+shared").count(), 2);
            assert_eq!(brief.matches("+extra").count(), 1);
            assert_eq!(restore(&brief), raw);
            assert_eq!(review_files(&brief), review_files(&raw));
            assert!(review_files(&brief.replace("full ", "file ")).is_none());
            assert!(review_files(&format!("{brief}full x\n")).is_none());
        }
    }

    #[test]
    fn patch_review_falls_back_instead_of_truncating_or_growing() {
        let a = section("a", " keep\n-old\n+new\n");
        let b = section("b", " keep\n-old\n+new\n");
        assert!(review_files(&a.repeat(2)).is_none());
        assert!(review_files(&format!("{GUIDE}file a\nindex abc\n")).is_none());
        for raw in [
            a.clone(),
            format!("{a}{b}"),
            a.repeat(17),
            format!("{}{}", a.repeat(8), section("b", "-old\n+new\n")),
            format!(
                "{}{}",
                a.repeat(8),
                section("b", " keep\n-other\n+different\n")
            ),
            a.repeat(8).replace(" b/a", " b/b"),
            a.repeat(8).replace("--- a/a", "--- a/b"),
            a.repeat(8).replace("+++ b/a", "+++ b/b"),
            a.repeat(8).replace("index ", "deleted file mode "),
            a.repeat(8).replace(" keep", "?"),
            a.repeat(8).replace("@@ ", "GIT binary patch "),
            a.repeat(8).trim_end().to_owned(),
        ] {
            assert!(compact(&raw).is_none(), "{raw}");
        }
        let many: String = (0..17)
            .map(|id| section(&format!("f{id}"), "-a\n+b\n"))
            .collect();
        assert!(review_files(&many).is_none());
    }
}
