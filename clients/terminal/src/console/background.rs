use super::*;

const TAIL: usize = 16384;

#[derive(Default)]
pub(super) struct Terminals {
    jobs: VecDeque<Job>,
    next: u64,
}

struct Job {
    id: u64,
    label: String,
    child: Option<GroupChild>,
    status: String,
    tail: Arc<Mutex<VecDeque<u8>>>,
}

impl Job {
    fn stop(&mut self) -> Result<()> {
        let child = self.child.as_mut().context("already exited")?;
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
        self.child = None;
        self.status = "stopped".into();
        Ok(())
    }

    fn describe(&self) -> String {
        format!("#{} {} · {}", self.id, self.status, self.label)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn capture(mut pipe: impl Read + Send + 'static, tail: Arc<Mutex<VecDeque<u8>>>) -> Result<()> {
    thread::Builder::new().spawn(move || {
        let mut bytes = [0; 4096];
        while let Ok(n) = pipe.read(&mut bytes) {
            if n == 0 {
                break;
            }
            let mut buffer = tail.lock().unwrap();
            let trim = (buffer.len() + n).saturating_sub(TAIL);
            buffer.drain(..trim);
            buffer.extend(&bytes[..n]);
        }
    })?;
    Ok(())
}

fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}

impl Terminals {
    pub(super) fn count(&self) -> usize {
        self.jobs.iter().filter(|job| job.child.is_some()).count()
    }

    pub(super) fn poll(&mut self) -> Result<Vec<String>> {
        let mut events = Vec::new();
        for job in &mut self.jobs {
            if let Some(child) = &mut job.child
                && let Some(exit) = child.try_wait()?
            {
                job.child = None;
                job.status = exit.to_string();
                events.push(job.describe());
            }
        }
        Ok(events)
    }

    pub(super) fn command(&mut self, workspace: &Path, arg: &str) -> Result<String> {
        if matches!(arg, "" | "list") {
            return Ok(if self.jobs.is_empty() {
                "No background terminals. /bg run COMMAND (local, unsandboxed)".into()
            } else {
                self.jobs
                    .iter()
                    .map(Job::describe)
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        if let Some(script) = arg
            .strip_prefix("run ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ensure!(
                self.count() < 8,
                "eight background terminals already running"
            );
            #[cfg(windows)]
            let mut cmd = Command::new("cmd.exe");
            #[cfg(windows)]
            cmd.args(["/D", "/S", "/C", script]);
            #[cfg(not(windows))]
            let mut cmd = Command::new("/bin/sh");
            #[cfg(not(windows))]
            cmd.args(["-c", script]);
            let child = cmd
                .current_dir(workspace)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .group_spawn()?;
            self.next += 1;
            let mut job = Job {
                id: self.next,
                label: printable(script.lines().next().unwrap())
                    .chars()
                    .take(100)
                    .collect(),
                child: Some(child),
                status: "running".into(),
                tail: Default::default(),
            };
            let process = job.child.as_mut().unwrap().inner();
            capture(process.stdout.take().unwrap(), job.tail.clone())?;
            capture(process.stderr.take().unwrap(), job.tail.clone())?;
            if self.jobs.len() >= 16 {
                let index = self
                    .jobs
                    .iter()
                    .position(|job| job.child.is_none())
                    .unwrap();
                self.jobs.remove(index);
            }
            let description = job.describe();
            self.jobs.push_back(job);
            return Ok(description);
        }
        let (action, id) = arg
            .split_once(' ')
            .context("/bg run COMMAND | list | tail ID | stop ID")?;
        let id = id.trim().trim_start_matches('#').parse::<u64>()?;
        let job = self
            .jobs
            .iter_mut()
            .find(|job| job.id == id)
            .context("unknown terminal")?;
        match action {
            "tail" => {
                let mut tail = job.tail.lock().unwrap();
                Ok(format!(
                    "{}\n{}",
                    job.describe(),
                    printable(&String::from_utf8_lossy(tail.make_contiguous()))
                ))
            }
            "stop" => {
                job.stop()?;
                Ok(job.describe())
            }
            _ => anyhow::bail!("/bg run COMMAND | list | tail ID | stop ID"),
        }
    }
}
