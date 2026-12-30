//! Local, versioned goal amendments. Writers hold the same goal lock as budget updates.
use super::Goal;
use anyhow::{Context, Result, ensure};
use i_session::state;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn valid(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}
fn create_private(file: &Path) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(file)?;
    Ok(())
}
fn store(path: &Path, id: &str, create: bool) -> Result<Connection> {
    ensure!(valid(id), "invalid document binding");
    let file = path.with_extension(format!("requirements-{id}.sqlite"));
    ensure!(
        !file.is_symlink() && (create || file.is_file()),
        "missing or unsafe goal document store"
    );
    if create && !file.exists() {
        create_private(&file)?;
    }
    let db = Connection::open_with_flags(
        file,
        if create {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
        },
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    if create {
        db.execute_batch("CREATE TABLE IF NOT EXISTS versions(id INTEGER PRIMARY KEY, digest TEXT NOT NULL UNIQUE, body TEXT NOT NULL, created INTEGER DEFAULT(unixepoch()));
    CREATE TABLE IF NOT EXISTS requirements(id INTEGER PRIMARY KEY, version INTEGER NOT NULL, body TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS by_version ON requirements(version,id);
    CREATE TABLE IF NOT EXISTS evidence(seq INTEGER PRIMARY KEY, entry INTEGER NOT NULL REFERENCES requirements(id), status TEXT NOT NULL, note TEXT NOT NULL, created INTEGER DEFAULT(unixepoch()));
    CREATE TABLE IF NOT EXISTS test_reports(seq INTEGER PRIMARY KEY REFERENCES evidence(seq),entry INTEGER NOT NULL,location TEXT NOT NULL,test TEXT NOT NULL,result TEXT NOT NULL CHECK(result IN ('pass','fail')),completed_turns INTEGER NOT NULL,version INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS host_results(seq INTEGER PRIMARY KEY REFERENCES test_reports(seq),entry INTEGER NOT NULL,checkpoint TEXT NOT NULL,test TEXT NOT NULL, UNIQUE(entry,checkpoint,test));
    CREATE TABLE IF NOT EXISTS host_observations(seq INTEGER PRIMARY KEY,entry INTEGER NOT NULL,checkpoint TEXT NOT NULL,test TEXT NOT NULL,result TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS observed_entry ON host_observations(entry);
    CREATE INDEX IF NOT EXISTS report_history ON test_reports(entry,test,seq);
    CREATE TABLE IF NOT EXISTS plans(entry INTEGER PRIMARY KEY, priority INTEGER NOT NULL, dependency INTEGER NOT NULL, acceptance TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS extra_dependencies(entry INTEGER NOT NULL,dep INTEGER NOT NULL CHECK(dep>0 AND dep<entry),PRIMARY KEY(entry,dep));
    CREATE INDEX IF NOT EXISTS reverse_extra ON extra_dependencies(dep,entry);
    CREATE INDEX IF NOT EXISTS planned_priority ON plans(priority,entry);
    CREATE INDEX IF NOT EXISTS reverse_plan ON plans(dependency,entry);
    CREATE INDEX IF NOT EXISTS by_entry ON evidence(entry,seq);")?;
        // Install atomically on first write. Do not invent an ordering for
        // pre-upgrade plans and evidence; readers must start with a full review.
        db.execute_batch("BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS expected_observations(seq INTEGER PRIMARY KEY,entry INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS expected_entry ON expected_observations(entry);
            CREATE TRIGGER IF NOT EXISTS expect_observation AFTER INSERT ON host_observations BEGIN
                INSERT INTO expected_observations VALUES(new.seq,new.entry);
            END;
            CREATE TABLE IF NOT EXISTS requirement_changes(seq INTEGER PRIMARY KEY, entry INTEGER NOT NULL,
                kind TEXT NOT NULL, priority INTEGER, dependency INTEGER, evidence_seq INTEGER, status TEXT);
            CREATE TRIGGER IF NOT EXISTS change_plan AFTER INSERT ON plans BEGIN
                INSERT INTO requirement_changes(entry,kind,priority,dependency) VALUES(new.entry,'plan',new.priority,new.dependency);
            END;
            CREATE TRIGGER IF NOT EXISTS change_priority AFTER UPDATE OF priority ON plans BEGIN
                INSERT INTO requirement_changes(entry,kind,priority) VALUES(new.entry,'priority',new.priority);
            END;
            CREATE TRIGGER IF NOT EXISTS change_dependency AFTER UPDATE OF dependency ON plans BEGIN
                INSERT INTO requirement_changes(entry,kind,dependency) VALUES(new.entry,'dependency',new.dependency);
            END;
            CREATE TRIGGER IF NOT EXISTS change_extra AFTER INSERT ON extra_dependencies BEGIN
                INSERT INTO requirement_changes(entry,kind,dependency) VALUES(new.entry,'dependency',new.dep);
            END;
            CREATE TRIGGER IF NOT EXISTS change_evidence AFTER INSERT ON evidence BEGIN
                INSERT INTO requirement_changes(entry,kind,evidence_seq,status) VALUES(new.entry,'evidence',new.seq,new.status);
            END;
            COMMIT;")?;
        // Derived hints only. Backfill once, atomically with the triggers so
        // older writers also keep the index current after a binary rollback.
        if !has_open_roots(&db)? {
            db.execute_batch("BEGIN IMMEDIATE;
                CREATE TABLE open_roots(entry INTEGER PRIMARY KEY, priority INTEGER NOT NULL);
                CREATE INDEX open_priority ON open_roots(priority,entry);
                INSERT INTO open_roots SELECT entry,priority FROM plans p WHERE dependency=0
                    AND coalesce((SELECT status FROM evidence WHERE entry=p.entry ORDER BY seq DESC LIMIT 1),'todo')='todo';
                CREATE TRIGGER root_planned AFTER INSERT ON plans WHEN new.dependency=0 BEGIN
                    INSERT INTO open_roots VALUES(new.entry,new.priority);
                END;
                CREATE TRIGGER root_changed AFTER UPDATE OF priority,dependency ON plans BEGIN
                    DELETE FROM open_roots WHERE entry=new.entry AND new.dependency<>0;
                    UPDATE open_roots SET priority=new.priority WHERE entry=new.entry;
                END;
                CREATE TRIGGER root_status AFTER INSERT ON evidence BEGIN
                    DELETE FROM open_roots WHERE entry=new.entry;
                    INSERT INTO open_roots SELECT entry,priority FROM plans
                        WHERE entry=new.entry AND dependency=0 AND new.status='todo';
                END;
                COMMIT;")?;
        }
    }
    Ok(db)
}

/// Bind an inbox to this exact legacy checkpoint, never to the session name alone.
pub fn binding(path: &Path, goal: &Goal) -> Result<String> {
    Ok(match &goal.documents {
        Some(id) => id.clone(),
        None => digest(&state::read_bounded(path, 65536)?),
    })
}
pub fn check(text: &str) -> Result<()> {
    ensure!(
        !text.trim().is_empty()
            && text.len() <= 1024 * 1024
            && !text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r')),
        "invalid requirement text (1 MiB per amendment)"
    );
    Ok(())
}
/// Native offline importer. Both digests must match what the user inspected.
pub fn enqueue(path: &Path, expected: &str, source: &Path, hash: &str) -> Result<String> {
    ensure!(
        path.extension().is_some_and(|x| x == "json")
            && path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|x| x == "goals")
            && fs::symlink_metadata(path)?.is_file()
            && fs::symlink_metadata(source)?.is_file(),
        "expected regular goal and document files"
    );
    let bytes = state::read_bounded(source, 1024 * 1024)?;
    ensure!(digest(&bytes) == hash, "document changed");
    let _lock = state::Lock::acquire(&path.with_extension("lock"))?;
    let raw = state::read_bounded(path, 65536)?;
    ensure!(
        digest(&raw) == expected,
        "goal changed; inspect before appending"
    );
    let goal: Goal = serde_json::from_slice(&raw)?;
    append(path, &goal, std::str::from_utf8(&bytes)?)
}
fn marker(s: &str) -> Option<(char, u32, &str)> {
    let s = s.trim_start();
    let first = s.chars().next()?;
    if ('①'..='⑳').contains(&first) {
        return Some(('①', first as u32 - '①' as u32 + 1, &s[first.len_utf8()..]));
    }
    let (style, digits, end) = match first {
        '（' => ('（', &s[first.len_utf8()..], '）'),
        '1'..='9' => ('、', s, '、'),
        _ => return None,
    };
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    let suffix = &digits[n..];
    // Markdown requires whitespace after the delimiter: 1.0 is not a list.
    if style == '、' && suffix.starts_with(['.', ')']) {
        let tail = &suffix[1..];
        if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
            return None;
        }
        return Some((
            suffix.as_bytes()[0] as char,
            digits[..n].parse().ok()?,
            tail,
        ));
    }
    Some((style, digits[..n].parse().ok()?, suffix.strip_prefix(end)?))
}

// Only infer boundaries for a complete, consecutively numbered inline list.
// Keep separators and spacing verbatim: activation verifies the original bytes.
fn numbered_parts(line: &str) -> Vec<&str> {
    // A heading belongs to item one. Don't treat a URL or a second
    // marker in an already numbered item as a new list.
    let list = match (marker(line), line.split_once(['：', ':'])) {
        (None, Some((heading, tail)))
            if !heading.trim().is_empty()
                && (line[heading.len()..].starts_with('：')
                    || tail.starts_with(char::is_whitespace)) =>
        {
            tail
        }
        _ => line,
    };
    let Some((style, 1, body)) = marker(list) else {
        return vec![line];
    };
    let mut parts = Vec::new();
    let mut start = 0;
    let mut content = line.len() - body.len();
    for (offset, sep) in body.match_indices(['；', ';', '。']) {
        let pos = line.len() - body.len() + offset;
        let end = pos + sep.len();
        let Some((kind, number, tail)) = marker(&line[end..]) else {
            continue;
        };
        if kind != style || number != parts.len() as u32 + 2 || line[content..pos].trim().is_empty()
        {
            return vec![line];
        }
        parts.push(&line[start..end]);
        start = end;
        content = line.len() - tail.len();
    }
    if line[content..].trim().is_empty() {
        return vec![line];
    }
    parts.push(&line[start..]);
    parts
}

#[test]
fn numbered_boundaries_are_conservative_and_lossless() {
    for (intro, rest) in [
        ("普通任务也可用。按以下阶段：①注册；", "②评估"),
        ("Steps: 1、register;", " 2、evaluate"),
        ("Steps: 1. register;", " 2. evaluate"),
        ("1) 无前置：注册；", "2) 依赖 1：评估"),
        ("验收： （1）保留历史。", "（2）禁止重放"),
    ] {
        let line = format!("{intro}{rest}");
        assert_eq!(numbered_parts(&line), [intro, rest]);
    }
    for line in [
        "步骤：①检查；③跳号",
        "②跳号：①检查；②拒绝",
        "目标：①检查；2、混用",
        "路径:①文件；②拒绝",
        "：①首项；②拒绝",
        "步骤：①；②验收",
        "①；②验收",
        "①方案；②验收；④拒绝",
        "①方案；2、验收",
        "（1）方案；（2）  ",
        "1、说明；2.0版本",
        "1.0 release; 2.0 release",
        "1. test; 2) mixed",
        "1) test; 3) gap",
        "1. test; 2. ",
        "1. test; 2.0 version",
        "1)first; 2)second",
        "①方案。普通说明；",
        "1、a;4294967296、b",
        "（附注）；②内容",
    ] {
        assert_eq!(numbered_parts(line), [line]);
    }
    let text = (1..=4096)
        .map(|id| format!("{id}、条件；"))
        .collect::<String>();
    let parts = numbered_parts(&text);
    assert_eq!(parts.len(), 4096);
    assert_eq!(parts.concat(), text);
}

/// The caller holds the goal lock and publishes the JSON only on success.
/// A failed publish leaves an unreferenced ledger, never a reusable inbox.
pub fn initialize(path: &Path, goal: &mut Goal, text: &str) -> Result<()> {
    ensure!(
        goal.documents.is_none() && goal.document_version == 0 && !goal.done,
        "expected a new goal"
    );
    check(text)?;
    let id = digest(uuid::Uuid::new_v4().as_bytes());
    let file = path.with_extension(format!("requirements-{id}.sqlite"));
    create_private(&file)?;
    write_version(path, &id, text)?;
    goal.documents = Some(id);
    ensure!(
        activate(path, goal)? && goal.document_version == 1,
        "missing initial document"
    );
    Ok(())
}

/// Recognize trimmed short objectives and amendments before choosing inline storage.
pub fn is_requirement_list(text: &str) -> bool {
    text.contains('\n') || numbered_parts(text).len() > 1
}

pub fn append(path: &Path, goal: &Goal, text: &str) -> Result<String> {
    ensure!(
        !goal.done && goal.verification.is_none(),
        "expected open unchecked goal"
    );
    check(text)?;
    let id = binding(path, goal)?;
    if goal.documents.is_some() {
        current(path, goal)?;
    }
    write_version(path, &id, text)
}

/// Pin the exact committed batch, not the database head: another amendment
/// may follow a committed batch before its interrupted checkpoint is retried.
pub fn append_instructions(path: &Path, goal: &mut Goal, text: &str) -> Result<()> {
    append(path, goal, text)?;
    pin(path, goal)?;
    let id = binding(path, goal)?;
    let hash = digest(text.as_bytes());
    let version: i64 = store(path, &id, false)?
        .query_row(
            "SELECT id FROM versions WHERE digest=? AND id>?",
            params![hash, goal.document_version],
            |r| r.get(0),
        )
        .context("expected new steering document")?;
    goal.continuous.instruction_anchor = Some((version, hash));
    goal.continuous.document_instructions = true;
    Ok(())
}

fn has_layout(db: &Connection) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('versions') WHERE name='layout')",
        )?
        .query_row([], |r| r.get(0))?)
}

// Compare bytes rather than re-running today's splitter on older versions.
// Keep only one version and one indexed row in memory during final review.
fn verify_entries(db: &Connection, version: i64, mut text: &str) -> Result<(usize, String)> {
    // Plain evidence references only the entry ID. Checking the concatenated
    // text alone cannot detect rows exchanged between versions. Seek the
    // preceding boundary via by_version, without rescanning old documents.
    // The existing body digest covers the bytes. Bind their original
    // boundaries and stable entry IDs with fixed-width pairs.
    let mut layout = Sha256::new();
    layout.update(version.to_be_bytes());
    let mut previous = if version == 1 {
        0_i64
    } else {
        db.prepare_cached("SELECT id FROM requirements WHERE version=? ORDER BY id DESC LIMIT 1")?
            .query_row([version - 1], |row| row.get::<_, i64>(0))?
    };
    let mut query =
        db.prepare_cached("SELECT body,id FROM requirements WHERE version=? ORDER BY id")?;
    let mut rows = query.query([version])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(1)?;
        ensure!(
            id > 0 && id - 1 == previous,
            "requirement numbering damaged"
        );
        previous = id;
        let part = row.get_ref(0)?.as_str()?;
        ensure!(
            !part.is_empty() && text.starts_with(part),
            "requirement text mismatch"
        );
        layout.update(id.to_be_bytes());
        layout.update((part.len() as u64).to_be_bytes());
        text = &text[part.len()..];
        count += 1;
    }
    ensure!(count > 0 && text.is_empty(), "incomplete requirement text");
    let actual = format!("{:x}", layout.finalize());
    if has_layout(db)?
        && let Some(expected) = db
            .prepare_cached("SELECT layout FROM versions WHERE id=?")?
            .query_row([version], |r| r.get::<_, Option<String>>(0))?
    {
        ensure!(actual == expected, "requirement boundaries damaged");
    }
    Ok((count, actual))
}

fn write_version(path: &Path, id: &str, text: &str) -> Result<String> {
    let mut db = store(path, id, true)?;
    let tx = db.transaction()?;
    // Nullable for old ledgers and older binaries. Never certify a legacy
    // split retroactively, even on a duplicate append.
    if !has_layout(&tx)? {
        tx.execute_batch("ALTER TABLE versions ADD COLUMN layout TEXT")?;
    }
    let hash = digest(text.as_bytes());
    let added = tx.execute(
        "INSERT OR IGNORE INTO versions(digest,body) VALUES(?,?)",
        params![hash, text],
    )?;
    let version: i64 = tx.query_row(
        "SELECT id FROM versions WHERE digest=? AND body=?",
        params![hash, text],
        |r| r.get(0),
    )?;
    if added == 1 {
        let mut insert = tx.prepare("INSERT INTO requirements(version,body) VALUES(?,?)")?;
        let mut part = String::new();
        for line in text.split_inclusive('\n').flat_map(numbered_parts) {
            for ch in line.chars() {
                if part.len() + ch.len_utf8() > 2048 {
                    insert.execute(params![version, part])?;
                    part.clear();
                }
                part.push(ch);
            }
            if !part.trim().is_empty() {
                insert.execute(params![version, part])?;
                part.clear();
            }
        }
        if !part.is_empty() {
            insert.execute(params![version, part])?;
        }
    }
    let (count, layout) = verify_entries(&tx, version, text)?;
    if added == 1 {
        ensure!(
            tx.execute(
                "UPDATE versions SET layout=? WHERE id=?",
                params![layout, version]
            )? == 1,
            "missing requirement layout"
        );
    }
    tx.commit()?;
    Ok(format!(
        "{} v{version} · {count} entries · {hash} · /goal requirements",
        if added == 1 {
            "Appended"
        } else {
            "Already appended"
        }
    ))
}

pub fn current(path: &Path, goal: &Goal) -> Result<Option<(String, i64)>> {
    let id = binding(path, goal)?;
    ensure!(
        goal.continuous.instruction_anchor.is_none() || goal.documents.is_some(),
        "missing instruction binding"
    );
    if goal.documents.is_none()
        && !path
            .with_extension(format!("requirements-{id}.sqlite"))
            .try_exists()?
    {
        return Ok(None);
    }
    let db = store(path, &id, false)?;
    if let Some((version, hash)) = &goal.continuous.instruction_anchor {
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM versions WHERE id=? AND digest=?)",
                params![version, hash],
                |r| r.get::<_, bool>(0)
            )?,
            "saved local instructions missing or changed; restore matching goal documents before resume"
        );
    }
    let last = db
        .query_row(
            "SELECT id FROM versions ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    ensure!(
        last.unwrap_or(0) >= goal.document_version,
        "goal document history missing"
    );
    Ok(last.map(|v| (id, v)))
}
pub fn page(path: &Path, goal: &Goal, after: i64, history: bool) -> Result<Value> {
    page_with_limit(path, goal, after, history, 8)
}

pub fn page_with_limit(
    path: &Path,
    goal: &Goal,
    after: i64,
    history: bool,
    limit: usize,
) -> Result<Value> {
    Ok(page_with_total(path, goal, after, history, limit)?.0)
}

// IDs in each append-only table start at one and are contiguous. Use the
// last primary key rather than scanning the entire document to count rows.
pub fn page_with_total(
    path: &Path,
    goal: &Goal,
    after: i64,
    history: bool,
    limit: usize,
) -> Result<(Value, u64)> {
    ensure!((1..=10).contains(&limit), "invalid document page size");
    ensure!(after >= 0, "invalid cursor");
    let Some((id, v)) = current(path, goal)? else {
        return Ok((json!({"version":0,"entries":[]}), 0));
    };
    let db = store(path, &id, false)?;
    let mut stmt = db.prepare(if history {
        "SELECT id,created,digest FROM versions WHERE id>? ORDER BY id LIMIT ?"
    } else {
        "SELECT id,version,body FROM requirements WHERE id>? ORDER BY id LIMIT ?"
    })?;
    let mut rows = stmt
        .query_map([after, limit as i64 + 1], |r| {
            Ok(json!([
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?
            ]))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = if rows.len() > limit {
        rows.pop();
        rows.last().map(|r| r[0].clone())
    } else {
        None
    };
    let total = if history {
        v as u64
    } else {
        db.query_row("SELECT coalesce(max(id),0) FROM requirements", [], |r| {
            r.get(0)
        })?
    };
    Ok((
        json!({"version":v,"active_version":goal.document_version,"entries":rows,"next":next}),
        total,
    ))
}
pub fn activate(path: &Path, goal: &mut Goal) -> Result<bool> {
    let Some((id, v)) = current(path, goal)? else {
        return Ok(false);
    };
    // Activation already verifies every new version below. Also recheck the
    // anchored batch on later resumes, even when the head has not changed.
    if let Some((version, hash)) = &goal.continuous.instruction_anchor
        && *version <= goal.document_version
    {
        let db = store(path, &id, false)?;
        let body: String =
            db.query_row("SELECT body FROM versions WHERE id=?", [version], |r| {
                r.get(0)
            })?;
        ensure!(
            digest(body.as_bytes()) == *hash,
            "damaged local instructions"
        );
        verify_entries(&db, *version, &body)?;
    }
    if goal.document_version == v {
        return Ok(false);
    }
    let db = store(path, &id, false)?;
    let mut stmt = db.prepare("SELECT id,digest,body FROM versions WHERE id>? ORDER BY id")?;
    let mut rows = stmt.query([goal.document_version])?;
    let mut expected = goal.document_version;
    while let Some(row) = rows.next()? {
        let n = row.get::<_, i64>(0)?;
        expected += 1;
        ensure!(n == expected, "missing amendment version");
        let text = row.get::<_, String>(2)?;
        ensure!(
            digest(text.as_bytes()) == row.get::<_, String>(1)?,
            "corrupt goal amendment"
        );
        verify_entries(&db, n, &text)?;
    }
    goal.documents = Some(id);
    goal.document_version = v;
    goal.continuous.replan_after = None;
    goal.continuous.replan_deferred = false;
    goal.continuous
        .log(goal.elapsed_ms, "requirements", &format!("activated v{v}"));
    Ok(true)
}

/// Pin the inbox across unrelated checkpoint/usage writes without changing the in-flight prompt.
pub fn pin(path: &Path, goal: &mut Goal) -> Result<()> {
    if goal.documents.is_none() {
        let id = binding(path, goal)?;
        if path
            .with_extension(format!("requirements-{id}.sqlite"))
            .try_exists()?
        {
            goal.documents = Some(id);
        }
    }
    Ok(())
}
fn ledger(path: &Path, goal: &Goal) -> Result<Connection> {
    let (id, _) = current(path, goal)?.context("no document amendments")?;
    // Existing inboxes predate the optional evidence index.
    let db = store(path, &id, false)?;
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='evidence' AND type='table')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch(
            "CREATE TEMP TABLE evidence(seq INTEGER,entry INTEGER,status TEXT,note TEXT,created INTEGER)",
        )?;
    }
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='plans' AND type='table')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch("CREATE TEMP TABLE plans(entry INTEGER,priority INTEGER,dependency INTEGER,acceptance TEXT)")?;
    }
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='extra_dependencies' AND type='table')",[],|r|r.get::<_,bool>(0))? {
        db.execute_batch("CREATE TEMP TABLE extra_dependencies(entry INTEGER,dep INTEGER)")?;
    }
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='test_reports' AND type='table')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch("CREATE TEMP TABLE test_reports(seq INTEGER,entry INTEGER,location TEXT,test TEXT,result TEXT,completed_turns INTEGER,version INTEGER)")?;
    }
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='host_results' AND type='table')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch(
            "CREATE TEMP TABLE host_results(seq INTEGER,entry INTEGER,checkpoint TEXT,test TEXT)",
        )?;
    }
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='host_observations')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch("CREATE TEMP TABLE host_observations(seq INTEGER,entry INTEGER,checkpoint TEXT,test TEXT,result TEXT)")?;
    }
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='expected_observations' AND type='table')",[],|r|r.get::<_,bool>(0))? {
        db.execute_batch("CREATE TEMP TABLE expected_observations(seq INTEGER,entry INTEGER)")?;
    }
    Ok(db)
}
fn plan_history(path: &Path, goal: &Goal, cursor: &str, edges: bool) -> Result<String> {
    let after = cursor.parse::<i64>()?;
    ensure!(after >= 0, "negative cursor");
    let (id, _) = current(path, goal)?.context("no amendments")?;
    let db = store(path, &id, false)?;
    let mut changes = Vec::new();
    let mut next = None;
    let (table, sql) = if edges {
        (
            "dependency_log",
            "SELECT seq,entry,created,added FROM dependency_log WHERE seq>? ORDER BY seq LIMIT 9",
        )
    } else {
        (
            "priority_log",
            "SELECT seq,entry,created,prior,priority FROM priority_log WHERE seq>? ORDER BY seq LIMIT 9",
        )
    };
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=? AND type='table')",
        [table],
        |r| r.get::<_, bool>(0),
    )? {
        let mut query = db.prepare(sql)?;
        let mut rows = query.query([after])?;
        while let Some(row) = rows.next()? {
            let seq = row.get::<_, i64>(0)?;
            let entry = row.get::<_, i64>(1)?;
            let created = row.get::<_, i64>(2)?;
            changes.push(if edges {
                let added: Vec<i64> = serde_json::from_str(&row.get::<_, String>(3)?)?;
                json!({"seq":seq,"entry":entry,"added":added,"created":created})
            } else {
                let from = row.get::<_, u8>(3)?;
                let to = row.get::<_, u8>(4)?;
                json!({"seq":seq,"entry":entry,"from":from,"to":to,"created":created})
            });
        }
        if changes.len() > 8 {
            changes.pop();
            next = changes[7]["seq"].as_i64();
        }
    }
    Ok(json!({"changes":changes,"next":next}).to_string())
}

fn reprioritize(path: &Path, goal: &Goal, args: &str) -> Result<String> {
    let fields = args
        .split_whitespace()
        .map(str::parse::<i64>)
        .collect::<Result<Vec<_>, _>>()?;
    let [entry, from, to] = fields[..] else {
        anyhow::bail!("usage: /goal plan priority ID OLD NEW");
    };
    ensure!(
        entry > 0 && (0..=3).contains(&from) && (0..=3).contains(&to) && from != to,
        "expected distinct priorities 0..3"
    );
    let (id, _) = current(path, goal)?.context("no amendments")?;
    let mut conn = store(path, &id, true)?;
    let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure!(
        db.execute(
            "UPDATE plans SET priority=?3 WHERE entry=?1 AND priority=?2
        AND (SELECT status FROM evidence WHERE entry=?1 ORDER BY seq DESC LIMIT 1) IS NOT 'done'",
            params![entry, from, to]
        )? == 1,
        "missing, completed or stale plan; review again"
    );
    db.execute_batch("CREATE TABLE IF NOT EXISTS priority_log(seq INTEGER PRIMARY KEY, entry INTEGER NOT NULL, prior INTEGER NOT NULL, priority INTEGER NOT NULL, created INTEGER DEFAULT(unixepoch()))")?;
    ensure!(
        db.execute(
            "INSERT INTO priority_log(entry,prior,priority) VALUES(?,?,?)",
            params![entry, from, to],
        )? == 1,
        "priority log not written"
    );
    db.commit()?;
    Ok(format!("priority #{entry}: {from} -> {to}"))
}

// Only tighten an untouched plan. The caller holds the session goal lock.
fn require_more(path: &Path, goal: &Goal, args: &str) -> Result<String> {
    let (entry, raw) = args
        .split_once(' ')
        .context("usage: /goal plan require ID EARLIER_IDS_CSV")?;
    let entry = entry.parse::<i64>()?;
    let deps = prerequisites(raw, entry)?;
    ensure!(deps[0] > 0, "expected positive prerequisites");
    ensure!(
        !goal
            .checklist
            .requirement_links()
            .any(|(_, id)| id == entry),
        "already linked to tasks"
    );
    let mut ids = vec![entry];
    super::archive::exclude_frozen(path, &goal.checklist, &mut ids, &Default::default())?;
    ensure!(!ids.is_empty(), "already archived");
    let (id, _) = current(path, goal)?.context("no amendments")?;
    let mut conn = store(path, &id, true)?;
    let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (first, extra) = db
        .query_row(
            "SELECT dependency,(SELECT count(*) FROM extra_dependencies WHERE entry=?1)
        FROM plans WHERE entry=?1 AND NOT EXISTS(SELECT 1 FROM evidence WHERE entry=?1)",
            [entry],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, usize>(1)?)),
        )
        .context("missing or started plan")?;
    ensure!(
        extra + usize::from(first != 0) + deps.len() <= 32 && !deps.contains(&first),
        "duplicate or too many prerequisites"
    );
    // Preserve the first edge for older readers. The composite primary key
    // rejects any repeated extra edge, rolling back the whole batch.
    if first == 0 {
        ensure!(db.execute("UPDATE plans SET dependency=?2 WHERE entry=?1 AND EXISTS(SELECT 1 FROM requirements WHERE id=?2)",params![entry,deps[0]])? == 1, "unknown prerequisite");
        insert_extra(&db, entry, &deps[1..])?;
    } else {
        insert_extra(&db, entry, &deps)?;
    }
    db.execute_batch("CREATE TABLE IF NOT EXISTS dependency_log(seq INTEGER PRIMARY KEY, entry INTEGER NOT NULL, added TEXT NOT NULL, created INTEGER DEFAULT(unixepoch()))")?;
    ensure!(
        db.execute(
            "INSERT INTO dependency_log(entry,added) VALUES(?,?)",
            params![entry, serde_json::to_string(&deps)?]
        )? == 1,
        "dependency log not written"
    );
    db.commit()?;
    Ok(format!("added prerequisites #{entry}: {raw}"))
}

/// Checked goals may plan their initial ledger but cannot append revisions.
/// Keep the first edge in plans for existing ledgers. All edges point backward.
pub fn plan(path: &Path, goal: &Goal, args: &str) -> Result<String> {
    if let Some((direction @ ("upstream" | "downstream"), query)) = args.split_once(' ') {
        let (entry, after) = query
            .split_once(' ')
            .context("usage: /goal plan upstream|downstream ID AFTER")?;
        let edge = if direction == "upstream" {
            Edge::Upstream(entry.parse()?)
        } else {
            Edge::Downstream(entry.parse()?)
        };
        let page = review_window(path, goal, after.parse()?, None, true, Some(edge), None)?;
        return Ok(serde_json::to_string(&page)?);
    }
    if let Some(cursor) = args.strip_prefix("changes ") {
        return plan_history(path, goal, cursor, false);
    }
    if let Some(cursor) = args.strip_prefix("dependencies ") {
        return plan_history(path, goal, cursor, true);
    }
    ensure!(
        !goal.done
            && (goal.verification.is_none()
                || goal.document_version == 1 && goal.documents.is_some()),
        "closed goal or missing initial document"
    );
    if let Some(batch) = args.strip_prefix("auto ") {
        return plan_auto(path, goal, batch);
    }
    if let Some(change) = args.strip_prefix("require ") {
        return require_more(path, goal, change);
    }
    if let Some(change) = args.strip_prefix("priority ") {
        return reprioritize(path, goal, change);
    }
    if let Some((mode @ ("chain" | "parallel" | "join" | "graph"), batch)) = args.split_once(' ') {
        return plan_batch(path, goal, batch, mode);
    }
    let mut fields = args.splitn(4, ' ');
    let entry = fields.next().unwrap_or_default().parse::<i64>()?;
    let priority = fields.next().unwrap_or_default().parse::<u8>()?;
    let raw = fields.next().unwrap_or_default();
    let deps = prerequisites(raw, entry)?;
    let acceptance = fields.next().unwrap_or_default().trim();
    check(acceptance)?;
    ensure!(
        priority <= 3 && entry > 0 && acceptance.len() <= 2048,
        "expected ID PRIORITY(0..3) EARLIER_IDS_CSV_OR_0 ACCEPTANCE"
    );
    let (id, _) = current(path, goal)?.context("no amendments")?;
    let mut conn = store(path, &id, true)?;
    let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    insert_plan(&db, entry, priority, deps[0], acceptance)?;
    insert_extra(&db, entry, &deps[1..])?;
    db.commit()?;
    Ok(format!("planned #{entry}"))
}
fn prerequisites(raw: &str, entry: i64) -> Result<Vec<i64>> {
    ensure!(raw.len() <= 640, "too many dependencies");
    let deps = raw
        .split(',')
        .map(str::parse::<i64>)
        .collect::<Result<Vec<_>, _>>()?;

    ensure!(
        deps.len() <= 32
            && (deps == [0]
                || deps
                    .iter()
                    .enumerate()
                    .all(|(i, d)| *d > 0 && *d < entry && !deps[..i].contains(d))),
        "expected up to 32 distinct earlier IDs or 0"
    );
    Ok(deps)
}
fn insert_extra(db: &Connection, entry: i64, extra: &[i64]) -> Result<()> {
    for d in extra {
        ensure!(
            db.execute(
                "INSERT INTO extra_dependencies SELECT ?,id FROM requirements WHERE id=?",
                params![entry, d]
            )? == 1,
            "unknown prerequisite"
        );
    }
    Ok(())
}
fn insert_plan(
    db: &Connection,
    entry: i64,
    priority: u8,
    dep: i64,
    acceptance: &str,
) -> Result<()> {
    ensure!(db.execute("INSERT OR IGNORE INTO plans SELECT id,?1,?2,?3 FROM requirements WHERE id=?4 AND (?2=0 OR EXISTS(SELECT 1 FROM requirements WHERE id=?2)) AND NOT EXISTS(SELECT 1 FROM evidence WHERE entry=?4)",params![priority,dep,acceptance,entry])?==1,"unknown or already planned/started requirement");
    Ok(())
}

#[derive(serde::Serialize)]
struct Proposal {
    id: i64,
    priority: u8,
    after: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    extra_dependencies: Vec<i64>,
    acceptance: String,
}

fn explicit_edges(acceptance: &str, entry: i64) -> Result<(Vec<i64>, &str)> {
    // A list marker is presentation only, never a document ID.
    let acceptance = marker(acceptance).map_or(acceptance, |(_, _, rest)| rest);
    let (prefix, text) = acceptance
        .split_once([':', '：'])
        .context("expected explicit dependency prefix and acceptance")?;
    let edges = match prefix.trim() {
        "无前置" | "No dependencies" => vec![0],
        label => {
            let ids = label
                .strip_prefix("依赖 ")
                .or_else(|| label.strip_prefix("After "))
                .context("expected 无前置, 依赖 IDS, No dependencies or After IDS")?;
            let edges = prerequisites(ids, entry)?;
            ensure!(edges[0] != 0, "use an explicit no-dependencies label");
            edges
        }
    };
    let text = text.trim();
    check(text)?;
    Ok((edges, text))
}

// Preview only. Do not infer independence, alternatives, task IDs or
// implicit references from prose. Keep the entire consequent as acceptance.
fn sentence_edges(body: &str, entry: i64) -> Result<(Vec<i64>, &str)> {
    let body = marker(body).map_or(body, |(_, _, rest)| rest);
    let (condition, action) = body.split_once(['，', ',']).context("missing action")?;
    let condition = condition.trim();
    let (ids, separator) = if let Some(rest) = condition.strip_prefix("需求") {
        let ids = rest
            .strip_suffix("验收通过后")
            .or_else(|| rest.strip_suffix("完成后"))
            .context("expected completion")?;
        (ids, if ids.contains('、') { "、" } else { "和" })
    } else if let Some(rest) = condition.strip_prefix("After requirement ") {
        (rest.strip_suffix(" passes").context("expected pass")?, " ")
    } else {
        let ids = condition
            .strip_prefix("After requirements ")
            .and_then(|s| s.strip_suffix(" pass"))
            .context("expected requirements")?;
        ensure!(ids.contains(" and "), "expected multiple requirements");
        (ids, " and ")
    };
    let ids = ids.trim();
    let parts = ids.split(separator).map(str::trim).collect::<Vec<_>>();
    ensure!(
        (separator != " " || parts.len() == 1)
            && parts
                .iter()
                .all(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())),
        "expected requirement numbers"
    );
    let edges = prerequisites(&parts.join(","), entry)?;
    ensure!(edges[0] != 0, "expected a prerequisite");
    let action = action.trim();
    check(action)?;
    Ok((edges, action))
}

// A mixed page is not a chain. Only explicit row-local declarations may
// propose edges; an unknown prerequisite must never turn into a root.
fn plan_auto(path: &Path, goal: &Goal, args: &str) -> Result<String> {
    let mut fields = args.split_whitespace();
    let after = fields.next().context("missing cursor")?.parse::<i64>()?;
    let priority = fields.next().context("missing priority")?.parse::<u8>()?;
    let confirmation = fields.next();
    ensure!(
        after >= 0 && priority <= 3 && fields.next().is_none(),
        "usage: /goal plan auto AFTER PRIORITY [CONFIRM]"
    );
    let (id, version) = current(path, goal)?.context("no amendments")?;
    let mut conn = if confirmation.is_some() {
        store(path, &id, true)?
    } else {
        ledger(path, goal)?
    };
    let db = conn.transaction_with_behavior(if confirmation.is_some() {
        rusqlite::TransactionBehavior::Immediate
    } else {
        rusqlite::TransactionBehavior::Deferred
    })?;
    let mut plans = Vec::new();
    let mut skipped = serde_json::Map::new();
    let mut next = None;
    let mut last = after;
    {
        let mut stmt=db.prepare("SELECT r.id,r.body,length(CAST(prev.body AS BLOB)),
            EXISTS(SELECT 1 FROM plans WHERE entry=r.id),EXISTS(SELECT 1 FROM evidence WHERE entry=r.id)
            FROM requirements r LEFT JOIN requirements prev ON prev.id=r.id-1 AND prev.version=r.version
            WHERE r.id>? ORDER BY r.id LIMIT 9")?;
        let mut rows = stmt.query([after])?;
        while let Some(row) = rows.next()? {
            if plans.len() + skipped.len() == 8 {
                next = Some(last);
                break;
            }
            let entry: i64 = row.get(0)?;
            last = entry;
            let body = row.get_ref(1)?.as_str()?;
            let previous: Option<usize> = row.get(2)?;
            let reason = if row.get::<_, bool>(3)? {
                "planned"
            } else if row.get::<_, bool>(4)? {
                "started"
            } else if !whole_requirement(body, previous) {
                "possible_fragment"
            } else if let Ok((edges, text)) =
                explicit_edges(body.trim(), entry).or_else(|_| sentence_edges(body.trim(), entry))
            {
                for dep in edges.iter().filter(|d| **d != 0) {
                    ensure!(
                        db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM requirements WHERE id=?)",
                            [dep],
                            |r| r.get::<_, bool>(0)
                        )?,
                        "missing prerequisite"
                    );
                }
                plans.push(Proposal {
                    id: entry,
                    priority,
                    after: edges[0],
                    extra_dependencies: edges[1..].to_vec(),
                    acceptance: text.to_owned(),
                });
                continue;
            } else {
                "needs_explicit_dependencies"
            };
            skipped.insert(entry.to_string(), json!(reason));
        }
    }
    if !plans.is_empty() {
        let active = goal.checklist.active();
        let mut available = plans.iter().map(|plan| plan.id).collect();
        super::archive::exclude_frozen(path, &goal.checklist, &mut available, &Default::default())?;
        plans.retain(|plan| {
            if !available.contains(&plan.id)
                || active
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|task| task["requirement_id"] == plan.id)
            {
                skipped.insert(plan.id.to_string(), json!("linked"));
                return false;
            }
            true
        });
    }
    let mut page = json!({"version":version,"plans":plans,"skipped":skipped,"next":next});
    if plans.is_empty() {
        ensure!(confirmation.is_none(), "nothing to confirm");
    } else {
        let token = digest(&serde_json::to_vec(&(
            "auto", path, goal, id, after, priority, &page,
        ))?);
        if let Some(provided) = confirmation {
            ensure!(provided == token, "plan changed; preview again");
            for plan in &plans {
                insert_plan(&db, plan.id, plan.priority, plan.after, &plan.acceptance)?;
                insert_extra(&db, plan.id, &plan.extra_dependencies)?;
            }
            db.commit()?;
            page["planned"] = json!(plans.len());
        } else {
            page["confirm"] = json!(token);
        }
    }
    Ok(page.to_string())
}

fn whole_requirement(body: &str, previous: Option<usize>) -> bool {
    // UTF-8 storage chunks may end up to three bytes before the cap.
    body.len() <= 2048
        && (body.len() < 2045 || body.ends_with('\n'))
        && previous.is_none_or(|n| n < 2045)
}

// Only explicit ranges: adjacent requirements need not be sequential.
fn plan_batch(path: &Path, goal: &Goal, args: &str, mode: &str) -> Result<String> {
    let graph = mode == "graph";
    let mut fields = args.split_whitespace().collect::<Vec<_>>();
    if graph {
        ensure!(
            matches!(fields.len(), 3 | 4),
            "usage: /goal plan graph FIRST LAST PRIORITY [CONFIRM]"
        );
        // No shared edges: every row must explicitly declare its own prerequisites.
        fields.insert(3, "0");
    }
    ensure!(
        matches!(fields.len(), 4 | 5),
        "usage: /goal plan chain|parallel|join FIRST LAST PRIORITY EARLIER_IDS_CSV_OR_0 [CONFIRM]"
    );
    let first = fields[0].parse::<i64>()?;
    let last = fields[1].parse::<i64>()?;
    let priority = fields[2].parse::<u8>()?;
    let deps = prerequisites(fields[3], first)?;
    let serial = mode == "chain";
    let mut dep = deps[0];
    ensure!(
        first > 0
            && last >= first
            && last - first < 8
            && priority <= 3
            && (0..first).contains(&dep),
        "expected up to 8 successive IDs, priority 0..3 and earlier prerequisite or 0"
    );
    ensure!(
        mode != "join" || last - first >= 2,
        "join needs at least two branches and a final requirement"
    );
    let (id, version) = current(path, goal)?.context("no amendments")?;
    let mut conn = store(path, &id, fields.len() == 5)?;
    let db = conn.transaction_with_behavior(if fields.len() == 5 {
        rusqlite::TransactionBehavior::Immediate
    } else {
        rusqlite::TransactionBehavior::Deferred
    })?;
    let mut plans = Vec::new();
    let mut source = None;
    for entry in first..=last {
        let (v, body, previous): (i64, String, Option<usize>) = db
            .query_row(
                "SELECT version,body,(SELECT length(CAST(prev.body AS BLOB)) FROM requirements prev
                 WHERE prev.id=?1-1 AND prev.version=req.version)
             FROM requirements req WHERE id=?1
             AND (?2=0 OR EXISTS(SELECT 1 FROM requirements WHERE id=?2))
             AND NOT EXISTS(SELECT 1 FROM plans WHERE entry=?1)
             AND NOT EXISTS(SELECT 1 FROM evidence WHERE entry=?1)",
                params![entry, dep],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .context("missing requirement or prerequisite, or already planned/started")?;
        ensure!(
            *source.get_or_insert(v) == v,
            "batch must stay within one document version"
        );
        let acceptance = body.trim();
        check(acceptance)?;
        ensure!(
            whole_requirement(&body, previous),
            "possible storage fragment; use explicit acceptance with /goal plan ID"
        );
        if graph {
            let (edges, text) = explicit_edges(acceptance, entry)?;
            plans.push(Proposal {
                id: entry,
                priority,
                after: edges[0],
                extra_dependencies: edges[1..].to_vec(),
                acceptance: text.to_owned(),
            });
            continue;
        }
        let merge = mode == "join" && entry == last;
        plans.push(Proposal {
            id: entry,
            priority,
            after: if merge { first } else { dep },
            extra_dependencies: if merge {
                (first + 1..last).collect()
            } else if serial && entry != first {
                Vec::new()
            } else {
                deps[1..].to_vec()
            },
            acceptance: acceptance.to_owned(),
        });
        if serial {
            dep = entry;
        }
    }
    let token = digest(&serde_json::to_vec(&(
        mode, path, goal, id, version, &plans,
    ))?);
    if let Some(provided) = fields.get(4) {
        ensure!(*provided == token, "plan changed; preview again");
        for plan in plans {
            insert_plan(&db, plan.id, plan.priority, plan.after, &plan.acceptance)?;
            insert_extra(&db, plan.id, &plan.extra_dependencies)?;
        }
        db.commit()?;
        return Ok(format!("planned #{first}..#{last}"));
    }
    Ok(json!({"plans":plans,"confirm":token}).to_string())
}

// A report describes an observed test. It never names a command to execute.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    location: String,
    test: String,
    result: String,
    note: String,
}
impl Report {
    fn validate(&self) -> Result<()> {
        for field in [&self.location, &self.test] {
            ensure!(
                !field.is_empty()
                    && field.len() <= 384
                    && field.trim() == field
                    && !field.chars().any(char::is_control),
                "invalid location or test ID"
            );
        }
        ensure!(
            matches!(self.result.as_str(), "pass" | "fail"),
            "expected pass or fail"
        );
        Ok(())
    }
}
// Resolve only the immediate predecessor, using report_history(entry,test,seq).
// Never let a manual observation stand in for a host retest (or vice versa).
fn report_at(db: &Connection, entry: i64, seq: i64) -> Result<Option<Value>> {
    let mut stmt=db.prepare_cached("SELECT t.seq,t.location,t.test,t.result,t.completed_turns,t.version,h.checkpoint,
        e.entry IS t.entry AND r.version IS t.version AND t.entry=?1
        AND (h.seq IS NULL OR (h.entry=t.entry AND h.test=t.test)) AS bound
        FROM test_reports t LEFT JOIN evidence e ON e.seq=t.seq
        LEFT JOIN requirements r ON r.id=t.entry LEFT JOIN host_results h ON h.seq=t.seq
        WHERE t.seq=?2 OR t.seq=(SELECT p.seq FROM test_reports p
            WHERE p.entry=?1 AND p.test=(SELECT test FROM test_reports WHERE seq=?2) AND p.seq<?2
            AND EXISTS(SELECT 1 FROM host_results WHERE seq=p.seq)=EXISTS(SELECT 1 FROM host_results WHERE seq=?2)
            ORDER BY p.seq DESC LIMIT 1) ORDER BY t.seq DESC")?;
    let mut rows = stmt.query(params![entry, seq])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    ensure!(row.get::<_, bool>(7)?, "test report binding damaged");
    let checkpoint = row.get::<_, Option<String>>(6)?;
    let mut report = json!({"source":if checkpoint.is_some(){"host_shell"}else{"manual"},"checkpoint":checkpoint,
        "location":row.get::<_,String>(1)?,"test":row.get::<_,String>(2)?,"result":row.get::<_,String>(3)?,
        "completed_turns":row.get::<_,i64>(4)?,"version":row.get::<_,i64>(5)?});
    if let Some(previous) = rows.next()? {
        ensure!(
            previous.get::<_, bool>(7)?,
            "previous test report binding damaged"
        );
        report["previous"] =
            json!({"seq":previous.get::<_,i64>(0)?,"result":previous.get::<_,String>(3)?});
    }
    Ok(Some(report))
}
// A missing host link would silently reclassify a failed observation as
// manual. Keep the original tuple independently of that join, and check it
// before resolving failures, presenting history or accepting the whole goal.
fn verify_observations(db: &Connection, entry: Option<i64>) -> Result<()> {
    let scope = if entry.is_some() { "o.entry=?1" } else { "1" };
    // The trigger records only real observations, including writes by the
    // previous binary. Never infer historical provenance from a report.
    let mut missing = db.prepare_cached(&format!(
        "SELECT EXISTS(SELECT 1 FROM expected_observations o
        LEFT JOIN host_observations a ON a.seq=o.seq WHERE {scope} AND a.entry IS NOT o.entry)"
    ))?;
    ensure!(
        !missing.query_row(rusqlite::params_from_iter(entry), |r| r.get::<_, bool>(0))?,
        "host test observation missing"
    );
    let mut stmt=db.prepare_cached(&format!("SELECT EXISTS(SELECT 1 FROM host_observations o
        LEFT JOIN host_results h ON h.seq=o.seq LEFT JOIN test_reports t ON t.seq=o.seq
        LEFT JOIN evidence e ON e.seq=o.seq
        WHERE {scope} AND (h.entry IS NOT o.entry OR t.entry IS NOT o.entry OR e.entry IS NOT o.entry
        OR h.checkpoint IS NOT o.checkpoint OR h.test IS NOT o.test OR t.test IS NOT o.test
        OR t.result IS NOT o.result))"))?;
    ensure!(
        !stmt.query_row(rusqlite::params_from_iter(entry), |r| r.get::<_, bool>(0))?,
        "host test observation damaged"
    );
    Ok(())
}
fn unresolved(db: &Connection, entry: i64) -> Result<Option<(i64, String)>> {
    verify_observations(db, Some(entry))?;
    Ok(db.query_row("SELECT seq,test FROM test_reports t WHERE entry=? AND result='fail' AND NOT EXISTS(SELECT 1 FROM test_reports newer WHERE newer.entry=t.entry AND newer.test=t.test AND EXISTS(SELECT 1 FROM host_results WHERE seq=t.seq)=EXISTS(SELECT 1 FROM host_results WHERE seq=newer.seq) AND newer.seq>t.seq) ORDER BY seq LIMIT 1",[entry],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
}
pub fn record(path: &Path, goal: &Goal, args: &str) -> Result<String> {
    record_inner(path, goal, args, None)
}
/// Attach an observation from the goal's last published test checkpoint, not a user report.
pub fn record_observed(
    path: &Path,
    goal: &Goal,
    entry: i64,
    key: &str,
    passed: bool,
    checkpoint: &str,
) -> Result<String> {
    ensure!(
        goal.continuous.test_checkpoint.as_deref() == Some(checkpoint) && valid(key),
        "stale test checkpoint"
    );
    let args = format!(
        "report {entry} in_progress {}",
        json!({"location":"session checkpoint","test":key,"result":if passed{"pass"}else{"fail"},"note":"Observed shell exit status; not independent acceptance"})
    );
    record_inner(path, goal, &args, Some(checkpoint))
}
fn record_inner(path: &Path, goal: &Goal, args: &str, checkpoint: Option<&str>) -> Result<String> {
    ensure!(!goal.done, "closed goal");
    let (typed, args) = args
        .strip_prefix("report ")
        .map_or((false, args), |a| (true, a));
    let mut fields = args.splitn(3, ' ');
    let entry = fields.next().unwrap_or_default().parse::<i64>()?;
    let status = fields.next().unwrap_or_default();
    let note = fields.next().unwrap_or_default().trim();
    let report = if typed {
        ensure!(note.len() <= 4096, "report too long");
        let report: Report = serde_json::from_str(note)?;
        report.validate()?;
        Some(report)
    } else {
        None
    };
    let note = report.as_ref().map_or(note, |r| r.note.as_str());
    check(note)?;
    ensure!(
        matches!(status, "todo" | "in_progress" | "blocked" | "done") && note.len() <= 2048,
        "usage: /goal evidence ID STATUS NOTE"
    );
    let (id, _) = current(path, goal)?.context("no document amendments")?;
    let mut connection = store(path, &id, true)?;
    let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if checkpoint.is_some() {
        ensure!(
            db.query_row("SELECT max(id) FROM versions", [], |r| r.get::<_, i64>(0))?
                == goal.document_version,
            "pending amendment"
        );
    }
    if matches!(status, "in_progress" | "done") {
        ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM (SELECT dependency AS dep FROM plans WHERE entry=?1 AND dependency>0 UNION ALL SELECT dep FROM extra_dependencies WHERE entry=?1) edges WHERE (SELECT status FROM evidence WHERE entry=edges.dep ORDER BY seq DESC LIMIT 1) IS NOT 'done')",[entry],|r|r.get::<_,bool>(0))?,"finish prerequisite first");
    }
    if status != "done" {
        ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM (SELECT entry FROM plans WHERE dependency=?1 UNION ALL SELECT entry FROM extra_dependencies WHERE dep=?1) edges WHERE (SELECT status FROM evidence WHERE entry=edges.entry ORDER BY seq DESC LIMIT 1) IN ('in_progress','done'))",[entry],|r|r.get::<_,bool>(0))?,"reopen dependents first");
    }
    ensure!(
        db.execute(
            "INSERT INTO evidence(entry,status,note) SELECT id,?,? FROM requirements WHERE id=?",
            params![status, note, entry]
        )? == 1,
        "unknown requirement"
    );
    if let Some(report) = report {
        let seq = db.last_insert_rowid();
        ensure!(db.execute("INSERT INTO test_reports(seq,entry,location,test,result,completed_turns,version) SELECT ?1,id,?2,?3,?4,?5,version FROM requirements WHERE id=?6",params![seq,report.location,report.test,report.result,goal.turn()-1,entry])? == 1, "test report not written");
        if let Some(hash) = checkpoint {
            ensure!(
                db.execute(
                    "INSERT OR IGNORE INTO host_results VALUES(?,?,?,?)",
                    params![seq, entry, hash, report.test]
                )? == 1,
                "already attached"
            );
            ensure!(
                db.execute(
                    "INSERT INTO host_observations VALUES(?,?,?,?,?)",
                    params![seq, entry, hash, report.test, report.result]
                )? == 1,
                "host observation not recorded"
            );
            ensure!(
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM expected_observations WHERE seq=? AND entry=?)",
                    params![seq, entry],
                    |r| r.get::<_, bool>(0)
                )?,
                "host test observation not indexed"
            );
        }
    }
    if status == "done"
        && let Some((_, test)) = unresolved(&db, entry)?
    {
        anyhow::bail!("unresolved failed test: {test}");
    }
    db.commit()?;
    Ok(format!("recorded #{entry} {status}"))
}
// Only published versions can be referenced. A completed requirement permits
// follow-up work; a blocked one never grants a start or completion.
// None excludes a blocked link. Unknown and unpublished IDs remain errors.
fn link_rank(db: &Connection, entry: i64, version: i64) -> Result<Option<(u8, bool)>> {
    db.query_row("SELECT (SELECT status FROM evidence WHERE entry=?1 ORDER BY seq DESC LIMIT 1) IS NOT 'blocked'
        AND NOT EXISTS(SELECT 1 FROM (SELECT dependency AS dep FROM plans WHERE entry=?1 AND dependency>0 UNION ALL SELECT dep FROM extra_dependencies WHERE entry=?1) edges WHERE (SELECT status FROM evidence WHERE entry=edges.dep ORDER BY seq DESC LIMIT 1) IS NOT 'done')
        ,coalesce((SELECT priority FROM plans WHERE entry=?1),3),
        (SELECT status FROM evidence WHERE entry=?1 ORDER BY seq DESC LIMIT 1) IS NOT 'in_progress'
        FROM requirements WHERE id=?1 AND version<=?2", params![entry,version], |r| {
            let rank = (r.get(1)?,r.get(2)?);
            Ok(r.get::<_,bool>(0)?.then_some(rank))
        }).optional()?.context("unknown or pending requirement")
}

pub(super) fn validate_links(path: &Path, goal: &Goal, update: &super::Update) -> Result<()> {
    let changes = update.requirement_changes(&goal.checklist);
    if !changes.is_empty() {
        let db = ledger(path, goal)?;
        for (entry, needs_ready) in changes {
            ensure!(
                link_rank(&db, entry, goal.document_version)?.is_some() || !needs_ready,
                "blocked requirement or unfinished prerequisite; leave task pending"
            );
        }
    }
    Ok(())
}

pub fn ready_tasks(
    path: &Path,
    goal: &Goal,
    list: &i_protocol::goal_tools::Checklist,
) -> Result<Vec<usize>> {
    let mut ids = list.ready_ids();
    let mut links = list.requirement_links().peekable();
    if links.peek().is_some() {
        // A single SQLite read snapshot keeps priority and all dependency
        // checks consistent, even as another process records new evidence.
        let db = ledger(path, goal)?;
        let snapshot = db.unchecked_transaction()?;
        let mut ranks = std::collections::BTreeMap::new();
        for (task, entry) in links {
            if let Some(rank) = link_rank(&snapshot, entry, goal.document_version)? {
                ranks.insert(task, rank);
            } else {
                ids.retain(|id| *id != task);
            }
        }
        // Stable ties retain checklist order, including unlinked legacy tasks.
        ids.sort_by_key(|id| ranks.get(id).copied().unwrap_or((3, true)));
    }
    Ok(ids)
}

/// Latest evidence, prerequisite state and optionally the next eligible work.
/// Read-only, including on legacy databases without plans or evidence tables.
pub fn review(path: &Path, goal: &Goal, after: i64) -> Result<Value> {
    review_page(path, goal, after, None)
}

pub fn review_page(path: &Path, goal: &Goal, after: i64, priority: Option<u8>) -> Result<Value> {
    review_window(path, goal, after, priority, false, None, None)
}

#[derive(Clone, Copy)]
enum Edge {
    Upstream(i64),
    Downstream(i64),
}

pub(super) fn change_page(path: &Path, goal: &Goal, after: i64) -> Result<Value> {
    let mut conn = ledger(path, goal)?;
    let db = conn.transaction()?;
    let version = db.query_row("SELECT max(id) FROM versions", [], |r| r.get::<_, i64>(0))?;
    ensure!(
        version == goal.document_version,
        "requirements changed; wait for checkpoint"
    );
    ensure!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN
        ('change_plan','change_priority','change_dependency','change_extra','change_evidence')",
            [],
            |r| r.get::<_, i64>(0)
        )? == 5,
        "change tracking unavailable; use full review"
    );
    let latest = db.query_row(
        "SELECT coalesce(max(seq),0) FROM requirement_changes",
        [],
        |r| r.get::<_, i64>(0),
    )?;
    ensure!((0..=latest).contains(&after), "invalid change cursor");
    let mut query = db.prepare("SELECT seq,entry,kind,priority,dependency,evidence_seq,status FROM requirement_changes WHERE seq>? ORDER BY seq LIMIT 8")?;
    let mut rows = query.query([after])?;
    let mut events = Vec::new();
    let mut cursor = after;
    while let Some(row) = rows.next()? {
        cursor = row.get(0)?;
        let mut event =
            json!({"seq":cursor,"entry":row.get::<_, i64>(1)?,"kind":row.get::<_, String>(2)?});
        for name in ["priority", "dependency", "evidence_seq"] {
            if let Some(value) = row.get::<_, Option<i64>>(name)? {
                event[name] = json!(value);
            }
        }
        if let Some(status) = row.get::<_, Option<String>>(6)? {
            event["status"] = json!(status);
        }
        events.push(event);
    }
    Ok(
        json!({"version":version,"scope":"since_tracking_enabled","events":events,"cursor":cursor,"next":(cursor<latest).then_some(cursor)}),
    )
}

// Versions are appended in one transaction, so the final ID in the
// baseline version bounds all older entries. Seek via by_version.
pub(super) fn append_cursor(path: &Path, goal: &Goal, version: i64, after: i64) -> Result<i64> {
    ensure!(
        after >= 0 && (1..=goal.document_version).contains(&version),
        "invalid append cursor or version"
    );
    let last: i64 = ledger(path, goal)?.query_row(
        "SELECT id FROM requirements WHERE version=? ORDER BY id DESC LIMIT 1",
        [version],
        |r| r.get(0),
    )?;
    Ok(after.max(last))
}

pub(super) fn compact_review(
    path: &Path,
    goal: &Goal,
    after: i64,
    output_limit: usize,
) -> Result<Value> {
    review_window(
        path,
        goal,
        after,
        None,
        false,
        None,
        Some(output_limit.min(i_protocol::goal_tools::COMPACT_PAGE_BYTES)),
    )
}

#[cfg(test)]
thread_local! { static REVIEW_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn review_window(
    path: &Path,
    goal: &Goal,
    after: i64,
    priority: Option<u8>,
    planned_only: bool,
    edge: Option<Edge>,
    compact_limit: Option<usize>,
) -> Result<Value> {
    let compact = compact_limit.is_some();
    ensure!(priority.is_none_or(|p| p <= 3), "expected p0 through p3");
    ensure!(after >= 0, "invalid cursor");
    let Some((_, version)) = current(path, goal)? else {
        return Ok(json!({"version":0,"entries":[],"next":null}));
    };
    let db = ledger(path, goal)?;
    // Seek by planned priority before pagination. Keep blocked rows in the
    // cursor; planning and filtered queries still examine at most nine rows.
    let anchor = edge.map(|e| match e {
        Edge::Upstream(id) | Edge::Downstream(id) => id,
    });
    let (source, window) = if let Some(entry) = anchor {
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM requirements WHERE id=?)",
                [entry],
                |r| r.get::<_, bool>(0)
            )?,
            "unknown requirement"
        );
        if matches!(edge, Some(Edge::Upstream(_))) {
            // Include prerequisites without their own plan. Both seeks use the entry key.
            (
                "(SELECT dependency AS id FROM plans WHERE entry=?3 AND dependency>?1
                  UNION SELECT dep FROM extra_dependencies WHERE entry=?3 AND dep>?1) edges
                  CROSS JOIN requirements r ON r.id=edges.id LEFT JOIN plans p ON p.entry=r.id",
                "r.version<=?2 ORDER BY edges.id",
            )
        } else {
            // Bound each reverse-index seek before merging, even for high fan-out.
            (
            "(SELECT entry FROM (SELECT entry FROM plans WHERE dependency=?3 AND entry>?1 ORDER BY entry LIMIT 9)
              UNION SELECT entry FROM (SELECT entry FROM extra_dependencies WHERE dep=?3 AND entry>?1 ORDER BY entry LIMIT 9)) edges
              CROSS JOIN plans p ON p.entry=edges.entry CROSS JOIN requirements r ON r.id=p.entry",
            "r.version<=?2 ORDER BY edges.entry",
        )
        }
    } else if priority.is_some() {
        (
            "plans p JOIN requirements r ON r.id=p.entry",
            "p.priority=?3 AND p.entry>?1 AND r.version<=?2 ORDER BY p.entry",
        )
    } else if planned_only {
        // Drive the range scan from the plan key, not the much larger document.
        (
            "plans p CROSS JOIN requirements r ON r.id=p.entry",
            "?3 IS NULL AND p.entry>?1 AND r.version<=?2 ORDER BY p.entry",
        )
    } else {
        (
            "requirements r LEFT JOIN plans p ON p.entry=r.id",
            "?3 IS NULL AND r.id>?1 AND r.version<=?2 ORDER BY r.id",
        )
    };
    let limit = if compact { 64 } else { 8 };
    let fetch = limit + 1;
    let mut stmt=db.prepare(&format!("SELECT r.id,r.version,r.body,p.priority,p.dependency,p.acceptance,
        coalesce(e.status,'todo'),coalesce(e.note,''),
        (coalesce(p.dependency,0)=0 OR (SELECT status FROM evidence WHERE entry=p.dependency ORDER BY seq DESC LIMIT 1) IS 'done')
        AND NOT EXISTS(SELECT 1 FROM extra_dependencies x WHERE x.entry=r.id AND (SELECT status FROM evidence WHERE entry=x.dep ORDER BY seq DESC LIMIT 1) IS NOT 'done'),e.seq
        FROM {source}
        LEFT JOIN evidence e ON e.seq=(SELECT seq FROM evidence WHERE entry=r.id ORDER BY seq DESC LIMIT 1)
        WHERE {window} LIMIT {fetch}"))?;
    let rows=stmt.query_map(params![after,version,anchor.or(priority.map(i64::from))],|r|{
        #[cfg(test)] REVIEW_ROWS.with(|n|n.set(n.get()+1));
        let plan=if let Some(priority)=r.get::<_,Option<i64>>(3)? {json!({"priority":priority,"after":r.get::<_,i64>(4)?,"acceptance":r.get::<_,String>(5)?})} else {Value::Null};
        let status=r.get::<_,String>(6)?;
        let ready=matches!(status.as_str(),"todo"|"in_progress") && r.get::<_,bool>(8)?;
        Ok(json!({"seq":r.get::<_,Option<i64>>(9)?,"plan":plan,"id":r.get::<_,i64>(0)?,"version":r.get::<_,i64>(1)?,"requirement":r.get::<_,String>(2)?,"status":status,"evidence":r.get::<_,String>(7)?,"ready":ready}))
    })?;
    let mut more = db.prepare("SELECT dep FROM extra_dependencies WHERE entry=? ORDER BY dep")?;
    let mut pending = db.prepare("SELECT (SELECT status FROM evidence WHERE entry=? ORDER BY seq DESC LIMIT 1) IS NOT 'done'")?;
    let ready_tasks = goal.checklist.ready_ids();
    let mut items = Vec::new();
    let mut next = None;
    // Reserve the envelope. Fetch at most one row beyond this page, not
    // the full SQL window on every cursor advance through large reports.
    let mut bytes = 256;
    for row in rows {
        let mut item = row?;
        let linked: Vec<_> = goal
            .checklist
            .requirement_links()
            .filter_map(|(task, entry)| (item["id"] == entry).then_some(task))
            .collect();
        if !linked.is_empty() {
            item["active_task_ids"] = json!(linked);
            if item["ready"] == true
                && goal
                    .checklist
                    .stalled_requirement(item["id"].as_i64().unwrap(), &ready_tasks)
            {
                item["ready"] = json!(false);
                item["waiting_on_tasks"] = json!(true);
            }
        }
        if let Some(seq) = item["seq"].as_i64() {
            let entry = item["id"].as_i64().unwrap();
            item["report"] = json!(report_at(&db, entry, seq)?);
            let failure = unresolved(&db, entry)?;
            if let Some((seq, _)) = &failure {
                item["failure_seq"] = json!(seq);
                // A later pass may be for another test or from a different source.
                item["failure_report"] = if item["seq"] == *seq {
                    item["report"].clone()
                } else {
                    json!(report_at(&db, entry, *seq)?)
                };
            }
            item["unresolved_test"] = json!(failure.map(|(_, test)| test));
        }
        if let Some(first) = item["plan"]["after"].as_i64() {
            let mut ids = Vec::new();
            if first > 0 {
                ids.push(first);
            }
            for id in more.query_map([item["id"].as_i64().unwrap()], |r| r.get::<_, i64>(0))? {
                ids.push(id?);
            }
            let mut waiting = Vec::new();
            for id in &ids {
                if pending.query_row([id], |row| row.get::<_, bool>(0))? {
                    waiting.push(*id);
                }
            }
            if !waiting.is_empty() {
                item["waiting_on_requirements"] = json!(waiting);
            }
            item["plan"]["depends_on"] = json!(ids);
        }
        let mut fits = items.len() < limit;
        if let Some(max_bytes) = compact_limit.filter(|_| fits) {
            let fields = item.as_object_mut().unwrap();
            fields.retain(|key, v| !v.is_null() || !matches!(key.as_str(), "plan" | "seq"));
            if fields["version"] == version {
                fields.remove("version");
            }
            if fields["status"] == "todo" {
                fields.remove("status");
            }
            if fields["evidence"] == "" {
                fields.remove("evidence");
            }
            bytes += serde_json::to_vec(&item)?.len() + 1;
            if item["ready"] == true {
                bytes -= r#","ready":true"#.len();
                bytes += item["id"].to_string().len() + 1;
            }
            // A single oversized record must still advance the cursor.
            fits = bytes <= max_bytes || items.is_empty();
        }
        if !fits {
            next = items.last().map(|last: &Value| last["id"].clone());
            break;
        }
        items.push(item);
    }
    let mut ready: Vec<_> = items.iter().filter(|x| x["ready"] == true).collect();
    ready.sort_by_key(|x| {
        (
            x["plan"]["priority"].as_i64().unwrap_or(3),
            x["status"] != "in_progress",
        )
    });
    let ids: Vec<_> = ready.iter().map(|x| x["id"].clone()).collect();
    if compact {
        // Priority ordering above still uses the explicit readiness flag.
        for item in &mut items {
            if item["ready"] == true {
                item.as_object_mut().unwrap().remove("ready");
            }
        }
    }
    let mut page = json!({"version":version,"active_version":goal.document_version,"entries":items,"next":next,"page_ready_ids":ids});
    if compact {
        page["defaults"] = json!({"version":version,"status":"todo","evidence":"","plan":null,"seq":null,"ready":true});
    }
    match edge {
        Some(Edge::Upstream(entry)) => page["upstream_of"] = json!(entry),
        Some(Edge::Downstream(entry)) => page["downstream_of"] = json!(entry),
        None => {}
    }
    if let Some(p) = priority {
        page["priority"] = json!(p);
    }
    Ok(page)
}
/// The caller holds the goal lock and publishes the modified checkpoint only
/// after confirmation. No goal turn, evidence, budget reservation or tool run.
pub fn split_plan(
    path: &Path,
    goal: &mut Goal,
    after: i64,
    priority: Option<u8>,
    confirmation: Option<&str>,
) -> Result<Value> {
    split_window(path, goal, after, priority, confirmation, false)
}

fn split_window(
    path: &Path,
    goal: &mut Goal,
    after: i64,
    priority: Option<u8>,
    confirmation: Option<&str>,
    planned_only: bool,
) -> Result<Value> {
    ensure!(
        !goal.done
            && (goal.verification.is_none()
                || goal.document_version == 1 && goal.documents.is_some()),
        "closed goal or missing initial document"
    );
    let page = review_window(path, goal, after, priority, planned_only, None, None)?;
    let mut ids = Vec::new();
    let mut failures = std::collections::BTreeMap::new();
    let active = goal.checklist.active();
    for id in page["page_ready_ids"]
        .as_array()
        .context("no amendments")?
        .iter()
        .filter_map(Value::as_i64)
    {
        let row = page["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap();
        if !row["plan"].is_object() {
            continue;
        }
        if let Some(seq) = row["failure_seq"].as_i64() {
            // Do not duplicate unfinished work, or reissue the same repair
            // when only the status note changed. A new failure has a new seq.
            if active.as_array().unwrap().iter().any(|task| {
                task["requirement_id"] == id
                    && (task["status"] != "done" || task["failure_seq"] == seq)
            }) {
                continue;
            }
            failures.insert(id, seq);
        } else if row["status"] != "todo" || !row["active_task_ids"].is_null() {
            continue;
        }
        ids.push(id);
    }
    let candidates = ids.clone();
    if !ids.is_empty() {
        super::archive::exclude_frozen(path, &goal.checklist, &mut ids, &failures)?;
    }
    // Explain the existing decision, before capacity trimming. Never echo
    // raw evidence or document text in the compact preview.
    let mut skipped = serde_json::Map::new();
    for row in page["entries"].as_array().unwrap() {
        let id = row["id"].as_i64().unwrap();
        if ids.contains(&id) {
            continue;
        }
        let reason = if candidates.contains(&id) {
            json!("archived")
        } else if row["status"] == "done" || row["status"] == "blocked" {
            row["status"].clone()
        } else if row["waiting_on_requirements"].is_array() {
            row["waiting_on_requirements"].clone()
        } else if row["waiting_on_tasks"] == true {
            json!("waiting_on_tasks")
        } else if row["active_task_ids"].is_array() {
            json!("linked")
        } else if !row["plan"].is_object() {
            json!("unplanned")
        } else {
            row["status"].clone()
        };
        skipped.insert(id.to_string(), reason);
    }
    let mut tasks = Vec::new();
    for id in &ids {
        let first = goal.checklist.high() + tasks.len() + 1;
        if let Some(seq) = failures.get(id) {
            tasks.push(json!({"task":format!("Diagnose and repair requirement #{id} (failure #{seq})"),"requirement_id":id,"failure_seq":seq,"status":"todo"}));
            tasks.push(json!({"task":format!("Recheck requirement #{id} against failure #{seq}"),"requirement_id":id,"failure_seq":seq,"status":"todo","depends_on":[first]}));
        } else {
            tasks.push(json!({"task":format!("Implement requirement #{id}"),"requirement_id":id,"status":"todo"}));
            tasks.push(json!({"task":format!("Verify acceptance for requirement #{id}"),"requirement_id":id,"status":"todo","depends_on":[first]}));
        }
    }
    // At most eight previews, all in memory. Only the confirmed prefix may
    // publish an archive. Never reinterpret validation errors as lack of room.
    let mut deferred = Vec::new();
    let (mut result, update, next, archive) = loop {
        let mut result = json!({"requirements":ids,"tasks":tasks,"next":page["next"]});
        if let Some(p) = priority {
            result["priority"] = json!(p);
        }
        if !skipped.is_empty() {
            result["skipped"] = json!(skipped);
        }
        if !deferred.is_empty() {
            result["deferred"] = json!(deferred);
            result["retry_after"] = json!(after);
        }
        if ids.is_empty() {
            ensure!(
                confirmation.is_none(),
                "no eligible requirements; preview again"
            );
            return Ok(result);
        }
        let update: super::Update = serde_json::from_value(
            json!({"status":"active","evidence":"local planning only","tasks":tasks}),
        )?;
        match update.merge_plan(&goal.checklist, goal.constraints.len()) {
            Ok((next, archive)) => break (result, update, next, archive),
            Err(e) if e.is::<i_protocol::goal_tools::ChecklistCapacity>() => {
                deferred.insert(0, ids.pop().unwrap());
                tasks.truncate(ids.len() * 2);
            }
            Err(e) => return Err(e),
        }
    };
    let token = digest(&serde_json::to_vec(&(path, &*goal, after, &page, &result))?);
    let Some(provided) = confirmation else {
        result["confirm"] = json!(token);
        return Ok(result);
    };
    ensure!(provided == token, "plan changed; preview again");
    activate(path, goal)?;
    validate_links(path, goal, &update)?;
    if let Some((hash, page)) = archive {
        super::archive::stage(path, &hash, &page)?;
    }
    goal.checklist = next;
    goal.continuous.review.clear();
    goal.continuous.log(
        goal.elapsed_ms,
        "plan",
        &format!("split requirements {ids:?}"),
    );
    result["added"] = json!(tasks.len());
    Ok(result)
}

/// Bounded preview only; never supply a split confirmation here.
pub fn seek_plan(path: &Path, goal: &mut Goal, after: i64, priority: Option<u8>) -> Result<Value> {
    seek_window(path, goal, after, priority, false)
}

// Only expose IDs and pagination; preview tokens and task proposals remain local.
pub(super) fn plan_candidates(
    path: &Path,
    mut goal: Goal,
    after: i64,
    priority: Option<u8>,
) -> Result<Value> {
    let version = goal.document_version;
    ensure!(version > 0, "no published document");
    let page = seek_window(path, &mut goal, after, priority, true)?;
    ensure!(
        current(path, &goal)?.is_some_and(|(_, v)| v == version),
        "requirements changed; wait for checkpoint"
    );
    let mut result = json!({
        "version":version, "requirements":page["requirements"], "next":page["next"],
        "scanned_pages":page["scanned_pages"], "deferred":[]
    });
    if let Some(rank) = priority {
        result["priority"] = json!(rank);
    }
    if let Some(deferred) = page.get("deferred") {
        result["deferred"] = deferred.clone();
        result["retry_after"] = page["retry_after"].clone();
    }
    Ok(result)
}

fn has_open_roots(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='open_roots')",
        [],
        |r| r.get(0),
    )?)
}

// Bound the reverse seek before looking up status. Legacy read-only ledgers
// without this index retain the original round-robin cursor.
fn deep_roots(
    db: &Connection,
    checklist: &i_protocol::goal_tools::Checklist,
    current: (u8, i64),
    pending: &std::collections::VecDeque<(u8, i64)>,
) -> Result<Vec<(u8, i64)>> {
    let mut hints = Vec::new();
    if has_open_roots(db)? {
        let mut seek = db.prepare("SELECT entry FROM open_roots INDEXED BY open_priority WHERE priority=?1 AND entry>?2 ORDER BY entry LIMIT 8")?;
        for &(rank, cursor) in std::iter::once(&current).chain(pending) {
            let mut rows = seek.query(params![rank, cursor])?;
            while let Some(row) = rows.next()? {
                let id = row.get::<_, i64>(0)?;
                // No checklist task is ready at this point. Only unfinished
                // links preclude a new split: completed links may need repair.
                if !checklist.stalled_requirement(id, &[]) {
                    hints.push((rank, id));
                }
            }
        }
        hints.sort_unstable();
        return Ok(hints);
    }
    let indexed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='reverse_plan' AND tbl_name='plans')",
        [], |r|r.get(0),
    )?;
    if !indexed {
        return Ok(Vec::new());
    }
    let mut roots=db.prepare(
        "SELECT entry,priority FROM (
            SELECT entry,priority FROM plans INDEXED BY reverse_plan
            WHERE dependency=0 ORDER BY entry DESC LIMIT 8
        ) roots WHERE (SELECT status FROM evidence WHERE entry=roots.entry ORDER BY seq DESC LIMIT 1) IS NULL
        ORDER BY priority, entry DESC"
    )?;
    let candidates = roots.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u8>(1)?)))?;
    for candidate in candidates {
        let (id, rank) = candidate?;
        if std::iter::once(&current)
            .chain(pending.iter())
            .any(|&(p, cursor)| p == rank && id > cursor)
            && !checklist.stalled_requirement(id, &[])
        {
            hints.push((rank, id));
        }
    }
    Ok(hints)
}

// Seek recently unlocked successors without updating every dependent on a
// high-fanout evidence write. Bound both reverse seeks before filtering.
fn unlocked_hints(
    db: &Connection,
    checklist: &i_protocol::goal_tools::Checklist,
    version: i64,
    current: (u8, i64),
    pending: &std::collections::VecDeque<(u8, i64)>,
) -> Result<Vec<(u8, i64)>> {
    if !has_open_roots(db)? {
        return Ok(Vec::new());
    }
    // A successor's priority is known only after the index seek. Skip the
    // prefix already scanned by *every* remaining priority, not the longest
    // prefix; the per-priority check below still excludes stale candidates.
    let floor = pending
        .iter()
        .fold(current.1, |min, &(_, cursor)| min.min(cursor));
    let mut recent = db.prepare("SELECT entry,status FROM evidence ORDER BY seq DESC LIMIT 8")?;
    let mut successors = db.prepare("SELECT p.priority,p.entry FROM (
        SELECT entry FROM (SELECT entry FROM plans INDEXED BY reverse_plan WHERE dependency=?1 AND entry>?3 ORDER BY entry LIMIT 8)
        UNION SELECT entry FROM (SELECT entry FROM extra_dependencies INDEXED BY reverse_extra WHERE dep=?1 AND entry>?3 ORDER BY entry LIMIT 8)
        ) edges CROSS JOIN plans p ON p.entry=edges.entry CROSS JOIN requirements r ON r.id=p.entry
        WHERE r.version<=?2 AND coalesce((SELECT status FROM evidence WHERE entry=p.entry ORDER BY seq DESC LIMIT 1),'todo')='todo'")?;
    let mut hints = std::collections::BTreeSet::new();
    let mut events = recent.query([])?;
    while let Some(event) = events.next()? {
        if event.get_ref(1)?.as_str()? != "done" {
            continue;
        }
        let mut rows = successors.query(params![event.get::<_, i64>(0)?, version, floor])?;
        while let Some(row) = rows.next()? {
            let candidate = (row.get::<_, u8>(0)?, row.get::<_, i64>(1)?);
            if !hints.contains(&candidate)
                && std::iter::once(&current)
                    .chain(pending)
                    .any(|&(rank, cursor)| candidate.0 == rank && candidate.1 > cursor)
                && !checklist.stalled_requirement(candidate.1, &[])
                && link_rank(db, candidate.1, version)?.is_some()
            {
                hints.insert(candidate);
            }
        }
    }
    Ok(hints.into_iter().collect())
}

pub(super) fn can_replan(path: &Path, goal: &mut Goal) -> Result<bool> {
    // Probe each priority before revisiting a long blocked queue. The page
    // budget is shared, not multiplied by the number of priorities.
    let mut pending = std::collections::VecDeque::from([(0, 0), (1, 0), (2, 0), (3, 0)]);
    // Always revisit each head. Only publish new offsets after a clean miss;
    // a hint is not proof that the intervening pages were checked.
    let saved = goal.continuous.replan_after.unwrap_or_default();
    let mut cursors = [0; 4];
    for probe in 0..8 {
        let Some((mut priority, mut after)) = pending.pop_front() else {
            break;
        };
        // A deep root is a hint only. The normal preview below still checks
        // dependencies, linked tasks, archives and checklist capacity.
        let ordinary = (priority, after);
        // If all four queues are long, don't keep stealing p3's only
        // continuation slot for a stale hint on every restart.
        if probe == 7 && !(pending.len() == 3 && saved[3] > 0) {
            let db = ledger(path, goal)?;
            let snapshot = db.unchecked_transaction()?;
            let mut hints = deep_roots(&snapshot, &goal.checklist, (priority, after), &pending)?;
            hints.extend(unlocked_hints(
                &snapshot,
                &goal.checklist,
                goal.document_version,
                (priority, after),
                &pending,
            )?);
            // Check both bounded sources in a single archive walk. The normal
            // split preview below still validates the selected page independently.
            if goal.checklist.archived() > 0 && !hints.is_empty() {
                let mut ids = Vec::with_capacity(hints.len());
                let mut failures = std::collections::BTreeMap::new();
                for &(_, entry) in &hints {
                    ids.push(entry);
                    if let Some((seq, _)) = unresolved(&snapshot, entry)? {
                        failures.insert(entry, seq);
                    }
                }
                super::archive::exclude_frozen(path, &goal.checklist, &mut ids, &failures)?;
                hints.retain(|(_, entry)| ids.contains(entry));
            }
            if let Some((rank, id)) = hints.into_iter().min() {
                priority = rank;
                after = id - 1;
            }
        }
        let page = split_window(path, goal, after, Some(priority), None, true)?;
        if page.get("confirm").is_some() {
            goal.continuous.replan_deferred = false;
            return Ok(true);
        }
        if page.get("deferred").is_some() {
            goal.continuous.replan_deferred = true;
            return Ok(false);
        }
        if (priority, after) == ordinary {
            let index = usize::from(priority);
            let mut next = page["next"].as_i64().unwrap_or_default();
            if after == 0 && next > 0 {
                next = next.max(saved[index]);
            }
            cursors[index] = next;
            if next > 0 {
                pending.push_back((priority, next));
            }
        }
    }
    goal.continuous.replan_deferred = false;
    goal.continuous.replan_after = (cursors != [0; 4]).then_some(cursors);
    Ok(false)
}

fn seek_window(
    path: &Path,
    goal: &mut Goal,
    after: i64,
    priority: Option<u8>,
    planned_only: bool,
) -> Result<Value> {
    let mut cursor = after;
    let mut scanned = 0;
    loop {
        let mut page = split_window(path, goal, cursor, priority, None, planned_only)?;
        scanned += 1;
        if scanned < 8
            && page.get("confirm").is_none()
            && page.get("deferred").is_none()
            && let Some(next) = page["next"].as_i64()
        {
            cursor = next;
            continue;
        }
        page["scanned_pages"] = json!(scanned);
        page["split_after"] = json!(cursor);
        return Ok(page);
    }
}

pub fn reviewed(path: &Path, goal: &Goal) -> Result<bool> {
    let Some((_, version)) = current(path, goal)? else {
        return Ok(true);
    };
    if version != goal.document_version {
        return Ok(false);
    }
    let mut connection = ledger(path, goal)?;
    // Bind all final checks to one read snapshot. Sequence alone is not
    // enough: a result must still describe the same requirement and test.
    let db = connection.transaction()?;
    verify_observations(&db, None)?;
    // Recheck stored edges, not just the write path. Strictly earlier IDs
    // exclude cycles without materializing the graph or recursive traversal.
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM plans p
            LEFT JOIN requirements r ON r.id=p.entry
            LEFT JOIN requirements parent ON parent.id=p.dependency
            WHERE r.id IS NULL OR p.entry<=0 OR typeof(p.priority)!='integer'
            OR p.priority NOT BETWEEN 0 AND 3 OR typeof(p.dependency)!='integer'
            OR p.dependency<0 OR p.dependency>=p.entry
            OR (p.dependency>0 AND parent.id IS NULL))
        OR EXISTS(SELECT 1 FROM extra_dependencies x
            LEFT JOIN plans p ON p.entry=x.entry
            LEFT JOIN requirements parent ON parent.id=x.dep
            WHERE p.entry IS NULL OR p.dependency=0 OR parent.id IS NULL
            OR x.dep<=0 OR x.dep>=x.entry OR x.dep=p.dependency)
        OR EXISTS(SELECT 1 FROM extra_dependencies GROUP BY entry HAVING count(*)>31)",
            [],
            |r| r.get::<_, bool>(0)
        )?,
        "goal plan or dependency damaged"
    );
    let mut plans = db.prepare("SELECT acceptance FROM plans")?;
    let mut criteria = plans.query([])?;
    while let Some(row) = criteria.next()? {
        let text = row.get_ref(0)?.as_str()?;
        ensure!(text.len() <= 2048, "oversized plan acceptance");
        check(text)?;
    }
    ensure!(!db.query_row(
        "SELECT EXISTS(SELECT 1 FROM requirements r LEFT JOIN versions v ON v.id=r.version WHERE v.id IS NULL)
        OR EXISTS(SELECT 1 FROM evidence e LEFT JOIN requirements r ON r.id=e.entry WHERE r.id IS NULL)
        OR EXISTS(SELECT 1 FROM test_reports t
            LEFT JOIN evidence e ON e.seq=t.seq LEFT JOIN requirements r ON r.id=t.entry
            WHERE e.entry IS NOT t.entry OR r.version IS NOT t.version)
        OR EXISTS(SELECT 1 FROM host_results h LEFT JOIN test_reports t ON t.seq=h.seq
            WHERE t.entry IS NOT h.entry OR t.test IS NOT h.test)",
        [], |r|r.get::<_,bool>(0))?,"goal evidence or test report binding damaged");
    if db.query_row("SELECT EXISTS(SELECT 1 FROM test_reports t WHERE result='fail' AND NOT EXISTS(SELECT 1 FROM test_reports newer WHERE newer.entry=t.entry AND newer.test=t.test AND EXISTS(SELECT 1 FROM host_results WHERE seq=t.seq)=EXISTS(SELECT 1 FROM host_results WHERE seq=newer.seq) AND newer.seq>t.seq))",[],|r|r.get::<_,bool>(0))? {return Ok(false);}
    if db.query_row("SELECT EXISTS(SELECT 1 FROM requirements r WHERE (SELECT status FROM evidence WHERE entry=r.id ORDER BY seq DESC LIMIT 1) IS NOT 'done')",[],|r|r.get::<_,bool>(0))? {
        return Ok(false);
    }
    let mut query = db.prepare("SELECT id,digest,body FROM versions ORDER BY id")?;
    let mut rows = query.query([])?;
    let mut expected = 1;
    while let Some(row) = rows.next()? {
        let text = row.get_ref(2)?.as_str()?;
        ensure!(
            row.get::<_, i64>(0)? == expected
                && row.get_ref(1)?.as_str()? == digest(text.as_bytes()),
            "goal version missing or damaged"
        );
        verify_entries(&db, expected, text)?;
        expected += 1;
    }
    Ok(expected - 1 == version)
}

/// Append-only evidence stream, including superseded decisions.
pub fn evidence_page(path: &Path, goal: &Goal, entry: i64, after: i64) -> Result<Value> {
    ensure!(entry > 0 && after >= 0, "invalid entry or cursor");
    let db = ledger(path, goal)?;
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM requirements WHERE id=?)",
            [entry],
            |r| r.get::<_, bool>(0)
        )?,
        "unknown requirement"
    );
    let db = db.unchecked_transaction()?;
    verify_observations(&db, Some(entry))?;
    let mut stmt = db.prepare(
        "SELECT seq,status,note,created FROM evidence WHERE entry=? AND seq>? ORDER BY seq LIMIT 9",
    )?;
    let mut events=stmt.query_map(params![entry,after],|r|Ok(json!({"seq":r.get::<_,i64>(0)?,"status":r.get::<_,String>(1)?,"note":r.get::<_,String>(2)?,"created":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for event in &mut events {
        event["report"] = json!(report_at(&db, entry, event["seq"].as_i64().unwrap())?);
    }
    let next = if events.len() > 8 {
        events.pop();
        Some(events[7]["seq"].clone())
    } else {
        None
    };
    Ok(json!({"entry":entry,"events":events,"next":next}))
}

#[test]
fn goal_shifted_boundaries_do_not_reassign_evidence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"layout");
    let mut goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, "base")?;
    let text = "load\n禁止外发";
    write_version(&path, &id, text)?;
    for i in 1..=3 {
        record(&path, &goal, &format!("{i} done checked"))?;
    }
    let saved = serde_json::to_vec(&goal)?;
    let db = store(&path, &id, true)?;
    let shift = "UPDATE requirements SET body=CASE id WHEN 2 THEN 'load'||char(10)||'禁止' ELSE '外发' END WHERE version=2";
    let restore = "UPDATE requirements SET body=CASE id WHEN 2 THEN 'load'||char(10) ELSE '禁止外发' END WHERE version=2";
    db.execute_batch(shift)?;
    assert!(activate(&path, &mut goal).is_err());
    assert_eq!(serde_json::to_vec(&goal)?, saved);
    assert!(write_version(&path, &id, text).is_err());
    db.execute_batch(restore)?;
    assert!(activate(&path, &mut goal)?);
    assert!(reviewed(&path, &goal)?);
    db.execute_batch(shift)?;
    assert!(reviewed(&path, &goal).is_err());
    db.execute_batch(restore)?;
    assert!(reviewed(&path, &goal)?);
    db.execute_batch("ALTER TABLE versions DROP COLUMN layout")?;
    assert!(reviewed(&path, &goal)?);
    assert!(!has_layout(&db)?);
    write_version(&path, &id, text)?;
    assert!(has_layout(&db)?);
    assert_eq!(
        db.query_row("SELECT count(layout) FROM versions", [], |r| r
            .get::<_, usize>(0))?,
        0
    );
    db.execute_batch("CREATE TRIGGER reject_layout BEFORE UPDATE OF layout ON versions BEGIN SELECT RAISE(IGNORE); END")?;
    assert!(write_version(&path, &id, "third").is_err());
    assert!(reviewed(&path, &goal)?);
    db.execute_batch("DROP TRIGGER reject_layout")?;
    write_version(&path, &id, "third")?;
    assert_eq!(
        db.query_row("SELECT count(layout) FROM versions", [], |r| r
            .get::<_, usize>(0))?,
        1
    );
    Ok(())
}

#[test]
fn goal_version_swaps_cannot_reassign_plain_evidence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"swap");
    let mut goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, "first")?;
    record(&path, &goal, "1 done checked-first")?;
    write_version(&path, &id, "second")?;
    record(&path, &goal, "2 done checked-second")?;
    let saved = serde_json::to_vec(&goal)?;
    let db = store(&path, &id, true)?;
    let swap = "UPDATE requirements SET version=3-version, body=CASE version WHEN 1 THEN 'second' ELSE 'first' END";
    db.execute_batch(swap)?;
    assert!(activate(&path, &mut goal).is_err());
    assert_eq!(serde_json::to_vec(&goal)?, saved);
    assert!(write_version(&path, &id, "second").is_err());
    db.execute_batch(swap)?;
    assert!(activate(&path, &mut goal)?);
    assert!(reviewed(&path, &goal)?);
    db.execute_batch(swap)?;
    assert!(reviewed(&path, &goal).is_err());
    db.execute_batch(swap)?;
    write_version(&path, &id, "third\nfourth")?;
    db.execute_batch("UPDATE requirements SET id=5 WHERE id=4")?;
    assert!(activate(&path, &mut goal).is_err());
    assert_eq!(goal.document_version, 2);
    db.execute_batch("UPDATE requirements SET id=4 WHERE id=5")?;
    assert!(activate(&path, &mut goal)?);
    assert!(!reviewed(&path, &goal)?);
    record(&path, &goal, "3 done checked-third")?;
    record(&path, &goal, "4 done checked-fourth")?;
    assert!(reviewed(&path, &goal)?);
    Ok(())
}

#[test]
fn goal_final_review_rejects_broken_plans_at_scale() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"review");
    let goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    let started = std::time::Instant::now();
    write_version(&path, &id, &"row\n".repeat(100_000))?;
    let db = store(&path, &id, true)?;
    db.execute_batch(
        "BEGIN;
        INSERT INTO plans SELECT id, id%4, id-1, 'checked' FROM requirements;
        INSERT INTO extra_dependencies SELECT id,1 FROM requirements WHERE id>2;
        INSERT INTO evidence(entry,status,note) SELECT id,'done','verified' FROM requirements;
        COMMIT;",
    )?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM requirements", [], |r| r
            .get::<_, usize>(0))?,
        100_000
    );
    let elapsed = started.elapsed();
    let scan = std::time::Instant::now();
    assert!(reviewed(&path, &goal)?);
    eprintln!(
        "100000 rows: setup={elapsed:?} review={:?} bytes={}",
        scan.elapsed(),
        fs::metadata(path.with_extension(format!("requirements-{id}.sqlite")))?.len()
    );
    for fault in [
        "UPDATE plans SET dependency=100000 WHERE entry=100000",
        "UPDATE plans SET dependency=1 WHERE entry=3",
        "UPDATE plans SET dependency=0 WHERE entry=3",
        "UPDATE plans SET priority=4 WHERE entry=1",
        "UPDATE plans SET acceptance='  ' WHERE entry=1",
        "UPDATE plans SET acceptance=hex(zeroblob(1025)) WHERE entry=1",
        "DELETE FROM plans WHERE entry=3",
        "INSERT INTO plans VALUES(100001,0,0,'extra')",
        "INSERT INTO extra_dependencies SELECT 40,id FROM requirements WHERE id BETWEEN 2 AND 32",
    ] {
        db.execute_batch(fault)?;
        assert!(reviewed(&path, &goal).is_err(), "{fault}");
        db.execute_batch("DELETE FROM plans WHERE entry=100001; DELETE FROM extra_dependencies WHERE entry=40 AND dep>1;
          INSERT OR REPLACE INTO plans VALUES(1,1,0,'checked'),(3,3,2,'checked'),(100000,0,99999,'checked');")?;
    }
    assert!(reviewed(&path, &goal)?);
    db.execute_batch("ALTER TABLE plans RENAME COLUMN priority TO damaged")?;
    assert!(reviewed(&path, &goal).is_err());
    Ok(())
}

#[test]
fn goal_auto_skips_fragments_links_and_rolls_back_partial_plan() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1,"checklist":[{"task":"existing","status":"blocked","requirement_id":3}]}),
    )?;
    write_version(
        &path,
        &id,
        &format!(
            "No dependencies: {}\n无前置：existing\n无前置：four\nAfter 4: five",
            "x".repeat(2100)
        ),
    )?;
    let preview: Value = serde_json::from_str(&plan(&path, &goal, "auto 0 0")?)?;
    assert_eq!(
        preview["skipped"],
        json!({"1":"possible_fragment","2":"possible_fragment","3":"linked"})
    );
    let db = store(&path, &id, true)?;
    db.execute_batch("CREATE TRIGGER reject_five BEFORE INSERT ON plans WHEN new.entry=5 BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
    let confirm = format!("auto 0 0 {}", preview["confirm"].as_str().unwrap());
    assert!(plan(&path, &goal, &confirm).is_err());
    for table in ["plans", "requirement_changes"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, usize>(0))?,
            0
        );
    }
    db.execute_batch("DELETE FROM requirements WHERE id=4")?;
    assert!(plan(&path, &goal, "auto 0 0").is_err());
    Ok(())
}

#[test]
fn instruction_anchor_survives_interleaving_and_detects_damage() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let mut goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, "baseline")?;
    let text = "first\nlast";
    append(&path, &goal, text)?;
    append(&path, &goal, "later amendment")?;
    append_instructions(&path, &mut goal, text)?;
    assert_eq!(
        goal.continuous.instruction_anchor,
        Some((2, digest(text.as_bytes())))
    );
    assert!(activate(&path, &mut goal)?);
    assert_eq!(goal.document_version, 3);
    assert!(!activate(&path, &mut goal)?);
    assert!(append_instructions(&path, &mut goal, text).is_err());
    let db = store(&path, &id, true)?;
    db.execute("UPDATE versions SET body='other' WHERE id=2", [])?;
    assert!(activate(&path, &mut goal).is_err());
    db.execute("UPDATE versions SET body=? WHERE id=2", [text])?;
    db.execute(
        "DELETE FROM requirements WHERE version=2 AND body='last'",
        [],
    )?;
    assert!(activate(&path, &mut goal).is_err());
    db.execute_batch("DROP TABLE versions")?;
    assert!(current(&path, &goal).is_err());
    assert_eq!(goal.document_version, 3);
    Ok(())
}

#[test]
fn version_must_match_ordered_requirement_bytes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    let db = store(&path, &id, true)?;
    let text = format!("{}\nsecond\n  ", "中文".repeat(500));
    db.execute_batch("CREATE TRIGGER skip BEFORE INSERT ON requirements WHEN new.body LIKE 'second%' BEGIN SELECT RAISE(IGNORE); END")?;
    assert!(write_version(&path, &id, &text).is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM versions", [], |r| r
            .get::<_, usize>(0))?,
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM requirements", [], |r| r
            .get::<_, usize>(0))?,
        0
    );
    db.execute_batch("DROP TRIGGER skip")?;
    assert!(write_version(&path, &id, &text)?.contains("4 entries"));
    for i in 1..=4 {
        record(&path, &goal, &format!("{i} done checked"))?;
    }
    assert!(reviewed(&path, &goal)?);
    db.execute("DELETE FROM evidence WHERE entry=4", [])?;
    db.execute("DELETE FROM requirements WHERE id=4", [])?;
    assert!(append(&path, &goal, &text).is_err());
    assert!(reviewed(&path, &goal).is_err());
    db.execute("UPDATE requirements SET body='changed' WHERE id=2", [])?;
    assert!(append(&path, &goal, &text).is_err());
    assert!(reviewed(&path, &goal).is_err());
    db.execute("UPDATE versions SET body='changed'", [])?;
    assert!(append(&path, &goal, &text).is_err());
    assert!(reviewed(&path, &goal).is_err());
    Ok(())
}

#[test]
fn ignored_test_report_cannot_publish_done_evidence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, "one")?;
    let db = store(&path, &id, true)?;
    db.execute_batch(
        "CREATE TRIGGER skip BEFORE INSERT ON test_reports BEGIN SELECT RAISE(IGNORE); END",
    )?;
    let report =
        r#"report 1 done {"location":"local","test":"sample","result":"fail","note":"failed"}"#;
    assert!(record(&path, &goal, report).is_err());
    assert!(!reviewed(&path, &goal)?);
    assert_eq!(
        db.query_row("SELECT count(*) FROM evidence", [], |r| r
            .get::<_, usize>(0))?,
        0
    );
    Ok(())
}

#[test]
fn goal_missing_host_binding_cannot_be_cleared_by_manual_pass() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"source");
    let mut goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, "verify")?;
    let key = digest(b"test");
    goal.continuous.test_checkpoint = Some("first".into());
    record_observed(&path, &goal, 1, &key, false, "first")?;
    let db = store(&path, &id, true)?;
    db.execute_batch("DELETE FROM host_results")?;
    let manual = format!(
        r#"report 1 done {{"location":"app:12","test":"{key}","result":"pass","note":"checked"}}"#
    );
    assert!(record(&path, &goal, &manual).is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM evidence", [], |r| r
            .get::<_, usize>(0))?,
        1
    );
    assert!(evidence_page(&path, &goal, 1, 0).is_err());
    assert!(review_page(&path, &goal, 0, None).is_err());
    db.execute("INSERT INTO host_results VALUES(1,1,'first',?)", [&key])?;
    assert!(record(&path, &goal, &manual).is_err());
    goal.continuous.test_checkpoint = Some("second".into());
    record_observed(&path, &goal, 1, &key, true, "second")?;
    record(&path, &goal, &manual)?;
    assert!(reviewed(&path, &goal)?);
    for fault in [
        "UPDATE host_results SET checkpoint='other' WHERE seq=1",
        "DELETE FROM host_results WHERE seq=1",
        "UPDATE test_reports SET result='pass' WHERE seq=1",
    ] {
        db.execute_batch(fault)?;
        assert!(reviewed(&path, &goal).is_err());
        db.execute_batch("UPDATE test_reports SET result='fail' WHERE seq=1; DELETE FROM host_results WHERE seq=1; INSERT INTO host_results SELECT seq,entry,'first',test FROM test_reports WHERE seq=1;")?;
    }
    assert!(reviewed(&path, &goal)?);
    db.execute_batch("CREATE TRIGGER reject_observation BEFORE INSERT ON host_observations BEGIN SELECT RAISE(IGNORE); END")?;
    goal.continuous.test_checkpoint = Some("third".into());
    assert!(record_observed(&path, &goal, 1, &key, false, "third").is_err());
    assert!(reviewed(&path, &goal)?);
    db.execute_batch("DROP TRIGGER reject_observation; CREATE TRIGGER reject_expected BEFORE INSERT ON expected_observations BEGIN SELECT RAISE(IGNORE); END")?;
    assert!(record_observed(&path, &goal, 1, &key, false, "third").is_err());
    assert!(reviewed(&path, &goal)?);
    assert_eq!(
        db.query_row("SELECT count(*) FROM host_observations", [], |r| r
            .get::<_, usize>(0))?,
        2
    );
    db.execute_batch("DELETE FROM host_observations WHERE seq=1")?;
    assert!(reviewed(&path, &goal).is_err());
    assert!(evidence_page(&path, &goal, 1, 0).is_err());
    assert!(record(&path, &goal, &manual).is_err());
    db.execute_batch("DROP TABLE host_observations")?;
    assert!(reviewed(&path, &goal).is_err());
    assert!(record(&path, &goal, &manual).is_err());
    assert!(reviewed(&path, &goal).is_err());
    // Simulate a legacy store without either table.
    db.execute_batch("DROP TABLE host_observations; DROP TABLE expected_observations")?;
    assert!(reviewed(&path, &goal)?);
    assert!(!db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='host_observations')",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    Ok(())
}

#[test]
fn goal_retest_links_cross_pages_without_crossing_sources() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let mut goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, "first\nsecond")?;
    let key = digest(b"test");
    let manual = |entry, result| {
        format!(
            r#"report {entry} in_progress {{"location":"app:12","test":"{key}","result":"{result}","note":"checked"}}"#
        )
    };
    record(&path, &goal, &manual(1, "fail"))?;
    goal.continuous.test_checkpoint = Some("a".into());
    record_observed(&path, &goal, 1, &key, false, "a")?;
    for _ in 0..6 {
        record(&path, &goal, "1 in_progress note")?;
    }
    record(&path, &goal, &manual(2, "pass"))?;
    record(&path, &goal, &manual(1, "pass"))?;
    let first = evidence_page(&path, &goal, 1, 0)?;
    assert_eq!(first["next"], 8);
    assert!(first["events"][1]["report"]["previous"].is_null());
    let review = review_page(&path, &goal, 0, None)?;
    assert_eq!(
        review["entries"][0]["report"]["previous"],
        json!({"seq":1,"result":"fail"})
    );
    assert_eq!(review["entries"][0]["failure_seq"], 2);
    assert!(record(&path, &goal, "1 done premature").is_err());
    goal.continuous.test_checkpoint = Some("b".into());
    record_observed(&path, &goal, 1, &key, true, "b")?;
    record(&path, &goal, &manual(1, "pass"))?;
    let tail = evidence_page(&path, &goal, 1, 8)?;
    assert_eq!(
        tail["events"][1]["report"]["previous"],
        json!({"seq":2,"result":"fail"})
    );
    assert_eq!(
        tail["events"][2]["report"]["previous"],
        json!({"seq":10,"result":"pass"})
    );
    let db = store(&path, &id, true)?;
    db.execute_batch("UPDATE test_reports SET version=2 WHERE seq=10")?;
    assert!(evidence_page(&path, &goal, 1, 8).is_err());
    assert!(review_page(&path, &goal, 0, None).is_err());
    db.execute_batch(
        "UPDATE test_reports SET version=1; UPDATE host_results SET test='wrong' WHERE seq=11",
    )?;
    assert!(evidence_page(&path, &goal, 1, 8).is_err());
    Ok(())
}

#[test]
fn review_rejects_misbound_reports_without_rewriting_history() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":2}),
    )?;
    write_version(&path, &id, "first")?;
    write_version(&path, &id, "second")?;
    record(
        &path,
        &goal,
        r#"report 1 in_progress {"location":"local","test":"sample","result":"pass","note":"checked"}"#,
    )?;
    record(&path, &goal, "1 done accepted")?;
    record(&path, &goal, "2 done accepted")?;
    let db = store(&path, &id, true)?;
    db.execute_batch("PRAGMA foreign_keys=OFF;")?;
    for fault in [
        "INSERT INTO requirements(version,body) VALUES(3,'orphan')",
        "UPDATE test_reports SET version=2",
        "UPDATE test_reports SET entry=2,version=2",
        "DELETE FROM evidence WHERE seq=1",
        "INSERT INTO host_results VALUES(2,1,'checkpoint','sample')",
        "INSERT INTO host_results VALUES(1,2,'checkpoint','sample')",
        "INSERT INTO host_results VALUES(1,1,'checkpoint','other')",
        "INSERT INTO evidence(entry,status,note) VALUES(3,'done','orphan')",
    ] {
        assert!(reviewed(&path, &goal)?);
        db.execute_batch(fault)?;
        let before = db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))?;
        assert!(reviewed(&path, &goal).is_err(), "{fault}");
        assert_eq!(
            before,
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))?
        );
        db.execute_batch("DELETE FROM host_results; DELETE FROM evidence WHERE entry=3; DELETE FROM requirements WHERE version=3;
            INSERT OR IGNORE INTO evidence(seq,entry,status,note) VALUES(1,1,'in_progress','checked');
            UPDATE test_reports SET entry=1,version=1;")?;
    }
    db.execute_batch("INSERT INTO host_results VALUES(1,1,'checkpoint','sample')")?;
    assert!(reviewed(&path, &goal)?);
    Ok(())
}

#[test]
fn review_rejects_missing_intermediate_version() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let mut goal: Goal = serde_json::from_value(json!({"objective":"test","done":false}))?;
    goal.documents = Some(id.clone());
    for i in 1..=3 {
        goal.document_version = i;
        write_version(&path, &id, &format!("item {i}"))?;
        record(&path, &goal, &format!("{i} done checked"))?;
    }
    assert!(reviewed(&path, &goal)?);
    let db = store(&path, &id, true)?;
    db.execute_batch("DELETE FROM evidence WHERE entry=2; DELETE FROM requirements WHERE version=2; DELETE FROM versions WHERE id=2;")?;
    assert!(reviewed(&path, &goal).is_err());
    Ok(())
}

#[test]
fn legacy_root_seek_keeps_original_cursor() -> Result<()> {
    let db = Connection::open_in_memory()?;
    let pending = std::collections::VecDeque::from([(0, 41)]);
    assert_eq!(
        deep_roots(&db, &Default::default(), (2, 17), &pending)?,
        vec![]
    );
    db.execute_batch(
        "CREATE TABLE plans(entry INTEGER PRIMARY KEY, priority, dependency);
        CREATE INDEX reverse_plan ON plans(dependency,entry);
        CREATE TABLE evidence(seq INTEGER PRIMARY KEY, entry,status);
        INSERT INTO plans VALUES(41,0,0),(42,0,0),(43,0,0),(44,0,1),(50,2,0);
        INSERT INTO evidence VALUES(1,43,'blocked');",
    )?;
    assert_eq!(
        deep_roots(&db, &Default::default(), (2, 17), &pending)?,
        vec![(0, 42), (2, 50)]
    );
    assert_eq!(
        deep_roots(&db, &Default::default(), (2, 17), &Default::default())?,
        vec![(2, 50)]
    );
    let linked =
        serde_json::from_value(json!([{"task":"blocked","status":"blocked","requirement_id":42}]))?;
    assert_eq!(deep_roots(&db, &linked, (2, 17), &pending)?, vec![(2, 50)]);
    db.execute_batch("DROP TABLE evidence")?;
    assert!(deep_roots(&db, &Default::default(), (2, 17), &pending).is_err());
    Ok(())
}

#[test]
fn backfill_and_track_open_roots() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"roots");
    let db = store(&path, &id, true)?;
    db.execute_batch("DROP TRIGGER root_status; DROP TRIGGER root_planned; DROP TRIGGER root_changed; DROP TABLE open_roots;
    INSERT INTO requirements VALUES(1,1,'a'),(2,1,'b'),(3,1,'c');
    INSERT INTO plans VALUES(1,0,0,'a'),(2,1,0,'b'),(3,3,0,'c');
    INSERT INTO evidence(entry,status,note) VALUES(1,'blocked','wait');")?;
    drop(db);
    let db = store(&path, &id, true)?;
    let probe = || deep_roots(&db, &Default::default(), (3, 0), &[(0, 0), (1, 0)].into());
    assert_eq!(probe()?, vec![(1, 2), (3, 3)]);
    db.execute_batch("UPDATE plans SET priority=0 WHERE entry=3")?;
    assert_eq!(probe()?, vec![(0, 3), (1, 2)]);
    db.execute_batch("UPDATE plans SET dependency=1 WHERE entry=3")?;
    assert_eq!(probe()?, vec![(1, 2)]);
    db.execute_batch("BEGIN; INSERT INTO evidence(entry,status,note) VALUES(2,'done','test');")?;
    assert_eq!(probe()?, vec![]);
    db.execute_batch("ROLLBACK")?;
    assert_eq!(probe()?, vec![(1, 2)]);
    Ok(())
}

#[test]
fn unlocked_hints_respect_versions_priority_and_recent_window() -> Result<()> {
    assert_eq!(
        unlocked_hints(
            &Connection::open_in_memory()?,
            &Default::default(),
            1,
            (0, 0),
            &Default::default()
        )?,
        vec![]
    );
    let tmp = tempfile::tempdir()?;
    let db = store(&tmp.path().join("goal"), &digest(b"edges"), true)?;
    db.execute_batch(
        "INSERT INTO requirements VALUES(1,1,'a'),(2,1,'b'),(3,1,'c'),(4,2,'d');
    INSERT INTO plans VALUES(3,2,1,'a'),(4,0,2,'b');
    INSERT INTO extra_dependencies VALUES(3,2);
    INSERT INTO evidence(entry,status,note) VALUES(1,'done','a'),(2,'done','b');",
    )?;
    let probe =
        |v, cursor| unlocked_hints(&db, &Default::default(), v, (2, cursor), &[(0, 0)].into());
    assert_eq!(probe(1, 0)?, vec![(2, 3)]);
    assert_eq!(probe(1, 3)?, vec![]);
    assert_eq!(probe(2, 0)?, vec![(0, 4), (2, 3)]);
    for _ in 0..8 {
        db.execute_batch("INSERT INTO evidence(entry,status,note) VALUES(4,'blocked','wait')")?;
    }
    assert_eq!(probe(2, 0)?, vec![]);
    db.execute_batch("DROP INDEX reverse_extra")?;
    assert!(probe(2, 0).is_err());
    Ok(())
}

#[test]
fn replan_cursors_resume_old_unlocks_without_granting_a_turn() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"cursors");
    let mut goal: Goal = serde_json::from_value(
        json!({"objective":"scan","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, &"line\n".repeat(128))?;
    let db = store(&path, &id, true)?;
    db.execute_batch("INSERT INTO plans SELECT id,0,CASE WHEN id=67 THEN 2 ELSE 1 END,'test' FROM requirements WHERE id>2;
      INSERT INTO evidence(entry,status,note) VALUES(2,'done','test');
      INSERT INTO evidence(entry,status,note) SELECT id,'blocked','test' FROM requirements WHERE id BETWEEN 3 AND 12;")?;
    assert!(!can_replan(&path, &mut goal)?);
    let bytes = serde_json::to_vec(&goal)?;
    let mut resumed: Goal = serde_json::from_slice(&bytes)?;
    assert!(can_replan(&path, &mut resumed)?);
    assert_eq!(resumed.turn(), 1);
    assert_eq!(resumed.checklist.high(), 0);
    assert_eq!(serde_json::to_vec(&resumed)?, bytes);
    db.execute_batch("INSERT INTO evidence(entry,status,note) VALUES(2,'todo','reopen')")?;
    assert!(!can_replan(&path, &mut resumed)?);
    assert_ne!(serde_json::to_vec(&resumed)?, bytes);
    assert_eq!(resumed.continuous.replan_after, Some([74, 0, 0, 0]));
    assert!(!can_replan(&path, &mut resumed)?);
    assert_eq!(resumed.continuous.replan_after, Some([106, 0, 0, 0]));
    assert!(!can_replan(&path, &mut resumed)?);
    assert_eq!(resumed.continuous.replan_after, None);
    db.execute_batch("UPDATE plans SET priority=(entry-3)%4")?;
    assert!(!can_replan(&path, &mut resumed)?);
    assert_eq!(resumed.continuous.replan_after, Some([63, 64, 65, 66]));
    let saved = serde_json::to_vec(&resumed)?;
    db.execute_batch("ALTER TABLE requirements RENAME TO inaccessible")?;
    assert!(can_replan(&path, &mut resumed).is_err());
    assert_eq!(serde_json::to_vec(&resumed)?, saved);
    db.execute_batch("ALTER TABLE inaccessible RENAME TO requirements")?;
    assert!(!can_replan(&path, &mut resumed)?);
    assert_eq!(resumed.continuous.replan_after, Some([95, 96, 97, 98]));
    write_version(&path, &id, "next version")?;
    assert!(activate(&path, &mut resumed)?);
    assert_eq!(resumed.continuous.replan_after, None);
    Ok(())
}

#[test]
fn recent_unlock_skips_scanned_successors_on_both_indexes() -> Result<()> {
    for extra in [true, false] {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("goal");
        let id = digest(b"wide fanout");
        let mut goal: Goal = serde_json::from_value(
            json!({"objective":"scan","done":false,"documents":id,"document_version":1}),
        )?;
        write_version(&path, &id, &"line\n".repeat(128))?;
        let db = store(&path, &id, true)?;
        // The first eight successors still wait on #3. Only #67 is ready,
        // beyond even the eighth ordinary page. All other plans wait on #3.
        db.execute_batch(
            "INSERT INTO plans SELECT id,0,3,'test' FROM requirements WHERE id>3;
            INSERT INTO evidence(entry,status,note) VALUES(1,'done','test'),(2,'done','test');",
        )?;
        if extra {
            db.execute_batch("UPDATE plans SET dependency=1 WHERE entry=67;
                INSERT INTO extra_dependencies SELECT entry,2 FROM plans WHERE entry<=11 OR entry=67;")?;
        } else {
            db.execute_batch(
                "UPDATE plans SET dependency=2 WHERE entry<=11 OR entry=67;
                INSERT INTO extra_dependencies SELECT entry,3 FROM plans WHERE entry<=11;",
            )?;
        }
        // Keep only #2 in the recent window, not the other completed parent.
        db.execute_batch("INSERT INTO evidence(entry,status,note) SELECT entry,'blocked','wait' FROM plans WHERE entry BETWEEN 12 AND 18")?;
        let saved = serde_json::to_vec(&goal)?;
        assert!(can_replan(&path, &mut goal)?, "extra={extra}");
        assert_eq!(serde_json::to_vec(&goal)?, saved);
        assert_eq!(
            unlocked_hints(&db, &Default::default(), 1, (0, 70), &[(1, 12)].into())?,
            vec![]
        );
        assert_eq!(
            unlocked_hints(&db, &Default::default(), 1, (1, 70), &[(0, 12)].into())?,
            vec![(0, 67)]
        );
        assert_eq!(
            unlocked_hints(&db, &Default::default(), 1, (0, 12), &[(1, 70)].into())?,
            vec![(0, 67)]
        );
        db.execute_batch("INSERT INTO evidence(entry,status,note) VALUES(2,'todo','reopened')")?;
        assert!(!can_replan(&path, &mut goal)?);
        assert_eq!(goal.continuous.replan_after, Some([43, 0, 0, 0]));
        assert_eq!(goal.checklist.high(), 0);
        assert_eq!(goal.turn(), 1);
    }
    Ok(())
}

#[test]
fn stalled_links_do_not_consume_the_last_replan_probe() -> Result<()> {
    for dep in [2, 0] {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("goal");
        let id = digest(b"stalled links");
        let mut goal: Goal = serde_json::from_value(json!({
            "objective":"scan","done":false,"documents":id,"document_version":1,
            "checklist":[{"task":"waiting","status":"blocked","note":"approval","requirement_id":67}]
        }))?;
        write_version(&path, &id, &"line\n".repeat(128))?;
        let db = store(&path, &id, true)?;
        db.execute("INSERT INTO plans SELECT id,0,CASE WHEN id IN (67,97) THEN ? ELSE 1 END,'test' FROM requirements WHERE id>2",[dep])?;
        db.execute(
            "INSERT INTO evidence(entry,status,note) VALUES(2,'done','test')",
            [],
        )?;
        assert!(ready_tasks(&path, &goal, &goal.checklist)?.is_empty());
        let saved = serde_json::to_vec(&goal)?;
        assert!(can_replan(&path, &mut goal)?, "dep={dep}");
        assert_eq!(serde_json::to_vec(&goal)?, saved);
        db.execute(
            "INSERT INTO evidence(entry,status,note) VALUES(97,'blocked','review')",
            [],
        )?;
        assert!(!can_replan(&path, &mut goal)?);
        assert_eq!(goal.checklist.high(), 1);
        // A later failure on a completed link must remain eligible for a new repair pair.
        goal.continuous.replan_after = None;
        goal.checklist = serde_json::from_value(json!([
            {"task":"initial work","status":"done","note":"checked","requirement_id":67},
            {"task":"waiting","status":"blocked","note":"approval","requirement_id":97}
        ]))?;
        record(
            &path,
            &goal,
            r#"report 67 todo {"location":"local","test":"sample","result":"fail","note":"failed"}"#,
        )?;
        let saved = serde_json::to_vec(&goal)?;
        assert!(can_replan(&path, &mut goal)?);
        assert_eq!(serde_json::to_vec(&goal)?, saved);
        db.execute_batch("DROP INDEX open_priority")?;
        assert!(can_replan(&path, &mut goal).is_err());
        assert_eq!(serde_json::to_vec(&goal)?, saved);
        assert_eq!(goal.turn(), 1);
    }
    Ok(())
}

#[test]
fn frozen_links_leave_the_last_probe_for_other_work_or_new_failures() -> Result<()> {
    for dep in [2, 0] {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("goal");
        let id = digest(b"archived");
        let page = json!({"previous":null,"items":[{"id":1,"task":"repair","requirement_id":67,"failure_seq":2,"status":"done","note":"checked"}]});
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&page)?));
        super::archive::stage(&path, &hash, &page)?;
        let mut goal: Goal = serde_json::from_value(
            json!({"objective":"scan","done":false,"documents":id,"document_version":1,
            "checklist":{"archive":{"head":hash,"high":2},"active":[{"id":2,"task":"waiting","status":"blocked","note":"approval"}]}}),
        )?;
        write_version(&path, &id, &"line\n".repeat(128))?;
        let db = store(&path, &id, true)?;
        db.execute("INSERT INTO plans SELECT id,0,CASE WHEN id IN (67,97) THEN ? ELSE 1 END,'test' FROM requirements WHERE id>2",[dep])?;
        record(&path, &goal, "2 done checked")?;
        let fail = r#"report 67 todo {"location":"local","test":"sample","result":"fail","note":"failed"}"#;
        record(&path, &goal, fail)?;
        let saved = serde_json::to_vec(&goal)?;
        assert!(can_replan(&path, &mut goal)?, "dep={dep}");
        assert_eq!(serde_json::to_vec(&goal)?, saved);
        record(&path, &goal, "97 blocked wait")?;
        assert!(!can_replan(&path, &mut goal)?);
        goal.continuous.replan_after = None;
        record(
            &path,
            &goal,
            r#"report 67 todo {"location":"local","test":"sample","result":"pass","note":"fixed"}"#,
        )?;
        assert!(!can_replan(&path, &mut goal)?);
        goal.continuous.replan_after = None;
        record(&path, &goal, fail)?;
        assert!(can_replan(&path, &mut goal)?);
        assert_eq!(serde_json::to_vec(&goal)?, saved);
        db.execute_batch("DROP INDEX reverse_extra")?;
        assert!(can_replan(&path, &mut goal).is_err());
        assert_eq!(serde_json::to_vec(&goal)?, saved);
        db.execute_batch("CREATE INDEX reverse_extra ON extra_dependencies(dep,entry)")?;
        assert!(can_replan(&path, &mut goal)?);
        fs::write(
            path.with_extension(format!("milestones-{hash}.page")),
            b"{}",
        )?;
        assert!(can_replan(&path, &mut goal).is_err());
        assert_eq!(serde_json::to_vec(&goal)?, saved);
    }
    Ok(())
}

#[test]
fn changes_require_tracking_and_published_version() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, "one")?;
    let db = store(&path, &id, true)?;
    db.execute_batch("DROP TABLE requirement_changes")?;
    assert!(change_page(&path, &goal, 0).is_err());
    db.execute_batch(
        "DROP TRIGGER change_plan; DROP TRIGGER change_priority;
        DROP TRIGGER change_dependency; DROP TRIGGER change_extra; DROP TRIGGER change_evidence;
        INSERT INTO plans VALUES(1,2,0,'legacy')",
    )?;
    assert!(change_page(&path, &goal, 0).is_err());
    // Read-only access never installs triggers or backdates legacy records.
    assert!(change_page(&path, &goal, 0).is_err());
    record(&path, &goal, "1 in_progress new")?;
    let page = change_page(&path, &goal, 0)?;
    assert_eq!(page["scope"], "since_tracking_enabled");
    assert_eq!(page["cursor"], 1);
    assert_eq!(page["events"][0]["kind"], "evidence");
    assert_eq!(
        review(&path, &goal, 0)?["entries"][0]["plan"]["priority"],
        2
    );
    db.execute_batch("BEGIN; UPDATE plans SET priority=0 WHERE entry=1;")?;
    assert_eq!(change_page(&path, &goal, 1)?["events"], json!([]));
    db.execute_batch("COMMIT;")?;
    assert_eq!(change_page(&path, &goal, 1)?["events"][0]["priority"], 0);
    write_version(&path, &id, "two")?;
    assert!(change_page(&path, &goal, 2).is_err());
    Ok(())
}

#[test]
fn compact_review_stops_at_one_lookahead() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let id = digest(b"fixture");
    let goal: Goal = serde_json::from_value(
        json!({"objective":"test","done":false,"documents":id,"document_version":1}),
    )?;
    write_version(&path, &id, &"line\n".repeat(88))?;
    // A missing baseline must not silently return an unfiltered page.
    let mut stale: Goal = serde_json::from_value(serde_json::to_value(&goal)?)?;
    stale.document_version = 2;
    assert!(append_cursor(&path, &stale, 2, 0).is_err());
    let first = compact_review(&path, &goal, 0, usize::MAX)?;
    assert_eq!(first["next"], 64);
    assert_eq!(first["entries"].as_array().unwrap().len(), 64);
    let escaped = "\"".repeat(2048);
    plan(&path, &goal, &format!("1 0 0 {escaped}"))?;
    record(&path, &goal, &format!("1 in_progress {escaped}"))?;
    let big = compact_review(&path, &goal, 0, usize::MAX)?;
    assert!(big.to_string().len() > 8192);
    assert_eq!(big["next"], 1);
    assert_eq!(big["entries"][0]["evidence"], escaped);
    assert_eq!(
        compact_review(&path, &goal, 1, usize::MAX)?["entries"][0]["id"],
        2
    );
    for i in 1..=88 {
        record(
            &path,
            &goal,
            &format!("{i} in_progress {}", "核对".repeat(90)),
        )?;
    }
    REVIEW_ROWS.with(|n| n.set(0));
    let mut after = 0;
    let mut pages = 0;
    loop {
        let page = compact_review(&path, &goal, after, usize::MAX)?;
        pages += 1;
        assert!(page.to_string().len() <= 8192);
        for row in page["entries"].as_array().unwrap() {
            after += 1;
            assert_eq!(row["id"], after);
            assert_eq!(row["evidence"], "核对".repeat(90));
        }
        if page["next"].is_null() {
            break;
        }
        assert_eq!(page["next"], after);
    }
    let reads = REVIEW_ROWS.with(|n| n.get());
    eprintln!("pages={pages} reads={reads}");
    assert_eq!(after, 88);
    assert_eq!(reads, 88 + pages - 1);
    write_version(&path, &id, "missing rows")?;
    store(&path, &id, true)?.execute("DELETE FROM requirements WHERE version=2", [])?;
    assert!(append_cursor(&path, &stale, 2, 0).is_err());
    Ok(())
}

#[cfg(test)]
fn planning_fixture(text: &str) -> Result<(tempfile::TempDir, std::path::PathBuf, Goal)> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("goal");
    let mut goal: Goal = serde_json::from_value(json!({"objective":"test","done":false}))?;
    initialize(&path, &mut goal, text)?;
    Ok((tmp, path, goal))
}

#[cfg(test)]
mod storage_tests;

#[test]
fn plan_batches_bind_confirmation_to_mode_and_document_head() -> Result<()> {
    for (command, edges) in [
        ("chain 3 5 1 1,2", json!([[1, 2], [3], [4]])),
        ("parallel 3 5 1 1,2", json!([[1, 2], [1, 2], [1, 2]])),
        ("join 3 5 1 1,2", json!([[1, 2], [1, 2], [3, 4]])),
        ("graph 3 5 1", json!([[], [2], [1, 4]])),
    ] {
        let (_tmp, path, goal) =
            planning_fixture("one\ntwo\nNo dependencies: three\nAfter 2: four\n依赖 1,4：five")?;
        let preview = || -> Result<String> {
            let page: Value = serde_json::from_str(&plan(&path, &goal, command)?)?;
            Ok(format!("{command} {}", page["confirm"].as_str().unwrap()))
        };
        let old = preview()?;
        append(&path, &goal, "six")?;
        assert!(plan(&path, &goal, &old).is_err());
        let confirm = preview()?;
        let other = if command.starts_with("chain") {
            "parallel"
        } else {
            "chain"
        };
        let token = confirm.split_whitespace().next_back().unwrap();
        assert!(plan(&path, &goal, &format!("{other} 3 5 1 1,2 {token}")).is_err());
        assert!(plan(&path, &goal, "chain 5 6 0 0").is_err());
        plan(&path, &goal, &confirm)?;
        assert!(plan(&path, &goal, &confirm).is_err());
        let page = review(&path, &goal, 2)?;
        for i in 0..3 {
            assert_eq!(
                page["entries"][i]["plan"]["depends_on"], edges[i],
                "{command}"
            );
        }
    }
    Ok(())
}

#[test]
fn automatic_plan_skips_ambiguous_sentences_and_refuses_stale_preview() -> Result<()> {
    let (_tmp, path, goal) = planning_fixture(
        "无前置：root\nAfter requirement 1 passes, export, then check\n需求1和2完成后，复核\n\
         需求1、3验收通过后，交付\nAfter requirements 2 and 4 pass, release\n\
         After requirements 1 or 2 pass, ambiguous\nAfter requirement 0 passes, invalid\n需求1和1完成后，重复\nlast",
    )?;
    let preview =
        || -> Result<Value> { Ok(serde_json::from_str(&plan(&path, &goal, "auto 0 1")?)?) };
    let page = preview()?;
    assert_eq!(page["next"], 8);
    assert_eq!(page["plans"][1]["acceptance"], "export, then check");
    assert_eq!(page["plans"][2]["extra_dependencies"], json!([2]));
    assert_eq!(page["plans"][3]["extra_dependencies"], json!([3]));
    assert_eq!(page["plans"][4]["extra_dependencies"], json!([4]));
    for id in ["6", "7", "8"] {
        assert_eq!(page["skipped"][id], "needs_explicit_dependencies");
    }
    let confirm = |p: &Value| format!("auto 0 1 {}", p["confirm"].as_str().unwrap());
    record(&path, &goal, "1 in_progress started")?;
    assert!(plan(&path, &goal, &confirm(&page)).is_err());
    let next = preview()?;
    assert_eq!(next["skipped"]["1"], "started");
    let grant = confirm(&next);
    let applied: Value = serde_json::from_str(&plan(&path, &goal, &grant)?)?;
    assert_eq!(applied["planned"], 4);
    assert!(plan(&path, &goal, &grant).is_err());
    assert!(preview()?["confirm"].is_null());
    Ok(())
}

#[test]
fn plan_edits_rollback_duplicate_edges_and_log_only_committed_changes() -> Result<()> {
    let (_tmp, path, goal) = planning_fixture("a\nb\nc\nd\ne")?;
    let query = |args| -> Result<Value> { Ok(serde_json::from_str(&plan(&path, &goal, args)?)?) };
    assert_eq!(query("dependencies 0")?["changes"], json!([]));
    plan(&path, &goal, "1 0 0 root")?;
    plan(&path, &goal, "5 1 0 sink")?;
    plan(&path, &goal, "require 5 1,2")?;
    for args in [
        "require 5 3,2",
        "require 5 1",
        "require 5 0",
        "require 5 5",
        "require 5 3,3",
        "changes -1",
        "priority 5 1",
        "priority 5 1 4",
        "priority 5 1 1",
        "priority 5 0 2",
        "chain 1 9 0 0",
        "join 2 3 0 0",
        "graph 1 2",
        "parallel 2 3 4 0",
    ] {
        assert!(plan(&path, &goal, args).is_err(), "{args}");
    }
    assert_eq!(query("downstream 3 0")?["entries"], json!([]));
    plan(&path, &goal, "require 5 3")?;
    assert_eq!(query("upstream 5 1")?["entries"][1]["id"], 3);
    assert_eq!(query("dependencies 1")?["changes"][0]["added"], json!([3]));
    for i in 0..9 {
        plan(&path, &goal, &format!("priority 1 {} {}", i % 2, 1 - i % 2))?;
    }
    record(&path, &goal, "1 done verified")?;
    record(&path, &goal, "5 blocked pending")?;
    assert!(plan(&path, &goal, "priority 1 1 0").is_err());
    assert!(plan(&path, &goal, "require 5 4").is_err());
    assert_eq!(query("changes 0")?["next"], 8);
    let tail = query("changes 8")?;
    assert_eq!(tail["changes"].as_array().unwrap().len(), 1);
    assert_eq!(tail["changes"][0]["to"], 1);
    assert!(tail["next"].is_null());
    assert_eq!(
        query("dependencies 0")?["changes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    Ok(())
}

#[test]
fn split_rechecks_evidence_before_adding_tasks_once_without_a_turn() -> Result<()> {
    let (_tmp, path, mut goal) = planning_fixture("a\nb\nc\nd\ne")?;
    for args in [
        "1 0 0 build",
        "2 1 1 check",
        "3 1 0 repair",
        "4 1 0 skipped",
    ] {
        plan(&path, &goal, args)?;
    }
    record(&path, &goal, "4 blocked idle")?;
    let first = split_plan(&path, &mut goal, 0, None, None)?;
    assert_eq!(
        first["skipped"],
        json!({"2":[1],"4":"blocked","5":"unplanned"})
    );
    record(
        &path,
        &goal,
        r#"report 3 in_progress {"location":"lib:1","test":"unit","result":"fail","note":"private evidence"}"#,
    )?;
    let before = serde_json::to_value(&goal)?;
    assert!(split_plan(&path, &mut goal, 0, None, first["confirm"].as_str()).is_err());
    let page = split_plan(&path, &mut goal, 0, None, None)?;
    assert_eq!(serde_json::to_value(&goal)?, before);
    assert!(!page.to_string().contains("private evidence"));
    assert_eq!(page["requirements"], json!([1, 3]));
    assert_eq!(page["tasks"][2]["failure_seq"], 2);
    assert_eq!(page["tasks"][3]["depends_on"], json!([3]));
    let token = page["confirm"].as_str();
    assert_eq!(split_plan(&path, &mut goal, 0, None, token)?["added"], 4);
    assert!(split_plan(&path, &mut goal, 0, None, token).is_err());
    assert!(plan(&path, &goal, "require 3 1").is_err());
    assert_eq!(goal.checklist.high(), 4);
    assert_eq!(goal.turn(), 1);
    Ok(())
}
