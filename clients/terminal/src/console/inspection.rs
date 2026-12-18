use super::{
    Path, PathBuf, Result, Ui,
    dashboard::{self, Samples},
};

#[derive(Default)]
pub(super) struct Inspection {
    enabled: bool,
    dashboard: Option<dashboard::Dashboard>,
    session: PathBuf,
    samples: Option<Samples>,
}

impl Inspection {
    pub fn capture(&mut self, session: &Path) -> Option<Samples> {
        if self.dashboard.is_none() || self.session != session || self.samples.is_none() {
            self.samples = self.enabled.then(Default::default);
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
            ["/dashboard"] => {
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
                let dashboard = self.dashboard.as_ref().unwrap();
                self.enabled = true;
                dashboard.sync(detail, self.enabled, self.current(session).cloned());
                if dashboard.open().is_err() {
                    ui.note(&format!(
                        "[open local dashboard manually: {}]",
                        dashboard.url()
                    ))?;
                }
                return Ok(());
            }
            ["/dashboard", "network", rest @ ..] | ["/net", rest @ ..] => rest,
            _ => {
                ui.note("[usage: /dashboard [network [on|off|NUMBER]]]")?;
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
                self.samples = None;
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
