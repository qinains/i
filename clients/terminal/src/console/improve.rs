use super::settings::Scope;
use super::*;
use crate::labels::PROMPT as L;
use std::sync::mpsc;

struct Preferences<'a> {
    dir: &'a Path,
    workspace: &'a Path,
    session: &'a Path,
}

fn valid_model(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

impl Preferences<'_> {
    fn path(&self, scope: Scope) -> Result<PathBuf> {
        use sha2::{Digest, Sha256};
        let path = match scope {
            Scope::User => self.dir.join("prompt-model.json"),
            Scope::Project => self.workspace.join(".i/prompt-model.json"),
            Scope::Session => {
                let session = std::path::absolute(self.session)?;
                let id = Sha256::digest(session.as_os_str().as_encoded_bytes());
                self.dir
                    .join("session-prompt-models")
                    .join(format!("{id:x}.json"))
            }
        };
        ensure!(
            !path.is_symlink() && !path.parent().unwrap().is_symlink(),
            "invalid prompt preference path"
        );
        Ok(path)
    }

    // Missing means inherit. An empty string explicitly follows the chat model.
    fn read(&self, scope: Scope) -> Result<Option<String>> {
        let path = self.path(scope)?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let id: String = serde_json::from_slice(&state::read_bounded(&path, 2048)?)?;
        ensure!(id.is_empty() || valid_model(&id), "invalid prompt model");
        Ok(Some(id))
    }

    fn inherited(&self, scope: Scope) -> Result<String> {
        if scope == Scope::Session
            && let Ok(Some(id)) = self.read(Scope::Project)
        {
            return Ok(id);
        }
        Ok(self.read(Scope::User)?.unwrap_or_default())
    }

    fn save(&self, scope: Scope, id: Option<&str>) -> Result<()> {
        let path = self.path(scope)?;
        if id.is_none() && !path.try_exists()? {
            return Ok(());
        }
        fs::create_dir_all(path.parent().unwrap())?;
        let _lock = state::Lock::acquire(&path.with_extension("lock"))?;
        if self.read(scope)?.as_deref() == id {
            return Ok(());
        }
        if let Some(id) = id {
            ensure!(id.is_empty() || valid_model(id), "invalid prompt model");
            state::atomic(&path, &json!(id))?;
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

#[test]
fn prompt_preferences_inherit_but_explicit_chat_and_sessions_are_isolated() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("config");
    let prefs = Preferences {
        dir: &dir,
        workspace: temp.path(),
        session: Path::new("one"),
    };
    prefs.save(Scope::User, Some("user"))?;
    assert_eq!(prefs.inherited(Scope::Session)?, "user");
    assert!(!temp.path().join(".i").exists());
    prefs.save(Scope::Project, Some("project"))?;
    assert_eq!(prefs.inherited(Scope::Session)?, "project");
    prefs.save(Scope::Session, Some(""))?;
    assert_eq!(prefs.read(Scope::Session)?.as_deref(), Some(""));
    let other = Preferences {
        session: Path::new("two"),
        ..prefs
    };
    assert_eq!(other.read(Scope::Session)?, None);
    prefs.save(Scope::Session, None)?;
    assert_eq!(prefs.read(Scope::Session)?, None);
    prefs.save(Scope::Project, None)?;
    assert_eq!(prefs.inherited(Scope::Session)?, "user");
    Ok(())
}

struct Job {
    child: GroupChild,
    output: mpsc::Receiver<io::Result<String>>,
    started: Instant,
}
impl Drop for Job {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Default)]
pub(super) struct Editor {
    workspace: PathBuf,
    pub(super) scope: Scope,
    job: Option<Job>,
    model: String,
    mode: String,
    original: String,
    result: String,
    undo: Option<(PathBuf, String, String)>,
}

fn valid(text: &str) -> bool {
    !text.trim().is_empty()
        && !text.trim_start().starts_with(['!', '/'])
        && text.len() <= 64 * 1024
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}
fn markers(text: &str) -> Vec<&str> {
    text.split("[Image #")
        .skip(1)
        .filter_map(|s| s.split_once(']').map(|p| p.0))
        .collect()
}

impl Editor {
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.into(),
            ..Self::default()
        }
    }
    pub fn working(&self) -> bool {
        self.job.is_some()
    }
    pub fn cancel(&mut self) {
        self.job = None;
        self.original.clear();
        self.result.clear();
    }
    fn menu(&self, ui: &mut Ui, session: &Path) -> Result<()> {
        let mut rows: Vec<_> = ["improve", "polish", "structure"]
            .into_iter()
            .map(|k| (format!("{} · {}", L[k], self.model), k.to_string()))
            .collect();
        rows.push((format!("{} ›", L["model"]), "models".into()));
        if self
            .undo
            .as_ref()
            .is_some_and(|(path, text, _)| path == session && *text == self.original)
        {
            rows.push((L["undo"].clone(), "undo".into()));
        }
        rows.push((
            (if crate::labels::UI.timing.goal.starts_with('目') {
                "加入笔记（仅文字）"
            } else {
                "Add to notes (text only)"
            })
            .into(),
            "note-draft".into(),
        ));
        ui.open_picker(PickerKind::Improve, rows, 0)?;
        Ok(())
    }
    pub fn action(
        &mut self,
        ui: &mut Ui,
        paths: &AppPaths,
        args: &[String],
        session: &Path,
        binary: &str,
        key: &str,
    ) -> Result<()> {
        let prefs = Preferences {
            dir: &paths.config_dir,
            workspace: &self.workspace,
            session,
        };
        let current = || super::super::model_settings::selection(paths, args).map(|p| p.0);
        match key {
            "note-draft" => {
                self.cancel();
                ui.note_from_draft();
                ui.draw()?;
            }
            "open" => {
                self.scope = Scope::Session;
                let saved = match prefs.read(self.scope)? {
                    Some(id) => id,
                    None => prefs.inherited(self.scope)?,
                };
                self.cancel();
                self.original = ui.draft_text();
                self.model = if saved.is_empty() { current()? } else { saved };
                if self.original.is_empty() {
                    return self.action(ui, paths, args, session, binary, "defaults");
                }
                ensure!(valid(&self.original), "invalid draft");
                self.menu(ui, session)?;
            }
            "models" | "defaults" | "prompt-model" => {
                let config = super::super::model_settings::current(paths, args)?;
                let mut ids = i_services::model_caps::prompt_models(paths, &config, args);
                if config["provider"]["managed_connection"] == "chatgpt" && ids.is_empty() {
                    ids.extend(["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-luna"].map(String::from));
                }
                if let Ok(id) = env::var("I_PROMPT_MODEL") {
                    ids.insert(0, id);
                }
                let save = key != "models";
                let prefix = if save { "save:" } else { "pick:" };
                let local = prefs.read(self.scope)?;
                let inherit = local.is_none() && self.scope != Scope::User;
                let selected = local.clone().unwrap_or_default();
                if !selected.is_empty() && !ids.contains(&selected) {
                    ids.insert(0, selected.clone());
                }
                let chat = current()?;
                let mut rows = vec![(
                    format!("[{}] {} · {}", self.scope.label(), L["current"], chat),
                    prefix.to_owned(),
                )];
                if self.scope != Scope::User {
                    let id = prefs.inherited(self.scope)?;
                    let source = if id.is_empty() { &chat } else { &id };
                    let origin =
                        if self.scope == Scope::Session && prefs.read(Scope::Project)?.is_some() {
                            Scope::Project.label()
                        } else if prefs.read(Scope::User)?.is_some() {
                            Scope::User.label()
                        } else {
                            &L["current"]
                        };
                    rows.insert(
                        0,
                        (
                            format!(
                                "[{}] {} · {source} · {origin}",
                                self.scope.label(),
                                crate::labels::UI.inherit_context
                            ),
                            if save { "inherit" } else { "pick-inherit" }.into(),
                        ),
                    );
                }
                for id in ids {
                    if valid_model(&id) {
                        rows.push((id.clone(), format!("{prefix}{id}")));
                    }
                }
                let index = if inherit {
                    0
                } else {
                    rows.iter()
                        .position(|(_, key)| key.strip_prefix(prefix) == Some(selected.as_str()))
                        .unwrap_or_default()
                };
                rows[index].0.insert_str(0, "✓ ");
                if save && self.scope == Scope::Session && local.is_some() {
                    let name = if selected.is_empty() {
                        &L["current"]
                    } else {
                        &selected
                    };
                    for (target, key) in
                        [(Scope::User, "copy-user"), (Scope::Project, "copy-project")]
                    {
                        rows.insert(
                            index + 1,
                            (
                                format!(
                                    "{} {} · {name}",
                                    crate::labels::UI.apply_to,
                                    target.label()
                                ),
                                format!("{key}:{selected}"),
                            ),
                        );
                    }
                }
                if key == "prompt-model" {
                    for (_, action) in &mut rows {
                        action.insert_str(0, "prompt:");
                    }
                    let back = crate::labels::UI
                        .config
                        .get("back")
                        .map_or("‹ Categories", String::as_str);
                    rows.insert(0, (back.into(), "back".into()));
                    rows.insert(0, (self.scope.header(), "scope".into()));
                    ui.open_picker(PickerKind::Config, rows, index + 2)?;
                } else {
                    ui.open_picker(PickerKind::Improve, rows, index)?;
                }
            }
            "apply" => {
                ensure!(
                    !self.result.is_empty() && ui.draft_text() == self.original,
                    "draft changed"
                );
                ui.apply_draft(&self.result)?;
                self.undo = Some((
                    session.into(),
                    std::mem::take(&mut self.result),
                    std::mem::take(&mut self.original),
                ));
            }
            "undo" => {
                if let Some((path, text, original)) = self.undo.take()
                    && path == session
                    && text == ui.draft_text()
                {
                    ui.apply_draft(&original)?;
                }
                self.cancel();
            }
            "improve" | "polish" | "structure" | "retry" => {
                ensure!(
                    self.original == ui.draft_text()
                        && valid(&self.original)
                        && !self.model.is_empty(),
                    "invalid draft"
                );
                if key != "retry" {
                    self.mode = key.into();
                }
                self.result.clear();
                let mut command = Command::new(binary);
                for flag in [
                    "--config",
                    "--plugins",
                    "--protocol",
                    "--base-url",
                    "--api-key-env",
                    "--dir",
                    "-C",
                ] {
                    if let Some(value) = option(args, flag) {
                        command.arg(format!("{flag}={value}"));
                    }
                }
                let child = command
                    .arg("--improve-draft")
                    .arg(&self.mode)
                    .arg(format!("--model={}", self.model))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .group_spawn()?;
                let (sender, output) = mpsc::sync_channel(1);
                let mut job = Job {
                    child,
                    output,
                    started: Instant::now(),
                };
                let mut input = job.child.inner().stdin.take().context("missing input")?;
                let output = job.child.inner().stdout.take().context("missing output")?;
                let text = self.original.clone();
                thread::Builder::new().spawn(move || {
                    let _ = sender.send((|| {
                        input.write_all(text.as_bytes())?;
                        drop(input);
                        let mut reply = String::new();
                        output.take(65537).read_to_string(&mut reply)?;
                        Ok(reply)
                    })());
                })?;
                self.job = Some(job);
                ui.open_picker(
                    PickerKind::Improve,
                    vec![(
                        format!("{} {} · Esc", L["busy"], self.model),
                        "cancel".into(),
                    )],
                    0,
                )?;
            }
            _ if key.starts_with("prompt:") => {
                let action = &key["prompt:".len()..];
                let (target, id) = match action.split_once(':') {
                    Some(("save", id)) => (self.scope, Some(id)),
                    Some(("copy-project", id)) if self.scope == Scope::Session => {
                        (Scope::Project, Some(id))
                    }
                    Some(("copy-user", id)) if self.scope == Scope::Session => {
                        (Scope::User, Some(id))
                    }
                    None if action == "inherit" => (self.scope, None),
                    _ => anyhow::bail!("Unknown prompt preference"),
                };
                prefs.save(target, id)?;
                return self.action(ui, paths, args, session, binary, "prompt-model");
            }
            _ if self.scope == Scope::Session
                && (key.starts_with("copy-project:") || key.starts_with("copy-user:")) =>
            {
                let (action, id) = key.split_once(':').unwrap();
                let target = if action == "copy-project" {
                    Scope::Project
                } else {
                    Scope::User
                };
                prefs.save(target, Some(id))?;
                self.cancel();
            }
            _ if key.starts_with("save:")
                || key.starts_with("pick:")
                || matches!(key, "inherit" | "pick-inherit") =>
            {
                let id = key.split_once(':').map(|(_, id)| id);
                let changed = prefs.read(self.scope)?.as_deref() != id;
                prefs.save(self.scope, id)?;
                if key.starts_with("save:") || key == "inherit" {
                    self.cancel();
                    if self.scope == Scope::Session && id.is_some() && changed {
                        return self.action(ui, paths, args, session, binary, "defaults");
                    }
                } else {
                    let id = match id {
                        Some(id) => id.to_owned(),
                        None => prefs.inherited(self.scope)?,
                    };
                    self.model = if id.is_empty() { current()? } else { id };
                    self.menu(ui, session)?;
                }
            }
            _ => self.cancel(),
        }
        Ok(())
    }

    pub fn poll(&mut self, ui: &mut Ui) -> Result<()> {
        let Some(job) = self.job.as_mut() else {
            return Ok(());
        };
        if ui.picker_kind() != Some(PickerKind::Improve) || ui.draft_text() != self.original {
            self.cancel();
            return Ok(());
        }
        ensure!(job.started.elapsed() < Duration::from_secs(90), "timeout");
        let Some(status) = job.child.try_wait()? else {
            return Ok(());
        };
        ensure!(status.success(), "draft failed");
        self.result = match job.output.try_recv() {
            Ok(text) => text?,
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        self.job = None;
        ensure!(
            valid(&self.result) && markers(&self.result) == markers(&self.original),
            "invalid response"
        );
        ui.preview_draft(&self.result)?;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn finish(editor: &mut Editor, ui: &mut Ui) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(4);
        while editor.working() {
            ensure!(Instant::now() < deadline, "fixture did not finish");
            editor.poll(ui)?;
            thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    #[test]
    fn cancelling_a_live_rewrite_stops_the_worker_and_discards_the_preview() -> Result<()> {
        use nix::fcntl::{FcntlArg, OFlag, fcntl};

        // Keep stdin open outside the job: the child cannot finish by racing
        // the cancellation or simply because the job dropped its handles.
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .group_spawn()?;
        let mut input = child.inner().stdin.take().unwrap();
        let mut output = child.inner().stdout.take().unwrap();
        input.write_all(b"ready")?;
        let mut ready = [0; 5];
        output.read_exact(&mut ready)?;
        assert_eq!(&ready, b"ready");
        fcntl(&output, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        let mut editor = Editor {
            job: Some(Job {
                child,
                output: mpsc::channel().1,
                started: Instant::now(),
            }),
            original: "draft".into(),
            result: "stale".into(),
            ..Editor::default()
        };
        editor.cancel();
        assert!(!editor.working());
        assert!(editor.original.is_empty() && editor.result.is_empty());
        assert_eq!(output.read(&mut ready)?, 0, "worker still owns stdout");
        drop(input);
        Ok(())
    }

    #[test]
    fn rewrites_require_a_current_preview_and_never_replace_edits_on_failure() -> Result<()> {
        super::super::flow_tests::isolated(None, rewrite_flow, |_| {})
    }

    fn rewrite_flow() -> Result<()> {
        fs::write(
            "fixture.json",
            r#"{"model":"chat","provider":{"managed_connection":"chatgpt"}}"#,
        )?;
        fs::write(
            "rewrite",
            r#"#!/bin/sh
printf '%s\n' "$@" > args
IFS= read -r draft || :
case "$draft" in
  fail) exit 7 ;;
  command) printf '  /exit' ;;
  swap*) printf 'swap [Image #2] [Image #1]' ;;
  *) printf 'Revised: %s' "$draft" ;;
esac
"#,
        )?;
        fs::set_permissions("rewrite", fs::Permissions::from_mode(0o700))?;
        let paths = AppPaths::desktop()?;
        let session = Path::new("session.json");
        let args = ["--config=fixture.json", "--allow-all", "--model=chat"].map(String::from);
        let mut editor = Editor::new(&env::current_dir()?);
        let mut ui = Ui::new(statusline::ScreenMode::Fullscreen)?;
        let act = |editor: &mut Editor, ui: &mut Ui, key: &str| {
            ui.close_picker()?;
            editor.action(ui, &paths, &args, session, "./rewrite", key)
        };
        act(&mut editor, &mut ui, "open")?;
        act(&mut editor, &mut ui, "prompt:copy-project:offline")?;
        act(&mut editor, &mut ui, "prompt:save:other")?;
        assert!(ui.picker_kind() == Some(PickerKind::Config));
        let original = "Describe [Image #1]";
        ui.apply_draft(original)?;
        act(&mut editor, &mut ui, "open")?;
        assert_eq!(editor.model, "other");
        act(&mut editor, &mut ui, "models")?;
        act(&mut editor, &mut ui, "pick-inherit")?;
        assert_eq!(editor.model, "offline");
        for key in ["polish", "retry"] {
            act(&mut editor, &mut ui, key)?;
            finish(&mut editor, &mut ui)?;
            assert!(ui.picker_kind() == Some(PickerKind::Preview));
            assert_eq!(ui.draft_text(), original);
            assert_eq!(
                fs::read_to_string("args")?,
                "--config=fixture.json\n--improve-draft\npolish\n--model=offline\n"
            );
        }
        act(&mut editor, &mut ui, "apply")?;
        assert_eq!(ui.draft_text(), "Revised: Describe [Image #1]");
        act(&mut editor, &mut ui, "open")?;
        act(&mut editor, &mut ui, "undo")?;
        assert_eq!(ui.draft_text(), original);

        for (draft, error) in [
            ("fail", "draft failed"),
            ("command", "invalid response"),
            ("swap [Image #1] [Image #2]", "invalid response"),
        ] {
            ui.apply_draft(draft)?;
            act(&mut editor, &mut ui, "open")?;
            act(&mut editor, &mut ui, "structure")?;
            assert_eq!(finish(&mut editor, &mut ui).unwrap_err().to_string(), error);
            assert!(ui.picker_kind() != Some(PickerKind::Preview));
            editor.cancel(); // Same cleanup as the console's poll error path.
            assert!(act(&mut editor, &mut ui, "apply").is_err());
            assert_eq!(ui.draft_text(), draft);
        }
        for state in ["closed", "edited", "previewed"] {
            ui.apply_draft(original)?;
            act(&mut editor, &mut ui, "open")?;
            act(&mut editor, &mut ui, "improve")?;
            match state {
                "closed" => ui.close_picker()?,
                "edited" => ui.apply_draft("manual")?,
                _ => {
                    finish(&mut editor, &mut ui)?;
                    ui.apply_draft("manual")?;
                }
            }
            editor.poll(&mut ui)?;
            assert!(!editor.working());
            assert!(act(&mut editor, &mut ui, "apply").is_err());
            assert_eq!(
                ui.draft_text(),
                if state == "closed" {
                    original
                } else {
                    "manual"
                }
            );
        }
        fs::remove_file("args")?;
        for draft in ["  /exit", "!echo test", " "] {
            ui.apply_draft(draft)?;
            assert!(act(&mut editor, &mut ui, "open").is_err());
            assert!(act(&mut editor, &mut ui, "improve").is_err());
            assert_eq!(ui.draft_text(), draft);
        }
        assert!(!Path::new("args").exists() && !session.exists());
        Ok(())
    }
}
