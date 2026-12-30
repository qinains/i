use super::*;
use crate::blockers::Kind;

impl TaskUsage {
    /// Validate the whole wave before dispatch. A missing receipt is not a refund.
    pub fn check_delegates(&self, quotes: &[u64]) -> Result<()> {
        ensure!(self.delegate_quotes.is_empty(), Kind::SubmissionUnknown);
        self.delegate_capacity(quotes, None)
    }

    pub(super) fn delegate_capacity(
        &self,
        quotes: &[u64],
        parent_quote: Option<u64>,
    ) -> Result<()> {
        ensure!(
            self.has_request_slots(quotes.len() as u64 + u64::from(parent_quote.is_some()) + 1),
            Kind::RequestLimit
        );
        let reserved = self
            .delegate_quotes
            .iter()
            .chain(quotes)
            .chain(parent_quote.iter())
            .try_fold(0u64, |sum, &quote| sum.checked_add(quote))
            .ok_or(Kind::CostLimit)?;
        if let Some(limit) = self.max_estimated_usd {
            ensure!(
                self.priced_responses + self.delegate_quotes.len() as u64 == self.requests,
                Kind::CostIncomplete
            );
            // The parent cannot resume at the stop threshold, even with a free slot.
            ensure!(
                self.estimated_usd * 1e6 + (reserved as f64) < limit * 1e6,
                Kind::CostLimit
            );
        }
        Ok(())
    }

    /// Atomically charge every child slot and hold one parent continuation,
    /// leaving a separate request for the final synthesis.
    pub fn begin_background(&mut self, quotes: &[u64], parent_quote: u64) -> Result<()> {
        self.begin_background_batch(quotes, parent_quote, false)
    }

    pub fn check_background(&self, quotes: &[u64], parent_quote: u64, overlap: bool) -> Result<()> {
        ensure!(!quotes.is_empty(), "empty background wave");
        ensure!(
            self.delegate_quotes.is_empty()
                || (overlap
                    && matches!(self.delegate_overlap,
                    DelegateOverlap::Ready(held) if parent_quote >= held)),
            Kind::SubmissionUnknown
        );
        ensure!(
            self.max_estimated_usd.is_some() && self.rates.is_some(),
            Kind::CostIncomplete
        );
        self.delegate_capacity(quotes, Some(parent_quote))
    }

    /// Only sibling batches in the same model response may share its continuation.
    pub fn begin_background_batch(
        &mut self,
        quotes: &[u64],
        parent_quote: u64,
        overlap: bool,
    ) -> Result<()> {
        self.check_background(quotes, parent_quote, overlap)?;
        self.delegate_quotes.extend_from_slice(quotes);
        self.requests += quotes.len() as u64;
        self.delegate_lane.requests += quotes.len() as u64;
        self.delegate_overlap = DelegateOverlap::Ready(parent_quote);
        Ok(())
    }

    /// Recheck before each send, including siblings still in flight.
    pub fn begin_delegate(&mut self, quote: u64) -> Result<()> {
        ensure!(
            matches!(self.delegate_overlap, DelegateOverlap::Disabled),
            Kind::SubmissionUnknown
        );
        self.delegate_capacity(&[quote], None)?;
        self.delegate_quotes.push(quote);
        self.requests += 1;
        self.delegate_lane.requests += 1;
        Ok(())
    }

    /// The caller owns receipt identity; equal quotes are interchangeable holds.
    pub fn observe_delegate(
        &mut self,
        usage: &Value,
        protocol: &str,
        quote: u64,
    ) -> Result<(Option<f64>, Option<u64>)> {
        self.settle_delegate(usage, protocol, quote, self.rates)
    }

    /// Rates come from the host's immutable task policy, never a worker receipt.
    pub fn observe_delegate_for(
        &mut self,
        policy: &ResourcePolicy,
        model: &str,
        usage: &Value,
        protocol: &str,
        quote: u64,
    ) -> Result<(Option<f64>, Option<u64>)> {
        let rates = Self::with_policy(policy, model)?.rates;
        ensure!(rates.is_some(), Kind::CostIncomplete);
        self.settle_delegate(usage, protocol, quote, rates)
    }

    fn settle_delegate(
        &mut self,
        usage: &Value,
        protocol: &str,
        quote: u64,
        rates: Option<Rates>,
    ) -> Result<(Option<f64>, Option<u64>)> {
        let index = self
            .delegate_quotes
            .iter()
            .position(|q| *q == quote)
            .ok_or_else(|| anyhow::anyhow!("delegate reservation not found"))?;
        self.delegate_quotes.swap_remove(index);
        if self.delegate_quotes.is_empty() {
            self.delegate_overlap = DelegateOverlap::Disabled;
        }
        Ok(self.record_response(usage, protocol, true, rates))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> ResourcePolicy {
        serde_json::from_value(json!({
            "max_requests": 4,
            "max_estimated_usd": 1.0,
            "rates": {
                "main":{"input":2,"cached":1,"output":4,"cache_write":3},
                "summary":{"input":4,"cached":2,"output":8}
            }
        }))
        .unwrap()
    }

    fn priced(input: u64) -> Value {
        json!({"prompt_tokens":input,"cached_tokens":0,"completion_tokens":0})
    }

    #[test]
    fn background_admission_is_all_or_nothing() -> Result<()> {
        let mut u = TaskUsage::with_policy(&policy(), "main")?;
        let fresh = u.snapshot();
        for (quotes, parent) in [
            (&[][..], 1),
            (&[1, 2, 3], 1),
            (&[300000, 300000], 400000),
            (&[1], u64::MAX),
        ] {
            assert!(u.begin_background(quotes, parent).is_err());
            assert_eq!(u.snapshot(), fresh);
        }
        let mut unpriced = TaskUsage::default();
        assert!(unpriced.begin_background(&[1], 1).is_err());
        assert_eq!(unpriced.requests, 0);
        u.begin_request()?;
        assert!(u.begin_background(&[1], 1).is_err());
        u.record(&priced(125000), "chat");
        let after_parent = u.snapshot();
        assert!(u.begin_background(&[500000], 250000).is_err());
        assert!(u.begin_background(&[1, 1], 1).is_err());
        assert_eq!(u.snapshot(), after_parent);
        u.begin_background(&[250000], 250000)?;
        assert_eq!(u.resources()["delegate"]["reserved_micros"], 250000);
        assert_eq!(u.resources()["remaining_requests"], 2);
        Ok(())
    }

    #[test]
    fn sibling_waves_share_one_continuation_without_rearming_it() -> Result<()> {
        let mut u = TaskUsage::with_policy(&policy(), "main")?;
        u.begin_background(&[300000], 300000)?;
        let held = u.snapshot();
        for (quotes, parent) in [(&[1][..], 2), (&[400000], 300000), (&[1, 2], 300000)] {
            assert!(u.begin_background_batch(quotes, parent, true).is_err());
            assert_eq!(u.snapshot(), held);
        }
        u.begin_background_batch(&[100000], 300000, true)?;
        u.begin_request()?;
        u.record(&priced(1), "chat");
        assert!(u.begin_background_batch(&[1], 300000, true).is_err());
        u.observe_delegate(&priced(2), "chat", 100000)?;
        assert!(u.begin_request().is_err());
        u.observe_delegate(&priced(3), "chat", 300000)?;
        u.begin_request()?;
        assert!(u.begin_request().is_err());
        Ok(())
    }

    #[test]
    fn background_allows_one_parent_but_never_a_summary_or_another_wave() -> Result<()> {
        for parent_first in [true, false] {
            let mut u = TaskUsage::with_policy(&policy(), "main")?;
            u.begin_background(&[125000, 250000], 300000)?;
            let held = u.snapshot();
            assert!(u.begin_background(&[1], 1).is_err());
            assert!(u.begin_delegate(1).is_err());
            assert!(u.begin_summary_for(&policy(), "summary").is_err());
            assert!(u.begin_refresh(5000, 0).is_err());
            assert_eq!(u.snapshot(), held);
            u.observe_delegate(&priced(62500), "chat", 125000)?;
            u.begin_request()?;
            u.observe_prefix(json!({"body_bytes":70}));
            assert!(u.begin_request().is_err());
            assert!(u.begin_summary().is_err());
            if parent_first {
                u.record(&priced(100000), "chat");
                assert!(u.begin_request().is_err());
                assert!(u.begin_delegate(0).is_err());
                assert!(u.check_delegates(&[1]).is_err());
                u.observe_delegate(&priced(125000), "chat", 250000)?;
            } else {
                u.observe_delegate(&priced(125000), "chat", 250000)?;
                assert!(u.begin_request().is_err());
                u.record(&priced(100000), "chat");
            }
            let state = u.resources();
            assert_eq!(state["remaining_requests"], 1);
            assert_eq!(state["unpriced_requests"], 0);
            assert_eq!(state["delegate"]["pending"], 0);
            assert_eq!(state["delegate"]["estimated_usd"], 0.375);
            assert_eq!(state["model"]["requests"], 1);
            assert_eq!(state["model"]["estimated_usd"], 0.2);
            assert_eq!(state["last_main_usage"]["input"], 100000);
            assert_eq!(state["prefix_stats"]["http_body_samples"], 1);
            u.begin_request()?;
            assert!(u.begin_request().is_err());
        }
        Ok(())
    }

    #[test]
    fn background_rechecks_cost_and_disarms_when_children_finish_first() -> Result<()> {
        let mut u = TaskUsage::with_policy(&policy(), "main")?;
        u.begin_background(&[100000, 200000], 400000)?;
        u.observe_delegate(&priced(250000), "chat", 100000)?;
        let prior = u.snapshot();
        assert!(u.begin_request().is_err());
        assert_eq!(u.snapshot(), prior);
        u.observe_delegate(&priced(62500), "chat", 200000)?;
        u.begin_request()?;
        assert!(u.begin_request().is_err());

        let mut u = TaskUsage::with_policy(&policy(), "main")?;
        u.begin_background(&[1, 2], 1)?;
        u.observe_delegate(&Value::Null, "chat", 1)?;
        assert!(u.begin_request().is_err());
        u.observe_delegate(&priced(5), "chat", 2)?;
        assert!(u.begin_request().is_err());
        assert!(u.begin_background(&[1], 1).is_err());
        Ok(())
    }

    #[test]
    fn parallel_receipts_preserve_parent_context_and_continuation() -> Result<()> {
        let mut u = TaskUsage::with_policy(&policy(), "main")?;
        u.begin_request()?;
        u.observe_prefix(
            json!({"first_change":"append_only","compared_prefix_items":1,
                                "prefix_scan_capped":false,"body_bytes":9}),
        );
        u.record(
            &json!({"prompt_tokens":125000,"cached_tokens":0,"completion_tokens":0}),
            "chat",
        );
        let parent = u.resources();
        let cache = u.cache_frame();
        assert!(u.check_delegates(&[1, 1, 1]).is_err());
        assert!(u.check_delegates(&[400000, 350000]).is_err());
        assert!(u.check_delegates(&[u64::MAX, 1]).is_err());
        u.check_delegates(&[400000, 300000])?;
        assert_eq!(u.resources(), parent);
        u.begin_delegate(400000)?;
        assert!(u.begin_delegate(360000).is_err());
        u.begin_delegate(300000)?;
        assert!(u.begin_delegate(1).is_err());
        assert!(u.begin_request().is_err());
        assert_eq!(u.resources()["delegate"]["reserved_micros"], 700000);
        let answer = json!({"input_tokens":50000,"cache_read_input_tokens":25000,
                            "cache_creation_input_tokens":25000,"output_tokens":12500});
        let (cost, tokens) = u.observe_delegate(&answer, "anthropic", 300000)?;
        assert!((cost.unwrap() - 0.25).abs() < 1e-12);
        assert_eq!(tokens, Some(112500));
        assert_eq!(u.resources()["delegate"]["reserved_micros"], 400000);
        let partial = u.snapshot();
        assert!(u.observe_delegate(&answer, "anthropic", 300000).is_err());
        assert_eq!(u.snapshot(), partial);
        let counts = json!({"input_tokens":125000,"input_tokens_details":{"cached_tokens":0},
                             "output_tokens":0});
        assert_eq!(
            u.observe_delegate(&counts, "responses", 400000)?,
            (Some(0.25), Some(125000))
        );
        let report = u.snapshot();
        let r = &report["resources"];
        assert_eq!(r["remaining_requests"], 1);
        assert_eq!(r["delegate"]["pending"], 0);
        assert_eq!(r["delegate"]["requests"], 2);
        assert_eq!(r["delegate"]["priced_responses"], 2);
        assert_eq!(r["delegate"]["cache_zero_after_append"], 0);
        assert_eq!(r["delegate"]["estimated_usd"], 0.5);
        assert_eq!(r["estimated_usd"], 0.75);
        assert_eq!(report["responses"], 3);
        assert_eq!(report["input"]["tokens"], 350000);
        assert_eq!(report["cached_input"]["tokens"], 25000);
        assert_eq!(report["output"]["tokens"], 12500);
        for field in [
            "model",
            "summary",
            "cache_refresh",
            "last_usage",
            "last_main_usage",
            "model_input_span",
            "prefix",
            "prefix_stats",
            "fold_stats",
        ] {
            assert_eq!(r[field], parent[field], "{field}");
        }
        assert_eq!(u.cache_frame(), cache);
        u.begin_request()?;
        assert!(u.begin_request().is_err());
        Ok(())
    }

    #[test]
    fn unknown_and_unpriced_receipts_never_authorize_another_priced_wave() -> Result<()> {
        let mut u = TaskUsage::with_policy(&policy(), "main")?;
        u.begin_delegate(1000)?;
        u.begin_delegate(1000)?;
        assert_eq!(
            u.observe_delegate(&Value::Null, "chat", 1000)?,
            (None, None)
        );
        assert_eq!(u.resources()["delegate"]["pending"], 1);
        assert!(u.check_delegates(&[1]).is_err());
        assert!(u.begin_delegate(1).is_err());
        u.observe_delegate(&Value::Null, "chat", 1000)?;
        assert_eq!(u.resources()["unpriced_requests"], 2);
        assert!(u.check_delegates(&[1]).is_err());
        assert!(u.begin_request().is_err());
        let mut unpriced = TaskUsage::default();
        unpriced.begin_delegate(0)?;
        assert!(unpriced.check_delegates(&[0]).is_err());
        let counts = json!({"prompt_tokens":4,"completion_tokens":3});
        assert_eq!(
            unpriced.observe_delegate(&counts, "chat", 0)?,
            (None, Some(7))
        );
        unpriced.check_delegates(&[0])?;
        assert!(unpriced.last_total_tokens().is_none());
        Ok(())
    }

    #[test]
    fn child_settlement_uses_selected_model_rates_and_preserves_a_missing_quote() -> Result<()> {
        let p = policy();
        let mut u = TaskUsage::with_policy(&p, "main")?;
        u.begin_background(&[500000], 300000)?;
        u.begin_request()?;
        let held = u.snapshot();
        assert!(
            u.observe_delegate_for(&p, "missing", &priced(125000), "chat", 500000)
                .is_err()
        );
        assert_eq!(u.snapshot(), held);
        assert_eq!(
            u.observe_delegate_for(&p, "summary", &priced(125000), "chat", 500000)?,
            (Some(0.5), Some(125000))
        );
        assert_eq!(u.record_cost(&priced(125000), "chat"), Some(0.25));
        assert_eq!(u.resources()["estimated_usd"], 0.75);
        assert_eq!(u.resources()["delegate"]["estimated_usd"], 0.5);
        assert_eq!(u.resources()["model"]["estimated_usd"], 0.25);
        assert_eq!(u.summary_meter(), (0, 0, 0.0));
        Ok(())
    }

    #[test]
    fn delegate_prices_do_not_use_a_different_summary_model() -> Result<()> {
        let policy = policy();
        let mut u = TaskUsage::with_policy(&policy, "main")?;
        u.begin_summary_for(&policy, "summary")?;
        let counts = json!({"prompt_tokens":125000,"cached_tokens":0,"completion_tokens":0});
        assert_eq!(u.record_cost(&counts, "chat"), Some(0.5));
        u.begin_delegate(250000)?;
        assert_eq!(u.observe_delegate(&counts, "chat", 250000)?.0, Some(0.25));
        assert_eq!(u.summary_meter(), (1, 1, 0.5));
        assert_eq!(u.resources()["model"]["requests"], 0);
        Ok(())
    }
}
