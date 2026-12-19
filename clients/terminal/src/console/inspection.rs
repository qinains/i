use super::{
    Path, PathBuf, Result, Ui,
    dashboard::{self, Samples},
};

#[derive(Default)]
pub(super) struct Inspection {
    enabled: bool,
    raw: bool,
    dashboard: Option<dashboard::Dashboard>,
    session: PathBuf,
    samples: Option<Samples>,
}

impl Inspection {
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
