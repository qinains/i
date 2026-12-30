//! Opt-in local graphs. Work crosses the process boundary as data, never a command.
use super::*;
pub(super) use i_services::fleet::coordinator::{check_goal, goal_binding};
use i_services::fleet::{
    coordinator::{Access, parent_session, permit, valid},
    graph::{Graph, LocalTask, Plan, Task, Ticket},
};
use i_session::state;

mod pool;
mod runner;
#[cfg(test)]
mod tests;

pub(crate) fn local_worker() -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let mut frame = Vec::new();
        if input
            .by_ref()
            .take(8 * 1024 * 1024)
            .read_until(b'\n', &mut frame)?
            == 0
        {
            return Ok(());
        }
        ensure!(frame.last() == Some(&b'\n'), "invalid local frame");
        let jobs: Vec<LocalTask> = serde_json::from_slice(&frame)?;
        ensure!((1..=32).contains(&jobs.len()), "invalid batch");
        let answers = jobs
            .iter()
            .map(LocalTask::compute)
            .collect::<Result<Vec<_>>>()?;
        writeln!(output, "{}", serde_json::to_string(&answers)?)?;
        output.flush()?;
    }
}

pub(super) fn origin(parent: &Path, workspace: &Path) -> Result<Value> {
    let index = i_session::session_log::index::Index::shared(parent, Some(workspace))?;
    let end = index.len();
    let anchor = end
        .checked_sub(1)
        .and_then(|i| index.message_id(i))
        .context("missing stable checkpoint")?;
    let name = parent
        .file_stem()
        .and_then(|v| v.to_str())
        .context("invalid parent")?;
    Ok(json!({"parent":name,"through":end,"anchor":anchor,
        "session_id":i_session::steering::session_id(parent)?}))
}

fn local(
    path: &Path,
    cap: i64,
    runner: Option<(i64, &str)>,
    allowed: &(impl Fn() -> Result<Option<state::Lock>> + Sync),
) -> Result<(Vec<usize>, usize, Vec<Value>)> {
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4)
        .min(cap as usize);
    // Opening a graph itself takes a writer transaction. Finish starting the
    // whole pool before a fast worker can begin draining the ready queue.
    let pool = (0..workers)
        .map(|_| {
            let graph = Graph::open(path)?;
            if let Some((generation, token)) = runner {
                graph.check_runner(generation, token)?;
            }
            Ok((graph, Process::spawn("--fleet-local-worker")?))
        })
        .collect::<Result<Vec<_>>>()?;
    let writers = tokio::sync::Mutex::new(());
    std::thread::scope(|scope| {
        let handles = pool
            .into_iter()
            .enumerate()
            .map(|(i, (mut graph, mut process))| {
                let writers = &writers;
                let prefix =
                    runner.map_or_else(|| "local".to_owned(), |(g, _)| format!("runner-{g}"));
                scope.spawn(move || {
                    drain_local(
                        &mut graph,
                        &format!("{prefix}-{}-{i}", std::process::id()),
                        workers as i64,
                        writers,
                        allowed,
                        |tasks, pulse| {
                            process.exchange(
                                serde_json::to_vec(tasks)?,
                                pulse,
                                Duration::from_secs(10),
                                Duration::from_secs(90),
                            )
                        },
                    )
                })
            })
            .collect::<Vec<_>>();
        let counts = handles
            .into_iter()
            .map(|h| {
                h.join()
                    .map_err(|_| anyhow::anyhow!("local worker failed"))?
            })
            .collect::<Result<Vec<_>>>()?;
        let (counts, metrics) = counts.into_iter().unzip();
        Ok((counts, workers, metrics))
    })
}

fn drain_local<Guard>(
    graph: &mut Graph,
    worker: &str,
    workers: i64,
    writers: &tokio::sync::Mutex<()>,
    allowed: impl Fn() -> Result<Guard>,
    execute: impl FnMut(&[LocalTask], Pulse<'_>) -> Result<Vec<i64>>,
) -> Result<(usize, Value)> {
    let waited = std::cell::Cell::new(Duration::ZERO);
    let count = graph.drain_shared(
        worker,
        32,
        workers,
        || {
            // Dedicated OS threads only. Queue FIFO before taking Goal locks;
            // drain drops both guards before worker I/O or waiting for work.
            let start = Instant::now();
            let turn = writers.blocking_lock();
            waited.set(waited.get() + start.elapsed());
            Ok((allowed()?, turn))
        },
        execute,
    )?;
    let mut metrics = graph.metrics();
    metrics["writer_queue_us"] = json!(waited.get().as_micros());
    Ok((count, metrics))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    ticket: Ticket,
    answer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Steering {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expansion {
    ticket: Ticket,
    tasks: Vec<Task>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Receipt {
    Answer(Submission),
    Split(Expansion),
}
fn input<T: serde::de::DeserializeOwned>(reader: impl Read) -> Result<T> {
    let mut bytes = Vec::new();
    reader.take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536, "worker receipt too large");
    Ok(serde_json::from_slice(&bytes)?)
}

// One outstanding ticket per pipe. Free-form output requires a separate
// decision by the trusted local coordinator, never a flag in the reply.
fn stream(
    graph: &mut Graph,
    worker: &str,
    mut input: impl BufRead,
    access: &Access<'_>,
) -> Result<Value> {
    let mut output = io::stdout().lock();
    let mut received = 0u64;
    let mut pending = None;
    loop {
        let next = match pending.take() {
            Some(work) => Some(work),
            None => graph.pull_stream(worker, Duration::from_millis(250), access)?,
        };
        let Some(work) = next else {
            return Ok(
                json!({"received":received, "availability":graph.availability()?,
                "metrics":graph.metrics()}),
            );
        };
        writeln!(output, "{work}")?;
        output.flush()?;
        let mut bytes = Vec::new();
        input.by_ref().take(65537).read_until(b'\n', &mut bytes)?;
        ensure!(
            bytes.len() <= 65536 && bytes.last() == Some(&b'\n'),
            "worker disconnected; do not replay"
        );
        let msg: Receipt = serde_json::from_slice(&bytes)?;
        let ticket = match &msg {
            Receipt::Answer(s) => &s.ticket,
            Receipt::Split(s) => &s.ticket,
        };
        ensure!(json!(ticket) == work["ticket"], "unexpected receipt");
        match msg {
            Receipt::Answer(s) => {
                pending = graph.answer_stream(s.ticket, &s.answer, access)?;
            }
            Receipt::Split(s) => {
                let _guard = access.authorize()?;
                graph.expand(s.ticket, s.tasks)?;
            }
        }
        received += 1;
    }
}

pub(crate) fn command(args: &[String]) -> Result<Value> {
    command_in(
        args,
        dunce::canonicalize(".")?,
        i_services::paths::AppPaths::desktop()?,
        io::stdin().lock(),
    )
}

fn command_in(
    args: &[String],
    root: PathBuf,
    app: i_services::paths::AppPaths,
    reader: impl BufRead,
) -> Result<Value> {
    let [action, name, rest @ ..] = args else {
        bail!("missing fleet action or name")
    };
    valid(name)?;
    let (_, store) = app.workspace(&root, None)?;
    if action == "pool" && rest.is_empty() {
        return pool::run(
            &root,
            &app.config_dir,
            &store,
            name,
            reader,
            io::stdout().lock(),
        );
    }
    let dir = state::inside(&store, Path::new("fleets"))?;
    ensure!(!dir.is_symlink(), "unexpected fleet directory link");
    if action == "init" {
        fs::create_dir_all(&dir)?;
    }
    let path = state::inside(&dir, Path::new(&format!("{name}.sqlite")))?;
    let params = rest.iter().map(String::as_str).collect::<Vec<_>>();
    let params = params.as_slice();
    if action == "reconcile" && params.is_empty() {
        return Graph::reconciliation(&store, name);
    }
    if action == "reconcile" && params == ["receipts"] {
        let report = Graph::reconciliation(&store, name)?;
        ensure!(report["delegated"] == true, "expected delegated graph");
        let posted = i_services::fleet::ledger::reconcile_usage(&store, name, true)?;
        return Ok(json!({"posted":posted,"report":Graph::reconciliation(&store,name)?}));
    }
    if let ("init", [plan]) = (action.as_str(), params) {
        let plan: Plan =
            serde_json::from_slice(&state::read_bounded(Path::new(plan), 64 * 1024 * 1024)?)?;
        let source = parent_session(&store, plan.parent.as_deref())?;
        permit(
            &app.config_dir,
            &root,
            source.as_deref(),
            plan.concurrency,
            plan.budget,
        )?;
        let mut from = Value::Null;
        if let Some(parent) = source {
            from = origin(&parent, &root)?;
            from["goal"] = goal_binding(&store, field(&from, "parent")?)?.1;
        }
        return Graph::create(&path, plan, &from)?.status();
    }
    let mut graph = if action == "stream" {
        Graph::open_stream(&path)?
    } else {
        Graph::open(&path)?
    };
    let cursor = |after: &[&str]| -> Result<i64> {
        let value = after.first().map_or(Ok(0), |s| s.parse::<i64>())?;
        ensure!(value >= 0, "invalid cursor");
        Ok(value)
    };
    match (action.as_str(), params) {
        ("cancel", []) => {
            graph.cancel()?;
            return graph.status();
        }
        ("status", []) => return graph.status(),
        ("results", after) if after.len() <= 1 => return Ok(json!(graph.page(cursor(after)?)?)),
        ("history", [id, after @ ..]) if after.len() <= 1 => {
            return graph.history(id.parse()?, cursor(after)?);
        }
        _ => {}
    }
    let from = graph.origin()?;
    if from["delegate"] == true {
        ensure!(
            matches!(
                (action.as_str(), params),
                ("fork", [_, _]) | ("review", [_, _, "accept"])
            ) || (from["proposal"] == true && action == "patch"),
            "delegated requests cannot be dispatched or replayed by CLI workers"
        );
    }
    let (cap, budget) = graph.limits()?;
    let authority = Access {
        root: &root,
        config: &app.config_dir,
        store: &store,
        from: &from,
        limits: (cap, budget),
    };
    let access = || authority.check();
    if action == "stop" && params.is_empty() {
        graph.stop_runner()?;
        return graph.status();
    }
    if action == "supervise" && params.is_empty() {
        return runner::supervise(&graph, &path, &authority, input(reader)?);
    }
    if action == "patch" {
        access()?;
        // Patch checks its own binding except for removal of registered trees.
        return super::patches::command(&root, &store, name, &graph, params, access);
    }
    let allowed = || authority.authorize();
    if let ("submit", []) = (action.as_str(), params) {
        let s: Submission = input(reader)?;
        let authorization = allowed();
        graph.submit(s.ticket, &s.answer, authorization.is_ok())?;
        return Ok(json!({"received":true,"requires_revalidation":authorization.is_err()}));
    }
    // Keep the revision lock through the mutation, never across worker I/O.
    let guard = allowed()?;
    match (action.as_str(), params) {
        ("start" | "resume" | "takeover", []) => {
            let (generation, token) = graph.start_runner(action)?;
            drop(guard);
            runner::launch(&graph, name, generation, &token).inspect_err(|_| {
                let _ = graph.runner_state(generation, "failed");
            })
        }
        ("reconcile", ["apply"]) => {
            let recovered = graph.reconcile_local()?;
            drop(guard);
            let mut report = Graph::reconciliation(&store, name)?;
            report["recovered"] = json!(recovered);
            Ok(report)
        }
        ("control", [id, epoch, action]) => {
            drop(guard);
            let text = if *action == "steer" {
                Some(input::<Steering>(reader)?.text)
            } else {
                None
            };
            let _guard = allowed()?;
            graph.control(id.parse()?, epoch.parse()?, action, text.as_deref())
        }
        ("expand", []) => {
            drop(guard);
            let s: Expansion = input(reader)?;
            let _guard = allowed()?;
            graph.expand(s.ticket, s.tasks)
        }
        ("fork", [id, epoch]) => {
            let (id, epoch) = (id.parse::<i64>()?, epoch.parse::<i64>()?);
            authority.fork(&graph, name, id, epoch)
        }
        ("run", []) => {
            ensure!(
                graph.runner_status()?.is_null(),
                "managed runner; use resume or takeover"
            );
            drop(guard);
            let (counts, peak, metrics) = local(&path, cap, None, &allowed)?;
            let mut report = graph.status()?;
            report["workers"] = json!(counts);
            report["worker_peak"] = json!(peak);
            report["metrics"] = json!(metrics);
            Ok(report)
        }
        ("pull", [worker]) => {
            valid(worker)?;
            Ok(graph.pull(worker)?.unwrap_or(Value::Null))
        }
        ("stream", [worker]) => {
            drop(guard);
            valid(worker)?;
            stream(&mut graph, worker, reader, &authority)
        }
        ("heartbeat", []) => {
            drop(guard);
            let ticket = input(reader)?;
            let _guard = allowed()?;
            graph.renew(ticket)?;
            Ok(json!({"renewed":true}))
        }
        ("review", [id, epoch, verdict @ ("accept" | "retry")]) => {
            graph.review(id.parse()?, epoch.parse()?, *verdict == "accept")?;
            graph.status()
        }
        _ => bail!("invalid fleet command; see --help"),
    }
}
