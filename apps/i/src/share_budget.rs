use crate::config::ShareLimits;
use anyhow::{Context, Result, ensure};
use i_session::state::{Lock, atomic, read_bounded};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Budget {
    goal: Option<i_services::goal_budget::Meter>,
    path: Option<PathBuf>,
    requests: Option<u64>,
    usd: Option<f64>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    requests: u64,
    priced: u64,
    estimated_usd: f64,
}

// Only the dispatching call owns a ticket. Never reconstruct one from a
// checkpoint: a crash can leave an unknown charge, not permission to resend.
pub(super) enum Ticket {
    Share(Option<(PathBuf, u64)>),
    Goal(i_services::goal_budget::Receipt),
}

fn update(path: &Path, change: impl FnOnce(&mut Ledger) -> Result<()>) -> Result<()> {
    let _lock = Lock::acquire(&path.with_extension("share-budget-lock"))?;
    let mut ledger: Ledger = match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(meta.is_file(), "invalid Share budget file");
            serde_json::from_slice(&read_bounded(path, 4096)?)?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        ledger.priced <= ledger.requests && ledger.estimated_usd >= 0.0,
        "invalid Share budget"
    );
    change(&mut ledger)?;
    atomic(path, &serde_json::to_value(ledger)?)?;
    #[cfg(unix)]
    std::fs::File::open(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?
    .sync_all()?;
    Ok(())
}

impl Budget {
    pub(super) fn metered_goal(&self) -> bool {
        self.goal.is_some()
    }

    pub(super) fn reserve_quoted(
        &self,
        micros: u64,
        tokens: u64,
        review: Option<&i_services::fleet::ledger::Config>,
    ) -> Result<Ticket> {
        let Some(meter) = &self.goal else {
            return self.reserve();
        };
        let spare = review
            .map(|config| i_services::goal_budget::Headroom {
                requests: config.reserve_requests,
                micros: config.reserve_micros,
                tokens: config.reserve_tokens,
            })
            .unwrap_or_default();
        meter
            .reserve_quoted(micros, tokens, spare)
            .map(Ticket::Goal)
    }

    pub(super) fn goal(
        session: Option<&Path>,
        id: &str,
        usage: &mut crate::task_usage::TaskUsage,
    ) -> Result<Self> {
        let meter =
            i_services::goal_budget::Meter::open(session.context("goal requires session")?, id)?;
        let (requests, usd) = meter.remaining()?;
        usage.restrict(requests, usd)?;
        Ok(Self {
            goal: Some(meter),
            ..Self::default()
        })
    }

    pub(super) fn new(session: Option<&Path>, limits: &ShareLimits) -> Result<Self> {
        let requests = limits.session_max_requests;
        let usd = limits.session_max_estimated_usd;
        if requests.is_none() && usd.is_none() {
            return Ok(Self::default());
        }
        ensure!(requests != Some(0), "invalid Share session request limit");
        ensure!(
            usd.is_none_or(|n| n.is_finite() && n > 0.0),
            "invalid Share session USD limit"
        );
        let session = session.context("Share session limits require a saved session")?;
        let mut path = session.as_os_str().to_owned();
        path.push(".share-budget");
        Ok(Self {
            goal: None,
            path: Some(path.into()),
            requests,
            usd,
        })
    }

    pub(super) fn reserve(&self) -> Result<Ticket> {
        if let Some(meter) = &self.goal {
            return meter.reserve().map(Ticket::Goal);
        }
        let Some(path) = &self.path else {
            return Ok(Ticket::Share(None));
        };
        let mut number = 0;
        update(path, |ledger| {
            ensure!(
                self.requests.is_none_or(|n| ledger.requests < n),
                "Share session request budget exhausted"
            );
            if let Some(cap) = self.usd {
                ensure!(
                    ledger.requests == ledger.priced,
                    "Share session cost unknown; host review required"
                );
                ensure!(
                    ledger.estimated_usd < cap,
                    "Share session cost budget exhausted"
                );
            }
            number = ledger
                .requests
                .checked_add(1)
                .context("Share request counter exhausted")?;
            ledger.requests = number;
            Ok(())
        })?;
        Ok(Ticket::Share(Some((path.clone(), number))))
    }
}

impl Ticket {
    pub(super) fn settle(self, cost: Option<f64>, tokens: Option<u64>) -> Result<()> {
        let (path, number, cost) = match (self, cost) {
            (Ticket::Goal(receipt), cost) => return receipt.settle(cost, tokens),
            (Ticket::Share(Some((path, number))), Some(cost)) => (path, number, cost),
            _ => return Ok(()),
        };
        update(&path, |ledger| {
            ensure!(
                number <= ledger.requests && ledger.priced < ledger.requests,
                "invalid Share budget reservation"
            );
            ledger.estimated_usd += cost;
            ensure!(
                cost >= 0.0 && ledger.estimated_usd.is_finite(),
                "invalid Share estimate"
            );
            ledger.priced += 1;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_reservations_cannot_overspend_or_lose_settlements() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.json");
        let limits = ShareLimits {
            session_max_requests: Some(4),
            ..Default::default()
        };
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..12)
                .map(|_| {
                    scope.spawn(|| {
                        let ticket = Budget::new(Some(&path), &limits).unwrap().reserve().ok()?;
                        ticket.settle(Some(0.25), None).unwrap();
                        Some(())
                    })
                })
                .collect();
            assert_eq!(
                workers
                    .into_iter()
                    .filter_map(|t| t.join().unwrap())
                    .count(),
                4
            );
        });
        let file = dir.path().join("demo.json.share-budget");
        let ledger: Ledger = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(
            (ledger.requests, ledger.priced, ledger.estimated_usd),
            (4, 4, 1.0)
        );
    }

    #[test]
    fn interrupted_unknown_and_corrupt_state_never_reset_a_cost_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.json");
        let limits = ShareLimits {
            session_max_estimated_usd: Some(1.0),
            ..Default::default()
        };
        let open = || Budget::new(Some(&path), &limits).unwrap();
        let ticket = open().reserve().unwrap();
        assert!(open().reserve().is_err());
        drop(ticket);
        assert!(open().reserve().is_err());
        let file = dir.path().join("demo.json.share-budget");
        std::fs::write(&file, b"{").unwrap();
        assert!(open().reserve().is_err());
        assert_eq!(std::fs::read(file).unwrap(), b"{");
    }

    #[test]
    fn invalid_or_duplicate_settlement_cannot_change_the_share_ledger() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("demo.json");
        let file = dir.path().join("demo.json.share-budget");
        let open = |cap| {
            Budget::new(
                Some(&path),
                &ShareLimits {
                    session_max_estimated_usd: Some(cap),
                    ..Default::default()
                },
            )
        };
        for invalid in [0., f64::INFINITY] {
            assert!(open(invalid).is_err());
        }
        let b = open(1.)?;
        let t = b.reserve()?;
        let held = std::fs::read(&file)?;
        assert!(t.settle(Some(-1.), None).is_err());
        assert!(
            Ticket::Share(Some((file.clone(), 2)))
                .settle(Some(0.1), None)
                .is_err()
        );
        assert_eq!(std::fs::read(&file)?, held);
        for (total, priced) in [(-1., 0), (0., 2)] {
            let invalid = serde_json::to_vec(&Ledger {
                requests: 1,
                priced,
                estimated_usd: total,
            })?;
            std::fs::write(&file, &invalid)?;
            assert!(b.reserve().is_err());
            assert_eq!(std::fs::read(&file)?, invalid);
        }
        Ok(())
    }
}
