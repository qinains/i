//! Offline workers use a bounded, ordered JSON-lines protocol. No host paths,
//! credentials, session state, shell, tool calls or model text go over the pipe.
use super::*;
use i_services::fleet::{Lease, Pulse};
pub(super) mod delegate;
pub(super) mod dispatch_state;
pub(super) mod evidence;
pub(super) mod execution;
mod patches;
pub(crate) mod route;
#[cfg(test)]
mod tests;
pub(super) mod threads;
use std::io::{BufReader, Read};
use std::process::Child;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn frame(input: &mut impl BufRead) -> Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    if input.take(16384).read_until(b'\n', &mut bytes)? == 0 {
        return Ok(None);
    }
    ensure!(bytes.last() == Some(&b'\n'), "invalid worker frame");
    Ok(Some(bytes))
}

pub(super) fn worker() -> Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    while let Some(bytes) = frame(&mut input)? {
        let batch: Vec<(String, Vec<i64>)> = serde_json::from_slice(&bytes)?;
        ensure!((1..=32).contains(&batch.len()), "invalid batch");
        let mut replies = Vec::new();
        for (route, values) in batch {
            ensure!((1..=3).contains(&values.len()), "invalid payload");
            let result = match route.as_str() {
                "mock-a" if values.len() == 1 => values[0],
                "mock-b" | "exam-a" | "exam-b" if route != "mock-b" || values.len() > 1 => values
                    .into_iter()
                    .try_fold(0i64, i64::checked_add)
                    .context("overflow")?,
                _ => bail!("unknown route"),
            };
            replies.push(result);
        }
        writeln!(out, "{}", serde_json::to_string(&replies)?)?;
        out.flush()?;
    }
    Ok(())
}

struct Process {
    child: Child,
    requests: mpsc::SyncSender<Vec<u8>>,
    replies: mpsc::Receiver<Result<Vec<i64>>>,
}
impl Drop for Process {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Process {
    fn new() -> Result<Self> {
        Self::spawn("--fleet-offline-worker")
    }
    fn spawn(mode: &str) -> Result<Self> {
        let child = Command::new(env::current_exe()?)
            .env_clear()
            .current_dir(env::temp_dir())
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Self::attach(child)
    }
    fn attach(mut child: Child) -> Result<Self> {
        let mut reader = BufReader::new(child.stdout.take().context("missing worker stdout")?);
        let mut stdin = child.stdin.take().context("missing worker stdin")?;
        let (requests, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let (tx, replies) = mpsc::sync_channel(1);
        // Bound both pipe directions: even a stalled write must not block supervision.
        std::thread::spawn(move || {
            while let Ok(bytes) = rx.recv() {
                let result = (|| -> Result<Vec<i64>> {
                    stdin.write_all(&bytes)?;
                    stdin.flush()?;
                    Ok(serde_json::from_slice(
                        &frame(&mut reader)?.context("worker disconnected; do not replay")?,
                    )?)
                })();
                let failed = result.is_err();
                if tx.send(result).is_err() || failed {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            requests,
            replies,
        })
    }
    fn call(
        &mut self,
        batch: &[Lease],
        pulse: Pulse<'_>,
        interval: Duration,
        timeout: Duration,
    ) -> Result<Vec<i64>> {
        let request = batch
            .iter()
            .map(|l| (&l.route, &l.input))
            .collect::<Vec<_>>();
        self.exchange(serde_json::to_vec(&request)?, pulse, interval, timeout)
    }
    fn exchange(
        &mut self,
        mut bytes: Vec<u8>,
        pulse: Pulse<'_>,
        interval: Duration,
        timeout: Duration,
    ) -> Result<Vec<i64>> {
        bytes.push(b'\n');
        self.requests
            .try_send(bytes)
            .map_err(|_| anyhow::anyhow!("worker unavailable; do not replay"))?;
        let start = Instant::now();
        loop {
            let left = timeout.saturating_sub(start.elapsed());
            ensure!(!left.is_zero(), "worker timeout; do not replay");
            match self.replies.recv_timeout(interval.min(left)) {
                Ok(reply) => {
                    ensure!(start.elapsed() < timeout, "worker timeout; do not replay");
                    return reply;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("worker disconnected; do not replay")
                }
                Err(mpsc::RecvTimeoutError::Timeout) if start.elapsed() < timeout => pulse()?,
                Err(_) => bail!("worker timeout; do not replay"),
            }
        }
    }
}
pub(super) fn run(count: i64, pricing: [i64; 3], limits: [i64; 2]) -> Result<Value> {
    with_process_count(i_services::fleet::simulate_limited(
        count, pricing, limits, executor,
    )?)
}
pub(super) fn run_evaluated(count: i64, budget: i64, pattern: i64) -> Result<Value> {
    with_process_count(i_services::fleet::simulate_evaluated(
        count, budget, pattern, executor,
    )?)
}
fn executor(_: usize) -> Result<impl FnMut(&[Lease], Pulse<'_>) -> Result<Vec<i64>> + Send> {
    let mut process = Process::new()?;
    Ok(move |batch: &[Lease], pulse: Pulse<'_>| {
        process.call(
            batch,
            pulse,
            Duration::from_secs(15),
            Duration::from_secs(120),
        )
    })
}
fn with_process_count(mut report: Value) -> Result<Value> {
    report["worker_processes"] = json!(
        report["workers"]
            .as_array()
            .context("missing worker totals")?
            .len()
    );
    Ok(report)
}

pub(super) struct TurnRoute<'a> {
    pub root: &'a Path,
    pub session: Option<&'a Path>,
    pub task: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub provider: &'a str,
    pub effort: &'a str,
    pub manual: bool,
    pub vision: bool,
    pub output: usize,
}
pub(super) struct PendingPin {
    session: PathBuf,
    file: PathBuf,
    expected: Option<String>,
    selected: String,
}

fn read_pin(file: &Path) -> Result<Option<String>> {
    ensure!(!file.is_symlink(), "invalid fleet pin");
    if !file.try_exists()? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(
        &i_session::state::read_bounded(file, 256)?,
    )?))
}

impl PendingPin {
    pub(super) fn commit(self, lock: &session_lock::SessionLock) -> Result<()> {
        ensure!(
            lock.path() == self.session,
            "fleet requires the canonical session path"
        );
        ensure!(
            !self.file.parent().unwrap().is_symlink(),
            "invalid fleet pin directory"
        );
        let _guard = i_session::state::Lock::acquire(&self.file.with_extension("lock"))?;
        ensure!(
            read_pin(&self.file)? == self.expected,
            "fleet pin changed before session lock; review selection"
        );
        if self.expected.as_ref() != Some(&self.selected) {
            i_session::state::atomic(&self.file, &json!(self.selected))?;
        }
        Ok(())
    }
}

impl TurnRoute<'_> {
    pub fn select(
        &self,
        model: &mut String,
        resources: &mut task_usage::ResourcePolicy,
    ) -> Result<(Option<PendingPin>, Option<delegate::Grant>)> {
        use i_services::fleet::settings::Settings;
        let settings = config_dir()
            .map(|dir| Settings::load(&dir))
            .transpose()?
            .flatten();
        let Some(settings) = settings else {
            ensure!(self.task.is_none(), "fleet.json required");
            return Ok((None, None));
        };
        let paths = i_services::paths::AppPaths::desktop()?;
        let grant = delegate::Grant::resolve(&settings, self)?;
        let pin = self.select_with(settings, &paths, model, resources)?;
        Ok((pin, grant))
    }
    fn select_with(
        &self,
        settings: i_services::fleet::settings::Settings,
        paths: &i_services::paths::AppPaths,
        model: &mut String,
        resources: &mut task_usage::ResourcePolicy,
    ) -> Result<Option<PendingPin>> {
        use i_services::fleet::policy::{Layer, Need, Strategy, choose};
        let task: Layer = self
            .task
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let policy = settings.resolve(self.root, self.session, &task)?;
        if settings.global.routing != Some(true) {
            ensure!(task.routing != Some(true), "automatic routing not granted");
            return Ok(None);
        }
        let scope = self
            .scope
            .context("no verified model catalog for fleet routing")?;
        ensure!(
            matches!(self.provider, "chatgpt" | "claude" | "deepseek"),
            "automatic routing requires a private catalog scope"
        );
        resources.constrain_fleet(policy.requests, policy.micros)?;
        let output = u64::try_from(self.output)?;
        let context = policy
            .context_tokens
            .checked_add(output)
            .context("context overflow")?;
        let mut models = Vec::new();
        for (key, name) in &settings.models {
            if !policy.allow.contains(key) {
                continue;
            }
            let mut item = i_services::model_evaluation::fleet_profile_for(
                paths,
                scope,
                self.provider,
                name,
                self.effort,
                if policy.evaluation
                    && policy.routing
                    && !self.manual
                    && policy.strategy != Strategy::Manual
                {
                    policy.work
                } else {
                    None
                },
            )?;
            if item.key != *key || !item.fresh {
                continue;
            }
            item.authorized = true;
            item.private_allowed = true; // Explicit per-profile grant, same connection only.
            item.cost_micros = resources.fleet_quote(name, policy.context_tokens, output);
            models.push(item);
        }
        // A persistent pin is separate from the session snapshot and journal. Never
        // silently reroute a live context when its version, grant, or scope changes.
        let mut pin = None;
        let mut pin_path = None;
        if let Some(session) = self.session {
            let dir = paths.data_dir.join("fleet-pins");
            ensure!(!dir.is_symlink(), "invalid fleet pin directory");
            fs::create_dir_all(&dir)?;
            let mut hash = sha2::Sha256::new();
            hash.update(self.root.as_os_str().as_encoded_bytes());
            hash.update([0]);
            hash.update(std::path::absolute(session)?.as_os_str().as_encoded_bytes());
            let file = dir.join(format!("{:x}.json", hash.finalize()));
            let expected = read_pin(&file)?;
            pin = expected.clone();
            if pin.is_none() && session.try_exists()? && !self.manual {
                pin = Some(
                    models
                        .iter()
                        .find(|m| m.model == *model)
                        .context("existing session requires an authorized current model")?
                        .key
                        .clone(),
                );
            }
            pin_path = Some((std::path::absolute(session)?, file, expected));
        }
        // A disabled ranker does not turn the configured fallback into an
        // explicit switch. Revalidate an existing pin even in manual mode.
        let manual = if self.manual
            || (pin.is_none() && (!policy.routing || policy.strategy == Strategy::Manual))
        {
            Some(
                models
                    .iter()
                    .find(|m| m.model == *model)
                    .context("manual model not authorized for this fleet")?
                    .key
                    .as_str(),
            )
        } else {
            None
        };
        let need = Need {
            tools: true,
            vision: self.vision,
            context,
            manual,
            pinned: pin.as_deref(),
            private: true,
            ..Default::default()
        };
        let (chosen, why) = choose(&policy, &need, &models)?;
        model.clone_from(&chosen.model);
        eprintln!("[fleet · {} · {} · {}]", self.provider, model, why);
        Ok(pin_path.map(|(session, file, expected)| PendingPin {
            session,
            file,
            expected,
            selected: chosen.key.clone(),
        }))
    }
}
