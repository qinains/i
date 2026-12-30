use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
};

use i_services::{
    HOST_VERSION, brand, cache, connections, credentials, desktop, dispatch, executable,
    model_settings, module_names, option, paths, provider_files, proxy,
};
use i_session::state;
pub use i_terminal::readline;
use i_terminal::{console, terminal_mode};
mod deployment;
mod doctor;
mod handoff;
pub fn entry(args: Vec<String>, version: &'static str) -> Result<()> {
    use std::io::IsTerminal;
    HOST_VERSION.get_or_init(|| version);
    match args.first().map(String::as_str) {
        Some("--runtime") => main(args.into_iter().skip(1).collect()),
        #[cfg(unix)]
        Some("host" | "share" | "join") => main(args),
        Some(
            "install" | "setup" | "start" | "resume" | "plugins" | "login" | "handoff" | "doctor",
        ) => main(args),
        _ if bare_console_args(&args)
            && io::stdin().is_terminal()
            && io::stdout().is_terminal() =>
        {
            main(std::iter::once("start".into()).chain(args).collect())
        }
        _ => Ok(()),
    }
}
fn bare_console_args(args: &[String]) -> bool {
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--allow-all" | "--allow-unsandboxed-shell" | "--ask" => (),
            "--model" | "-m" | "--effort" => {
                if args
                    .next()
                    .is_none_or(|v| v.is_empty() || v.starts_with('-'))
                {
                    return false;
                }
            }
            s if s.starts_with("--model=") || s.starts_with("--effort=") => (),
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
#[test]
fn bare_console_accepts_the_shell_flag_but_not_single_task_arguments() {
    let opts = ["-m", "fixture", "--effort", "medium", "--allow-all"].map(str::to_owned);
    assert!(bare_console_args(&opts));
    assert!(!bare_console_args(&[
        "--model".into(),
        "m".into(),
        "task".into()
    ]));
    assert!(bare_console_args(&[]));
    assert!(bare_console_args(&["--allow-all".into()]));
    assert!(bare_console_args(&["--allow-unsandboxed-shell".into()]));
    assert!(!bare_console_args(&[
        "--allow-unsandboxed-shell".into(),
        "task".into(),
    ]));
    assert!(!bare_console_args(&["--version".into()]));
}

fn run(args: Vec<String>) -> Result<i32> {
    #[cfg(unix)]
    if matches!(
        args.first().map(String::as_str),
        Some("host" | "share" | "join")
    ) {
        return i_terminal::share::commands::run(&args);
    }
    let command = args
        .first()
        .with_context(|| format!("usage: i-plugins console|init|setup|install|start|plugins|login|handoff|paths|logo|manifest|cache-report|provider-files; worker modules: {}",module_names().collect::<Vec<_>>().join("|")))?;
    if command == "resume" {
        if args.get(1).is_some_and(|s| s == "--help") {
            println!(
                "i resume ID|NAME [--model MODEL] [--effort LEVEL] [--allow-all] [--ask] [-C DIR]"
            );
            return Ok(0);
        }
        return deployment::run("start", &console::resume_args(&args[1..])?);
    }
    if command == "host-protocol" {
        let [_, grant] = args.as_slice() else {
            bail!("expected a local host grant")
        };
        i_session::steering::host::serve(Path::new(grant), io::stdin().lock(), io::stdout().lock())
            .map_err(|_| anyhow::anyhow!("host protocol unavailable"))?;
        return Ok(0);
    }
    if command == "handoff" {
        return handoff::cli(&args[1..]);
    }
    if command == "doctor" {
        return doctor::run(&args[1..]);
    }
    if matches!(command.as_str(), "plugins" | "login") {
        return connections::run_cli(command, &args[1..]);
    }
    if matches!(
        command.as_str(),
        "install" | "setup" | "start" | "migrate-lean"
    ) {
        return deployment::run(command, &args[1..]);
    }
    if command == "console" {
        return console::run(&args[1..]);
    }
    if command == "logo" {
        if args.iter().any(|arg| arg == "--svg") {
            print!("{}", brand::svg());
            return Ok(0);
        }
        use std::io::IsTerminal;
        print!(
            "{}",
            brand::render(
                io::stdout().is_terminal()
                    && env::var_os("NO_COLOR").is_none()
                    && !args.iter().any(|a| a == "--plain"),
                args.iter().any(|a| a == "--ascii")
            )
        );
        return Ok(0);
    }
    if matches!(
        command.as_str(),
        "paths" | "cache-report" | "provider-files" | "init"
    ) {
        let locations = paths::AppPaths::desktop()?;
        let root = option(&args, "-C").unwrap_or_else(|| ".".into());
        if command == "init" {
            return desktop::initialize(&locations);
        }
        let value = if command == "provider-files" {
            provider_files::registry(&locations.workspace(Path::new(&root), None)?.1, &args[1..])?
        } else if command == "paths" {
            locations.describe(Path::new(&root))?
        } else {
            let mut options = args[1..].to_vec();
            let default = locations.config_dir.join("cache.json");
            if option(&options, "--config").is_none() && default.try_exists()? {
                options.extend(["--config".into(), default.to_string_lossy().into_owned()]);
            }
            cache::report(&locations.workspace(Path::new(&root), None)?.1, &options)?
        };
        serde_json::to_writer_pretty(io::stdout().lock(), &value)?;
        return Ok(0);
    }
    if command == "manifest" {
        let locations = paths::AppPaths::desktop()?;
        std::fs::create_dir_all(&locations.config_dir)?;
        let manifest = desktop::manifest(&locations, args.get(1).map(String::as_str))?;
        serde_json::to_writer_pretty(io::stdout().lock(), &manifest)?;
        return Ok(0);
    }
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let mut bytes = Vec::new();
        input
            .by_ref()
            .take(48 * 1024 * 1024 + 1)
            .read_until(b'\n', &mut bytes)?;
        if bytes.is_empty() {
            break;
        }
        ensure!(
            bytes.len() <= 48 * 1024 * 1024 && bytes.last() == Some(&b'\n'),
            "invalid/oversized worker frame"
        );
        let event: Value = serde_json::from_slice(&bytes)?;
        let id = event["id"]
            .as_u64()
            .context("worker request needs unsigned id")?;
        let reply = match dispatch(command, event, &args[1..]) {
            Ok(data) => json!({"id":id,"data":data}),
            Err(error) => json!({"id":id,"error":format!("{error:#}")}),
        };
        let bytes = serde_json::to_vec(&reply)?;
        ensure!(
            bytes.len() < 48 * 1024 * 1024,
            "worker output exceeds 48 MiB"
        );
        output.write_all(&bytes)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    Ok(0)
}
pub fn main(args: Vec<String>) -> ! {
    match run(args) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            if let Some(message) = console::plugin_failure(&error) {
                eprintln!("plugin: {message}");
            } else {
                eprintln!("plugin: {error:#}");
            }
            std::process::exit(1);
        }
    }
}
