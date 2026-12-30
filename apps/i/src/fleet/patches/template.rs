//! Materialize one range replacement against the exact files the parent read.
use super::*;
use crate::fleet::evidence::Excerpt;
use i::platform::native::NativeFs;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    replacement: String,
}

pub(in crate::fleet) fn replacement(answer: &str) -> Result<String> {
    let text = serde_json::from_str::<Reply>(answer)?.replacement;
    ensure!(
        !text.trim().is_empty() && !text.ends_with('\n') && !text.contains(['\r', '\0']),
        "expected replacement lines without a final newline"
    );
    Ok(text)
}

fn apply(text: &str, range: &Excerpt, replacement: &str) -> Result<(String, String)> {
    ensure!(!text.contains('\0'), "binary template target");
    let mut lines = text.split_inclusive('\n');
    let start = lines
        .by_ref()
        .take(range.start_line - 1)
        .map(str::len)
        .sum::<usize>();
    let mut end = start;
    let mut original = Vec::new();
    let mut eol = None;
    for _ in range.start_line..=range.end_line {
        let line = lines.next().context("missing template range")?;
        end += line.len();
        let body = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);
        ensure!(!body.contains('\r'), "invalid line ending");
        if body.len() != line.len() {
            let suffix = &line[body.len()..];
            ensure!(
                *eol.get_or_insert(suffix) == suffix,
                "mixed template line endings"
            );
        }
        original.push(body);
    }
    let old = original.join("\n");
    ensure!(old != replacement, "empty template edit");
    let eol = eol.unwrap_or_else(|| {
        if text[..start].ends_with("\r\n") {
            "\r\n"
        } else {
            "\n"
        }
    });
    let mut next = text[..start].to_owned();
    next.push_str(&replacement.replace('\n', eol));
    if text[..end].ends_with('\n') {
        next.push_str(eol);
    }
    next.push_str(&text[end..]);
    ensure!(next.len() <= MAX_FILE, "expanded file exceeds 8192 bytes");
    Ok((old, next))
}

pub(super) fn expand(
    root: &Path,
    source: &Excerpt,
    proof: &Value,
    answer: &str,
) -> Result<Proposal> {
    let text = replacement(answer)?;
    let fs = NativeFs::new(root.to_owned())?.restricted();
    let mut files = BTreeMap::new();
    let mut sample = None;
    let mut digest = Sha256::new();
    for path in source.paths() {
        let data = regular(&fs.path(Path::new(path))?, MAX_FILE)?;
        digest.update(Sha256::digest(&data));
        let (old, next) = apply(std::str::from_utf8(&data)?, source, &text)
            .with_context(|| format!("cannot expand template for {path}"))?;
        if let Some(first) = &sample {
            ensure!(first == &old, "template mismatch: {path}");
        } else {
            sample = Some(old);
        }
        files.insert(path.to_owned(), next);
    }
    ensure!(
        proof == &format!("{:x}", digest.finalize()),
        "template evidence changed"
    );
    Ok(Proposal { files })
}

// Do this once before allocating a worktree. Subsequent rechecks rebind
// the same base, evidence and expanded outputs without spawning Git per file.
pub(super) fn check_base(root: &Path, base: &str, origin: &Value) -> Result<()> {
    let source: Excerpt = serde_json::from_value(origin["sources"][0].clone())?;
    let mut digest = Sha256::new();
    for path in source.paths() {
        let object = format!("{base}:{path}");
        let size = String::from_utf8(git(root, &["cat-file", "-s", &object])?)?;
        ensure!(
            size.trim().parse::<usize>()? <= MAX_FILE,
            "template base too large"
        );
        digest.update(Sha256::digest(git(root, &["cat-file", "blob", &object])?));
    }
    ensure!(
        origin["evidence_proof"] == format!("{:x}", digest.finalize()),
        "template targets differ from the approved base"
    );
    Ok(())
}

#[test]
fn shared_replacement_changes_only_the_selected_logical_lines() -> Result<()> {
    let mut range: Excerpt =
        serde_json::from_value(json!({"path":"a","start_line":2,"end_line":3,"also":["b"]}))?;
    for ending in ["\n", "\r\n"] {
        let text = ["first", "second", "third", "last"].join(ending);
        let (old, new) = apply(&text, &range, "A\nB")?;
        assert_eq!(old, "second\nthird");
        assert_eq!(new, ["first", "A", "B", "last"].join(ending));
        let eof = ["first", "second", "third"].join(ending);
        assert_eq!(
            apply(&eof, &range, "A\nB")?.1,
            ["first", "A", "B"].join(ending)
        );
    }
    for input in ["x\na\r\nb\n", "x\na\rb\nb", "x\na\0\nb", "x\na"] {
        assert!(apply(input, &range, "change").is_err());
    }
    assert!(apply("x\na\nb", &range, "a\nb").is_err());
    assert!(apply("x\na\nb", &range, &"x".repeat(MAX_FILE)).is_err());
    range.end_line = 2;
    assert_eq!(apply("a\r\nb", &range, "X\nY")?.1, "a\r\nX\r\nY");
    assert_eq!(apply("a\nb", &range, "X\nY")?.1, "a\nX\nY");
    for bad in ["", " \t", "a\r", "x\0", "x\n"] {
        assert!(replacement(&json!({"replacement":bad}).to_string()).is_err());
    }
    Ok(())
}
