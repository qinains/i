//! Ephemeral local preview. Never translate shell syntax into a command or
//! persist inferred file contents in the rewind journal.
use i::platform::{FileSystem, native::NativeFs};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

const FILES: usize = 32;
const MAX_FILE: usize = 256 * 1024;
const MAX_BODY: usize = 32 * 1024;

fn candidate(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.as_os_str().len() <= 512
        && path.components().all(|c| {
            let Component::Normal(name) = c else {
                return false;
            };
            let name = name.to_string_lossy().to_ascii_lowercase();
            !name.starts_with('.')
                && !name
                    .chars()
                    .any(|c| c.is_control() || "*?$%`\\:".contains(c))
                && !matches!(
                    name.as_str(),
                    "target"
                        | "node_modules"
                        | "build"
                        | "dist"
                        | "vendor"
                        | "coverage"
                        | "__pycache__"
                )
                && ![
                    "secret",
                    "password",
                    "credential",
                    "token",
                    "private_key",
                    "auth.json",
                    "keychain",
                ]
                .iter()
                .any(|s| name.contains(s))
        })
}

// Resolve only command-local literals. Never inspect the host environment
// or evaluate command substitutions, parameter operators or shell code.
fn resolve_word(word: &str, vars: &std::collections::BTreeMap<String, String>) -> Option<String> {
    let mut rest = word;
    let mut result = String::new();
    while let Some((head, tail)) = rest.split_once('$') {
        result.push_str(head);
        let (name, suffix) = if let Some(braced) = tail.strip_prefix('{') {
            braced.split_once('}')?
        } else {
            let len = tail
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
                .count();
            tail.split_at(len)
        };
        result.push_str(vars.get(name)?);
        if result.len() > 512 {
            return None;
        }
        rest = suffix;
    }
    result.push_str(rest);
    (result.len() <= 512).then_some(result)
}

// Only a single unquoted star in the final component. Limit directory
// reads across the whole command, not per pattern. Never expand via a shell.
struct Discovery<'a> {
    fs: &'a NativeFs,
    entries_left: usize,
    patterns_left: usize,
}

impl Discovery<'_> {
    fn expand(&mut self, cwd: &Path, value: &str) -> Vec<String> {
        let literal = Path::new(value.trim_start_matches("./"));
        if candidate(literal) {
            return vec![value.to_owned()];
        }
        let Some((prefix, suffix)) = literal
            .file_name()
            .and_then(|f| f.to_str())
            .and_then(|s| s.split_once('*'))
        else {
            return vec![];
        };
        let parent = literal.parent().unwrap_or(Path::new(""));
        if self.entries_left == 0
            || self.patterns_left == 0
            || (prefix.is_empty() && suffix.is_empty())
            || !candidate(&parent.join(format!("{prefix}x{suffix}")))
        {
            return vec![];
        }
        self.patterns_left -= 1;
        let Ok(dir) = self.fs.archive_target(&cwd.join(parent)) else {
            return vec![];
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return vec![];
        };
        let mut names = Vec::new();
        for entry in entries.take(self.entries_left) {
            self.entries_left -= 1;
            let Ok(entry) = entry else { continue };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.len() < prefix.len() + suffix.len()
                || !name.starts_with(prefix)
                || !name.ends_with(suffix)
            {
                continue;
            }
            let path = parent.join(name);
            if candidate(&path) && entry.file_type().is_ok_and(|t| t.is_file()) {
                names.push(path.to_string_lossy().into_owned());
                if names.len() == FILES {
                    break;
                }
            }
        }
        names.sort();
        names
    }
}

// In a quoted python -c / node -e program the shell sees only one word.
// Recognize a literal first argument, never interpolate or run the program.
// Resolve only literal components. Never run the script or expand environment
// variables to discover paths. Cap the work even for deeply nested input.
fn literal_join(mut args: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for _ in 0..16 {
        args = args.trim_start();
        let quote @ ('\'' | '"') = args.chars().next()? else {
            return None;
        };
        let (part, rest) = args[1..].split_once(quote)?;
        let component = Path::new(part.trim_start_matches("./"));
        if !candidate(component) {
            return None;
        }
        path.push(component);
        if !candidate(&path) {
            return None;
        }
        let rest = rest.trim_start();
        if let Some(tail) = rest.strip_prefix(',') {
            args = tail;
        } else {
            return rest.starts_with(')').then_some(path);
        }
    }
    None
}

fn script_paths(script: &str, cwd: &Path, paths: &mut BTreeSet<PathBuf>) {
    for (offset, _) in script.match_indices('(') {
        if paths.len() >= FILES {
            break;
        }
        let prefix = script[..offset].trim_end();
        let callee = prefix
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.')
            .next();
        if matches!(
            callee,
            Some("path.join" | "os.path.join" | "Path" | "pathlib.Path")
        ) {
            let args = &script[offset + 1..];
            if let Some(literal) = literal_join(args) {
                let path = cwd.join(literal);
                if candidate(&path) {
                    paths.insert(path);
                }
                continue;
            }
        }
        let name = script[..offset]
            .trim_end()
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next();
        if !matches!(
            name,
            Some(
                "Path"
                    | "open"
                    | "writeFile"
                    | "writeFileSync"
                    | "appendFile"
                    | "appendFileSync"
                    | "unlink"
                    | "unlinkSync"
                    | "remove"
            )
        ) {
            continue;
        }
        let args = script[offset + 1..].trim_start();
        let Some(quote @ ('\'' | '"')) = args.chars().next() else {
            continue;
        };
        let Some((literal, rest)) = args[1..].split_once(quote) else {
            continue;
        };
        if !rest.trim_start().starts_with([',', ')']) {
            continue;
        }
        let literal = Path::new(literal.trim_start_matches("./"));
        let path = cwd.join(literal);
        if candidate(literal) && candidate(&path) {
            paths.insert(path);
            if paths.len() >= FILES {
                break;
            }
        }
    }
}

// For "cp a b dir/" and "mv a dir/" the destination file isn't a
// literal operand. Resolve basenames only for existing, local directories.
fn transfer_paths(
    fs: &NativeFs,
    args: &[PathBuf],
    paths: &mut BTreeSet<PathBuf>,
    checks: &mut usize,
) {
    let Some((dir, sources)) = args.split_last() else {
        return;
    };
    if sources.is_empty() || *checks == 0 {
        return;
    }
    *checks -= 1;
    if !fs.archive_target(dir).is_ok_and(|p| p.is_dir()) {
        return;
    }
    for src in sources {
        if paths.len() >= FILES {
            break;
        }
        if let Some(name) = src.file_name() {
            let target = dir.join(name);
            if candidate(&target) {
                paths.insert(target);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Program {
    Start,
    Transfer,
    Python,
    Node,
    Inline,
    ApplyPatch,
    Git,
    GitApply,
    Other,
}

// Consume the body as data, not shell words. Unsupported delimiters stop
// discovery rather than interpreting patch lines or string literals as commands.
struct HereDoc {
    program: Program,
    marker: String,
    strip_tabs: bool,
}

impl HereDoc {
    fn parse(
        program: Program,
        chars: &mut std::iter::Peekable<impl Iterator<Item = char>>,
    ) -> Option<Self> {
        let strip_tabs = chars.next_if_eq(&'-').is_some();
        while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
        let quote = chars.next_if(|c| matches!(c, '\'' | '"'));
        let mut marker = String::new();
        while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
            marker.push(c);
            if marker.len() > 64 {
                return None;
            }
        }
        if marker.is_empty()
            || quote.is_some_and(|q| chars.next() != Some(q))
            || !chars
                .peek()
                .is_some_and(|c| c.is_whitespace() || ";|&><".contains(*c))
        {
            return None;
        }
        Some(Self {
            program,
            marker,
            strip_tabs,
        })
    }

    fn collect(
        self,
        chars: &mut impl Iterator<Item = char>,
        cwd: &Path,
        paths: &mut BTreeSet<PathBuf>,
    ) -> bool {
        let mut body = String::new();
        let mut line = String::new();
        for ch in chars {
            if ch != '\n' {
                line.push(ch);
                continue;
            }
            let text = if self.strip_tabs {
                line.trim_start_matches('\t')
            } else {
                &line
            };
            if text == self.marker {
                match self.program {
                    Program::Python | Program::Node => script_paths(&body, cwd, paths),
                    Program::ApplyPatch | Program::GitApply => {
                        patch_paths(&body, self.program, cwd, paths)
                    }
                    _ => {}
                }
                return true;
            }
            body.push_str(text);
            body.push('\n');
            line.clear();
        }
        false
    }
}

fn patch_paths(body: &str, program: Program, cwd: &Path, paths: &mut BTreeSet<PathBuf>) {
    let mut in_patch = false;
    for line in body.lines() {
        if paths.len() >= FILES {
            break;
        }
        let name = if program == Program::GitApply {
            if line.starts_with("diff --git ") {
                in_patch = true;
            }
            if line.starts_with("@@") {
                in_patch = false;
            }
            if !in_patch {
                continue;
            }
            line.strip_prefix("--- a/")
                .or_else(|| line.strip_prefix("+++ b/"))
                .or_else(|| line.strip_prefix("rename from "))
                .or_else(|| line.strip_prefix("rename to "))
        } else {
            if line == "*** Begin Patch" {
                in_patch = true;
            }
            if line == "*** End Patch" {
                break;
            }
            if !in_patch {
                continue;
            }
            [
                "*** Add File: ",
                "*** Update File: ",
                "*** Delete File: ",
                "*** Move to: ",
            ]
            .iter()
            .find_map(|s| line.strip_prefix(s))
        };
        if let Some(name) = name {
            let path = Path::new(name.trim_start_matches("./"));
            if candidate(path) && candidate(&cwd.join(path)) {
                paths.insert(cwd.join(path));
            }
        }
    }
}

// Literal operands, including quoted paths and simple cd sequences.
// The result is a bounded set of candidates, not an assertion of attribution.
fn operands(fs: &NativeFs, command: &str, paths: &mut BTreeSet<PathBuf>) {
    let mut discovery = Discovery {
        fs,
        entries_left: 1024,
        patterns_left: 8,
    };
    let mut loop_var = None;
    let mut values: Vec<String> = Vec::new();
    let mut substitutions_left = 1024;
    let mut header = false;
    let mut collecting = false;
    let mut cwd = PathBuf::new();
    let mut cd = false;
    let mut word = String::new();
    let mut quote = None;
    let mut vars = std::collections::BTreeMap::new();
    let mut boundary = false;
    let mut program = Program::Start;
    let mut checks = FILES;
    let mut transfer = Vec::new();
    let mut chars = command.chars().take(64 * 1024).chain(['\n']).peekable();
    let mut doc: Option<HereDoc> = None;
    let mut body_start = false;
    let mut redirect = false;
    loop {
        if body_start {
            body_start = false;
            if let Some(doc) = doc.take()
                && (!doc.collect(&mut chars, &cwd, paths) || paths.len() >= FILES)
            {
                break;
            }
        }
        let Some(ch) = chars.next() else { break };
        if redirect {
            redirect = false;
            if doc.is_some() {
                break;
            }
            doc = HereDoc::parse(program, &mut chars);
            if doc.is_none() {
                break;
            }
            continue;
        }
        if boundary {
            transfer_paths(fs, &transfer, paths, &mut checks);
            if paths.len() >= FILES {
                return;
            }
            transfer.clear();
            program = Program::Start;
            boundary = false;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if (q == '\'' && ch == '$') || ch == '*' {
                word.push('\0');
            } else {
                word.push(ch);
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if ch.is_whitespace() || ";|&><(),".contains(ch) {
            redirect = ch == '<' && chars.peek() == Some(&'<');
            body_start = ch == '\n' && doc.is_some();
            boundary = ";|&\n><()".contains(ch);
            if word.is_empty() {
                continue;
            }
            let token = std::mem::take(&mut word);
            if program == Program::Inline {
                script_paths(&token, &cwd, paths);
                if paths.len() >= FILES {
                    return;
                }
                program = Program::Other;
                continue;
            }
            if program == Program::Start && !token.contains('=') && token != "do" {
                program = match token.rsplit('/').next().unwrap_or("") {
                    "cp" | "mv" => Program::Transfer,
                    "python" | "python3" => Program::Python,
                    "node" | "nodejs" => Program::Node,
                    "apply_patch" => Program::ApplyPatch,
                    "git" => Program::Git,
                    _ => Program::Other,
                };
                if program != Program::Other {
                    continue;
                }
            }
            if program == Program::Git {
                program = if token == "apply" {
                    Program::GitApply
                } else {
                    Program::Other
                };
            } else if program == Program::GitApply && token != "-" {
                program = Program::Other;
            }
            if matches!(
                (program, token.as_str()),
                (Program::Python, "-c") | (Program::Node, "-e" | "--eval")
            ) {
                program = Program::Inline;
                continue;
            }
            if token.len() > 512 {
                continue;
            }
            if token == "for" || token == "done" {
                header = token == "for";
                collecting = false;
                loop_var = None;
                values.clear();
                continue;
            }
            if header {
                if loop_var.is_none()
                    && token
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    loop_var = Some(token);
                    continue;
                }
                header = false;
                collecting = token == "in";
                if collecting {
                    continue;
                }
                loop_var = None;
            }
            if token == "do" && collecting {
                collecting = false;
                continue;
            }
            if token == "cd" {
                cd = true;
                continue;
            }
            if token.starts_with('-') {
                continue;
            }
            let mut raw = token.as_str();
            if let Some((name, value)) = token.split_once('=') {
                if vars.len() < 32
                    && !name.is_empty()
                    && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    let value = resolve_word(value, &vars);
                    vars.remove(name);
                    if let Some(value) =
                        value.filter(|v| candidate(Path::new(v.trim_start_matches("./"))))
                    {
                        vars.insert(name.to_owned(), value);
                    }
                }
                raw = value;
            }
            if !collecting
                && !cd
                && raw.contains('$')
                && let Some(name) = &loop_var
            {
                let mut local = vars.clone();
                for value in &values {
                    if substitutions_left == 0 {
                        return;
                    }
                    substitutions_left -= 1;
                    local.insert(name.clone(), value.clone());
                    if let Some(resolved) = resolve_word(raw, &local) {
                        let path = cwd.join(resolved.trim_start_matches("./"));
                        if candidate(&path) {
                            paths.insert(path);
                        }
                    }
                    if paths.len() >= FILES {
                        return;
                    }
                }
                continue;
            }
            let Some(resolved) = resolve_word(raw, &vars) else {
                if cd {
                    break;
                }
                continue;
            };
            if resolved.is_empty() {
                continue;
            }
            if program == Program::Transfer
                && transfer.len() < FILES
                && matches!(resolved.as_str(), "." | "./")
            {
                transfer.push(cwd.clone());
                continue;
            }
            let path = cwd.join(resolved.trim_start_matches("./"));
            if cd {
                cd = false;
                if !candidate(&path) {
                    break;
                }
                cwd = path;
            } else {
                for value in discovery.expand(&cwd, &resolved) {
                    if collecting && values.len() < FILES {
                        values.push(value);
                    } else if !collecting {
                        let path = cwd.join(value.trim_start_matches("./"));
                        if candidate(&path) {
                            if program == Program::Transfer && transfer.len() < FILES {
                                transfer.push(path.clone());
                            }
                            paths.insert(path);
                        }
                        if paths.len() >= FILES {
                            return;
                        }
                    }
                }
            }
        } else {
            word.push(ch);
        }
    }
    transfer_paths(fs, &transfer, paths, &mut checks);
}

#[derive(PartialEq)]
enum State {
    Missing,
    Text(String),
    Other(u64, Option<std::time::SystemTime>),
}

async fn state(fs: &NativeFs, path: &Path) -> Option<State> {
    let full = fs.archive_target(path).ok()?;
    let meta = match std::fs::symlink_metadata(full) {
        Ok(meta) if meta.is_file() => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(State::Missing),
        _ => return None,
    };
    if meta.len() <= MAX_FILE as u64 {
        let data = fs.read_file_limited(path, MAX_FILE).await.ok()?;
        if !data.contains(&0)
            && let Ok(text) = String::from_utf8(data)
        {
            return Some(State::Text(text));
        }
    }
    Some(State::Other(meta.len(), meta.modified().ok()))
}

pub(super) struct Capture {
    fs: NativeFs,
    move_command: bool,
    before: Vec<(PathBuf, State)>,
}

impl Capture {
    pub(super) async fn start(
        root: &Path,
        command: &str,
        explicit: &[(String, Option<String>)],
    ) -> Option<Self> {
        let fs = NativeFs::new(root.to_owned()).ok()?.restricted();
        let mut paths = explicit
            .iter()
            .map(|(p, _)| PathBuf::from(p))
            .filter(|p| candidate(p))
            .collect();
        operands(&fs, command, &mut paths);
        let mut before = Vec::new();
        for path in paths.into_iter().take(FILES) {
            if let Some(old) = state(&fs, &path).await {
                before.push((path, old));
            }
        }
        let move_command = command
            .split_whitespace()
            .any(|w| matches!(w, "mv" | "rename" | "move"))
            || command.lines().any(|l| {
                let line = l.trim_start_matches('\t');
                line.starts_with("*** Move to: ") || line.starts_with("rename from ")
            });
        Some(Self {
            fs,
            before,
            move_command,
        })
    }

    pub(super) async fn finish(self) -> Value {
        let mut changed = Vec::new();
        for (path, old) in self.before {
            if let Some(new) = state(&self.fs, &path).await
                && new != old
            {
                changed.push((path, old, new));
            }
        }
        if changed.is_empty() {
            return Value::Null;
        }
        // Only coalesce an unambiguous text move; keep unrelated deletes
        // and creates as independent events.
        if self.move_command && changed.len() == 2 {
            for (from, to) in [(&changed[0], &changed[1]), (&changed[1], &changed[0])] {
                if matches!(from.1, State::Text(_))
                    && from.2 == State::Missing
                    && to.1 == State::Missing
                    && from.1 == to.2
                {
                    return json!({"files":[{"path":to.0,"from":from.0,"status":"R","added":0,"removed":0}]});
                }
            }
        }
        let mut files = Vec::new();
        let mut remaining = MAX_BODY;
        for (path, old, new) in &changed {
            let path = path.to_string_lossy();
            let mut item = match (old, new) {
                (State::Text(a), State::Text(b)) => i::workspace::file_preview(&path, Some(a), b),
                (State::Missing, State::Text(b)) => i::workspace::file_preview(&path, None, b),
                (State::Text(a), State::Missing) => i::workspace::file_preview(&path, Some(a), ""),
                _ => json!({"path":path,"omitted":true}),
            };
            item["status"] = json!(match (old, new) {
                (State::Missing, _) => "A",
                (_, State::Missing) => "D",
                _ => "M",
            });
            let size = item.to_string().len();
            if size > remaining {
                item.as_object_mut().unwrap().remove("rows");
                item["omitted"] = json!(true);
            }
            remaining = remaining.saturating_sub(size);
            files.push(item);
        }
        json!({"files":files})
    }
}

#[test]
fn patch_bodies_are_not_parsed_as_shell_words() {
    let temp = tempfile::tempdir().unwrap();
    let fs = NativeFs::new(temp.path().to_owned()).unwrap().restricted();
    let mut paths = BTreeSet::new();
    let filler = "cd elsewhere; rm unrelated\n".repeat(90);
    operands(
        &fs,
        &format!(
            "cd src; apply_patch <<'END'\n*** Begin Patch\n*** Update File: a b\n{filler}*** Add File: next\n*** Move to: other\n*** Delete File: old\n*** Update File: ../outside\n*** Add File: .env\n*** Delete File: private_key\n*** End Patch\nEND\ncat <<-DATA > final\n\t{filler}\tDATA\n"
        ),
        &mut paths,
    );
    for path in ["a b", "next", "other", "old", "final"] {
        assert!(paths.contains(&Path::new("src").join(path)), "{paths:?}");
    }
    assert!(
        !paths
            .iter()
            .any(|p| p.ends_with("unrelated") || !candidate(p))
    );
    let mut paths = BTreeSet::new();
    operands(
        &fs,
        "git apply <<PATCH\ndiff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -1 +1 @@\n--- a/fake\n+++ b/fake\nPATCH\n",
        &mut paths,
    );
    assert!(paths.contains(Path::new("file")));
    assert!(!paths.contains(Path::new("fake")));
}

#[test]
fn joined_script_paths_are_literal_and_bounded() {
    let mut paths = BTreeSet::new();
    script_paths(
        r#"fs.writeFileSync(path.join("web", "file.js"), data)
        Path("src", "lib.rs").write_text(data)
        open(os.path.join("docs", "a b"), "w")
        path.join("ok", "../escape")
        path.join("ok", ".env")
        path.join("ok", name)
        path.join("ok", "/absolute")
        notpath.join("bad", "file")"#,
        Path::new("pkg"),
        &mut paths,
    );
    for name in ["pkg/web/file.js", "pkg/src/lib.rs", "pkg/docs/a b"] {
        assert!(paths.contains(Path::new(name)), "{paths:?}");
    }
    assert_eq!(paths.len(), 3);
}

#[tokio::test]
async fn captures_patch_changes_and_git_rename() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    std::fs::write(root.join("note"), "old\n")?;
    std::fs::write(root.join("gone"), "obsolete\n")?;
    let patch = "apply_patch <<'END'
*** Begin Patch
*** Update File: note
@@
-old
+new
*** Delete File: gone
*** Add File: src/new
+hello
*** End Patch
END";
    let preview = Capture::start(root, patch, &[]).await.unwrap();
    std::fs::write(root.join("note"), "new\n")?;
    std::fs::remove_file(root.join("gone"))?;
    std::fs::create_dir(root.join("src"))?;
    std::fs::write(root.join("src/new"), "hello\n")?;
    let result = preview.finish().await;
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0]["status"], "D");
    assert_eq!(files[1]["status"], "M");
    assert_eq!(files[2]["status"], "A");
    let rename = "git apply <<'END'
diff --git a/note b/moved
similarity index 100%
rename from note
rename to moved
END";
    let preview = Capture::start(root, rename, &[]).await.unwrap();
    std::fs::rename(root.join("note"), root.join("moved"))?;
    let result = preview.finish().await;
    assert_eq!(result["files"][0]["status"], "R");
    assert_eq!(result["files"][0]["from"], "note");
    assert_eq!(result["files"][0]["path"], "moved");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn captures_heredoc_scripts_and_following_commands() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    std::fs::create_dir(temp.path().join("src"))?;
    std::fs::write(temp.path().join("src/a b"), "old")?;
    let command = "cd src && python3 - <<'PY'\nfrom pathlib import Path\nPath('a b').write_text('new')\nPath('deep').mkdir()\nopen('deep/added','w').close()\nPY\nprintf end > tail";
    let preview = Capture::start(temp.path(), command, &[]).await.unwrap();
    assert!(
        std::process::Command::new("/bin/sh")
            .env_clear()
            .current_dir(temp.path())
            .args(["-c", command])
            .status()?
            .success()
    );
    let result = preview.finish().await;
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 3, "{result}");
    assert_eq!(files[0]["path"], "src/a b");
    assert_eq!(files[0]["status"], "M");
    assert_eq!(files[1]["path"], "src/deep/added");
    assert_eq!(files[1]["status"], "A");
    assert_eq!(files[2]["path"], "src/tail");
    Ok(())
}

#[test]
fn expands_only_local_literal_paths() {
    let dir = tempfile::tempdir().unwrap();
    let fs = NativeFs::new(dir.path().to_owned()).unwrap().restricted();
    let mut paths = BTreeSet::new();
    operands(
        &fs,
        r#"D='src dir'; F="${D}/note.txt"; echo ok > "$F"; touch $D/next '$D/ignored' "$HOME/x" "${D:-other}/no" "$D/../no" "$D/.env""#,
        &mut paths,
    );
    assert!(paths.contains(Path::new("src dir/note.txt")));
    assert!(paths.contains(Path::new("src dir/next")));
    assert!(paths.iter().all(|p| candidate(p)
        && !p.ends_with("ignored")
        && !p.ends_with("x")
        && !p.ends_with("no")));
}

#[cfg(unix)]
#[tokio::test]
async fn captures_directory_transfers_and_inline_scripts() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    std::fs::create_dir(root.join("source"))?;
    std::fs::create_dir(root.join("out dir"))?;
    std::fs::write(root.join("source/a.txt"), "new")?;
    std::fs::write(root.join("source/b b.txt"), "second")?;
    std::fs::write(root.join("out dir/a.txt"), "old")?;
    let command = r#"D='out dir'; cp source/*.txt "$D"; mv "source/b b.txt" ."#;
    let preview = Capture::start(root, command, &[]).await.unwrap();
    assert!(
        std::process::Command::new("/bin/sh")
            .env_clear()
            .current_dir(root)
            .args(["-c", command])
            .status()?
            .success()
    );
    let result = preview.finish().await;
    let files = result["files"].as_array().unwrap();
    assert_eq!(
        files
            .iter()
            .map(|f| (f["path"].as_str().unwrap(), f["status"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        [
            ("b b.txt", "A"),
            ("out dir/a.txt", "M"),
            ("out dir/b b.txt", "A"),
            ("source/b b.txt", "D")
        ]
    );
    let command = r#"cd source && python3 -c 'from pathlib import Path; Path("a.txt").write_text("yes"); open(".env","w"); open("prefix" + name,"w")'; node -e 'require("fs").writeFileSync("item two", "ok")'"#;
    let preview = Capture::start(root, command, &[]).await.unwrap();
    for name in ["a.txt", "item two", ".env", "prefix", "unrelated"] {
        std::fs::write(root.join("source").join(name), "edited")?;
    }
    let result = preview.finish().await;
    assert_eq!(result["files"].as_array().unwrap().len(), 2);
    assert_eq!(result["files"][0]["path"], "source/a.txt");
    assert_eq!(result["files"][1]["path"], "source/item two");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn observes_globs_and_loop_destinations_without_traversal() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("src");
    std::fs::create_dir(&dir)?;
    for path in [
        "one.txt",
        "two words.txt",
        "private_key.txt",
        ".hidden.txt",
        "unrelated.rs",
    ] {
        std::fs::write(dir.join(path), "before\n")?;
    }
    let command = r#"cd src; for f in *.txt; do echo after >> "$f"; done; for n in a b; do echo new > "${n}.rs"; done"#;
    let capture = Capture::start(temp.path(), command, &[]).await.unwrap();
    assert!(
        std::process::Command::new("/bin/sh")
            .env_clear()
            .current_dir(temp.path())
            .args(["-c", command])
            .status()?
            .success()
    );
    std::fs::write(dir.join("unrelated.rs"), "external")?;
    let diff = capture.finish().await;
    let files = diff["files"].as_array().unwrap();
    assert_eq!(
        files
            .iter()
            .map(|f| f["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["src/a.rs", "src/b.rs", "src/one.txt", "src/two words.txt"]
    );
    assert_eq!(files[0]["status"], "A");
    assert_eq!(files[2]["status"], "M");
    std::os::unix::fs::symlink(&dir, temp.path().join("linked"))?;
    let capture = Capture::start(
        temp.path(),
        "rm src/*.rs 'src/*.txt' linked/*.txt src/* */*.txt",
        &[],
    )
    .await
    .unwrap();
    std::fs::remove_file(dir.join("a.rs"))?;
    std::fs::remove_file(dir.join("one.txt"))?;
    let diff = capture.finish().await;
    assert_eq!(diff["files"].as_array().unwrap().len(), 1);
    assert_eq!(diff["files"][0]["status"], "D");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn captures_literal_variables_after_unsuccessful_shell_exit() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("source tree");
    std::fs::create_dir(&dir)?;
    std::fs::write(dir.join("existing"), "before\n")?;
    let command = r#"D='source tree'; echo after > "$D/existing"; echo new > "${D}/added"; exit 1"#;
    let preview = Capture::start(temp.path(), command, &[]).await.unwrap();
    let status = std::process::Command::new("/bin/sh")
        .env_clear()
        .current_dir(temp.path())
        .args(["-c", command])
        .status()?;
    assert_eq!(status.code(), Some(1));
    let result = preview.finish().await;
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["path"], "source tree/added");
    assert_eq!(files[0]["status"], "A");
    assert_eq!(files[1]["status"], "M");
    assert_eq!(files[1]["rows"][0]["text"], "before");
    assert_eq!(files[1]["rows"][1]["text"], "after");
    Ok(())
}

#[tokio::test]
async fn captures_only_visible_local_operands() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("src");
    std::fs::create_dir(&dir)?;
    std::fs::write(dir.join("a file"), "prior\n")?;
    std::fs::write(dir.join("gone"), "removed\n")?;
    let capture = Capture::start(temp.path(),
        "cd src; echo new > 'a file'; rm gone; echo hello>added; touch .env credentials.json binary", &[]).await.unwrap();
    std::fs::write(dir.join("a file"), "after\n")?;
    std::fs::write(dir.join("added"), "hello")?;
    std::fs::write(dir.join("binary"), [0, 1, 2])?;
    std::fs::write(dir.join(".env"), "hidden")?;
    std::fs::write(dir.join("credentials.json"), "hidden")?;
    std::fs::remove_file(dir.join("gone"))?;
    let result = capture.finish().await;
    assert_eq!(result["files"].as_array().unwrap().len(), 4);
    assert_eq!(result["files"][0]["rows"][0]["text"], "prior");
    assert_eq!(result["files"][0]["added"], 1);
    assert_eq!(result["files"][1]["status"], "A");
    assert_eq!(result["files"][2]["omitted"], true);
    assert_eq!(result["files"][3]["status"], "D");
    assert!(!result.to_string().contains("hidden"));
    let stable = Capture::start(temp.path(), "cat src/added", &[])
        .await
        .unwrap();
    assert!(stable.finish().await.is_null());
    let moved = Capture::start(temp.path(), "mv src/added src/moved", &[])
        .await
        .unwrap();
    std::fs::rename(dir.join("added"), dir.join("moved"))?;
    let result = moved.finish().await;
    assert_eq!(result["files"][0]["status"], "R");
    assert_eq!(result["files"][0]["from"], "src/added");
    Ok(())
}
