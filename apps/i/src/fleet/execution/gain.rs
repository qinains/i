//! Gate optional work before admission. Never cancel admitted work,
//! alter a budget, infer acceptance from a child, or replace a requested review.
use super::*;
use i_services::fleet::settings::Analysis;

pub(super) struct Route {
    review_only: bool,
    report: Value,
}

impl Plan {
    fn discretionary(&self) -> bool {
        self.may_group() && self.scope == Scope::Independent && self.may_delegate()
    }

    pub(crate) fn review_only(&self) -> bool {
        self.route.as_ref().is_some_and(|route| route.review_only) && self.discretionary()
    }

    pub(in crate::fleet) fn check_batch(&self, review: bool, reuse: bool) -> Result<()> {
        self.check(crate::fleet::delegate::TOOL)?;
        ensure!(
            review || reuse || !self.review_only(),
            "Continue locally; only independent review is available for paid work."
        );
        Ok(())
    }

    // One lane cannot overlap any pair, even on a cold route. The quote
    // is not a charge. Preserve the separate review and reuse paths.
    pub(super) fn check_serial_split(
        &mut self,
        jobs: usize,
        lanes: usize,
        quote: u128,
    ) -> Result<()> {
        if lanes == 1 && quote > 0 && self.discretionary() && !crate::goal_tools_enabled() {
            self.route = Some(Route {
                review_only: true,
                report: json!({"reason":"serial_capacity","jobs":jobs,"lanes":lanes,
                    "quote_micros":quote,"max_saved_ms":0}),
            });
            anyhow::bail!(
                "No parallel capacity. Continue locally; independent review remains available."
            );
        }
        Ok(())
    }

    // The wall span includes refills and gaps. Using only the longest child
    // would price sequential waves as if all jobs started together.
    pub(in crate::fleet) fn measure_wave(
        &mut self,
        policy: Analysis,
        samples: &[Value],
        wave_ms: u64,
    ) {
        let priced = policy.micros_per_second != 0;
        if !self.discretionary() || (!priced && policy.overhead_ms == 0) || samples.len() < 2 {
            return;
        }
        let mut total = 0u64;
        let mut peak = 0;
        let mut usd = 0.0;
        for row in samples {
            let (Some(ms), Some(price)) = (
                row["elapsed_ms"].as_u64(),
                row["receipts"][0]["estimated_usd"].as_f64(),
            ) else {
                return;
            };
            if row["ok"] != true || row["calls"] != 1 || price < 0.0 {
                return;
            }
            total = total.saturating_add(ms);
            peak = peak.max(ms);
            usd += price;
        }
        let saved = total
            .saturating_sub(wave_ms.max(peak))
            .saturating_sub(u64::from(policy.overhead_ms));
        let paid = (usd * 1e6).round() as u64;
        // Positive overlap has no monetary value assigned unless the user
        // provided one. Only rule out a paid repeat when no time was saved.
        if !priced && (saved > 0 || paid == 0) {
            return;
        }
        let worth =
            priced.then(|| saved.saturating_mul(u64::from(policy.micros_per_second)) / 1000);
        let review_only = paid > 0 && worth.is_none_or(|worth| paid >= worth);
        self.route = Some(Route {
            review_only,
            report: json!({"reason":if !priced {"no_overlap"} else if review_only {"observed_overhead"} else {"parallel_gain"},
                "child_total_ms":total,"wave_ms":wave_ms,"overhead_ms":policy.overhead_ms,
                "paid_micros":paid,"max_saved_ms":saved,"max_value_micros":worth}),
        });
    }

    pub(crate) fn repair(&mut self) {
        if self.discretionary() {
            self.route = Some(Route {
                review_only: true,
                report: json!({"reason":"verifier_repair"}),
            });
        }
    }

    pub(super) fn route_report(&self, report: &mut Value) {
        if let Some(route) = &self.route {
            report["route"] = route.report.clone();
            report["route"]["next"] = json!(if !self.may_delegate() {
                "local"
            } else if self.review_only() {
                "local_or_review"
            } else {
                "parallel_or_review"
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto() -> Plan {
        let mut p = Plan::local(Preference::Auto);
        p.input(Some("migrate across modules")).unwrap();
        p
    }

    #[test]
    fn serial_preflight_only_blocks_optional_paid_fanout() -> Result<()> {
        let history = history::History::default();
        let mut p = auto();
        p.value(Analysis::default(), &[1], 1, 100, &history)?;
        p.value(Analysis::default(), &[0, 0], 1, 100, &history)?;
        p.value(Analysis::default(), &[2, 3], 2, 100, &history)?;
        assert!(!p.review_only());
        assert!(
            p.value(Analysis::default(), &[2, 3], 1, 100, &history)
                .is_err()
        );
        assert_eq!(p.report()["route"]["reason"], "serial_capacity");
        assert_eq!(p.report()["route"]["quote_micros"], 5);
        assert!(p.check_batch(false, false).is_err());
        p.check_batch(true, false)?;
        p.check_batch(false, true)?;
        p.input(Some("new task"))?;
        p.check_batch(false, false)?;
        p.input(Some("independently review in parallel"))?;
        p.value(Analysis::default(), &[2, 3], 1, 100, &history)?;
        assert!(!p.review_only());
        Ok(())
    }

    #[test]
    fn serial_preflight_preserves_goal_mode_without_a_checklist() -> Result<()> {
        let key = "I_TEST_SERIAL_GOAL";
        if std::env::var_os(key).is_none() {
            let status = std::process::Command::new(std::env::current_exe()?)
                .arg("serial_preflight_preserves_goal_mode_without_a_checklist")
                .env(key, "1")
                .env("I_APPROVAL_TOKEN", "fixture")
                .env(i_protocol::goal_input::GOAL_ENV, "1")
                .env_remove("I_CONSOLE_SHARED_TASK")
                .status()?;
            assert!(status.success());
            return Ok(());
        }
        assert!(crate::goal_tools_enabled());
        let mut p = auto();
        p.value(
            Analysis::default(),
            &[1, 2],
            1,
            100,
            &history::History::default(),
        )?;
        p.check_batch(false, false)
    }

    #[test]
    fn actual_overlap_and_host_repair_only_gate_discretionary_jobs() -> Result<()> {
        let mut p = auto();
        let policy = Analysis {
            micros_per_second: 1000,
            overhead_ms: 10,
            ..Default::default()
        };
        let sample = |ms: u64| json!({"ok":true,"calls":1,"elapsed_ms":ms,"receipts":[{"estimated_usd":0.00005}]});
        p.measure_wave(policy, &[sample(10)], 10);
        assert!(p.report().get("route").is_none());
        let free = json!({"ok":true,"calls":1,"elapsed_ms":1,"receipts":[{"estimated_usd":0.0}]});
        p.measure_wave(policy, &[free.clone(), free], 1);
        assert!(!p.review_only());
        p.measure_wave(policy, &[sample(111), sample(200)], 200);
        p.check_batch(false, false)?;
        assert_eq!(p.report()["route"]["max_value_micros"], 101);
        assert_eq!(p.report()["route"]["paid_micros"], 100);
        p.measure_wave(policy, &[sample(110), sample(400)], 400);
        assert!(p.check_batch(false, false).is_err());
        p.check_batch(true, false)?;
        p.check_batch(false, true)?;
        assert_eq!(p.report()["route"]["next"], "local_or_review");
        p.input(Some("new task"))?;
        p.check_batch(false, false)?;
        assert!(p.report().get("route").is_none());
        p.repair();
        assert_eq!(p.report()["route"]["reason"], "verifier_repair");
        assert!(p.check_batch(false, false).is_err());
        p.check_batch(true, false)?;
        p.input(Some("do not delegate"))?;
        assert!(p.check_batch(true, false).is_err());
        assert!(p.check_batch(false, true).is_err());
        Ok(())
    }

    #[test]
    fn two_lanes_cannot_claim_a_four_lane_saving() -> Result<()> {
        let mut p = auto();
        let policy = Analysis {
            micros_per_second: 1000,
            overhead_ms: 10,
            ..Default::default()
        };
        let samples = vec![
            json!({"ok":true,"calls":1,"elapsed_ms":160,
            "receipts":[{"estimated_usd":0.00008}]});
            4
        ];
        p.measure_wave(policy, &samples, 320);
        let route = &p.report()["route"];
        assert_eq!(route["child_total_ms"], 640);
        assert_eq!(route["wave_ms"], 320);
        assert_eq!(route["overhead_ms"], 10);
        assert_eq!(route["max_saved_ms"], 310);
        assert_eq!(route["paid_micros"], 320);
        assert!(p.check_batch(false, false).is_err());
        p.check_batch(true, false)?;
        p.check_batch(false, true)?;
        for (wall, saved) in [(160, 470), (400, 230), (650, 0)] {
            let mut p = auto();
            p.measure_wave(policy, &samples, wall);
            assert_eq!(p.report()["route"]["max_saved_ms"], saved);
            assert_eq!(p.review_only(), saved <= 320);
        }
        Ok(())
    }

    #[test]
    fn explicit_coordination_time_can_rule_out_overlap_without_pricing_time() -> Result<()> {
        let mut p = auto();
        let policy = Analysis {
            overhead_ms: 50,
            ..Default::default()
        };
        let samples = vec![
            json!({"ok":true,"calls":1,"elapsed_ms":100,
            "receipts":[{"estimated_usd":0.0001}]});
            2
        ];
        p.measure_wave(Analysis::default(), &samples, 200);
        assert!(p.report().get("route").is_none());
        p.measure_wave(policy, &samples, 149);
        assert!(p.report().get("route").is_none());
        p.measure_wave(policy, &samples, 150);
        assert!(p.check_batch(false, false).is_err());
        let route = &p.report()["route"];
        assert_eq!(route["reason"], "no_overlap");
        assert!(route["max_value_micros"].is_null());
        assert_eq!(route["next"], "local_or_review");
        p.check_batch(true, false)?;
        p.check_batch(false, true)?;
        p.input(Some("new objective"))?;
        p.check_batch(false, false)?;
        let free = vec![
            json!({"ok":true,"calls":1,"elapsed_ms":100,
            "receipts":[{"estimated_usd":0}]});
            2
        ];
        p.measure_wave(policy, &free, 200);
        assert!(!p.review_only());
        Ok(())
    }

    #[test]
    fn missing_prices_failures_and_explicit_modes_do_not_change_route() -> Result<()> {
        let policy = Analysis {
            micros_per_second: 1,
            ..Default::default()
        };
        for row in [
            json!({}),
            json!({"ok":false,"calls":1,"elapsed_ms":1,"receipts":[{"estimated_usd":1}]}),
            json!({"ok":true,"calls":2,"elapsed_ms":1,"receipts":[{"estimated_usd":1}]}),
            json!({"ok":true,"calls":1,"elapsed_ms":1,"receipts":[{"estimated_usd":-1}]}),
        ] {
            let mut p = auto();
            p.measure_wave(policy, &[row.clone(), row], 1);
            assert!(p.report().get("route").is_none());
        }
        for mode in [Preference::Parallel, Preference::Fleet, Preference::Auto] {
            let mut p = Plan::local(mode);
            p.input(Some("independently review in parallel"))?;
            p.repair();
            p.check_batch(false, false)?;
            assert!(!p.review_only());
        }
        let mut p = auto();
        p.repair();
        p.take_over()?;
        assert_eq!(p.report()["route"]["next"], "local");
        assert!(p.check_batch(true, false).is_err());
        Ok(())
    }
}
