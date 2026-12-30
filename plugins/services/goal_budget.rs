//! A reservation is durable before dispatch; an unknown outcome is never refunded.
use super::goal::Goal;
use anyhow::{Context, Result, ensure};
use i_session::state;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const ENV: &str = "I_CONSOLE_GOAL_BUDGET";

#[derive(Serialize, Deserialize)]
struct Hold {
    owner: Uuid,
    number: u64,
    micros: u64,
    tokens: u64,
}

#[derive(Default)]
pub struct Headroom {
    pub requests: u64,
    pub micros: u64,
    pub tokens: u64,
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<Hold>,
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
            pending: Vec::new(),
        };
        limits.check()?;
        Ok((Some(limits), objective))
    }

    pub fn check(&self) -> Result<()> {
        self.admit(None)
    }

    fn admit(&self, owner: Option<Uuid>) -> Result<()> {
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
            if self.pending.is_empty() {
                self.settled == self.used
                    || (self.tokens.is_none() && self.usd.is_none() && owner.is_none())
            } else {
                self.used - self.settled == self.pending.len() as u64
                    && self.pending.iter().all(|hold| Some(hold.owner) == owner)
            },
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
        let near = |used: u64, cap: u64| u128::from(used) * 5 >= u128::from(cap) * 4;
        if near(self.used, self.requests)
            || self.tokens.is_some_and(|cap| near(self.total_tokens, cap))
            || self.usd.is_some_and(|cap| self.total_usd >= 0.8 * cap)
        {
            text.push_str(" · ⚠ budget ≥80%");
        }
        if self.settled != self.used {
            text.push_str(" · incomplete usage");
        }
        text
    }
}

#[derive(Clone)]
pub struct Meter {
    path: PathBuf,
    id: Uuid,
    owner: Uuid,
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
            owner: Uuid::new_v4(),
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
        super::goal::documents::pin(&self.path, &mut goal)?;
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
            Ok(Receipt(self.clone(), None))
        })
    }

    /// Only this live meter can overlap its own outstanding quotes. A new
    /// process cannot infer completion or reclaim a crashed owner's holds.
    pub fn reserve_quoted(&self, micros: u64, tokens: u64, spare: Headroom) -> Result<Receipt> {
        self.update(|limits| {
            limits.admit(Some(self.owner))?;
            ensure!(
                tokens > 0 && micros > 0 && limits.pending.len() < 4,
                "invalid concurrent goal quote"
            );
            ensure!(
                limits.requests - limits.used > spare.requests,
                "goal request limit reached"
            );
            let mut cost = u128::from(micros) + u128::from(spare.micros);
            let mut count =
                u128::from(tokens) + u128::from(spare.tokens) + u128::from(limits.total_tokens);
            for h in &limits.pending {
                cost += u128::from(h.micros);
                count += u128::from(h.tokens);
            }
            ensure!(
                limits.tokens.is_none_or(|cap| count <= u128::from(cap)),
                "goal token limit reached"
            );
            ensure!(
                limits
                    .usd
                    .is_none_or(|cap| limits.total_usd + cost as f64 / 1e6 <= cap),
                "goal estimated cost limit reached"
            );
            limits.used += 1;
            limits.pending.push(Hold {
                owner: self.owner,
                number: limits.used,
                micros,
                tokens,
            });
            Ok(Receipt(self.clone(), Some(limits.used)))
        })
    }
}

#[test]
fn malformed_meter_and_foreign_receipts_fail_before_debit() -> Result<()> {
    let mut limits = Limits::parse("budget 10 - - check")?.0.unwrap();
    limits.used = 1;
    limits.check()?;
    assert!(limits.admit(Some(Uuid::new_v4())).is_err());
    limits.settled = 2;
    assert!(limits.check().is_err());
    limits.settled = 1;
    for bad in [f64::INFINITY, -0.5] {
        limits.total_usd = bad;
        assert!(limits.check().is_err());
    }
    limits.total_usd = 0.;
    let owner = Uuid::new_v4();
    limits.pending.push(Hold {
        owner,
        number: 1,
        micros: 1,
        tokens: 1,
    });
    assert!(limits.admit(Some(owner)).is_err());
    Ok(())
}

#[test]
fn quoted_goal_holds_share_only_the_live_owner_and_settle_by_number() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("goals"))?;
    let path = dir.path().join("goals/demo.json");
    let session = dir.path().join("sessions/demo.json");
    let limits = Limits::parse("budget 5 1000 1 demo")?.0.unwrap();
    let id = limits.id.to_string();
    state::atomic(
        &path,
        &serde_json::json!({"objective":"demo","done":false,"budget":limits}),
    )?;
    let meter = Meter::open(&session, &id)?;
    let reopened = Meter::open(&session, &id)?;
    let spare = || Headroom {
        requests: 1,
        tokens: 100,
        micros: 100_000,
    };
    let first = meter.reserve_quoted(300_000, 300, spare())?;
    let second = meter.reserve_quoted(300_000, 300, spare())?;
    let saved = std::fs::read(&path)?;
    assert!(reopened.reserve_quoted(1, 1, spare()).is_err());
    assert!(meter.reserve().is_err());
    for (price, tokens) in [(0, 1), (1, 0), (300_001, 1), (1, 301)] {
        assert!(meter.reserve_quoted(price, tokens, spare()).is_err());
    }
    assert_eq!(std::fs::read(&path)?, saved);
    let parent = meter.reserve_quoted(300_000, 300, spare())?;
    second.settle(Some(0.125), Some(100))?;
    assert!(reopened.remaining().is_err());
    first.settle(Some(0.25), Some(200))?;
    parent.settle(Some(0.125), Some(100))?;
    assert_eq!(reopened.remaining()?, (2, Some(0.5)));
    let interrupted = meter.reserve_quoted(1, 1, spare())?;
    assert!(meter.reserve_quoted(1, 1, spare()).is_err());
    let saved = std::fs::read(&path)?;
    assert!(interrupted.settle(None, Some(1)).is_err());
    assert_eq!(std::fs::read(&path)?, saved);
    assert!(reopened.remaining().is_err());
    assert!(reopened.reserve().is_err());
    let mut finished = meter.read()?;
    finished.done = true;
    state::atomic(&path, &serde_json::to_value(finished)?)?;
    assert!(meter.read().is_err());
    Ok(())
}

#[test]
fn late_receipt_cannot_charge_the_replacement_goal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("goals"))?;
    let session = dir.path().join("sessions/demo.json");
    let path = dir.path().join("goals/demo.json");
    let open = || -> Result<Meter> {
        let budget = Limits::parse("budget 2 - - run")?.0.unwrap();
        let id = budget.id.to_string();
        state::atomic(
            &path,
            &serde_json::json!({"objective":"run","budget":budget,"done":false}),
        )?;
        Meter::open(&session, &id)
    };
    let stale = open()?.reserve()?;
    let current = open()?;
    let live = current.reserve()?;
    let pending = std::fs::read(&path)?;
    assert!(stale.settle(Some(0.25), Some(3)).is_err());
    assert_eq!(std::fs::read(&path)?, pending);
    // With only a request cap, the reservation already debited its full cost.
    assert_eq!(current.remaining()?, (1, None));
    assert!(
        current
            .read()?
            .budget
            .unwrap()
            .summary()
            .contains("incomplete usage")
    );
    live.settle(None, None)?;
    assert_eq!(current.remaining()?, (1, None));
    assert_eq!(current.read()?.budget.unwrap().summary(), "requests 1/2");
    Ok(())
}

#[test]
fn goal_budget_warns_at_eighty_percent() -> Result<()> {
    let (limits, text) = Limits::parse("budgeting is the task")?;
    assert!(limits.is_none());
    assert_eq!(text, "budgeting is the task");
    let mut limits = Limits::parse("budget 10 1000 1 demo")?.0.unwrap();
    limits.used = 7;
    assert!(!limits.summary().contains("80%"));
    limits.used = 8;
    assert!(limits.summary().contains("80%"));
    limits.used = 0;
    limits.total_tokens = 800;
    assert!(limits.summary().contains("80%"));
    limits.total_tokens = 0;
    limits.total_usd = 0.8;
    assert!(limits.summary().contains("80%"));
    Ok(())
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
    super::goal::documents::append(&path, &meter.read()?, "preserve")?;
    let pending = meter.reserve()?;
    let reopened = Meter::open(&session, &meter.id.to_string())?;
    assert!(reopened.reserve().is_err());
    pending.settle(Some(0.25), Some(100))?;
    assert_eq!(reopened.remaining()?, (3, Some(0.75)));
    let mut saved = reopened.read()?;
    assert_eq!(saved.document_version, 0);
    assert!(super::goal::documents::activate(&path, &mut saved)?);
    assert_eq!(saved.document_version, 1);
    reopened.reserve()?.settle(Some(0.75), Some(10))?;
    assert!(meter.reserve().is_err());
    let tokens = create("budget 2 50 - x")?;
    tokens.reserve()?.settle(None, Some(51))?;
    assert!(tokens.reserve().is_err());
    let uncertain = create("budget 2 - 1 x")?;
    assert!(uncertain.reserve()?.settle(Some(-0.5), None).is_err());
    assert!(uncertain.reserve().is_err());
    let uncertain = create("budget 2 - 1 x")?;
    assert!(uncertain.reserve()?.settle(None, Some(10)).is_err());
    assert!(uncertain.reserve().is_err());
    let once = create("budget 1 - - x")?;
    assert!(meter.reserve().is_err());
    drop(once.reserve()?);
    assert!(once.reserve().is_err());
    Ok(())
}

pub struct Receipt(Meter, Option<u64>);
impl Receipt {
    pub fn settle(self, cost: Option<f64>, tokens: Option<u64>) -> Result<()> {
        self.0.update(|limits| {
            ensure!(limits.settled < limits.used, "invalid goal reservation");
            if let Some(number) = self.1 {
                let i = limits
                    .pending
                    .iter()
                    .position(|h| h.number == number && h.owner == self.0.owner)
                    .context("missing goal quote")?;
                limits.pending.swap_remove(i);
            }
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
