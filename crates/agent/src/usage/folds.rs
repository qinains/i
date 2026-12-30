use serde_json::{Value, json};

// Coalesce projection changes before the same request. Compare provider reads
// only across consecutive primary responses that both reported valid usage.
#[derive(Default)]
pub(super) struct Stats {
    pending: bool,
    previous_read: Option<u64>,
    previous_input: Option<u64>,
    input_pair: Option<(u64, u64)>,
    changes: u64,
    measured: u64,
    reduced: u64,
    restored: u64,
    paired: u64,
    read_decrease: u64,
    read_increase: u64,
    changed_prefix: u64,
    comparable: u64,
}

impl Stats {
    pub(super) fn observe(&mut self, delta: Option<i64>) {
        self.changes += 1;
        self.pending = true;
        if let Some(tokens) = delta {
            self.measured += 1;
            if tokens > 0 {
                self.reduced = self.reduced.saturating_add(tokens as u64);
            } else {
                self.restored = self.restored.saturating_add(tokens.unsigned_abs());
            }
        }
    }

    pub(super) fn response(
        &mut self,
        input: Option<u64>,
        read: Option<u64>,
        prefix: Option<&Value>,
    ) {
        let previous_input = std::mem::replace(&mut self.previous_input, input);
        let previous = std::mem::replace(&mut self.previous_read, read);
        if !std::mem::take(&mut self.pending) {
            return;
        }
        // Includes newly appended messages, not a counterfactual billing claim.
        self.input_pair = previous_input.zip(input);
        if let Some((before, after)) = previous.zip(read) {
            self.paired += 1;
            self.read_decrease = self
                .read_decrease
                .saturating_add(before.saturating_sub(after));
            self.read_increase = self
                .read_increase
                .saturating_add(after.saturating_sub(before));
        }
        if let Some(audit) = prefix
            && audit["compared_prefix_items"].is_u64()
            && audit["prefix_scan_capped"] == false
        {
            match audit["first_change"].as_str() {
                Some("history" | "history_shortened" | "system" | "tools") => {
                    self.changed_prefix += 1;
                    self.comparable += 1;
                }
                Some("append_only") if audit["compared_prefix_items"].as_u64() > Some(0) => {
                    self.comparable += 1
                }
                _ => {}
            }
        }
    }

    pub(super) fn snapshot(&self) -> Value {
        if self.changes == 0 {
            return Value::Null;
        }
        json!({"changes":self.changes,"measured":self.measured,
            "provider_input_pair":self.input_pair,
            "estimated_reduced":(self.measured>0).then_some(self.reduced),
            "estimated_restored":(self.measured>0).then_some(self.restored),
            "compared_prefixes":self.comparable,"changed_prefixes":self.changed_prefix,
            "paired_cache_reads":self.paired,
            "observed_read_decrease":(self.paired>0).then_some(self.read_decrease),
            "observed_read_increase":(self.paired>0).then_some(self.read_increase)})
    }
}

#[test]
fn missing_measurements_and_capped_scans_cannot_invent_savings() {
    let mut stats = Stats::default();
    stats.response(Some(100), Some(80), None);
    let mut audit =
        json!({"first_change":"history","compared_prefix_items":4,"prefix_scan_capped":true});
    stats.observe(None);
    stats.response(None, None, Some(&audit));
    let gap = stats.snapshot();
    assert_eq!(gap["changes"], 1);
    assert_eq!(gap["measured"], 0);
    assert!(gap["estimated_reduced"].is_null());
    assert!(gap["observed_read_decrease"].is_null());
    assert_eq!(gap["compared_prefixes"], 0);

    audit["prefix_scan_capped"] = json!(false);
    audit["first_change"] = json!("append_only");
    for items in [0, 3] {
        audit["compared_prefix_items"] = json!(items);
        stats.observe(None);
        stats.response(Some(60 + items), Some(20 + items), Some(&audit));
    }
    let report = stats.snapshot();
    assert_eq!(report["compared_prefixes"], 1);
    assert_eq!(report["changed_prefixes"], 0);
    assert_eq!(report["paired_cache_reads"], 1);
    assert_eq!(report["observed_read_decrease"], 0);
    assert_eq!(report["observed_read_increase"], 3);
    assert_eq!(report["provider_input_pair"], json!([60, 63]));
}
