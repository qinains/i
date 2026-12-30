use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// Identifies one exported attempt, independent of session and task contents.
pub fn attempt_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_main: Option<(String, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_delivery: Option<Delivery>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Delivery {
    model: String,
    status: String,
    verification: String,
    estimated_usd: Option<f64>,
}

impl Delivery {
    fn line(&self) -> String {
        let label = |s: &str| {
            s.chars()
                .take(96)
                .map(|c| if c.is_ascii_graphic() { c } else { '?' })
                .collect::<String>()
        };
        let cost = self.estimated_usd.map_or_else(
            || "cost unknown".into(),
            |usd| format!("local est. ${usd:.6}"),
        );
        format!(
            "Last recorded turn · {} · {} · checks: {} · {cost}",
            label(&self.model),
            label(&self.status),
            label(&self.verification)
        )
    }
}

impl Totals {
    pub fn add(&mut self, usage: &Value) {
        let r = &usage["resources"];
        let hit = &usage["cache_hit"];
        self.last_delivery = usage
            .get("delivery")
            .and_then(|row| serde_json::from_value(row.clone()).ok());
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
        self.last_main = usage["meter_key"]
            .as_str()
            .map(str::to_owned)
            .zip(r["last_main_usage"]["input"].as_u64());
    }

    pub fn main_input(&self, key: &str) -> Option<u64> {
        let (source, tokens) = self.last_main.as_ref()?;
        (source == key).then_some(*tokens)
    }

    pub fn read(path: &Path) -> Option<Self> {
        super::session_log::display_meter(path)
    }

    pub fn last_recorded(path: &Path) -> Option<String> {
        Some(Self::read(path)?.last_delivery?.line())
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
        let mut detail = format!(
            "Session · {} recorded turns · {} requests · Cache {hit} ({} paired) · {cost} (priced {}/{})",
            self.turns, self.requests, self.paired, self.priced, self.requests
        );
        if let Some(last) = &self.last_delivery {
            detail.push('\n');
            detail.push_str(&last.line());
        }
        detail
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
    fn distinct_attempts_have_distinct_report_ids() {
        let id = attempt_id();
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().simple().to_string(), id);
        assert_ne!(attempt_id(), id);
    }

    #[test]
    fn partial_pricing_survives_reopen_without_reusing_another_models_input() -> anyhow::Result<()>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = crate::session_log::Writer::open(&path, dir.path())?;
        let usage = json!({
            "meter_key":"model-a",
            "resources":{"requests":2,"priced_responses":1,"estimated_usd":0.125,
                "last_usage":{"input":20},"last_main_usage":{"input":120}},
            "cache_hit":{"input_tokens":100,"cached_input_tokens":75,"paired_responses":1},
            "cache_read_discount_usd":0.0625,
            "delivery":{"model":"model-a","status":"failed","verification":"failed","estimated_usd":0.125}
        });
        let key = uuid::Uuid::new_v4().to_string();
        writer.record_turn(&usage, Some(&key))?;
        drop(writer);
        let recorded = Totals::read(&path).unwrap();
        assert_eq!(recorded.main_input("model-a"), Some(120));
        assert_eq!(recorded.main_input("model-b"), None);
        assert_eq!(recorded.last_input, Some(20));
        let mut writer = crate::session_log::Writer::open(&path, dir.path())?;
        let before = writer.state().clone();
        assert!(writer.record_turn(&usage, Some("invalid")).is_err());
        let ignored = json!({"resources":{"requests":0,"estimated_usd":42,"priced_responses":1}});
        writer.record_turn(&ignored, Some(&uuid::Uuid::new_v4().to_string()))?;
        assert_eq!(writer.state(), &before);
        assert_eq!(crate::session_log::inspect(&path)?, before);
        writer.record_usage(&json!({
            "meter_key":"model-b","resources":{"requests":1,"last_usage":{"input":50}},
            "delivery":{"model":"model-b","status":"incomplete"}
        }))?;
        drop(writer);
        let totals = Totals::read(&path).unwrap();
        assert_eq!((totals.turns, totals.priced, totals.requests), (2, 1, 3));
        assert_eq!((totals.cost, totals.discount), (0.125, 0.0625));
        assert_eq!((totals.cached, totals.input, totals.paired), (75, 100, 1));
        assert_eq!(totals.last_input, Some(50));
        assert_eq!(totals.main_input("model-a"), None);
        assert_eq!(totals.main_input("model-b"), None);
        assert!(Totals::last_recorded(&path).is_none());
        assert_eq!(
            crate::session_log::inspect(&path)?["completed_turn_key"],
            key
        );
        Ok(())
    }

    #[test]
    fn unreadable_totals_are_not_replaced_by_a_fresh_zero_balance() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let snapshot = json!({"version":1,"workspace":dir.path(),"messages":[],
            "session_meter":{"requests":"damaged","cost":1.5}});
        let bytes = serde_json::to_vec(&snapshot)?;
        std::fs::write(&path, &bytes)?;
        let mut writer = crate::session_log::Writer::open(&path, dir.path())?;
        assert!(Totals::read(&path).is_none());
        assert!(
            writer
                .record_usage(&json!({"resources":{"requests":1}}))
                .is_err()
        );
        assert_eq!(writer.state(), &snapshot);
        assert_eq!(std::fs::read(&path)?, bytes);
        assert!(Totals::read(&path).is_none());
        Ok(())
    }

    #[test]
    fn last_recorded_delivery_survives_reopen_but_not_a_new_unclassified_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = crate::session_log::Writer::open(&path, dir.path()).unwrap();
        let mut usage = json!({"resources":{"requests":1},"delivery":{
            "model":"fixture\n\u{001b}","status":"blocked","verification":"not_run","estimated_usd":null,
            "output":"do not persist"
        }});
        writer.record_usage(&usage).unwrap();
        let lines = Totals::read(&path).unwrap().detail();
        assert!(lines.contains("fixture?? · blocked · checks: not_run · cost unknown"));
        assert!(lines.ends_with(&Totals::last_recorded(&path).unwrap()));
        assert!(!writer.state().to_string().contains("do not persist"));
        usage["delivery"] = json!({"model":"fixture","status":"verified","verification":"passed","estimated_usd":0.01});
        writer.record_usage(&usage).unwrap();
        let lines = Totals::read(&path).unwrap().detail();
        assert!(lines.contains("fixture · verified · checks: passed · local est. $0.010000"));
        assert!(!lines.contains("blocked"));
        usage["delivery"] = Value::Null;
        writer.record_usage(&usage).unwrap();
        assert!(Totals::last_recorded(&path).is_none());
        assert!(
            !Totals::read(&path)
                .unwrap()
                .detail()
                .contains("Last recorded turn")
        );
    }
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
