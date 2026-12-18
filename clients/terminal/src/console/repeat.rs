//! Console-local only. Never persist a plan or pre-fill the task queue.
use super::Ui;

#[derive(Default)]
pub(super) struct Repeat(Option<Plan>);

struct Plan {
    text: String,
    remaining: Option<u32>,
}

impl Plan {
    fn parse(args: &str) -> Option<Self> {
        let (text, count) = args.trim().rsplit_once(char::is_whitespace)?;
        let text = text.trim();
        if text.is_empty() || text.starts_with(['/', '!']) || args.contains(char::is_control) {
            return None;
        }
        let remaining = match count {
            "一直回复" | "infinite" | "∞" => None,
            _ => Some(count.parse::<u32>().ok().filter(|n| *n > 0)?),
        };
        Some(Self {
            text: text.into(),
            remaining,
        })
    }

    fn count(&self) -> String {
        self.remaining.map_or_else(|| "∞".into(), |n| n.to_string())
    }
}

impl Repeat {
    #[cfg(unix)]
    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub fn stop(&mut self, ui: &mut Ui) -> std::io::Result<bool> {
        if self.0.take().is_none() {
            return Ok(false);
        }
        ui.note("[/continue · off]")?;
        Ok(true)
    }

    pub fn command(&mut self, ui: &mut Ui, args: &str, blocked: bool) -> std::io::Result<()> {
        match args {
            "stop" | "停止" => {
                if !self.stop(ui)? {
                    ui.note("[/continue · off]")?;
                }
                return Ok(());
            }
            "" | "status" => {}
            _ if blocked => {
                return ui.note("[/continue · unavailable during prompts, goals or queued work]");
            }
            _ => {
                let Some(plan) = Plan::parse(args) else {
                    return ui.note("[/continue TEXT N | infinite · /continue 是，继续 10 · /continue 是，继续 一直回复]");
                };
                self.0 = Some(plan);
            }
        }
        if let Some(plan) = &self.0 {
            ui.note(&format!(
                "[/continue ×{} · Esc / /continue stop]",
                plan.count()
            ))
        } else {
            ui.note("[/continue · off · /continue TEXT N | infinite · /continue 是，继续 一直回复]")
        }
    }

    pub fn next(&mut self) -> Option<(String, String)> {
        let plan = self.0.as_mut()?;
        let reply = plan.text.clone();
        if let Some(n) = &mut plan.remaining {
            *n -= 1;
        }
        let left = plan.count();
        if plan.remaining == Some(0) {
            self.0 = None;
        }
        Some((reply, left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_is_a_suffix_and_infinite_is_explicit() {
        let mut repeat = Repeat(Plan::parse("yes, keep going  2"));
        assert_eq!(repeat.next(), Some(("yes, keep going".into(), "1".into())));
        assert_eq!(repeat.next(), Some(("yes, keep going".into(), "0".into())));
        assert_eq!(repeat.next(), None);
        let mut repeat = Repeat(Plan::parse("是，继续 一直回复"));
        for _ in 0..20 {
            assert_eq!(repeat.next(), Some(("是，继续".into(), "∞".into())));
        }
        for bad in [
            "yes",
            "yes 0",
            "yes -1",
            "yes 4294967296",
            "/approve 5",
            "!ls 2",
            "a\nb 3",
        ] {
            assert!(Plan::parse(bad).is_none());
        }
    }
}
