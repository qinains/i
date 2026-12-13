//! A reservation is durable before dispatch; an unknown outcome is never refunded.
use super::goal::Goal;
use anyhow::{Context, Result, ensure};
use i_session::state;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const ENV: &str = "I_CONSOLE_GOAL_BUDGET";

#[derive(Serialize, Deserialize)]
pub struct Limits {
    pub id: Uuid,
    pub requests: u64,
    pub tokens: Option<u64>,
    pub usd: Option<f64>,
    used: u64,
    total_tokens: u64,
    total_usd: f64,
    settled: u64,
}

impl Limits {
    pub fn parse(text: &str) -> Result<(Option<Self>, &str)> {
        let usage = "usage: /goal budget REQUESTS TOKENS|- USD|- TEXT";
        ensure!(text != "budget", usage);
        let Some(rest) = text.strip_prefix("budget ") else {
            return Ok((None, text));
        };
        let mut fields = rest.splitn(4, ' ');
        let requests = fields.next().context(usage)?.parse()?;
        let tokens = fields
            .next()
            .filter(|v| *v != "-")
            .map(str::parse)
            .transpose()?;
        let usd = fields
            .next()
            .filter(|v| *v != "-")
            .map(str::parse)
            .transpose()?;
        let objective = fields.next().context(usage)?.trim();
        ensure!(!objective.is_empty(), usage);
        let limits = Self {
            id: Uuid::new_v4(),
            requests,
            tokens,
            usd,
            used: 0,
            total_tokens: 0,
            total_usd: 0.,
            settled: 0,
        };
        limits.check()?;
        Ok((Some(limits), objective))
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            (1..=1_000_000).contains(&self.requests)
                && self.tokens != Some(0)
                && self.settled <= self.used
                && self.total_usd.is_finite()
                && self.total_usd >= 0.
                && self.usd.is_none_or(|v| v.is_finite() && v > 0.),
            "invalid goal budget"
        );
        ensure!(self.used < self.requests, "goal request limit reached");
        ensure!(
            self.settled == self.used || (self.tokens.is_none() && self.usd.is_none()),
            "goal usage uncertain; inspect history before setting a new budget"
        );
        ensure!(
            self.tokens.is_none_or(|n| self.total_tokens < n),
            "goal token limit reached"
        );
        ensure!(
            self.usd.is_none_or(|n| self.total_usd < n),
            "goal estimated cost limit reached"
        );
        Ok(())
    }

    pub fn summary(&self) -> String {
        let mut text = format!("requests {}/{}", self.used, self.requests);
        if let Some(cap) = self.tokens {
            text.push_str(&format!(" · tokens {}/{cap}", self.total_tokens));
        }
        if let Some(cap) = self.usd {
            text.push_str(&format!(" · estimate ${:.6}/${cap}", self.total_usd));
        }
        if self.settled != self.used {
            text.push_str(" · incomplete usage");
        }
        text
    }
}

pub struct Meter {
    path: PathBuf,
    id: Uuid,
}

impl Meter {
    pub fn open(session: &Path, id: &str) -> Result<Self> {
        let root = session
            .parent()
            .and_then(Path::parent)
            .context("invalid goal session")?;
        let path = state::inside(
            root,
            &Path::new("goals").join(session.file_name().context("missing session name")?),
        )?;
        Ok(Self {
            path,
            id: id.parse()?,
        })
    }

    fn read(&self) -> Result<Goal> {
        let goal: Goal = serde_json::from_slice(&state::read_bounded(&self.path, 65536)?)?;
        let limits = goal.budget.as_ref().context("missing goal budget")?;
        ensure!(!goal.done && limits.id == self.id, "goal changed");
        Ok(goal)
    }

    pub fn remaining(&self) -> Result<(u64, Option<f64>)> {
        let limits = self.read()?.budget.context("missing goal budget")?;
        limits.check()?;
        Ok((
            limits.requests - limits.used,
            limits.usd.map(|cap| cap - limits.total_usd),
        ))
    }

    fn update<T>(&self, f: impl FnOnce(&mut Limits) -> Result<T>) -> Result<T> {
        let _lock = state::Lock::acquire(&self.path.with_extension("lock"))?;
        let mut goal = self.read()?;
        let limits = goal.budget.as_mut().context("missing goal budget")?;
        let value = f(limits)?;
        state::atomic(&self.path, &serde_json::to_value(goal)?)?;
        #[cfg(unix)]
        std::fs::File::open(self.path.parent().context("missing budget directory")?)?.sync_all()?;
        Ok(value)
    }

    pub fn reserve(&self) -> Result<Receipt> {
        self.update(|limits| {
            limits.check()?;
            limits.used += 1;
            Ok(Receipt(Self {
                path: self.path.clone(),
                id: self.id,
            }))
        })
    }
}

#[test]
fn caps_survive_restart_and_incomplete_charges_fail_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("goals"))?;
    let session = dir.path().join("sessions/demo.json");
    let path = dir.path().join("goals/demo.json");
    let create = |command: &str| -> Result<Meter> {
        let (budget, _) = Limits::parse(command)?;
        let id = budget.as_ref().unwrap().id.to_string();
        state::atomic(
            &path,
            &serde_json::json!({"objective":"demo","done":false,"budget":budget}),
        )?;
        Meter::open(&session, &id)
    };
    for bad in [
        "budget 0 - - x",
        "budget 1 0 - x",
        "budget 1 - NaN x",
        "budget 2 4 5",
    ] {
        assert!(Limits::parse(bad).is_err());
    }
    let meter = create("budget 4 300 1 x")?;
    let pending = meter.reserve()?;
    let reopened = Meter::open(&session, &meter.id.to_string())?;
    assert!(reopened.reserve().is_err());
    pending.settle(Some(0.25), Some(100))?;
    assert_eq!(reopened.remaining()?, (3, Some(0.75)));
    reopened.reserve()?.settle(Some(0.75), Some(10))?;
    assert!(meter.reserve().is_err());
    let tokens = create("budget 2 50 - x")?;
    tokens.reserve()?.settle(None, Some(51))?;
    assert!(tokens.reserve().is_err());
    let uncertain = create("budget 2 - 1 x")?;
    assert!(uncertain.reserve()?.settle(None, Some(10)).is_err());
    assert!(uncertain.reserve().is_err());
    let once = create("budget 1 - - x")?;
    assert!(meter.reserve().is_err());
    drop(once.reserve()?);
    assert!(once.reserve().is_err());
    Ok(())
}

pub struct Receipt(Meter);
impl Receipt {
    pub fn settle(self, cost: Option<f64>, tokens: Option<u64>) -> Result<()> {
        self.0.update(|limits| {
            ensure!(limits.settled < limits.used, "invalid goal reservation");
            if limits.tokens.is_some() {
                limits.total_tokens = limits
                    .total_tokens
                    .checked_add(tokens.context("goal token usage unavailable")?)
                    .context("goal token overflow")?;
            }
            if limits.usd.is_some() {
                let price = cost.context("goal price unavailable")?;
                limits.total_usd += price;
                ensure!(
                    price >= 0. && limits.total_usd.is_finite(),
                    "invalid goal cost"
                );
            }
            limits.settled += 1;
            Ok(())
        })
    }
}
