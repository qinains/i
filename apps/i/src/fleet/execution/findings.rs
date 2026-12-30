//! A risk can predict one host check, not prove its cause or grant authority.
//! Keep only ordinals and counts; never expose review text in the task report.
use super::*;

#[derive(Default)]
pub(super) struct Findings {
    pending: [bool; 8],
    corroborated: u64,
    not_observed: u64,
    duplicate: u64,
    unverified: u64,
    last: (u64, u64),
}

impl Findings {
    // A later reply may be superseded without running verification itself.
    pub(super) fn commit_attempt(&mut self) {
        self.last = (0, 0);
    }

    pub(super) fn discard_pending(&mut self) {
        self.pending.fill(false);
    }

    pub(super) fn report(&self, report: &mut Value) {
        if self.corroborated + self.not_observed + self.duplicate + self.unverified > 0 {
            report["review_findings"] = json!({
                "corroborated":self.corroborated, "not_observed":self.not_observed,
                "duplicate":self.duplicate, "unverified":self.unverified
            });
        }
    }
}

impl Plan {
    // Called only on validated, fresh, foreground review output.
    pub(crate) fn review_findings(&mut self, output: &str) {
        let Ok(receipt) = serde_json::from_str::<Value>(output) else {
            return;
        };
        let risks = &receipt["results"][0]["review"]["risks"];
        for risk in risks
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let marker = risk.strip_prefix("check:").map(str::as_bytes);
            if let Some([n @ b'1'..=b'8']) = marker
                && std::mem::replace(&mut self.findings.pending[usize::from(*n - b'1')], true)
            {
                self.findings.duplicate += 1;
            } else {
                // This also covers no verifier, ordinary prose and steering.
                self.findings.unverified += 1;
            }
        }
    }

    pub(crate) fn checked_review_findings(&mut self, failures: &[bool]) {
        let f = &mut self.findings;
        f.commit_attempt();
        // Consume once even if some or all of the checks were unavailable.
        let pending = std::mem::take(&mut f.pending);
        for (predicted, &failed) in pending.into_iter().zip(failures) {
            if predicted {
                f.unverified -= 1;
                if failed {
                    f.corroborated += 1;
                    f.last.0 += 1;
                } else {
                    f.not_observed += 1;
                    f.last.1 += 1;
                }
            }
        }
    }

    // Verification precedes the final steering and reply-seal boundaries.
    pub(crate) fn supersede_review_findings(&mut self) {
        let f = &mut self.findings;
        let (hits, misses) = std::mem::take(&mut f.last);
        f.corroborated -= hits;
        f.not_observed -= misses;
        f.unverified += hits + misses;
        f.discard_pending();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submit(plan: &mut Plan, risks: &[&str]) {
        let output = json!({"results":[{"review":{"risks":risks,
            "conclusion":"not a verdict","remaining":["check:3"],"evidence":["check:4"]}}]});
        plan.review_findings(&output.to_string());
    }

    fn counts(hits: u64, misses: u64, duplicates: u64, unknown: u64) -> Value {
        json!({"corroborated":hits,"not_observed":misses,"duplicate":duplicates,"unverified":unknown})
    }

    #[test]
    fn only_exact_check_predictions_match_the_next_complete_run() {
        let mut p = Plan::default();
        p.review_findings("invalid");
        p.review_findings("{}");
        submit(&mut p, &[]);
        assert!(p.report().get("review_findings").is_none());
        submit(&mut p, &["check:1", "check:1", "check:2", "check:8"]);
        submit(
            &mut p,
            &["check:8", "sensitive prose", "check:01", "check:1 "],
        );
        submit(&mut p, &["check:0", "check:9", "check:10", "CHECK:1"]);
        assert_eq!(p.report()["review_findings"], counts(0, 0, 2, 10));
        assert!(!p.report().to_string().contains("sensitive"));
        p.checked_review_findings(&[true, false, true, true, true, true, true, true]);
        assert_eq!(p.report()["review_findings"], counts(2, 1, 2, 7));
        p.checked_review_findings(&[false; 8]);
        assert_eq!(p.report()["review_findings"], counts(2, 1, 2, 7));
    }

    #[test]
    fn superseding_a_later_unchecked_reply_keeps_the_previous_verdict() {
        let mut p = Plan::default();
        submit(&mut p, &["check:1"]);
        p.checked_review_findings(&[true]);
        p.before_request(false);
        p.supersede_review_findings();
        assert_eq!(p.report()["review_findings"], counts(1, 0, 0, 0));
    }

    #[test]
    fn supersession_only_retracts_the_latest_attempt() -> Result<()> {
        let mut p = Plan::default();
        submit(&mut p, &["check:1", "check:8"]);
        p.checked_review_findings(&[true]);
        submit(&mut p, &["check:1", "check:2"]);
        p.checked_review_findings(&[false, true]);
        assert_eq!(p.report()["review_findings"], counts(2, 1, 0, 1));
        p.supersede_review_findings();
        p.supersede_review_findings();
        assert_eq!(p.report()["review_findings"], counts(1, 0, 0, 3));
        submit(&mut p, &["check:2"]);
        p.input(Some("new scope"))?;
        p.checked_review_findings(&[true; 8]);
        submit(&mut p, &["check:2"]);
        p.checked_review_findings(&[]);
        p.checked_review_findings(&[true; 8]);
        assert_eq!(p.report()["review_findings"], counts(1, 0, 0, 5));
        Ok(())
    }
}
