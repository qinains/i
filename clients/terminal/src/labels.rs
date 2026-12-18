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
    pub context_freehand: String,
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
pub(crate) static PROMPT: LazyLock<std::collections::HashMap<String, String>> =
    LazyLock::new(|| {
        resolve(
            &language(),
            include_str!("../../web/app/improve-labels.json"),
        )
    });

#[test]
fn terminal_locales() {
    assert_eq!(terminal("zh_CN.UTF-8").expand, "展开");
    assert_eq!(terminal("zh-Hant-HK").collapse, "收合");
    assert_eq!(terminal("fr_CA").paste, "Texte collé");
    assert_eq!(terminal("C").edit, terminal("en").edit);
}
