//! Shared command metadata. The editor owns selection, not catalog policy.
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Clone, Default)]
pub(crate) struct Usage {
    file: Option<std::path::PathBuf>,
    counts: BTreeMap<String, u64>,
}

impl Usage {
    pub fn load(dir: &std::path::Path) -> Self {
        let file = dir.join("command-counts.json");
        let counts = Self::read(&file).unwrap_or_default();
        Self {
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
        counts.retain(|name, _| console(name).is_some());
        Ok(counts)
    }

    pub fn record(&mut self, line: &str) {
        let Some(command) = line.split_whitespace().next().and_then(console) else {
            return;
        };
        if line.contains(['\n', '\r'])
            || matches!(command.name.as_str(), "/answer" | "/approve" | "/deny")
        {
            return;
        }
        let bump = |map: &mut BTreeMap<String, u64>| {
            let count = map.entry(command.name.clone()).or_default();
            *count = count.saturating_add(1);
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
        if entries.len() > 5 {
            entries[5..].sort_by_key(|cmd| cmd.name.as_str());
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
    serde_json::from_str(include_str!("../../web/app/commands.json"))
        .expect("valid shared slash command catalog")
});

impl Command {
    pub fn console_args(&self) -> &[String] {
        self.console_arguments.as_deref().unwrap_or(&self.arguments)
    }

    fn supports(&self, platform: &str) -> bool {
        self.platforms.iter().any(|value| value == platform)
    }

    fn argument_row(&self, value: &str) -> (String, String) {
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
        return entry
            .console_args()
            .iter()
            .filter(|value| value.starts_with(prefix))
            .map(|value| entry.argument_row(value))
            .collect();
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
            rows.extend(
                entry
                    .console_args()
                    .iter()
                    .map(|arg| entry.argument_row(arg)),
            );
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
}
