use clap::{Arg, Command, CommandFactory, Parser, ValueHint};
use clap_complete::{Shell, generate};
use i::agent::usage as task_usage;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::io;
use std::path::PathBuf;

#[allow(dead_code)]
mod config;

fn flags(command: Command) -> Command {
    command.args([
        clap::arg!(--ask),
        clap::arg!(--"no-logo"),
        clap::arg!(--"no-statusline"),
    ])
}

fn command() -> Command {
    // Free-form task text is not a completion candidate. A positional before
    // subcommands would make zsh look for "start" in the second word.
    let args = config::Args::command();
    let core = Command::new("i")
        .version(env!("CARGO_PKG_VERSION"))
        .args(
            args.get_arguments()
                .filter(|a| !a.is_hide_set() && !a.is_positional())
                .cloned(),
        )
        .mut_arg("dir", |arg| arg.value_hint(ValueHint::DirPath))
        .mut_arg("effort", |arg| {
            arg.value_parser([
                "auto", "none", "minimal", "low", "medium", "high", "xhigh", "max",
            ])
        })
        .mut_arg("images", |arg| arg.value_hint(ValueHint::FilePath));
    let start = flags(
        core.clone()
            .name("start")
            .about("Open the interactive console"),
    )
    .arg(clap::arg!(--bin <PATH>).value_hint(ValueHint::ExecutablePath))
    .arg(Arg::new("task").long("task").value_name("TEXT"));
    let resume = flags(Command::new("resume").about("Resume a session"))
        .arg(Arg::new("session-id"))
        .args(
            core.get_arguments()
                .filter(|arg| {
                    matches!(
                        arg.get_long(),
                        Some(
                            "dir"
                                | "config"
                                | "model"
                                | "effort"
                                | "timeout"
                                | "allow-all"
                                | "allow-unsandboxed-shell"
                        )
                    )
                })
                .cloned(),
        );
    let provider = || Arg::new("provider").value_parser(["chatgpt", "claude"]);
    let mut plugins = Command::new("plugins").about("Manage plugins");
    for action in [
        "list",
        "install",
        "enable",
        "disable",
        "update",
        "remove",
        "status",
        "models",
        "logout",
        "serve",
        "reconnect",
    ] {
        let mut sub = Command::new(action);
        if action != "list" {
            sub = sub.arg(provider());
        }
        if action == "install" {
            sub = sub.arg(clap::arg!(--package <FILE>).value_hint(ValueHint::FilePath));
        }
        if action == "serve" {
            sub = sub.args([clap::arg!(--origin <URL>), clap::arg!(--port <PORT>)]);
        }
        plugins = plugins.subcommand(sub);
    }
    core.group(clap::ArgGroup::new("task"))
        .disable_help_subcommand(true)
        .subcommands([
            start,
            resume,
            plugins,
            Command::new("login")
                .about("Connect a provider")
                .arg(provider()),
            Command::new("doctor").about("Check configuration").args([
                clap::arg!(--online),
                clap::arg!(--config <FILE>).value_hint(ValueHint::FilePath),
            ]),
            Command::new("install").about("Install the CLI").args([
                clap::arg!(--"bin-dir" <DIR>).value_hint(ValueHint::DirPath),
                clap::arg!(--replace),
                clap::arg!(--"add-to-path"),
                clap::arg!(--sha256 <HASH>),
            ]),
            Command::new("setup").about("Configure a provider").args([
                clap::arg!(--provider <NAME>).value_parser(
                    clap::builder::PossibleValuesParser::new(i_services::presets::names()),
                ),
                clap::arg!(--url <URL>),
                clap::arg!(--model <MODEL>),
                clap::arg!(--"key-env" <NAME>),
                clap::arg!(--"key-stdin"),
                clap::arg!(--"context-window" <N>),
                clap::arg!(--confirm),
                clap::arg!(--"migrate-builtins"),
            ]),
            Command::new("handoff")
                .about("Manage handoffs")
                .arg(Arg::new("action").value_parser([
                    "register",
                    "register-adapter",
                    "rotate-adapter",
                    "send",
                    "inbox",
                    "accept",
                    "reply",
                    "adapter",
                ])),
            Command::new("host")
                .about("Manage a session host")
                .arg(Arg::new("name"))
                .arg(Arg::new("action").value_parser(["run", "status", "wait", "stop"])),
            Command::new("share")
                .about("Share a session")
                .arg(Arg::new("name"))
                .arg(Arg::new("mode").value_parser(["quick", "view", "write", "control"]))
                .args([clap::arg!(--persistent), clap::arg!(--revoke)]),
            Command::new("join")
                .about("Join a shared session")
                .arg(Arg::new("url")),
        ])
}

fn main() -> anyhow::Result<()> {
    let mut cmd = command();
    let shells = [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::PowerShell];

    // 创建 completions 目录
    fs::create_dir_all("completions")?;

    for shell in shells {
        let mut buf = Vec::new();
        generate(shell, &mut cmd, "i", &mut io::Cursor::new(&mut buf));
        // The bundled resume, doctor and plugin parsers require a separate value.
        if shell == Shell::Zsh {
            buf = String::from_utf8(buf)?.replace("=[", "[").into_bytes();
        }

        let ext = match shell {
            Shell::Bash => "bash",
            Shell::Zsh => "zsh",
            Shell::Fish => "fish",
            Shell::PowerShell => "ps1",
            _ => continue,
        };

        let filename = format!("completions/i.{}", ext);
        fs::write(&filename, &buf)?;
        println!("生成: {}", filename);
    }

    println!("\n安装说明：");
    println!("  Bash:  source completions/i.bash");
    println!("  Zsh:   source completions/i.zsh");
    println!("  Fish:  source completions/i.fish");
    println!("  PS:    . completions/i.ps1");

    Ok(())
}
