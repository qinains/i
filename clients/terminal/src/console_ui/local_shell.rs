use super::*;
use command_group::{CommandGroup, GroupChild};
use std::{
    path::Path,
    process::{Command, Stdio},
};

const LIMIT: usize = 64 * 1024;

pub(super) struct Job {
    child: GroupChild,
    output: mpsc::Receiver<io::Result<String>>,
    result: Option<String>,
}

fn capture(mut pipe: impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    pipe.by_ref().take(LIMIT as u64).read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if io::copy(&mut pipe, &mut io::sink())? > 0 {
        text.push_str("\n[output truncated at 64 KiB]");
    }
    Ok(text)
}

impl Job {
    fn start(workspace: &Path, script: &str, wake: Wake) -> io::Result<Self> {
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt;
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/D", "/S", "/C"])
                .raw_arg(format!("\"{script}\""));
            cmd
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", script]);
            cmd
        };
        let (reader, writer) = io::pipe()?;
        let (tx, output) = mpsc::channel();
        let child = command
            .current_dir(workspace)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .group_spawn()?;
        let job = Self {
            child,
            output,
            result: None,
        };
        thread::Builder::new()
            .name("i-local-output".into())
            .spawn(move || {
                let _ = tx.send(capture(reader));
                wake.signal();
            })?;
        Ok(job)
    }

    fn poll(&mut self) -> io::Result<Option<(String, String)>> {
        if self.result.is_none() {
            self.result = match self.output.try_recv() {
                Ok(result) => Some(result?),
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(_) => return Err(io::Error::other("local output interrupted")),
            };
        }
        Ok(self.child.try_wait()?.map(|status| {
            let body = self.result.take().unwrap();
            (
                format!("Local shell · {status}"),
                if body.is_empty() {
                    "[no output]".into()
                } else {
                    body
                },
            )
        }))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Ui {
    // Keep both the command and its output out of Input::Line, Share and the turn log.
    pub(super) fn run_local(&mut self) -> io::Result<()> {
        if !self.is_interactive()
            || self.editor.approval_pending
            || !matches!(
                self.picker_kind(),
                None | Some(PickerKind::Inspect | PickerKind::Usage)
            )
        {
            return self.note("[local command not sent; finish the active prompt first]");
        }
        if self.local_shell.is_some() {
            return self.inspect("Local shell", "Already running. Esc stops it.");
        }
        if !self.images.is_empty() {
            return self.inspect(
                "Local shell",
                "Remove attachments before running a command.",
            );
        }
        let line = self.editor.submit_with_images(&[]).0;
        let script = line.strip_prefix('!').unwrap_or("").trim();
        if script.is_empty() || script.contains(['\n', '\r', '\0']) {
            return self.inspect("Local shell", "Use !COMMAND on one line, e.g. !ls");
        }
        let Some(workspace) = &self.editor.workspace else {
            return self.inspect("Local shell", "Workspace unavailable.");
        };
        match Job::start(workspace, script, self.wake.clone()) {
            Ok(job) => {
                self.local_shell = Some(job);
                self.inspect("Local shell", "Running · Esc stops")
            }
            Err(error) => self.inspect("Local shell", &error.to_string()),
        }
    }

    pub(super) fn poll_local(&mut self) -> io::Result<()> {
        let Some(job) = &mut self.local_shell else {
            return Ok(());
        };
        let (title, body) = match job.poll() {
            Ok(None) => return Ok(()),
            Ok(Some(result)) => result,
            Err(error) => ("Local shell".into(), error.to_string()),
        };
        self.local_shell = None;
        if self.picker_kind() == Some(PickerKind::Inspect) && !self.editor.approval_pending {
            self.inspect(&title, &body)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
#[test]
fn pending_local_output_cannot_replace_a_new_approval() -> anyhow::Result<()> {
    isolated_screen(|ui| {
        // Hold the pipe open so neither poll depends on when the child is scheduled.
        let child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .group_spawn()?;
        let (tx, output) = mpsc::channel();
        ui.local_shell = Some(Job {
            child,
            output,
            result: None,
        });
        ui.inspect("Local shell", "Running")?;
        ui.poll_local()?;
        assert!(ui.local_shell.as_ref().unwrap().result.is_none());
        tx.send(Ok("private output".into()))?;
        ui.poll_local()?;
        let job = ui.local_shell.as_mut().unwrap();
        assert_eq!(job.result.as_deref(), Some("private output"));
        ui.editor.approval_pending = true;
        let before = ui.picker.as_ref().unwrap().options.clone();
        drop(job.child.inner().stdin.take());
        assert!(job.child.wait()?.success());
        ui.poll_local()?;
        assert!(ui.local_shell.is_none());
        assert_eq!(ui.picker.as_ref().unwrap().options, before);
        assert!(ui.editor.approval_pending && ui.pending.is_empty());
        Ok(())
    })
}

#[test]
fn local_capture_is_bounded_and_drains_excess() {
    let data = vec![b'x'; LIMIT + 123];
    let mut pipe = data.as_slice();
    let text = capture(&mut pipe).unwrap();
    assert!(text.ends_with("[output truncated at 64 KiB]"));
    assert!(pipe.is_empty());
}
