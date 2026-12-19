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
use execution::*;
mod cache_refresh;
mod inference;
use inference::*;
mod native_host;
use native_host::*;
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
    if args.build_version {
        println!("{}", i_services::build_version(env!("CARGO_PKG_VERSION")));
        return Ok(());
    }
    ensure!(args.max_steps > 0, t("error.invalid_input"));
    commands::execute(args, i18n).await
}
