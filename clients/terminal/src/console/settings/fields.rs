use super::Scope;
use crate::labels::UI;
use anyhow::{Context, Result, ensure};
use i_services::model_settings::scoped::*;
use serde_json::Value;

type Row = (String, String);
const GROUPS: &[(&str, &[&str])] = &[
    ("Models", MODEL),
    ("Compression", COMPACT),
    ("Anthropic cache", CACHE),
    ("Resource limits", LIMITS),
    ("Tool permissions", TOOLS),
    ("Language", &["language"]),
];
const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("pt", "Português"),
    ("it", "Italiano"),
    ("ru", "Русский"),
    ("ar", "العربية"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("tr", "Türkçe"),
    ("th", "ไทย"),
    ("vi", "Tiếng Việt"),
];

fn label(key: &str) -> &str {
    UI.config.get(key).map_or(key, String::as_str)
}
pub(super) fn section(name: &str) -> Option<&'static str> {
    GROUPS.iter().find(|g| g.0 == name).map(|g| g.0)
}
pub(super) fn is_panel(name: &str) -> bool {
    section(name).is_some()
}
pub(super) fn categories(scope: Scope) -> impl Iterator<Item = Row> {
    GROUPS
        .iter()
        .filter(move |g| scope == Scope::User || !matches!(g.0, "Language" | "Anthropic cache"))
        .map(|g| (label(g.0).into(), format!("section:{}", g.0)))
}
impl From<Scope> for Level {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::User => Level::User,
            Scope::Session => Level::Session,
            Scope::Project => Level::Project,
        }
    }
}
fn source(level: Level) -> &'static str {
    match level {
        Level::User => Scope::User,
        Level::Session => Scope::Session,
        Level::Project => Scope::Project,
    }
    .label()
}
fn display(key: &str, v: &Value) -> String {
    if key == "anthropic_cache_refresh" {
        return label(if v == true {
            "Refresh on"
        } else {
            "Refresh off"
        })
        .into();
    }
    match v.as_str() {
        Some(s) if TOOLS.contains(&key) => label(s).into(),
        Some(s) => s.into(),
        None if key == "max_estimated_usd" => format!("USD {v}"),
        None => v.to_string(),
    }
}
fn effective(layers: &Layers, level: Level, key: &str) -> String {
    if level == Level::Session
        && let Some(v) = layers.argument(key)
    {
        return format!("{} · CLI", display(key, v));
    }
    if let Some((origin, v)) = layers.resolve(key, level) {
        return format!("{} · {}", display(key, v), source(origin));
    }
    let fallback = match key {
        "anthropic_cache_refresh" => "Refresh off",
        "enabled" => "false",
        "reserve_tokens" => "16384",
        "keep_recent_tokens" => "20000",
        "summary_model" => "Main model",
        "effort" | "threshold_tokens" => "auto",
        k if LIMITS.contains(&k) => "Unlimited",
        _ => "Default",
    };
    format!("{} · {}", label(fallback), label("Built-in"))
}

#[derive(Default)]
pub(super) struct Panel {
    pub(super) key: Option<&'static str>,
    list: Vec<Row>,
    details: Vec<Row>,
    choices: Vec<Value>,
}
impl Panel {
    pub(super) fn clear_argument(&self, flags: &mut Vec<String>) {
        match self.key {
            Some("model") => {
                *flags = i_services::without(&i_services::without(flags, "--model"), "-m")
            }
            Some("effort") => *flags = i_services::without(flags, "--effort"),
            _ => (),
        }
    }
    pub(super) fn rows(&self) -> &[Row] {
        if self.key.is_some() {
            &self.details
        } else {
            &self.list
        }
    }
    pub(super) fn select(
        &mut self,
        store: &Store,
        scope: Scope,
        group: &str,
        action: &str,
    ) -> Result<(String, bool)> {
        if group == "Language" {
            ensure!(scope == Scope::User, "User preference only");
            if let Some(id) = action.strip_prefix("lang:") {
                ensure!(
                    id.is_empty() || LANGUAGES.iter().any(|r| r.0 == id),
                    "Unknown language"
                );
                store.paths.set_language((!id.is_empty()).then_some(id))?;
            }
            let saved = store.paths.language()?.unwrap_or_default();
            self.list = std::iter::once(("", label("System")))
                .chain(LANGUAGES.iter().copied())
                .map(|(id, name)| {
                    (
                        format!("[{}] {name}", if saved == id { "x" } else { " " }),
                        format!("lang:{id}"),
                    )
                })
                .collect();
            return Ok((format!("lang:{saved}"), false));
        }
        let level = Level::from(scope);
        let keys = GROUPS
            .iter()
            .find(|g| g.0 == group)
            .context("Unknown section")?
            .1;
        let mut changed = false;
        if let Some(field) = action.strip_prefix("field:") {
            self.key = Some(
                keys.iter()
                    .copied()
                    .find(|k| *k == field)
                    .context("Unknown field")?,
            );
        } else if let Some(key) = self.key {
            if action == "inherit" {
                store.set(level, key, None)?;
                changed = true;
            } else if let Some(index) = action.strip_prefix("choose:") {
                let v = self
                    .choices
                    .get(index.parse::<usize>()?)
                    .context("Invalid choice")?;
                store.set(level, key, Some(v.clone()))?;
                changed = true;
            } else if scope == Scope::Session && matches!(action, "copy:user" | "copy:project") {
                let target = if action == "copy:user" {
                    Level::User
                } else {
                    Level::Project
                };
                let layers = store.layers()?;
                let v = layers.get(level, key).context("No session override")?;
                ensure!(
                    layers
                        .resolve(key, level)
                        .is_some_and(|(_, best)| best == v),
                    "Inherited restriction is stricter"
                );
                store.set(target, key, Some(v.clone()))?;
            }
        }
        let mut flags = store.flags.to_vec();
        if changed && scope == Scope::Session {
            self.clear_argument(&mut flags);
        }
        let store = Store {
            flags: &flags,
            ..*store
        };
        let layers = store.layers()?;
        self.list = keys
            .iter()
            .map(|k| {
                let title = label(k);
                let name = if title == *k {
                    title.replace('_', " ")
                } else {
                    title.to_owned()
                };
                (
                    format!("{name} · {}", effective(&layers, level, k)),
                    format!("field:{k}"),
                )
            })
            .collect();
        let Some(key) = self.key else {
            return Ok((self.list[0].1.clone(), false));
        };
        let explicit = layers.get(level, key);
        self.choices = store.choices(&layers, level, key)?;
        let mut focus = "inherit".to_owned();
        let reset = if scope == Scope::User {
            &UI.context_default
        } else {
            &UI.inherit_context
        };
        let parent = match level {
            Level::Session => Some(Level::Project),
            Level::Project => Some(Level::User),
            Level::User => None,
        };
        let inherited = parent
            .map(|p| format!(" · {}", effective(&layers, p, key)))
            .unwrap_or_default();
        self.details = vec![(
            format!(
                "[{}] {reset}{inherited}",
                if explicit.is_none() { "x" } else { " " }
            ),
            "inherit".into(),
        )];
        for (i, v) in self.choices.iter().enumerate() {
            let id = format!("choose:{i}");
            let mark = if explicit == Some(v) {
                focus = id.clone();
                "x"
            } else {
                " "
            };
            let title = if explicit == Some(v) {
                format!(
                    "{} · {}: {}",
                    display(key, v),
                    label("Effective"),
                    effective(&layers, level, key)
                )
            } else {
                display(key, v)
            };
            self.details.push((format!("[{mark}] {title}"), id));
        }
        if self.choices.is_empty() {
            let hint = if key == "max_estimated_usd" {
                "Configure resources.rates first"
            } else {
                "Load models with /model first"
            };
            self.details.push((label(hint).into(), "hint:only".into()));
        }
        if scope == Scope::Session
            && let Some(v) = explicit
            && layers
                .resolve(key, level)
                .is_some_and(|(_, best)| best == v)
        {
            for (target, id) in [(Scope::Project, "copy:project"), (Scope::User, "copy:user")] {
                self.details.push((
                    format!("{} {} · {}", UI.apply_to, target.label(), display(key, v)),
                    id.into(),
                ));
            }
        }
        if action.starts_with("copy:") {
            focus = action.into();
        }
        Ok((focus, changed))
    }
}

#[test]
fn scoped_panel_restores_inheritance_and_user_language() -> Result<()> {
    use super::AppPaths;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = AppPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        cache_dir: root.join("cache"),
        runtime_dir: root.join("run"),
    };
    let session = root.join("s");
    let store = Store {
        paths: &paths,
        flags: &[],
        root,
        session: &session,
    };
    let mut panel = Panel::default();
    for action in [
        "section:Resource limits",
        "field:max_requests",
        "choose:1",
        "copy:project",
        "inherit",
    ] {
        panel.select(&store, Scope::Session, "Resource limits", action)?;
    }
    assert!(panel.rows()[0].0.contains(Scope::Project.label()));
    assert_eq!(
        store.layers()?.resolve("max_requests", Level::Session),
        Some((Level::Project, &Value::from(5)))
    );
    assert!(!categories(Scope::Session).any(|row| row.1 == "section:Language"));
    let mut language = Panel::default();
    for (id, expected) in [("zh-CN", Some("zh-CN")), ("en", Some("en")), ("", None)] {
        language.select(&store, Scope::User, "Language", &format!("lang:{id}"))?;
        assert_eq!(paths.language()?.as_deref(), expected);
    }
    Ok(())
}
