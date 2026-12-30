//! Read-only bridge to the separately authenticated Codex CLI.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TIMEOUT: Duration = Duration::from_secs(12);
const MAX_FRAME: u64 = 256 * 1024;
pub const SETTINGS: &str = "https://chatgpt.com/settings/usage";

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    used_percent: f64,
    window_duration_mins: u64,
    resets_at: Option<u64>,
}

impl Window {
    fn valid(&self) -> bool {
        self.window_duration_mins > 0 && self.used_percent.is_finite() && self.used_percent >= 0.0
    }

    fn label(&self) -> String {
        let minutes = self.window_duration_mins;
        match minutes {
            10080 => "weekly".into(),
            _ if minutes.is_multiple_of(1440) => format!("{}d", minutes / 1440),
            _ if minutes.is_multiple_of(60) => format!("{}h", minutes / 60),
            _ => format!("{minutes}m"),
        }
    }

    fn remaining(&self) -> u64 {
        (100.0 - self.used_percent).clamp(0.0, 100.0).floor() as u64
    }
}

pub fn footer(windows: &[Window]) -> Option<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    windows
        .iter()
        .filter(|window| window.valid() && window.resets_at.is_none_or(|reset| reset > now))
        .min_by_key(|w| w.remaining())
        .map(|w| {
            let period = if w.window_duration_mins == 10080 {
                "7d".into()
            } else {
                w.label()
            };
            format!("{period} {}% left", w.remaining())
        })
}

pub fn details(windows: &[Window]) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    details_at(windows, now)
}

fn reset_countdown(seconds: u64) -> String {
    if seconds < 60 {
        return "less than 1m".into();
    }
    let minutes = seconds.div_ceil(60);
    [
        (minutes / 1440, 'd'),
        (minutes / 60 % 24, 'h'),
        (minutes % 60, 'm'),
    ]
    .into_iter()
    .filter(|(count, _)| *count != 0)
    .map(|(count, unit)| format!("{count}{unit}"))
    .collect::<Vec<_>>()
    .join(" ")
}

fn details_at(windows: &[Window], now: u64) -> String {
    let lines = windows.iter().map(|w| {
        let reset = match w.resets_at {
            Some(reset) if reset > now => format!("; resets in {}", reset_countdown(reset - now)),
            Some(_) => "; reset time passed; refresh for current usage".into(),
            None => "; reset time unavailable".into(),
        };
        format!("  {}: {}% left{reset}", w.label(), w.remaining())
    });
    format!(
        "Codex allowance (not this app's limit):\n{}\nChatGPT app limits: {SETTINGS}",
        lines.collect::<Vec<_>>().join("\n")
    )
}

fn windows(data: &Value) -> Result<Vec<Window>> {
    let rate = data
        .pointer("/rateLimitsByLimitId/codex")
        .filter(|value| !value.is_null())
        .or_else(|| {
            let rate = data.get("rateLimits")?;
            let id = &rate["limitId"];
            (id.is_null() || id == "codex").then_some(rate)
        })
        .context("Codex did not return its primary allowance")?;
    let mut windows: Vec<Window> = ["primary", "secondary"]
        .into_iter()
        .filter_map(|key| serde_json::from_value::<Window>(rate[key].clone()).ok())
        .filter(Window::valid)
        .collect();
    windows.sort_by_key(|w| w.window_duration_mins);
    windows.dedup_by_key(|w| w.window_duration_mins);
    ensure!(!windows.is_empty(), "Codex did not report usage windows");
    Ok(windows)
}

fn verify_account(account: &Value, expected_email: &str) -> Result<()> {
    ensure!(
        account["type"] == "chatgpt",
        "sign in to the official Codex CLI with ChatGPT first"
    );
    let email = account["email"]
        .as_str()
        .context("Codex did not report an account email")?;
    ensure!(
        !expected_email.is_empty() && email.eq_ignore_ascii_case(expected_email),
        "the Codex and i ChatGPT accounts do not match"
    );
    ensure!(
        matches!(
            account["planType"].as_str(),
            Some("free" | "go" | "plus" | "pro" | "prolite")
        ),
        "cannot verify the workspace for this Codex plan"
    );
    Ok(())
}

struct Rpc {
    child: Child,
    stdin: ChildStdin,
    replies: mpsc::Receiver<Value>,
    deadline: Instant,
}

impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Rpc {
    fn start() -> Result<Self> {
        // Avoid loading project-local Codex configuration from the active workspace.
        let directory = tempfile::tempdir()?;
        let mut child = Command::new("codex")
            .args(["app-server", "--listen", "stdio://"])
            .current_dir(directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("could not start the official Codex CLI (codex must be on PATH)")?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, replies) = mpsc::sync_channel(8);
        let rpc = Self {
            child,
            stdin,
            replies,
            deadline: Instant::now() + TIMEOUT,
        };
        thread::Builder::new().spawn(move || {
            let _directory = directory;
            let mut reader = BufReader::new(stdout);
            let mut frame = Vec::new();
            loop {
                frame.clear();
                if reader
                    .by_ref()
                    .take(MAX_FRAME)
                    .read_until(b'\n', &mut frame)
                    .is_err()
                    || frame.last() != Some(&b'\n')
                {
                    break;
                }
                let Ok(value) = serde_json::from_slice::<Value>(&frame) else {
                    break;
                };
                if value.get("id").is_some() && sender.send(value).is_err() {
                    break;
                }
            }
        })?;
        Ok(rpc)
    }

    fn send(&mut self, frame: Value) -> Result<()> {
        writeln!(self.stdin, "{frame}").context("Codex app-server input closed")
    }

    fn call(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))?;
        while let Ok(value) = self
            .replies
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
        {
            if value["id"].as_u64() == Some(id) && value.get("method").is_none() {
                // Do not surface arbitrary RPC error text or account payloads.
                return value
                    .get("result")
                    .cloned()
                    .with_context(|| format!("Codex rejected {method}"));
            }
            if Instant::now() >= self.deadline {
                break;
            }
        }
        bail!("Codex app-server closed or timed out")
    }

    fn account(&mut self, id: u64) -> Result<Value> {
        Ok(self.call(id, "account/read", json!({"refreshToken":false}))?["account"].clone())
    }
}

pub fn read(expected_email: &str) -> Result<Vec<Window>> {
    let mut rpc = Rpc::start()?;
    rpc.call(
        1,
        "initialize",
        json!({"clientInfo":{
            "name":"i_usage","title":"i usage","version":env!("CARGO_PKG_VERSION")
        }}),
    )?;
    rpc.send(json!({"method":"initialized"}))?;
    let account = rpc.account(2)?;
    verify_account(&account, expected_email)?;
    let rate = rpc.call(3, "account/rateLimits/read", json!({}))?;
    ensure!(
        rpc.account(4)? == account,
        "Codex account changed while loading usage"
    );
    windows(&rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_windows_ignore_invalid_data_and_expired_limits() {
        let mut limits = json!({"rateLimits":{
            "primary":{"usedPercent":100,"windowDurationMins":45,"resetsAt":1},
            "secondary":{"usedPercent":20.1,"windowDurationMins":2880}
        }});
        let parsed = windows(&limits).unwrap();
        assert_eq!(footer(&parsed).as_deref(), Some("2d 79% left"));
        let text = details(&parsed);
        assert!(text.contains("45m: 0% left; reset time passed"));
        assert!(text.contains("2d: 79% left; reset time unavailable"));
        limits["rateLimits"]["limitId"] = json!("codex");
        limits["rateLimits"]["primary"]["usedPercent"] = json!(-1);
        limits["rateLimits"]["secondary"]["windowDurationMins"] = json!(0);
        assert!(windows(&limits).is_err());
        let invalid = Window {
            used_percent: f64::NAN,
            window_duration_mins: 60,
            resets_at: None,
        };
        assert_eq!(footer(&[invalid]), None);
    }

    #[cfg(unix)]
    #[test]
    fn allowance_rpc_is_scoped_to_one_account_and_never_refreshes() {
        use std::{fs, os::unix::fs::PermissionsExt};

        // Only the isolated child can resolve the fixture CLI. Never replace the
        // parent process's PATH or let a missing fixture fall back to a real CLI.
        if std::env::var_os("I_TEST_ALLOWANCE_CHILD").is_none() {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .env_clear()
                .env("PATH", std::env::join_paths([&root]).unwrap())
                .env("HOME", &root)
                .env("TMPDIR", &root)
                .env("I_TEST_ALLOWANCE_CHILD", "1")
                .current_dir(&root)
                .arg("allowance_rpc_is_scoped_to_one_account_and_never_refreshes");
            if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
                child.env("LLVM_PROFILE_FILE", profile);
            }
            assert!(child.status().unwrap().success());
            assert!(root.join("calls").is_file(), "fixture did not run");
            return;
        }

        let root = std::env::current_dir().unwrap();
        for key in ["HOME", "PATH", "TMPDIR"] {
            assert_eq!(std::env::var_os(key).unwrap(), root.as_os_str());
        }
        let cli = root.join("codex");
        fs::File::create_new(&cli).unwrap();
        fs::write(
            &cli,
            r#"#!/bin/sh
test "$*" = "app-server --listen stdio://" || exit 1
exec 3<"$HOME/replies"
printf '%s\n' '{"method":"notice"}' '{"id":9,"result":{}}' '{"id":1,"method":"notice"}'
while IFS= read -r request; do
    printf '%s\n' "$request" >>"$HOME/calls"
    case "$request" in
        *'"method":"initialized"'*) continue ;;
    esac
    IFS= read -r reply <&3 || exit 1
    printf '%s\n' "$reply"
done
"#,
        )
        .unwrap();
        fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
        let email = "owner@example.test";
        let account = |id, email| {
            json!({"id":id,"result":{"account":{
            "type":"chatgpt","planType":"plus","email":email}}})
        };
        let rate = json!({"id":3,"result":{"rateLimits":{"primary":{
            "windowDurationMins":10080,"usedPercent":25}}}});
        let query = |rate: Value, last: Value, expected: &str| {
            let replies = [json!({"id":1,"result":{}}), account(2, email), rate, last];
            fs::write(
                "replies",
                replies.iter().map(|v| format!("{v}\n")).collect::<String>(),
            )
            .unwrap();
            fs::write("calls", "").unwrap();
            read(expected)
        };
        let ok = query(rate.clone(), account(4, email), email).unwrap();
        assert_eq!(footer(&ok).as_deref(), Some("7d 75% left"));
        let calls = fs::read_to_string("calls").unwrap();
        let requests: Vec<Value> = calls
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(requests.len(), 5);
        assert_eq!(requests[0]["method"], "initialize");
        assert_eq!(requests[1], json!({"method":"initialized"}));
        for id in [2, 4] {
            assert_eq!(
                requests[id],
                json!({"method":"account/read","id":id,"params":{"refreshToken":false}})
            );
        }
        assert_eq!(requests[3]["method"], "account/rateLimits/read");
        assert!(
            query(rate.clone(), account(4, "other@example.test"), email)
                .unwrap_err()
                .to_string()
                .contains("account changed")
        );
        assert!(query(rate, account(4, email), "").is_err());
        assert!(
            !fs::read_to_string("calls")
                .unwrap()
                .contains("account/rateLimits/read")
        );
        let rejected = query(
            json!({"id":3,"error":"PRIVATE_DIAGNOSTIC"}),
            Value::Null,
            email,
        );
        assert_eq!(
            rejected.unwrap_err().to_string(),
            "Codex rejected account/rateLimits/read"
        );
        for bad in ["malformed".into(), "x".repeat(MAX_FRAME as usize)] {
            fs::write("replies", format!("{bad}\n")).unwrap();
            assert_eq!(
                read(email).unwrap_err().to_string(),
                "Codex app-server closed or timed out"
            );
        }
    }

    #[test]
    fn usage_countdown_uses_days_and_omits_zero_units() {
        for (seconds, expected) in [
            (12, "less than 1m"),
            (60, "1m"),
            (3600, "1h"),
            (86400, "1d"),
            (90000, "1d 1h"),
            (107 * 3600 + 34 * 60, "4d 11h 34m"),
        ] {
            assert_eq!(reset_countdown(seconds), expected);
        }
        let window = Window {
            used_percent: 42.0,
            window_duration_mins: 10080,
            resets_at: Some(107 * 3600 + 34 * 60 + 1),
        };
        assert!(details_at(&[window], 1).contains("weekly: 58% left; resets in 4d 11h 34m"));
    }

    #[test]
    fn only_matching_personal_chatgpt_accounts_are_accepted() {
        let account = |kind, plan| json!({"type":kind,"email":"a@example.test","planType":plan});
        assert!(verify_account(&account("chatgpt", "plus"), "A@example.test").is_ok());
        assert!(verify_account(&account("chatgpt", "plus"), "b@example.test").is_err());
        assert!(verify_account(&account("chatgpt", "business"), "a@example.test").is_err());
        assert!(verify_account(&account("apiKey", "plus"), "a@example.test").is_err());
    }

    #[test]
    fn footer_combines_only_reported_codex_windows() {
        let result = windows(&json!({"rateLimitsByLimitId":{
            "codex":{"secondary":{"usedPercent":17,"windowDurationMins":10080},"primary":{"usedPercent":36,"windowDurationMins":300}},
            "other":{"primary":{"usedPercent":100,"windowDurationMins":300}}
        }})).unwrap();
        assert_eq!(footer(&result).unwrap(), "5h 64% left");
        assert!(windows(&json!({"rateLimits":{"limitId":"other"}})).is_err());
        assert!(windows(&json!({"rateLimits":{"primary":{"usedPercent":0}}})).is_err());
        assert!(
            footer(&[Window {
                used_percent: 0.0,
                window_duration_mins: 300,
                resets_at: Some(1)
            }])
            .is_none()
        );
    }
}
