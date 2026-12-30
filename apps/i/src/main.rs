use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::Parser;
use command_group::{CommandGroup, GroupChild};
use i::agent::{blockers, compression, harness as lean, usage as task_usage};
use i::application::{ApplicationHost, Services};
use i::i18n;
use i::workspace::text::{clip, clipped_len};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    collections::HashMap,
    env, fs,
    io::{self, BufRead, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
mod capabilities;
use capabilities::*;
mod execution;
mod fleet;
use execution::*;
mod cache_refresh;
mod inference;
mod input_wake;
use inference::*;
mod native_host;
use native_host::*;
mod fold_trace;
mod projection;
mod session_store;
use session_store::*;
mod analysis_native;
mod interoperable_context;
mod native_bundle;
mod net;
mod personal_memory;
use i_plugins::readline;
use i_session::session_lock;
mod session_maintenance;
mod storage_wait;
mod task_card;
use i_services::task_meter;
mod share_budget;
mod share_sandbox;
mod transcript;
mod turn;
mod verification;
mod worker;
use turn::TurnState;
use worker::Worker;

mod commands;
mod config;
mod runner;
mod runtime;
mod support;
use config::{ApiConfig, Args};
use runtime::{Api, Workspace};
use support::*;
#[cfg(test)]
mod tests;

#[tokio::main]
async fn main() -> Result<()> {
    if env::args_os().skip(1).eq(["--fleet-offline-worker"]) {
        return fleet::worker();
    }
    if env::args_os().skip(1).eq(["--fleet-local-worker"]) {
        return fleet::threads::local_worker();
    }
    let bundled_args = match native_bundle::entry(env::args().skip(1).collect())? {
        Some(args) => args,
        None => return Ok(()),
    };

    // Initialize i18n
    let lang = i_services::paths::preferred_language().unwrap_or_else(i18n::detect_system_language);
    let i18n = i18n::I18n::load(&lang, Path::new("locales"));
    let t = |key: &str| i18n.t(key);

    let mut args =
        Args::parse_from(std::iter::once(env::args().next().unwrap()).chain(bundled_args));
    if let Some(size) = args.console_input_bytes.take() {
        ensure!(
            args.task == [i_protocol::CONSOLE_TASK_MARKER]
                && (1..=i_protocol::CONSOLE_TASK_BYTES).contains(&size),
            "invalid console task frame"
        );
        // Consume only the draft; the same stdin carries subsequent decisions.
        let mut bytes = vec![0; size];
        io::stdin()
            .lock()
            .read_exact(&mut bytes)
            .context("incomplete console task frame")?;
        args.task[0] = String::from_utf8(bytes).context("invalid console task encoding")?;
    }
    if let [path, expected, document, hash] = args.goal_append_document.as_slice() {
        println!(
            "{}",
            i_services::goal::documents::enqueue(path.as_ref(), expected, document.as_ref(), hash)?
        );
        return Ok(());
    }
    if !args.fleet.is_empty() {
        println!("{}", fleet::threads::command(&args.fleet)?);
        return Ok(());
    }
    if let &[count, budget, pattern] = args.fleet_simulate_evaluated.as_slice() {
        println!("{}", fleet::run_evaluated(count, budget, pattern)?);
        return Ok(());
    }
    if let &[count, budget, child, parent, workers, leases] = args.fleet_simulate_limited.as_slice()
    {
        println!(
            "{}",
            fleet::run(count, [budget, child, parent], [workers, leases])?
        );
        return Ok(());
    }
    if let &[count, budget, child, parent] = args.fleet_simulate_priced.as_slice() {
        println!("{}", fleet::run(count, [budget, child, parent], [4, 128])?);
        return Ok(());
    }
    if let Some(count) = args.fleet_simulate {
        println!("{}", fleet::run(count, [count, 1, 1], [4, 128])?);
        return Ok(());
    }
    if args.build_version {
        println!("{}", i_services::build_version(env!("CARGO_PKG_VERSION")));
        return Ok(());
    }
    ensure!(args.max_steps > 0, t("error.invalid_input"));
    let result = commands::execute(args, i18n).await;
    if let Err(error) = &result
        && blockers::terminal(error) == blockers::Kind::ProviderInvalidResponse
    {
        console_frame(":invalid-response");
    } else if let Err(error) = &result
        && blockers::terminal(error) == blockers::Kind::StepLimit
    {
        console_frame(":step-limit");
    } else if console_tools_enabled()
        && let Err(error) = &result
        && blockers::terminal(error) == blockers::Kind::SubmissionUnknown
    {
        console_frame(":submission-unknown");
        // Only shorten this specific transport failure in the interactive UI.
        // Preserve other diagnostics (including failed reservations after a retry).
        if !debug_enabled()
            && env::var_os("I_CONSOLE_SHARED_TASK").is_none()
            && let Some(failure) = error.downcast_ref::<worker::RetryableConnect>()
            && failure.uncertain
        {
            // Body and pre-header interruptions share a retry class. Use the
            // validated phase, not the worker's free-form error text.
            let notice = match (failure.kind, worker::diagnostic_phase(error)) {
                ("function_arguments_interrupted", Some("response_body")) => (
                    "Interrupted while receiving tool arguments; incomplete call discarded",
                    "接收工具参数时连接中断，已丢弃不完整的调用",
                ),
                ("response_transport_uncertain", Some("response_body")) => (
                    "Interrupted while reading the model response",
                    "读取模型回复时连接中断",
                ),
                ("response_transport_uncertain", Some("response_transport")) => (
                    "Interrupted while waiting for the model response",
                    "等待模型响应时连接中断",
                ),
                _ => return result,
            };
            bail!(if lang.starts_with("zh") {
                notice.1
            } else {
                notice.0
            });
        }
    }
    result
}
