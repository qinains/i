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

#[test]
fn denied_or_unsaved_approval_changes_leave_runtime_in_ask() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = dunce::canonicalize(dir.path())?;
    let sessions = store.join("sessions");
    let session = sessions.join("a.json");
    let mode = store.join("mode.json");
    approval::set_mode(&mode, "ask")?;
    let mut ui = crate::console_ui::tests::decoder();
    let policy = LaunchPolicy::from_args(&[]);
    #[cfg(unix)]
    let host = None;
    let menu = || ApprovalMenu {
        store: &store,
        current_session: &session,
        sessions: &sessions,
        mode: &mode,
        #[cfg(unix)]
        shared: &host,
        #[cfg(unix)]
        requires_ask: false,
    };
    let auto = &["/approval", "auto"];
    assert!(!menu().handle(&mut ui, &["/approval", "status"], false)?);
    assert!(!menu().handle(&mut ui, &["/approval", "invalid"], false)?);
    #[cfg(unix)]
    {
        use crate::share::Access;
        let unrestricted = LaunchPolicy::from_args(&["--allow-all".into()]);
        assert!(!policy.needs_gate(Some(Access::View)));
        for access in [Access::Submit, Access::Control] {
            assert!(!unrestricted.needs_gate(Some(access)));
            let shared = ApprovalMenu {
                requires_ask: policy.needs_gate(Some(access)),
                ..menu()
            };
            assert!(!shared.handle(&mut ui, auto, false)?);
        }
    }
    assert_eq!(console_sessions::approval_mode(&store, &session)?, None);
    assert_eq!(policy.mode(&store, &sessions, &session), "auto");
    assert_eq!(approval::mode(&mode)?, "ask");

    let blocked = store.join("session-approval");
    std::fs::write(&blocked, b"keep")?;
    assert!(!menu().handle(&mut ui, auto, false)?);
    assert_eq!(approval::mode(&mode)?, "ask");
    assert_eq!(policy.mode(&store, &sessions, &session), "ask");
    assert!(console_sessions::approval_mode(&store, &session).is_err());
    assert_eq!(std::fs::read(&blocked)?, b"keep");
    assert_eq!(
        LaunchPolicy::from_args(&["--allow-all".into()]).mode(&store, &sessions, &session),
        "auto"
    );

    std::fs::remove_file(&blocked)?;
    std::fs::create_dir(&blocked)?;
    let setting = blocked.join("a.json");
    std::fs::write(&setting, b"{")?;
    assert_eq!(policy.mode(&store, &sessions, &session), "ask");
    assert_eq!(std::fs::read(&setting)?, b"{");
    assert_eq!(approval::mode(&mode)?, "ask");

    assert!(menu().handle(&mut ui, auto, true)?);
    assert_eq!(approval::mode(&mode)?, "auto");
    assert_eq!(
        console_sessions::approval_mode(&store, &session)?.as_deref(),
        Some("auto")
    );
    let external = store.join("external.json");
    let outside = ApprovalMenu {
        current_session: &external,
        ..menu()
    };
    assert!(outside.handle(&mut ui, &["/approval", "ask"], false)?);
    assert_eq!(approval::mode(&mode)?, "ask");
    assert_eq!(policy.mode(&store, &sessions, &external), "auto");
    assert_eq!(policy.mode(&store, &sessions, &session), "auto");
    Ok(())
}

#[cfg(unix)]
#[test]
fn switching_to_ask_revokes_control_for_already_queued_submissions() -> Result<()> {
    use crate::share::{Access, Input, Intent, Request, Response, local::LocalHost};

    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let mode = root.join("mode.json");
    approval::set_mode(&mode, "auto")?;
    let host = LocalHost::bind(&root.join("share"))?;
    host.state()?.foreground_share(Some(Access::Control));
    let submit = || -> Result<_> {
        let id = uuid::Uuid::new_v4();
        let input = Input {
            id,
            text: "queued task".into(),
            png: None,
            model: None,
            intent: Intent::FollowUp,
        };
        let response = host
            .session()
            .dispatch(Access::Control, Request::Submit { input })?;
        assert!(matches!(response, Response::Receipt { .. }));
        Ok(id)
    };
    let first = submit()?;
    let pending = submit()?;
    assert!(host.state()?.take_control_task(first));
    let shared = Some(host);
    let sessions = root.join("sessions");
    let session = sessions.join("a.json");
    let menu = ApprovalMenu {
        store: &root,
        current_session: &session,
        sessions: &sessions,
        mode: &mode,
        shared: &shared,
        requires_ask: true,
    };
    let mut ui = crate::console_ui::tests::decoder();
    assert!(menu.handle(&mut ui, &["/approval", "ask"], true)?);
    assert_eq!(approval::mode(&mode)?, "ask");
    assert!(!shared.as_ref().unwrap().state()?.take_control_task(pending));
    Ok(())
}
