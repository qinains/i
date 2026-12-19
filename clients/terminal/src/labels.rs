use std::sync::LazyLock;

#[derive(serde::Deserialize)]
pub(crate) struct Timing {
    pub turn: String,
    pub tool: String,
    pub model: String,
    pub step: String,
    pub day: String,
    pub second: String,
    pub millisecond: String,
}

#[derive(serde::Deserialize)]
pub(crate) struct Labels {
    pub shell_quiet: String,
    pub timing: Timing,
    pub user_input: String,
    pub context_strategy: String,
    pub scope_user: String,
    pub scope_project: String,
    pub apply_to: String,
    #[serde(default)]
    pub config: std::collections::HashMap<String, String>,
    pub scope_session: String,
    pub inherit_context: String,
    pub context_default: String,
    pub context_adaptive: String,
    pub context_model_managed: String,
    pub failed: String,
    pub result: String,
    pub queued_input: String,
    pub paste: String,
    pub chars: String,
    pub expand: String,
    pub collapse: String,
    pub edit: String,
    pub short: String,
    pub older: String,
}

fn resolve<T: serde::de::DeserializeOwned>(lang: &str, data: &str) -> T {
    let lang = lang
        .split('.')
        .next()
        .unwrap_or("")
        .replace('_', "-")
        .to_ascii_lowercase();
    let mut parts = lang.split('-');
    let key = match parts.next().unwrap_or("") {
        "zh" if parts.any(|part| matches!(part, "tw" | "hk" | "mo" | "hant")) => "zh-TW",
        "zh" => "zh-CN",
        base => base,
    };
    let mut labels: std::collections::HashMap<String, T> =
        serde_json::from_str(data).expect("terminal labels");
    labels
        .remove(key)
        .unwrap_or_else(|| labels.remove("en").unwrap())
}

fn language() -> String {
    if let Some(lang) = i_services::paths::preferred_language() {
        return lang;
    }
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}
fn terminal(lang: &str) -> Labels {
    resolve(lang, include_str!("labels.json"))
}
pub(crate) static UI: LazyLock<Labels> = LazyLock::new(|| terminal(&language()));
#[derive(serde::Deserialize)]
pub(crate) struct PickerLabels {
    pub session: String,
    pub inspect: String,
    pub search: String,
    pub confirm: String,
    pub question: String,
    pub manual: String,
    pub submit: String,
    pub selection: String,
    pub approval: String,
    pub waiting: String,
    #[cfg(any(unix, test))]
    pub answer: String,
    #[cfg(any(unix, test))]
    pub pending: String,
    #[cfg(any(unix, test))]
    pub accepted: String,
}
pub(crate) static PICKER: LazyLock<PickerLabels> =
    LazyLock::new(|| resolve(&language(), include_str!("picker-labels.json")));
pub(crate) static GROUP: LazyLock<[String; 6]> =
    LazyLock::new(|| resolve(&language(), include_str!("group-labels.json")));
pub(crate) static INPUT_LIMIT: LazyLock<String> =
    LazyLock::new(|| resolve(&language(), include_str!("input-limit.json")));
#[derive(serde::Deserialize)]
pub(crate) struct ActivityLabels {
    pub shell_command: String,
    pub queued: String,
    pub included: String,
    pub followup: String,
    pub loading: String,
    pub stop: String,
    pub exit: String,
    #[cfg(any(unix, test))]
    pub share: String,
    pub background: String,
    pub unlimited: String,
    pub network: String,
    pub connecting: String,
    pub timeout: String,
    pub interrupted: String,
    pub unreachable: String,
    pub keys: String,
    pub refresh: String,
    pub uncertain: String,
    pub storage: String,
}
pub(crate) static ACTIVITY: LazyLock<ActivityLabels> =
    LazyLock::new(|| resolve(&language(), include_str!("activity-labels.json")));
pub(crate) static PHASES: LazyLock<[String; 9]> =
    LazyLock::new(|| resolve(&language(), include_str!("phase-labels.json")));
pub(crate) static OUTCOME: LazyLock<[String; 9]> =
    LazyLock::new(|| resolve(&language(), include_str!("outcome-labels.json")));
pub(crate) static DIFF: LazyLock<[String; 11]> =
    LazyLock::new(|| resolve(&language(), include_str!("diff-labels.json")));
pub(crate) static WORK: LazyLock<[String; 5]> =
    LazyLock::new(|| resolve(&language(), include_str!("work-labels.json")));
pub(crate) static CONTEXT: LazyLock<[String; 9]> =
    LazyLock::new(|| resolve(&language(), include_str!("context-labels.json")));
pub(crate) static PROMPT: LazyLock<std::collections::HashMap<String, String>> =
    LazyLock::new(|| {
        resolve(
            &language(),
            include_str!("../../web/app/improve-labels.json"),
        )
    });

#[test]
fn terminal_locales() {
    let diff: std::collections::BTreeMap<String, [String; 11]> =
        serde_json::from_str(include_str!("diff-labels.json")).unwrap();
    let work: std::collections::BTreeMap<String, [String; 5]> =
        serde_json::from_str(include_str!("work-labels.json")).unwrap();
    assert!(diff.keys().eq(work.keys()));
    let activity: std::collections::BTreeMap<String, ActivityLabels> =
        serde_json::from_str(include_str!("activity-labels.json")).unwrap();
    assert!(activity.keys().eq(work.keys()));
    assert!(activity.values().all(|a| a.stop.contains("Esc")
        && a.exit.contains("Esc")
        && a.loading.contains("Esc")
        && !a.share.is_empty()
        && !a.uncertain.is_empty()));
    let pickers: std::collections::BTreeMap<String, PickerLabels> =
        serde_json::from_str(include_str!("picker-labels.json")).unwrap();
    assert!(pickers.keys().eq(work.keys()));
    assert!(pickers.values().all(|p| p.answer.contains("/answer")
        && !p.pending.is_empty()
        && !p.accepted.is_empty()
        && p.submit.contains("Esc")
        && p.selection.contains("Esc")));
    let groups: std::collections::BTreeMap<String, [String; 6]> =
        serde_json::from_str(include_str!("group-labels.json")).unwrap();
    assert!(groups.keys().eq(work.keys()));
    assert_eq!(groups["en"][0], "{count} tool call");
    assert_eq!(groups["en"][3], "{count} saved tool calls");
    assert_eq!(groups["zh-CN"][1], "{count} 次工具调用");
    assert_eq!(groups["zh-CN"][2], "{count} 次历史工具调用");
    for row in groups.values() {
        assert!(row[..5].iter().all(|s| s.matches("{count}").count() == 1));
        assert!(!row[5].is_empty());
    }
    let limits: std::collections::BTreeMap<String, String> =
        serde_json::from_str(include_str!("input-limit.json")).unwrap();
    assert!(limits.keys().eq(work.keys()));
    assert!(limits.values().all(|message| message.contains("1 MiB")));
    let outcomes: std::collections::BTreeMap<String, [String; 9]> =
        serde_json::from_str(include_str!("outcome-labels.json")).unwrap();
    assert!(outcomes.keys().eq(work.keys()));
    assert!(outcomes.values().all(|row| row[5].contains("{tool}")));
    assert!(diff.values().flatten().all(|s| !s.trim().is_empty()));
    assert_eq!(terminal("zh_CN.UTF-8").expand, "展开");
    assert_eq!(terminal("zh-Hant-HK").collapse, "收合");
    assert_eq!(terminal("fr_CA").paste, "Texte collé");
    assert_eq!(terminal("C").edit, terminal("en").edit);
}
