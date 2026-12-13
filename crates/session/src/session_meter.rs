use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Totals {
    turns: u64,
    requests: u64,
    priced: u64,
    paired: u64,
    input: u64,
    cached: u64,
    cost: f64,
    discount: f64,
    pub last_input: Option<u64>,
}

impl Totals {
    pub fn add(&mut self, usage: &Value) {
        let r = &usage["resources"];
        let hit = &usage["cache_hit"];
        self.turns = self.turns.saturating_add(1);
        self.requests = self
            .requests
            .saturating_add(r["requests"].as_u64().unwrap_or(0));
        self.priced = self
            .priced
            .saturating_add(r["priced_responses"].as_u64().unwrap_or(0));
        self.cost += r["estimated_usd"].as_f64().unwrap_or(0.);
        self.discount += usage["cache_read_discount_usd"].as_f64().unwrap_or(0.);
        self.input = self
            .input
            .saturating_add(hit["input_tokens"].as_u64().unwrap_or(0));
        self.cached = self
            .cached
            .saturating_add(hit["cached_input_tokens"].as_u64().unwrap_or(0));
        self.paired = self
            .paired
            .saturating_add(hit["paired_responses"].as_u64().unwrap_or(0));
        self.last_input = r["last_usage"]["input"].as_u64();
    }

    pub fn read(path: &Path) -> Option<Self> {
        super::session_log::display_meter(path)
    }

    pub fn detail(&self) -> String {
        let hit = if self.input > 0 {
            format!("{:.1}%", self.cached as f64 * 100. / self.input as f64)
        } else {
            "unknown".into()
        };
        let cost = if self.priced > 0 {
            format!(
                "Est. ${:.6} · cache read discount ${:.6}",
                self.cost, self.discount
            )
        } else {
            "Est. unknown".into()
        };
        format!(
            "Session · {} recorded turns · {} requests · Cache {hit} ({} paired) · {cost} (priced {}/{})",
            self.turns, self.requests, self.paired, self.priced, self.requests
        )
    }
}

pub fn preview(input: u64, window: u64) -> Option<u64> {
    input.saturating_mul(100).checked_div(window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn weighted_and_partial() {
        let mut totals = Totals::default();
        totals.add(&json!({"resources":{"requests":1}}));
        assert!(totals.detail().contains("Cache unknown"));
        for (input, cached) in [(100, 0), (300, 240)] {
            totals.add(&json!({"resources":{"requests":1,"estimated_usd":0.1,"priced_responses":1,"last_usage":{"input":input}},
                "cache_hit":{"input_tokens":input,"cached_input_tokens":cached,"paired_responses":1},"cache_read_discount_usd":0.02}));
        }
        let text = totals.detail();
        assert!(
            text.contains("Cache 60.0%")
                && text.contains("$0.200000")
                && text.contains("$0.040000")
                && text.contains("priced 2/3")
        );
        assert_eq!(preview(300, 200), Some(150));
        assert_eq!(preview(300, 0), None);
    }
}
