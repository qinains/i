use super::{Path, console_sessions};

pub(super) struct LaunchPolicy {
    force_ask: bool,
    pub allow_all: bool,
    pub shell_opt_in: bool,
}

impl LaunchPolicy {
    pub fn from_args(args: &[String]) -> Self {
        let has = |flag: &str| args.iter().any(|arg| arg == flag);
        let allow_all = has("--allow-all");
        Self {
            force_ask: has("--ask"),
            allow_all,
            shell_opt_in: allow_all || has("--allow-unsandboxed-shell"),
        }
    }

    pub fn mode(&self, store: &Path, sessions: &Path, session: &Path) -> String {
        if self.force_ask {
            "ask".into()
        } else if self.allow_all || session.parent() != Some(sessions) {
            "auto".into()
        } else {
            console_sessions::approval_mode(store, session)
                .unwrap_or_else(|_| Some("ask".into()))
                .unwrap_or_else(|| "auto".into())
        }
    }

    #[cfg(unix)]
    pub fn needs_gate(&self, access: Option<crate::share::Access>) -> bool {
        !self.allow_all && share_requires_ask(access)
    }
}

#[cfg(unix)]
pub(super) fn share_requires_ask(access: Option<crate::share::Access>) -> bool {
    use crate::share::Access;
    matches!(access, Some(Access::Submit | Access::Control))
}

#[test]
fn explicit_ask_wins_even_with_allow_all() {
    let policy = LaunchPolicy::from_args(&["--ask".into(), "--allow-all".into()]);
    let dir = Path::new("store");
    assert_eq!(policy.mode(dir, dir, Path::new("external/session")), "ask");
    assert!(!LaunchPolicy::from_args(&[]).shell_opt_in);
}

use super::{Result, Ui, approval};
pub(super) struct ApprovalMenu<'a> {
    pub store: &'a Path,
    pub current_session: &'a Path,
    pub sessions: &'a Path,
    pub mode: &'a Path,
    #[cfg(unix)]
    pub shared: &'a Option<crate::share::local::LocalHost>,
    #[cfg(unix)]
    pub requires_ask: bool,
}
impl ApprovalMenu<'_> {
    pub fn handle(self, ui: &mut Ui, command: &[&str], pending: bool) -> Result<bool> {
        let Self {
            store,
            current_session,
            sessions,
            mode,
            #[cfg(unix)]
            shared,
            #[cfg(unix)]
            requires_ask,
        } = self;
        let selected = match &command[1..] {
            [] | ["status"] => None,
            ["auto"] => Some("auto"),
            ["ask"] => Some("ask"),
            _ => {
                ui.note(
                    "[usage: /approval to show current mode, /approval ask|auto to change it]",
                )?;
                return Ok(false);
            }
        };
        if let Some(selected) = selected {
            #[cfg(unix)]
            if selected == "auto" && requires_ask {
                ui.note("[This Share permission requires ask. Use /share stop, review queued work, then /approval auto.]")?;
                return Ok(false);
            }
            if current_session.parent() == Some(sessions)
                && let Err(error) =
                    console_sessions::save_approval_mode(store, current_session, selected)
            {
                ui.note(&format!(
                    "[approval unchanged: could not save session setting: {error:#}]"
                ))?;
                return Ok(false);
            }
            approval::set_mode(mode, selected)?;
            #[cfg(unix)]
            if selected == "ask"
                && let Some(host) = shared
            {
                host.state()?.revoke_control_tasks();
            }
        }
        let description = format!(
            "[mode: {}; auto may allow actions without asking; shell is NOT sandboxed]",
            approval::mode(mode)?
        );
        if selected.is_none() {
            ui.inspect("Approval", &description)?;
        } else {
            ui.note(&description)?;
        }
        if selected.is_some() && pending {
            ui.note("[current approval still needs /approve or /deny; new mode applies to subsequent requests]")?;
        }

        Ok(selected.is_some())
    }
}
