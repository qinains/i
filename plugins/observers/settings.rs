use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Top {
    Session,
    Turn,
    Tool,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Bottom {
    Quota,
    Cache,
    Context,
    Images,
    Requests,
    Cost,
    Pricing,
    Budget,
    Summary,
    Compression,
    Model,
    Git,
    Project,
    Session,
    Approval,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenMode {
    #[default]
    Auto,
    Fullscreen,
    Inline,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    pub notifications: Notifications,
    pub screen: ScreenMode,
    pub background_bell: bool,
    pub title_status: bool,
    pub title_animation: bool,
    pub top: Vec<Top>,
    pub bottom: Vec<Bottom>,
    pub emoji: bool,
    pub commands_by_name: bool,
    pub cache_last_request: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Notifications {
    pub desktop: bool,
    pub done: bool,
    pub failed: bool,
    pub approval: bool,
    pub question: bool,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            desktop: true,
            done: true,
            failed: true,
            approval: true,
            question: true,
        }
    }
}

impl Default for Layout {
    fn default() -> Self {
        use Bottom::*;
        Self {
            screen: ScreenMode::Auto,
            notifications: Notifications::default(),
            background_bell: true,
            title_status: true,
            title_animation: true,
            top: vec![Top::Session, Top::Turn, Top::Tool],
            bottom: vec![
                Model, Quota, Project, Git, Context, Cache, Cost, Session, Approval,
            ],
            emoji: true,
            commands_by_name: false,
            cache_last_request: false,
        }
    }
}

fn unique<T: PartialEq>(fields: &[T], max: usize) -> bool {
    fields.len() <= max
        && fields
            .iter()
            .enumerate()
            .all(|(index, entry)| !fields[..index].contains(entry))
}

impl Layout {
    pub fn toggle(directory: &Path, choice: &str) -> Result<Self> {
        std::fs::create_dir_all(directory)?;
        let _lock = super::state::Lock::acquire(&directory.join("statusline.lock"))?;
        let path = directory.join("statusline.json");
        ensure!(!path.is_symlink(), "statusline.json cannot be a symlink");
        let mut layout = Self::load(directory)?;
        if choice == "clear" {
            layout.top.clear();
            layout.bottom.clear();
        } else if choice == "reset_top" {
            layout.top = Self::default().top;
        } else if choice == "reset_bottom" {
            layout.bottom = Self::default().bottom;
            layout.cache_last_request = false;
        } else if choice == "cache_last_request" {
            layout.cache_last_request = !layout.cache_last_request;
        } else if choice == "reset_appearance" {
            let defaults = Self::default();
            layout.screen = defaults.screen;
            layout.emoji = defaults.emoji;
            layout.commands_by_name = defaults.commands_by_name;
            layout.title_status = defaults.title_status;
            layout.title_animation = defaults.title_animation;
        } else if choice == "reset_notifications" {
            let defaults = Self::default();
            layout.notifications = defaults.notifications;
            layout.background_bell = defaults.background_bell;
        } else if choice == "command_sort" {
            layout.commands_by_name = !layout.commands_by_name;
        } else if choice == "emoji" {
            layout.emoji = !layout.emoji;
        } else if choice == "background_bell" {
            layout.background_bell = !layout.background_bell;
        } else if let Some(key) = choice.strip_prefix("notify:") {
            let n = &mut layout.notifications;
            let enabled = match key {
                "desktop" => &mut n.desktop,
                "done" => &mut n.done,
                "failed" => &mut n.failed,
                "approval" => &mut n.approval,
                "question" => &mut n.question,
                _ => anyhow::bail!("unknown notification option"),
            };
            *enabled = !*enabled;
        } else if choice == "title_status" {
            layout.title_status = !layout.title_status;
        } else if choice == "title_animation" {
            layout.title_animation = !layout.title_animation;
        } else if choice == "screen" {
            layout.screen = match layout.screen {
                ScreenMode::Auto => ScreenMode::Fullscreen,
                ScreenMode::Fullscreen => ScreenMode::Inline,
                ScreenMode::Inline => ScreenMode::Auto,
            };
        } else if let Some(name) = choice.strip_prefix("top:") {
            let field: Top = serde_json::from_value(serde_json::json!(name))?;
            if let Some(index) = layout.top.iter().position(|v| *v == field) {
                layout.top.remove(index);
            } else {
                layout.top.push(field);
            }
        } else if let Some(name) = choice.strip_prefix("bottom:") {
            let field: Bottom = serde_json::from_value(serde_json::json!(name))?;
            if let Some(index) = layout.bottom.iter().position(|v| *v == field) {
                layout.bottom.remove(index);
            } else {
                layout.bottom.push(field);
            }
        } else {
            anyhow::bail!("unknown config option");
        }
        layout.validate()?;
        super::state::atomic(&path, &serde_json::to_value(&layout)?)?;
        Ok(layout)
    }

    pub fn options(&self) -> Vec<(String, String)> {
        let mut result = vec![
            ("Clear all status fields".into(), "clear".into()),
            (
                format!("[{}] Emoji icons", if self.emoji { "x" } else { " " }),
                "emoji".into(),
            ),
            (
                format!("Screen mode: {:?} (next launch)", self.screen),
                "screen".into(),
            ),
            (
                if self.commands_by_name {
                    "Command sort: Name (A-Z)"
                } else {
                    "Command sort: Frequency"
                }
                .into(),
                "command_sort".into(),
            ),
        ];
        for (key, label, on) in [
            (
                "cache_last_request",
                "Cache: last request only (off: task total)",
                self.cache_last_request,
            ),
            ("title_status", "Title status", self.title_status),
            ("title_animation", "Title animation", self.title_animation),
            (
                "notify:desktop",
                "Desktop notifications",
                self.notifications.desktop,
            ),
            ("background_bell", "Bell fallback", self.background_bell),
            ("notify:done", "Turn finished", self.notifications.done),
            ("notify:failed", "Turn failed", self.notifications.failed),
            (
                "notify:approval",
                "Approval required",
                self.notifications.approval,
            ),
            (
                "notify:question",
                "Answer required",
                self.notifications.question,
            ),
        ] {
            result.push((
                format!("[{}] {label}", if on { "x" } else { " " }),
                key.into(),
            ));
        }
        let state = serde_json::to_value(self).expect("serializable layout");
        for (row, fields) in [
            ("top", &["session", "turn", "tool"][..]),
            (
                "bottom",
                &[
                    "quota",
                    "cache",
                    "context",
                    "images",
                    "requests",
                    "cost",
                    "pricing",
                    "budget",
                    "summary",
                    "compression",
                    "model",
                    "git",
                    "project",
                    "session",
                    "approval",
                ][..],
            ),
        ] {
            for name in fields {
                let position = state[row]
                    .as_array()
                    .and_then(|values| values.iter().position(|v| v.as_str() == Some(name)));
                let label = if row == "top" && *name == "tool" {
                    "tool / model"
                } else {
                    name
                };
                result.push((
                    format!(
                        "[{}] {row}: {label}",
                        position.map_or_else(|| " ".into(), |n| (n + 1).to_string())
                    ),
                    format!("{row}:{name}"),
                ));
            }
        }
        result
    }
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("statusline.json");
        ensure!(!path.is_symlink(), "statusline.json cannot be a symlink");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let layout: Self = serde_json::from_slice(&super::state::read_bounded(&path, 8192)?)?;
        layout.validate()?;
        Ok(layout)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            unique(&self.top, 3) && unique(&self.bottom, 14),
            "status line fields cannot repeat"
        );
        Ok(())
    }

    pub fn timings(&self, labels: [String; 3]) -> Option<Vec<String>> {
        (!self.top.is_empty()).then(|| {
            self.top
                .iter()
                .map(|field| {
                    labels[match field {
                        Top::Session => 0,
                        Top::Turn => 1,
                        Top::Tool => 2,
                    }]
                    .clone()
                })
                .collect()
        })
    }

    pub fn save_command(directory: &Path, line: &[&str]) -> Result<Self> {
        std::fs::create_dir_all(directory)?;
        let _lock = super::state::Lock::acquire(&directory.join("statusline.lock"))?;
        let path = directory.join("statusline.json");
        ensure!(!path.is_symlink(), "statusline.json cannot be a symlink");
        let layout = if line == ["reset"] {
            Self::default()
        } else {
            let mut layout = Self::load(directory)?;
            let [row, fields @ ..] = line else {
                anyhow::bail!("missing status line row")
            };
            ensure!(
                !fields.is_empty(),
                "provide fields in display order, or off/default"
            );
            let values = if fields == ["off"] {
                Vec::new()
            } else {
                fields.to_vec()
            };
            match *row {
                "top" => {
                    layout.top = if fields == ["default"] {
                        Self::default().top
                    } else {
                        serde_json::from_value(serde_json::json!(values))?
                    }
                }
                "bottom" => {
                    layout.bottom = if fields == ["default"] {
                        Self::default().bottom
                    } else {
                        serde_json::from_value(serde_json::json!(values))?
                    }
                }
                _ => anyhow::bail!("use /statusline top|bottom FIELD..."),
            }
            layout
        };
        layout.validate()?;
        super::state::atomic(&path, &serde_json::to_value(&layout)?)?;
        Ok(layout)
    }
}
