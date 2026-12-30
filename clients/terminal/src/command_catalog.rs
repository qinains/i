//! Shared command metadata. The editor owns selection, not catalog policy.
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Clone, Default)]
pub(crate) struct Usage {
    pub by_name: bool,
    file: Option<std::path::PathBuf>,
    counts: BTreeMap<String, u64>,
}

impl Usage {
    pub fn load(dir: &std::path::Path) -> Self {
        let file = dir.join("command-counts.json");
        let counts = Self::read(&file).unwrap_or_default();
        Self {
            by_name: false,
            file: Some(file),
            counts,
        }
    }

    fn read(path: &std::path::Path) -> anyhow::Result<BTreeMap<String, u64>> {
        anyhow::ensure!(!path.is_symlink(), "invalid command stats");
        if !path.try_exists()? {
            return Ok(BTreeMap::new());
        }
        let mut counts: BTreeMap<String, u64> =
            serde_json::from_slice(&crate::state::read_bounded(path, 16384)?)?;
        counts.retain(|name, _| {
            console(name).is_some() || Self::subcommand(name).as_ref() == Some(name)
        });
        Ok(counts)
    }

    // Never use arbitrary user text as a key, including model names and task text.
    fn subcommand(line: &str) -> Option<String> {
        let mut words = line.split_whitespace();
        let command = console(words.next()?)?;
        let arg = command
            .console_args()
            .iter()
            .filter(|arg| {
                let mut rest = words.clone();
                arg.split_whitespace().all(|word| rest.next() == Some(word))
            })
            .max_by_key(|arg| arg.len())?;
        Some(format!("{} {arg}", command.name))
    }

    pub fn record(&mut self, line: &str) {
        self.record_line(line, true);
    }

    pub fn record_pick(&mut self, line: &str) {
        self.record_line(line, false);
    }

    fn record_line(&mut self, line: &str, parent: bool) {
        let Some(command) = line.split_whitespace().next().and_then(console) else {
            return;
        };
        if line.contains(['\n', '\r'])
            || matches!(
                command.name.as_str(),
                "/answer" | "/reply" | "/skip" | "/approve" | "/deny"
            )
        {
            return;
        }
        let sub = Self::subcommand(line);
        if !parent && sub.is_none() {
            return;
        }
        let bump = |map: &mut BTreeMap<String, u64>| {
            for name in parent
                .then_some(&command.name)
                .into_iter()
                .chain(sub.iter())
            {
                let count = map.entry(name.clone()).or_default();
                *count = count.saturating_add(1);
            }
        };
        bump(&mut self.counts);
        if let Some(path) = &self.file {
            // Merge simultaneous terminals, but never block submission on a cache error.
            let _ = (|| -> anyhow::Result<()> {
                std::fs::create_dir_all(path.parent().unwrap())?;
                let _lock = crate::state::Lock::acquire(&path.with_extension("lock"))?;
                let mut counts = Self::read(path)?;
                bump(&mut counts);
                crate::state::atomic(path, &serde_json::json!(counts))?;
                self.counts = counts;
                Ok(())
            })();
        }
    }

    fn rank(&self, entries: &mut [&Command]) {
        if self.by_name {
            entries.sort_by_key(|cmd| cmd.name.as_str());
            return;
        }
        use std::cmp::Reverse;
        const DEFAULTS: [&str; 5] = ["/help", "/model", "/resume", "/config", "/context"];
        entries.sort_by_key(|cmd| {
            let count = self.counts.get(&cmd.name).copied().unwrap_or_default();
            let fallback = if count == 0 {
                DEFAULTS.iter().position(|&s| s == cmd.name).unwrap_or(5)
            } else {
                0
            };
            (Reverse(count), fallback, cmd.name.as_str())
        });
    }

    fn rank_args(&self, rows: &mut [(String, String)], exact: &str) {
        if self.by_name {
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            return;
        }
        rows.sort_by_key(|(name, _)| {
            (
                name != exact,
                std::cmp::Reverse(self.counts.get(name).copied().unwrap_or_default()),
            )
        });
    }

    pub fn rank_goal(&self, options: &mut [(String, String)]) {
        // Keep confirmation and draft actions anchored; never promote clear.
        let movable = |value: &str| value.starts_with("/goal ") && value != "/goal clear";
        let mut rows: Vec<_> = options
            .iter()
            .filter(|row| movable(&row.1))
            .cloned()
            .collect();
        if self.by_name {
            rows.sort_by(|a, b| a.1.cmp(&b.1));
        } else {
            rows.sort_by_key(|row| {
                std::cmp::Reverse(self.counts.get(&row.1).copied().unwrap_or_default())
            });
        }
        for (slot, row) in options.iter_mut().filter(|row| movable(&row.1)).zip(rows) {
            *slot = row;
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Command {
    pub name: String,
    pub description: String,
    pub icon: String,
    platforms: Vec<String>,
    arguments: Vec<String>,
    console_arguments: Option<Vec<String>>,
    #[serde(default)]
    argument_hints: BTreeMap<String, String>,
}

static COMMANDS: LazyLock<Vec<Command>> = LazyLock::new(|| {
    let mut entries: Vec<Command> =
        serde_json::from_str(include_str!("../../web/app/commands.json"))
            .expect("valid shared slash command catalog");
    if let Some(goal) = entries.iter_mut().find(|entry| entry.name == "/goal") {
        goal.description = goal_hint("", crate::labels::UI.timing.goal.starts_with('目')).into();
    }
    entries
});

pub(crate) fn goal_hint(action: &str, zh: bool) -> &'static str {
    let (cn, en) = match action {
        "" => ("打开目标菜单", "Open goal menu"),
        "resume" => ("继续执行目标", "Resume goal"),
        "status" => ("查看状态与任务", "View status and tasks"),
        "current" => ("将当前任务转为目标", "Turn current task into a goal"),
        "edit" => ("修改目标", "Edit goal"),
        "verify" => ("按验收计划创建目标", "Start with a verification plan"),
        "budget" => ("按预算创建目标", "Start with a budget"),
        "pause" => ("暂停目标", "Pause goal"),
        "clear" => ("清除目标", "Clear goal"),
        "append" => ("追加要求，保留进度", "Add requirements, keep progress"),
        "append-doc" => ("追加长文档", "Append a document"),
        "requirements" => ("查看需求清单", "View requirement list"),
        "tasks" => ("查看任务清单", "List tasks"),
        "progress" => ("查看执行进度", "View progress"),
        "review" => ("查看需求与依赖", "Review requirements and dependencies"),
        "history" => ("查看追加历史", "View amendment history"),
        "archive" => ("查看归档任务", "View archived tasks"),
        "archive backup" => ("备份归档页", "Back up archive pages"),
        "archive restore" => ("恢复缺失的归档页", "Restore missing archive pages"),
        "plan" => ("规划需求与依赖", "Plan requirements and dependencies"),
        "evidence" => ("管理验收证据", "Manage evidence"),
        "evidence host" => ("关联本机验收证据", "Link host evidence"),
        _ => return "",
    };
    if zh { cn } else { en }
}

pub(crate) fn goal_row(command: &str, hint: &str) -> String {
    format!("{command:<13}  {hint}")
}

impl Command {
    pub fn console_args(&self) -> &[String] {
        self.console_arguments.as_deref().unwrap_or(&self.arguments)
    }

    fn supports(&self, platform: &str) -> bool {
        self.platforms.iter().any(|value| value == platform)
    }

    fn argument_row(&self, value: &str) -> (String, String) {
        if self.name == "/goal" {
            let hint = goal_hint(value, crate::labels::UI.timing.goal.starts_with('目'));
            return (format!("/goal {value}"), hint.into());
        }
        let hint = self.argument_hints.get(value).unwrap_or(&self.description);
        (format!("{} {value}", self.name), hint.clone())
    }
}

pub(crate) fn console(name: &str) -> Option<&'static Command> {
    COMMANDS
        .iter()
        .find(|entry| entry.name == name && entry.supports("console"))
}

pub(crate) fn visible(approval_pending: bool) -> impl Iterator<Item = &'static Command> {
    COMMANDS.iter().filter(move |entry| {
        entry.supports("console")
            && (approval_pending || !matches!(entry.name.as_str(), "/approve" | "/deny"))
    })
}

pub(crate) fn readline() -> impl Iterator<Item = (&'static str, &'static str)> {
    COMMANDS
        .iter()
        .filter(|entry| entry.supports("readline"))
        .map(|entry| (entry.name.as_str(), entry.description.as_str()))
}

// Completion is not confirmation for commands with side effects, nor a
// substitute for missing text. Opt in only complete panel/list actions.
pub(crate) fn opens_panel(line: &str) -> bool {
    matches!(
        line,
        "/config"
            | "/model"
            | "/resume"
            | "/context"
            | "/history"
            | "/help"
            | "/meter"
            | "/cache"
            | "/usage"
            | "/jobs"
            | "/agent"
            | "/agents"
            | "/events fleet"
            | "/events"
            | "/events tool"
            | "/events network"
            | "/events approval"
            | "/events question"
            | "/events goal"
            | "/raw"
            | "/tools"
            | "/memory"
            | "/outputs"
            | "/skills"
            | "/rewind"
            | "/context show"
            | "/model status"
            | "/model capabilities"
            | "/model history"
            | "/model fleet"
            | "/tools saved"
            | "/rewind list"
            | "/skills --all"
            | "/task show"
            | "/goal status"
            | "/continue status"
            | "/bg list"
            | "/plugins list"
    )
}

pub(crate) fn suggestions(
    text: &str,
    approval_pending: bool,
    usage: &Usage,
) -> Vec<(String, String)> {
    if let Some((name, prefix)) = text.split_once(' ') {
        let Some(entry) = console(name) else {
            return Vec::new();
        };
        let mut rows: Vec<_> = entry
            .console_args()
            .iter()
            .filter(|value| value.starts_with(prefix))
            .map(|value| entry.argument_row(value))
            .collect();
        usage.rank_args(&mut rows, text);
        return rows;
    }
    let mut rows = Vec::new();
    let mut entries: Vec<_> = visible(approval_pending).collect();
    usage.rank(&mut entries);
    if let Some(index) = entries.iter().position(|entry| entry.name == text) {
        entries[..=index].rotate_right(1);
    }
    for entry in entries
        .into_iter()
        .filter(|entry| entry.name.starts_with(text))
    {
        rows.push((entry.name.clone(), entry.description.clone()));
        if entry.name == text {
            let start = rows.len();
            rows.extend(
                entry
                    .console_args()
                    .iter()
                    .map(|arg| entry.argument_row(arg)),
            );
            usage.rank_args(&mut rows[start..], text);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_command_names_and_hints_are_unambiguous() {
        let mut names = std::collections::HashSet::new();
        for entry in COMMANDS.iter() {
            for platform in &entry.platforms {
                assert!(
                    names.insert((platform, &entry.name)),
                    "duplicate {platform} {}",
                    entry.name
                );
            }
            assert!(entry.name.starts_with('/') && !entry.name.contains(char::is_whitespace));
            assert!(!entry.description.trim().is_empty());
            assert!(!entry.platforms.is_empty());
            assert!(
                entry
                    .platforms
                    .iter()
                    .all(|p| matches!(p.as_str(), "web" | "readline" | "console"))
            );
            if entry.console_arguments.is_some() {
                assert!(entry.supports("console"));
            }
            for hint in entry.argument_hints.keys() {
                assert!(
                    entry.console_args().contains(hint),
                    "stale hint {} {hint}",
                    entry.name
                );
            }
        }
    }

    #[test]
    fn completion_matches_help_and_respects_platform_and_approval() {
        assert_eq!(console("/agent").unwrap().platforms, ["console"]);
        let suggestions =
            |text: &str, pending| super::suggestions(text, pending, &Usage::default());
        for pending in [false, true] {
            let rows = suggestions("/", pending);
            let mut help: Vec<_> = visible(pending)
                .map(|e| (e.name.clone(), e.description.clone()))
                .collect();
            help.sort();
            let mut sorted = rows.clone();
            sorted.sort();
            assert_eq!(sorted, help);
            assert!(rows[5..].is_sorted());
            for name in ["/approve", "/deny"] {
                assert_eq!(rows.iter().any(|row| row.0 == name), pending);
            }
            assert!(suggestions("/mode ", pending).is_empty());
            assert!(super::opens_panel("/model fleet"));
            assert!(
                suggestions("/model fl", pending)
                    .iter()
                    .any(|r| r.0 == "/model fleet")
            );
            assert!(console("/mode").is_none());
            assert_eq!(
                suggestions("/share vi", pending),
                [("/share view".into(), "Create a read-only link".into())]
            );
        }
    }

    #[test]
    fn counts_merge_across_terminals_and_store_no_arguments() {
        let root = tempfile::tempdir().unwrap();
        let mut first = Usage::load(root.path());
        let mut second = first.clone();
        first.record("/history private text");
        second.record("/history other");
        second.record("/continue yes 3");
        assert_eq!(second.counts["/history"], 2);
        let stored = Usage::load(root.path());
        assert_eq!(suggestions("/", false, &stored)[0].0, "/history");
        assert_eq!(suggestions("/context", false, &stored)[0].0, "/context");
        assert_eq!(stored.counts.len(), 2);
        assert!(
            !std::fs::read_to_string(stored.file.unwrap())
                .unwrap()
                .contains("private")
        );
    }

    #[test]
    fn rank_all_static_arguments_without_storing_values() {
        let root = tempfile::tempdir().unwrap();
        let mut usage = Usage::load(root.path());
        for entry in visible(false) {
            if let Some(last) = entry.console_args().last() {
                let line = format!("{} {last}", entry.name);
                usage.record(&format!("{line} private-data"));
                assert_eq!(suggestions(&entry.name, false, &usage)[1].0, line);
                assert_eq!(
                    suggestions(&format!("{} ", entry.name), false, &usage)[0].0,
                    line
                );
            }
        }
        usage.record("/model test tools private-data");
        usage.record("/model test tools private-data");
        usage.record("/goal resume");
        usage.record_pick("/goal resume");
        let saved = Usage::load(root.path());
        assert_eq!(saved.counts["/goal"], 2);
        assert_eq!(
            suggestions("/model test", false, &saved)[0].0,
            "/model test"
        );
        assert_eq!(suggestions("/goal ", false, &saved)[0].0, "/goal resume");
        let mut options = ["/goal status", "cancel", "/goal resume", "/goal clear"]
            .map(|s| (String::new(), s.to_owned()));
        saved.rank_goal(&mut options);
        assert_eq!(
            options.map(|row| row.1),
            ["/goal resume", "cancel", "/goal status", "/goal clear"]
        );
        assert!(
            !std::fs::read_to_string(saved.file.unwrap())
                .unwrap()
                .contains("private-data")
        );
    }
}

#[test]
fn goal_completion_explains_each_action_once() {
    let rows = suggestions("/goal", false, &Usage::default());
    let mut hints = std::collections::HashSet::new();
    for (name, hint) in &rows {
        assert!(!hint.contains("TEXT, current"), "{name}: {hint}");
        assert!(hints.insert(hint), "duplicate: {hint}");
    }
    for zh in [true, false] {
        let mut unique = std::collections::HashSet::new();
        for (command, _) in &rows {
            let action = command.strip_prefix("/goal").unwrap().trim();
            let hint = goal_hint(action, zh);
            assert!(!hint.is_empty() && unique.insert(hint));
        }
    }
    assert_eq!(goal_hint("unknown", true), "");
    assert_eq!(
        goal_row("/goal resume", goal_hint("resume", true)),
        "/goal resume   继续执行目标"
    );
    assert_eq!(goal_hint("status", false), "View status and tasks");
    assert_eq!(
        suggestions("/goal res", false, &Usage::default()),
        vec![rows.iter().find(|r| r.0 == "/goal resume").unwrap().clone()]
    );
}

#[test]
fn name_order_ignores_counts_but_keeps_them_and_protected_slots() {
    let mut usage = Usage::default();
    usage.record("/goal status");
    usage.by_name = true;
    for pending in [false, true] {
        assert!(suggestions("/", pending, &usage).is_sorted());
        for entry in visible(pending) {
            let rows = suggestions(&entry.name, pending, &usage);
            assert_eq!(rows[0].0, entry.name);
            let args = suggestions(&format!("{} ", entry.name), pending, &usage);
            assert!(args.is_sorted());
            assert_eq!(args, rows[1..=args.len()]);
        }
    }
    let mut options = [
        "/goal status",
        "discard-draft",
        "/goal resume",
        "confirm-clear",
    ]
    .map(|s| (String::new(), s.to_owned()));
    usage.rank_goal(&mut options);
    assert_eq!(
        options.each_ref().map(|r| r.1.as_str()),
        [
            "/goal resume",
            "discard-draft",
            "/goal status",
            "confirm-clear"
        ]
    );
    usage.record("/goal status");
    usage.by_name = false;
    usage.rank_goal(&mut options);
    assert_eq!(options[0].1, "/goal status");
    assert_eq!(usage.counts["/goal status"], 2);
    assert_eq!(suggestions("/goal ", false, &usage)[0].0, "/goal status");
}
