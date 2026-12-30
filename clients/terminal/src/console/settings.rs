use super::{AppPaths, PickerKind, RefCell, Result, Ui, statusline};
use crate::model_settings::{self, Strategy};

use std::path::{Path, PathBuf};
mod fields;

#[derive(Clone, Copy, PartialEq, Default)]
pub(super) enum Scope {
    #[default]
    Session,
    Project,
    User,
}

impl Scope {
    pub(super) fn label(self) -> &'static str {
        let l = &crate::labels::UI;
        match self {
            Self::Session => &l.scope_session,
            Self::Project => &l.scope_project,
            Self::User => &l.scope_user,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::User => Self::Project,
            Self::Project => Self::Session,
            Self::Session => Self::User,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Session => Self::Project,
            Self::Project => Self::User,
            Self::User => Self::Session,
        }
    }

    pub(super) fn header(self) -> String {
        let l = &crate::labels::UI;
        let tabs = [
            (Self::User, &l.scope_user),
            (Self::Project, &l.scope_project),
            (Self::Session, &l.scope_session),
        ];
        let text = tabs.map(|(scope, name)| {
            if scope == self {
                format!("【{name}】")
            } else {
                name.clone()
            }
        });
        format!("← {} →", text.join("   "))
    }
}

pub(super) struct Menu {
    workspace: PathBuf,
    pub(super) scope: Scope,
    section: Option<&'static str>,
    strategy: Option<Strategy>,
    inherited: Option<Strategy>,
    origin: Scope,
    fields: fields::Panel,
}

impl Menu {
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.into(),
            scope: Scope::Session,
            section: None,
            strategy: None,
            inherited: None,
            origin: Scope::User,
            fields: Default::default(),
        }
    }

    pub fn root(&mut self, ui: &mut Ui, layout: &statusline::Layout) -> Result<()> {
        if let Some(key) = self.fields.key.take() {
            return self.show(ui, layout, &format!("field:{key}"));
        }
        let focus = self.section.take().map(|section| match section {
            "prompt-model" => section.to_owned(),
            _ => format!("section:{section}"),
        });
        self.show(ui, layout, focus.as_deref().unwrap_or("section:context"))
    }

    fn options(&self, layout: &statusline::Layout) -> Vec<(String, String)> {
        let l = &crate::labels::UI;
        let mut options = if self.section.is_some_and(fields::is_panel) {
            let mut rows = vec![("‹ Categories".to_owned(), "back".to_owned())];
            rows.extend(self.fields.rows().iter().cloned());
            rows
        } else {
            config_options(layout, self.section)
        };
        for (label, key) in &mut options {
            if key == "command_sort" && l.timing.goal.starts_with('目') {
                *label = if layout.commands_by_name {
                    "命令排序：名称 (A-Z)"
                } else {
                    "命令排序：使用频率"
                }
                .into();
            } else if let Some(text) = l.config.get(key) {
                if key == "screen" {
                    *label = format!("{text} · {:?}", layout.screen);
                } else if let Some((flag, _)) = label.split_once("] ") {
                    *label = format!("{flag}] {text}");
                } else {
                    label.clone_from(text);
                }
            }
        }
        if self.section.is_none() {
            if self.scope != Scope::User {
                options.retain(|(_, key)| key == "section:context");
            }
            options.splice(1..1, fields::categories(self.scope));
            let p = &crate::labels::PROMPT;
            options.push((
                format!("{} · {} · Ctrl+P", p["improve"], p["model"]),
                "prompt-model".into(),
            ));
        }
        let header = self.scope.header();
        if self.section == Some("context") {
            for (label, key) in &mut options {
                if let Some(choice) = strategy_choice(key) {
                    if choice.is_none() && self.scope != Scope::User {
                        *label = l.inherit_context.clone();
                        if let Some(shared) = self.inherited {
                            *label +=
                                &format!(" · {} · {}", strategy_name(shared), self.origin.label());
                        } else {
                            *label += &format!(" · {}", l.context_model_managed);
                        }
                    } else if choice.is_none() {
                        *label += &format!(" · {}", l.context_model_managed);
                    }
                    *label = format!(
                        "[{}] {label}",
                        if choice == self.strategy { "x" } else { " " }
                    );
                }
            }
            if self.scope == Scope::Session
                && let Some(choice) = self.strategy
            {
                for (target, key) in [
                    (&l.scope_project, "apply:project"),
                    (&l.scope_user, "apply:user"),
                ] {
                    options.push((
                        format!("{} {} · {}", l.apply_to, target, strategy_name(choice)),
                        key.into(),
                    ));
                }
            }
        }
        options.insert(0, (header, "scope".into()));
        options
    }

    fn show(&self, ui: &mut Ui, layout: &statusline::Layout, focus: &str) -> Result<()> {
        let options = self.options(layout);
        let selected = options
            .iter()
            .position(|(_, key)| {
                key == focus
                    || (focus.is_empty()
                        && self.section == Some("context")
                        && strategy_choice(key) == Some(self.strategy))
            })
            .unwrap_or(1);
        ui.open_picker(PickerKind::Config, options, selected)?;
        Ok(())
    }

    pub fn in_section(&self) -> bool {
        self.section.is_some()
    }

    pub fn enter_prompt(&mut self) {
        self.section = Some("prompt-model");
    }

    fn load_context(&mut self, paths: &AppPaths, backend: &[String], session: &Path) -> Result<()> {
        let user = model_settings::context_strategy(paths, backend)?;
        self.inherited = user;
        self.origin = Scope::User;
        self.strategy = match self.scope {
            Scope::User => user,
            Scope::Project => model_settings::project_strategy(&self.workspace)?,
            Scope::Session => {
                if let Some(project) = model_settings::project_strategy(&self.workspace)? {
                    self.inherited = Some(project);
                    self.origin = Scope::Project;
                }
                model_settings::session_strategy(&paths.config_dir, session)?
            }
        };
        Ok(())
    }

    pub fn select(
        &mut self,
        ui: &mut Ui,
        paths: &AppPaths,
        backend: &mut Vec<String>,
        session: &Path,
        layout: &RefCell<statusline::Layout>,
        value: &str,
    ) -> Result<bool> {
        let switch = matches!(value, "open" | "scope" | "scope:prev");
        if switch {
            self.scope = match value {
                "open" => Scope::Session,
                "scope:prev" => self.scope.previous(),
                _ => self.scope.next(),
            };
            self.section = None;
            self.fields = Default::default();
            self.root(ui, &layout.borrow())?;
            return Ok(false);
        }
        if value == "section:context" {
            if let Err(error) = self.load_context(paths, backend, session) {
                ui.note(&format!("[config unchanged: {error:#}]"))?;
                self.root(ui, &layout.borrow())?;
                return Ok(false);
            }
            self.section = Some("context");
            self.show(ui, &layout.borrow(), "")?;
            return Ok(false);
        }
        if value == "back" {
            self.root(ui, &layout.borrow())?;
            return Ok(false);
        }
        if let Some(section) = value
            .strip_prefix("section:")
            .and_then(fields::section)
            .or(self.section.filter(|s| fields::is_panel(s)))
        {
            self.section = Some(section);
            let store = model_settings::scoped::Store {
                paths,
                flags: backend,
                root: &self.workspace,
                session,
            };
            match self.fields.select(&store, self.scope, section, value) {
                Ok((focus, changed)) => {
                    if self.scope == Scope::Session && changed {
                        self.fields.clear_argument(backend);
                    }
                    self.show(ui, &layout.borrow(), &focus)?;
                    return Ok(changed);
                }
                Err(error) => {
                    ui.note(&format!("[config: {error:#}]"))?;
                    self.fields = Default::default();
                    self.root(ui, &layout.borrow())?;
                    return Ok(false);
                }
            }
        }
        if self.section == Some("context") {
            let result = if let Some(choice) = strategy_choice(value) {
                match self.scope {
                    Scope::Session => {
                        model_settings::set_session_strategy(&paths.config_dir, session, choice)
                    }
                    Scope::Project => model_settings::set_project_strategy(&self.workspace, choice),
                    Scope::User => model_settings::set_context_strategy(paths, backend, choice),
                }
            } else if self.scope == Scope::Session && self.strategy.is_some() {
                match value {
                    "apply:project" => {
                        model_settings::set_project_strategy(&self.workspace, self.strategy)
                    }
                    "apply:user" => {
                        model_settings::set_context_strategy(paths, backend, self.strategy)
                    }
                    _ => return Ok(false),
                }
            } else {
                return Ok(false);
            };
            match result.and_then(|_| self.load_context(paths, backend, session)) {
                Ok(()) if value.starts_with("apply:") => ui.note(&format!(
                    "[✓ {}]",
                    if value == "apply:user" {
                        &crate::labels::UI.scope_user
                    } else {
                        &crate::labels::UI.scope_project
                    }
                ))?,
                Ok(()) => (),
                Err(error) => ui.note(&format!("[config: {error:#}]"))?,
            }
            self.show(ui, &layout.borrow(), value)?;
            return Ok(false);
        }
        if self.scope != Scope::User {
            return Ok(false);
        }
        if value.starts_with("section:") {
            self.section = match value {
                "section:top" => Some("top"),
                "section:bottom" => Some("bottom"),
                "section:appearance" => Some("appearance"),
                "section:notifications" => Some("notifications"),
                _ => None,
            };
            self.show(ui, &layout.borrow(), "")?;
            return Ok(false);
        }
        match statusline::Layout::toggle(&paths.config_dir, value) {
            Ok(updated) => {
                ui.apply_appearance(&updated)?;
                layout.replace(updated);
                self.show(ui, &layout.borrow(), value)?;
                Ok(true)
            }
            Err(error) => {
                ui.note(&format!("[config unchanged: {error:#}]"))?;
                Ok(false)
            }
        }
    }
}

fn strategy_name(strategy: Strategy) -> &'static str {
    match strategy {
        Strategy::Adaptive => "Adaptive",
        Strategy::ModelManaged => &crate::labels::UI.context_model_managed,
        Strategy::Hybrid => "Hybrid",
    }
}

#[test]
fn arrows_cycle_scopes_in_both_directions() {
    assert!(Scope::default() == Scope::Session);
    assert!(Scope::Session.previous() == Scope::Project);
    let l = &crate::labels::UI;
    assert_eq!(
        Scope::default().header(),
        format!(
            "← {}   {}   【{}】 →",
            l.scope_user, l.scope_project, l.scope_session
        )
    );
    for scope in [Scope::Session, Scope::Project, Scope::User] {
        assert!(scope.next().previous() == scope);
        assert!(scope.previous().next() == scope);
    }
}

#[test]
fn scope_filters_choices_and_offers_explicit_promotion() {
    let layout = statusline::Layout::default();
    let mut menu = Menu::new(Path::new("."));
    let has = |menu: &Menu, key: &str| menu.options(&layout).iter().any(|row| row.1 == key);
    assert!(has(&menu, "prompt-model"));
    menu.section = Some("bottom");
    assert!(has(&menu, "cache_last_request"));
    menu.section = Some("context");
    assert!(!has(&menu, "cache_last_request"));
    assert!(!has(&menu, "apply:user"));
    menu.strategy = Some(Strategy::ModelManaged);
    assert!(has(&menu, "apply:project") && has(&menu, "apply:user"));
    menu.scope = menu.scope.previous();
    assert!(!has(&menu, "apply:project") && !has(&menu, "section:appearance"));
    menu.scope = menu.scope.previous();
    menu.section = None;
    assert!(has(&menu, "section:appearance") && has(&menu, "prompt-model"));
    assert!(menu.scope.previous() == Scope::Session);
}

fn strategy_choice(key: &str) -> Option<Option<Strategy>> {
    match key {
        "reset_context" => Some(None),
        "context:adaptive" => Some(Some(Strategy::Adaptive)),
        "context:hybrid" => Some(Some(Strategy::Hybrid)),
        "context:model-managed" => Some(Some(Strategy::ModelManaged)),
        _ => None,
    }
}

pub(super) fn config_options(
    layout: &statusline::Layout,
    section: Option<&str>,
) -> Vec<(String, String)> {
    let rows = layout.options();
    let labels = &crate::labels::UI;
    match section {
        None => vec![
            (labels.context_strategy.clone(), "section:context".into()),
            (
                "Appearance · screen & title".into(),
                "section:appearance".into(),
            ),
            ("Status line · above input".into(), "section:top".into()),
            ("Status line · below input".into(), "section:bottom".into()),
            (
                "Notifications · background alerts".into(),
                "section:notifications".into(),
            ),
        ],
        Some("context") => vec![
            ("‹ Categories".into(), "back".into()),
            (labels.context_default.clone(), "reset_context".into()),
            (
                labels.context_model_managed.clone(),
                "context:model-managed".into(),
            ),
            (
                labels
                    .config
                    .get("context:hybrid")
                    .cloned()
                    .unwrap_or_else(|| "Hybrid".into()),
                "context:hybrid".into(),
            ),
            (
                format!("Adaptive · {}", labels.context_adaptive),
                "context:adaptive".into(),
            ),
        ],
        Some(section) => std::iter::once(("‹ Categories".into(), "back".into()))
            .chain((section == "top" || section == "bottom").then(|| {
                (
                    "Clear all status fields (above and below)".into(),
                    "clear".into(),
                )
            }))
            .chain(match section {
                "bottom" => Some((
                    "Restore defaults (below input)".into(),
                    "reset_bottom".into(),
                )),
                "top" => Some(("Restore defaults (above input)".into(), "reset_top".into())),
                "appearance" => Some((
                    "Restore appearance defaults".into(),
                    "reset_appearance".into(),
                )),
                "notifications" => Some((
                    "Restore notification defaults".into(),
                    "reset_notifications".into(),
                )),
                _ => None,
            })
            .chain(rows.into_iter().filter(|(_, key)| match section {
                "appearance" => matches!(
                    key.as_str(),
                    "emoji" | "screen" | "command_sort" | "title_status" | "title_animation"
                ),
                "notifications" => key.starts_with("notify:") || key == "background_bell",
                "top" => key.starts_with("top:"),
                "bottom" => key.starts_with("bottom:") || key == "cache_last_request",
                _ => false,
            }))
            .collect(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::console::flow_tests::isolated;
    use model_settings::scoped::{Level, Store};
    use std::fs;

    #[test]
    fn context_promotion_is_explicit_and_reset_reloads_the_nearest_parent() -> Result<()> {
        isolated(
            None,
            || {
                let paths = AppPaths::desktop()?;
                let root = Path::new("project");
                let session = Path::new("session.json");
                let mut menu = Menu::new(root);
                let layout = RefCell::default();
                let mut ui = Ui::new(statusline::ScreenMode::Fullscreen)?;
                let mut select = |m: &mut Menu, key: &str| {
                    m.select(&mut ui, &paths, &mut Vec::new(), session, &layout, key)
                };
                for key in ["open", "section:context", "context:adaptive"] {
                    select(&mut menu, key)?;
                }
                let saved = || model_settings::session_strategy(&paths.config_dir, session);
                assert_eq!(saved()?, Some(Strategy::Adaptive));
                assert_eq!(model_settings::project_strategy(root)?, None);
                assert_eq!(model_settings::context_strategy(&paths, &[])?, None);
                select(&mut menu, "apply:user")?;
                select(&mut menu, "context:hybrid")?;
                select(&mut menu, "apply:project")?;
                select(&mut menu, "context:model-managed")?;
                assert_eq!(saved()?, Some(Strategy::ModelManaged));
                select(&mut menu, "reset_context")?;
                assert_eq!(saved()?, None);
                assert!(menu.origin == Scope::Project);
                assert_eq!(menu.inherited, Some(Strategy::Hybrid));
                select(&mut menu, "scope:prev")?;
                assert!(menu.scope == Scope::Project && !menu.in_section());
                select(&mut menu, "section:context")?;
                let file = root.join(".i/context.json");
                fs::write(&file, b"broken")?;
                select(&mut menu, "reset_context")?;
                assert_eq!(fs::read(&file)?, b"broken");
                select(&mut menu, "open")?;
                select(&mut menu, "section:context")?;
                assert!(!menu.in_section());
                fs::remove_file(&file)?;
                select(&mut menu, "section:context")?;
                assert!(menu.in_section() && menu.origin == Scope::User);
                assert_eq!(menu.inherited, Some(Strategy::Adaptive));
                assert!(!session.exists());
                Ok(())
            },
            |_| {},
        )
    }

    #[test]
    fn back_and_stale_budget_choices_do_not_write_and_layout_changes_are_user_only() -> Result<()> {
        isolated(
            None,
            || {
                let paths = AppPaths::desktop()?;
                let root = Path::new("project");
                let session = Path::new("session.json");
                let store = Store {
                    paths: &paths,
                    flags: &[],
                    root,
                    session,
                };
                let mut menu = Menu::new(root);
                let layout = RefCell::default();
                let mut ui = Ui::new(statusline::ScreenMode::Fullscreen)?;
                let mut select = |m: &mut Menu, key: &str| {
                    m.select(&mut ui, &paths, &mut Vec::new(), session, &layout, key)
                };
                let limit = "max_requests";
                select(&mut menu, "section:Resource limits")?;
                select(&mut menu, "field:max_requests")?;
                select(&mut menu, "back")?;
                assert!(menu.in_section() && menu.fields.key.is_none());
                assert_eq!(store.layers()?.get(Level::Session, limit), None);
                select(&mut menu, "field:max_requests")?;
                let choices = store.choices(&store.layers()?, Level::Session, limit)?;
                let stale = choices.iter().position(|v| v.as_u64() == Some(10)).unwrap();
                let cap = serde_json::json!(5);
                store.set(Level::Project, limit, Some(cap.clone()))?;
                assert!(!select(&mut menu, &format!("choose:{stale}"))?);
                assert!(!menu.in_section());
                assert_eq!(store.layers()?.get(Level::Session, limit), None);
                select(&mut menu, "section:Resource limits")?;
                select(&mut menu, "field:max_requests")?;
                assert!(select(&mut menu, "choose:0")?);
                assert!(store.layers()?.get(Level::Session, limit).is_some());
                assert!(select(&mut menu, "inherit")?);
                assert_eq!(
                    store.layers()?.resolve(limit, Level::Session),
                    Some((Level::Project, &cap))
                );

                let file = paths.config_dir.join("statusline.json");
                select(&mut menu, "open")?;
                assert!(!select(&mut menu, "emoji")? && !file.exists());
                select(&mut menu, "scope")?;
                select(&mut menu, "section:appearance")?;
                let default = layout.borrow().emoji;
                assert!(select(&mut menu, "emoji")?);
                assert_ne!(statusline::Layout::load(&paths.config_dir)?.emoji, default);
                let before = fs::read(&file)?;
                assert!(!select(&mut menu, "unknown-option")?);
                assert_eq!(fs::read(&file)?, before);
                assert_ne!(layout.borrow().emoji, default);
                assert!(select(&mut menu, "reset_appearance")?);
                assert_eq!(layout.borrow().emoji, default);
                assert_eq!(statusline::Layout::load(&paths.config_dir)?.emoji, default);
                Ok(())
            },
            |_| {},
        )
    }
}
