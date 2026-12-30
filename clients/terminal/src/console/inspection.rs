use super::{
    Path, PathBuf, Result, Ui,
    dashboard::{self, Samples},
};
use i_protocol::NetworkSummary;

#[derive(Default)]
pub(super) struct Inspection {
    enabled: bool,
    raw: bool,
    dashboard: Option<dashboard::Dashboard>,
    session: PathBuf,
    samples: Option<Samples>,
    network_session: PathBuf,
    latest: Option<NetworkSummary>,
    totals: NetworkSummary,
}

impl Inspection {
    pub fn observe_network(&mut self, session: &Path, latest: Option<NetworkSummary>) {
        if self.network_session != session {
            self.network_session = session.to_owned();
            self.totals = NetworkSummary::default();
        }
        self.latest = latest;
        if let Some(n) = latest {
            let t = &mut self.totals;
            t.attempts = t.attempts.saturating_add(n.attempts);
            t.failed = t.failed.saturating_add(n.failed);
            t.safe_retries = t.safe_retries.saturating_add(n.safe_retries);
            t.uncertain_retries = t.uncertain_retries.saturating_add(n.uncertain_retries);
            t.tool_interruptions = t.tool_interruptions.saturating_add(n.tool_interruptions);
            t.tool_retries = t.tool_retries.saturating_add(n.tool_retries);
            t.elapsed_ms = t.elapsed_ms.saturating_add(n.elapsed_ms);
        }
    }

    fn network_report(&self, session: &Path, all: bool) -> String {
        let n = if all {
            self.totals
        } else {
            self.latest.unwrap_or_default()
        };
        if self.network_session != session || n.attempts == 0 {
            return "[No managed network attempts recorded for this session]".into();
        }
        format!(
            "[Network: {} | attempts {} / failed {} | avg {} ms | retries safe {} / potentially billed {} | tool streams interrupted {} / retried {}]",
            if all {
                "session in this console"
            } else {
                "last turn"
            },
            n.attempts,
            n.failed,
            n.elapsed_ms / n.attempts,
            n.safe_retries,
            n.uncertain_retries,
            n.tool_interruptions,
            n.tool_retries
        )
    }

    pub fn capture(&mut self, session: &Path) -> Option<Samples> {
        if self.dashboard.is_none() || self.session != session || self.samples.is_none() {
            self.samples = self.enabled.then(Default::default);
            if let Some(samples) = &self.samples {
                samples.lock().unwrap().debug = self.raw;
            }
        }
        self.session = session.to_owned();
        self.samples.clone()
    }
    fn current(&self, session: &Path) -> Option<&Samples> {
        self.samples.as_ref().filter(|_| self.session == session)
    }
    pub fn sync(&self, session: &Path, detail: impl FnOnce() -> String) {
        if let Some(dashboard) = &self.dashboard {
            dashboard.sync(detail(), self.enabled, self.current(session).cloned());
        }
    }
    pub fn command(
        &mut self,
        ui: &mut Ui,
        command: &[&str],
        session: &Path,
        detail: String,
    ) -> Result<()> {
        let args = match command {
            ["/network"] | ["/network", "status" | "stats"] => {
                ui.note(&self.network_report(session, command.get(1) == Some(&"stats")))?;
                return Ok(());
            }
            ["/network", ..] => {
                ui.note("[usage: /network [status|stats]]")?;
                return Ok(());
            }
            ["/debug"] | ["/debug", "record"] => {
                if !ui.is_interactive() {
                    ui.note("[dashboard requires an interactive terminal]")?;
                    return Ok(());
                }
                if self.dashboard.is_none() {
                    match dashboard::Dashboard::start() {
                        Ok(dashboard) => self.dashboard = Some(dashboard),
                        Err(error) => {
                            ui.note(&format!("[could not start dashboard: {error}]"))?;
                            return Ok(());
                        }
                    }
                }
                if !self.raw {
                    self.samples = None;
                    self.raw = true;
                }
                self.enabled = true;
                let samples = self.capture(session).unwrap();
                if command.len() == 2 {
                    let saved = dirs_next::home_dir()
                        .ok_or_else(|| std::io::Error::other("home directory unavailable"))
                        .and_then(|home| samples.lock().unwrap().record(&home.join(".i/debug")));
                    match saved {
                        Ok(path)=>ui.note(&format!("[Recording raw local model and tool data, including sensitive content: {} · /debug off stops recording but keeps the file]",path.display()))?,
                        Err(error)=>ui.note(&format!("[Recording unavailable: {error}; live view only]"))?,
                    }
                } else {
                    ui.note("[/debug: subsequent local model and tool data may contain secrets. /debug record saves to disk; /debug off stops capture]")?;
                }
                let dashboard = self.dashboard.as_ref().unwrap();
                dashboard.sync(detail, self.enabled, self.current(session).cloned());
                if dashboard.open().is_err() {
                    ui.note(&format!(
                        "[open local dashboard manually: {}]",
                        dashboard.url()
                    ))?;
                }
                return Ok(());
            }
            ["/debug", "network", rest @ ..] | ["/net", rest @ ..] => rest,
            ["/debug", "off"] => &command[1..],
            _ => {
                ui.note("[usage: /debug [record|off|network]]")?;
                return Ok(());
            }
        };
        if !ui.is_interactive() {
            ui.note("[network inspection requires an interactive terminal]")?;
            return Ok(());
        }
        match args {
            ["on"] => {
                self.enabled = true;
                ui.note("[network inspection enabled for subsequent turns; local memory only; text may contain private content]")?;
            }
            ["off"] => {
                self.enabled = false;
                self.raw = false;
                if let Some(samples) = &self.samples {
                    *samples.lock().unwrap() = Default::default();
                }
                self.samples = None;
                self.sync(session, || detail);
                ui.note("[network inspection disabled; captured samples cleared from the panel]")?;
            }
            [] => {
                if let Some(samples) = self.current(session) {
                    let samples = samples.lock().unwrap();
                    let detail = samples
                        .rows
                        .iter()
                        .enumerate()
                        .map(|(index, sample)| {
                            format!(
                                "{}  {}",
                                index + 1,
                                sample["stage"].as_str().unwrap_or("sample")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    drop(samples);
                    let detail = format!("{detail}\n\n/net NUMBER — open a formatted sample");
                    ui.inspect("Network · latest captured turn", &detail)?;
                } else {
                    ui.inspect("Network inspection", "No samples for this session. Use /net on before starting a turn; /net off clears the panel.")?;
                }
            }
            [number] => {
                let sample = number
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|index| {
                        self.current(session)?
                            .lock()
                            .unwrap()
                            .rows
                            .get(index)
                            .cloned()
                    });
                if let Some(sample) = sample {
                    ui.inspect("Network sample", &serde_json::to_string_pretty(&sample)?)?;
                } else {
                    ui.note("[network sample not found]")?;
                }
            }
            _ => ui.note("[usage: /net [on|off|NUMBER]]")?,
        }

        Ok(())
    }
}

#[test]
fn network_counts_are_local_and_independent_of_raw_capture() {
    let mut panel = Inspection::default();
    let a = Path::new("a");
    let b = Path::new("b");
    let sample = NetworkSummary {
        attempts: 2,
        failed: 1,
        tool_interruptions: 1,
        tool_retries: 1,
        uncertain_retries: 1,
        elapsed_ms: 400,
        ..Default::default()
    };
    panel.observe_network(a, Some(sample));
    panel.observe_network(a, Some(sample));
    assert!(
        panel
            .network_report(a, false)
            .contains("attempts 2 / failed 1 | avg 200 ms")
    );
    assert!(
        panel
            .network_report(a, true)
            .contains("tool streams interrupted 2 / retried 2")
    );
    assert!(panel.network_report(b, true).contains("No managed"));
    panel.observe_network(b, None);
    assert!(panel.network_report(b, false).contains("No managed"));
    assert!(panel.current(b).is_none());
}

#[test]
fn samples_never_cross_sessions() {
    let mut panel = Inspection {
        enabled: true,
        ..Default::default()
    };
    let a = Path::new("a");
    let b = Path::new("b");
    let first = panel.capture(a).unwrap();
    assert!(panel.current(b).is_none());
    assert!(!std::sync::Arc::ptr_eq(&first, &panel.capture(b).unwrap()));
    assert!(panel.current(a).is_none());
}

#[cfg(all(test, unix))]
#[test]
fn sample_selection_respects_the_current_session_and_off_clears_live_handles() -> Result<()> {
    super::flow_tests::isolated(
        None,
        || {
            let mut panel = Inspection::default();
            let mut ui = Ui::new(crate::statusline::ScreenMode::Fullscreen)?;
            let a = Path::new("a");
            let b = Path::new("b");
            assert!(panel.capture(a).is_none());
            panel.observe_network(
                a,
                Some(NetworkSummary {
                    attempts: 5,
                    tool_retries: 4,
                    ..Default::default()
                }),
            );
            for command in [
                "/network",
                "/network status",
                "/network stats",
                "/network unknown",
            ] {
                panel.command(
                    &mut ui,
                    &command.split_whitespace().collect::<Vec<_>>(),
                    a,
                    String::new(),
                )?;
            }
            assert!(panel.current(a).is_none());
            panel.command(&mut ui, &["/debug", "network", "on"], a, String::new())?;
            let samples = panel.capture(a).unwrap();
            samples.lock().unwrap().rows.extend([
                serde_json::json!({"stage":"sample-one","text":"visible-fixture"}),
                serde_json::json!({"stage":"sample-two","text":"unselected-fixture"}),
            ]);
            panel.command(&mut ui, &["/net"], a, String::new())?;
            ui.close_picker()?;
            panel.command(&mut ui, &["/net", "1"], a, String::new())?;
            assert!(ui.picker_kind() == Some(super::PickerKind::Inspect));
            ui.close_picker()?;
            for (session, index) in [(a, "0"), (a, "3"), (b, "2")] {
                panel.command(&mut ui, &["/net", index], session, String::new())?;
                assert!(ui.picker_kind().is_none());
            }
            panel.command(&mut ui, &["/debug", "off"], a, String::new())?;
            assert!(panel.current(a).is_none());
            assert!(samples.lock().unwrap().rows.is_empty());
            assert!(panel.capture(b).is_none());
            Ok(())
        },
        |output| {
            assert!(output.contains("attempts 5"));
            assert!(output.contains("usage: /network"));
            assert!(output.contains("sample-two"));
            assert!(output.contains("visible-fixture"));
            assert!(!output.contains("unselected-fixture"));
        },
    )
}
