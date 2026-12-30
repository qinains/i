use super::*;

// Only the coordinator receives a one-use launch token. It is never a worker
// ticket, an argument in the process list, or a replacement for authorization.
pub(super) fn launch(graph: &Graph, name: &str, generation: i64, token: &str) -> Result<Value> {
    let mut command = Command::new(env::current_exe()?);
    command
        .args(["--fleet", "supervise", name])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x00000008 | 0x00000200);
    let mut child = command.spawn()?;
    serde_json::to_writer(child.stdin.take().context("missing runner pipe")?, token)?;
    let start = Instant::now();
    loop {
        let state = graph.runner_status()?;
        ensure!(state["generation"] == generation, "runner superseded");
        if state["state"] != "starting" {
            ensure!(
                state["state"] != "failed",
                "runner failed; check status and permissions"
            );
            return Ok(json!({"runner":state}));
        }
        ensure!(
            child.try_wait()?.is_none() && start.elapsed() < Duration::from_secs(8),
            "runner did not attach; check status"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn supervise(
    graph: &Graph,
    path: &Path,
    access: &Access<'_>,
    token: String,
) -> Result<Value> {
    let generation = graph.attach_runner(&token)?;
    let allowed = || access.authorize();
    let result = (|| loop {
        drop(allowed()?);
        match graph.local_availability()? {
            "ready" => {
                graph.runner_state(generation, "running")?;
                local(path, access.limits.0, Some((generation, &token)), &allowed)?;
            }
            "temporary" => {
                // No worker pool or Goal lock survives the sleep. A previous
                // owner may still submit its paid result until lease expiry.
                graph.runner_state(generation, "sleeping")?;
                std::thread::sleep(Duration::from_millis(500));
            }
            "finished" => {
                graph.runner_state(generation, "finished")?;
                return Ok(Value::Null);
            }
            _ => bail!("runner needs attention"),
        }
    })();
    if result.is_err() {
        let _ = graph.runner_state(generation, "failed");
    }
    result
}
