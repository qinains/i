//! Observed turn totals only. Never used to authorize requests or relax a budget.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const LANES: [&str; 3] = ["model", "summary", "cache_refresh"];

#[derive(Default, Serialize, Deserialize)]
struct Lane {
    requests: u64,
    priced: u64,
    usd: f64,
}

// A subtotal is meaningful only with a matching count. Zero is a valid quote.
fn price(frame: &Value, n: u64) -> Option<(u64, f64)> {
    let count = frame["priced_responses"].as_u64()?;
    let usd = frame["estimated_usd"].as_f64()?;
    (count > 0 && count <= n && usd >= 0. && usd.is_finite()).then_some((count, usd))
}

#[derive(Default, Serialize, Deserialize)]
pub struct Totals {
    turns: u64,
    requests: u64,
    tokens: u64,
    reported: u64,
    input: u64,
    cached: u64,
    priced: u64,
    usd: f64,
    missing: u64,
    #[serde(default)]
    lanes: [Lane; 3],
    // Keep the fixed-length array in existing goal checkpoints readable.
    #[serde(default)]
    delegate: Lane,
}
impl Totals {
    pub fn add(&mut self, frame: &Value) {
        self.turns = self.turns.saturating_add(1);
        let Some(n) = frame["requests"].as_u64() else {
            self.missing = self.missing.saturating_add(1);
            return;
        };
        self.requests = self.requests.saturating_add(n);
        if let Some((count, usd)) = price(frame, n).filter(|(_, usd)| (self.usd + usd).is_finite())
        {
            self.priced = self.priced.saturating_add(count);
            self.usd += usd;
        }
        for (key, total) in LANES
            .into_iter()
            .zip(&mut self.lanes)
            .chain([("delegate", &mut self.delegate)])
        {
            let lane = &frame[key];
            if let Some(requests) = lane["requests"].as_u64().filter(|v| *v <= n) {
                total.requests = total.requests.saturating_add(requests);
                if let Some((count, usd)) =
                    price(lane, requests).filter(|(_, usd)| (total.usd + usd).is_finite())
                {
                    total.priced = total.priced.saturating_add(count);
                    total.usd += usd;
                }
            }
            for k in ["input", "output"] {
                if let Some(tokens) = lane[k]["tokens"].as_u64() {
                    self.tokens = self.tokens.saturating_add(tokens);
                    self.reported = self
                        .reported
                        .saturating_add(lane[k]["reported_responses"].as_u64().unwrap_or_default());
                }
            }
            if let Some((i, c)) = lane["paired_input"]
                .as_u64()
                .zip(lane["paired_cached"].as_u64())
                .filter(|(i, c)| c <= i)
            {
                self.input = self.input.saturating_add(i);
                self.cached = self.cached.saturating_add(c);
            }
        }
    }
    /// Lanes partition the host total; never add them to it or use them as a budget.
    pub fn observed(&self) -> Value {
        let mut lanes = json!({});
        let (mut requests, mut priced, mut usd) = (0u128, 0u128, 0.);
        for (name, lane) in LANES
            .into_iter()
            .zip(&self.lanes)
            .chain([("delegate", &self.delegate)])
        {
            requests += u128::from(lane.requests);
            priced += u128::from(lane.priced);
            usd += lane.usd;
            lanes[name] = json!({"requests":lane.requests,"priced":lane.priced,
                "known_usd":(lane.priced>0).then_some(lane.usd)});
        }
        let complete = self.requests > 0 && self.missing == 0 && self.priced == self.requests;
        json!({"turns":self.turns,"missing_frames":self.missing,"requests":self.requests,
            "priced":self.priced,"known_usd":(self.priced>0).then_some(self.usd),
            "pricing_complete":complete,"lanes":lanes,
            "breakdown_complete":complete && requests==u128::from(self.requests) && priced==requests
                && (usd-self.usd).abs()<=1e-9*self.usd.max(1.)})
    }
    pub fn summary(&self, zh: bool) -> Option<String> {
        if self.turns == 0 {
            return None;
        }
        let mut s = if zh {
            format!("{} 轮 · {} 请求", self.turns, self.requests)
        } else {
            format!("Turns {} · Requests {}", self.turns, self.requests)
        };
        if self.reported > 0 {
            s.push_str(&format!(" · {} tokens", self.tokens));
        }
        if self.input > 0 {
            s.push_str(&format!(
                " · {} {:.1}%",
                if zh { "缓存" } else { "cache" },
                100. * self.cached as f64 / self.input as f64
            ));
        }
        if self.priced > 0 {
            s.push_str(&format!(
                " · ≈${:.6} ({}/{})",
                self.usd, self.priced, self.requests
            ));
        }
        if self.missing > 0 || self.reported != self.requests.saturating_mul(2) {
            s.push_str(if zh {
                " · 用量不全"
            } else {
                " · partial usage"
            });
        }
        Some(s)
    }
}
#[test]
fn goal_totals_only_include_observed_usage() {
    let mut m = Totals::default();
    m.add(&serde_json::json!({"requests":1,"priced_responses":1,"estimated_usd":0.01,"model":{"input":{"tokens":10,"reported_responses":1},"output":{"tokens":3,"reported_responses":1},"paired_input":10,"paired_cached":4}}));
    assert_eq!(
        m.summary(false).unwrap(),
        "Turns 1 · Requests 1 · 13 tokens · cache 40.0% · ≈$0.010000 (1/1)"
    );
    m.add(&Value::Null);
    assert!(m.summary(true).unwrap().ends_with("用量不全"));
}

#[test]
fn delegate_costs_partition_the_turn_total_and_survive_resume() {
    let mut previous = json!(Totals::default());
    previous.as_object_mut().unwrap().remove("delegate");
    let mut m: Totals = serde_json::from_value(previous).unwrap();
    assert!(m.observed()["lanes"]["delegate"]["known_usd"].is_null());
    m.add(&json!({
        "requests":3,"priced_responses":3,"estimated_usd":0.75,
        "model":{"requests":1,"priced_responses":1,"estimated_usd":0.5,
            "input":{"tokens":30,"reported_responses":1},"output":{"tokens":10,"reported_responses":1},
            "paired_input":30,"paired_cached":5},
        "delegate":{"requests":2,"priced_responses":2,"estimated_usd":0.25,
            "input":{"tokens":20,"reported_responses":2},"output":{"tokens":6,"reported_responses":2},
            "paired_input":20,"paired_cached":15}
    }));
    let mut resumed: Totals = serde_json::from_value(json!(m)).unwrap();
    assert_eq!(resumed.observed()["breakdown_complete"], true);
    assert_eq!(resumed.observed()["lanes"]["delegate"]["known_usd"], 0.25);
    assert_eq!(
        resumed.summary(false).unwrap(),
        "Turns 1 · Requests 3 · 66 tokens · cache 40.0% · ≈$0.750000 (3/3)"
    );
    resumed
        .add(&json!({"requests":1,"delegate":{"requests":1,"pending":1,"reserved_micros":500000}}));
    let partial = resumed.observed();
    assert_eq!(partial["breakdown_complete"], false);
    assert_eq!(partial["lanes"]["delegate"]["requests"], 3);
    assert_eq!(partial["known_usd"], 0.75);
    assert_eq!(partial["requests"], 4);
    assert!(resumed.summary(false).unwrap().ends_with("partial usage"));
}

#[test]
fn goal_lane_costs_survive_reload_without_inventing_legacy_prices() {
    let mut m = Totals::default();
    assert!(m.observed()["known_usd"].is_null());
    let mut frame = json!({"requests":2,"priced_responses":2,"estimated_usd":0.5,
        "model":{"requests":1,"priced_responses":1,"estimated_usd":0.5},
        "summary":{"requests":1,"priced_responses":1,"estimated_usd":0.0}});
    m.add(&frame);
    let mut old = json!(m);
    old.as_object_mut().unwrap().remove("lanes");
    let old: Totals = serde_json::from_value(old).unwrap();
    assert_eq!(old.observed()["pricing_complete"], true);
    assert_eq!(old.observed()["breakdown_complete"], false);
    let mut m: Totals = serde_json::from_value(json!(m)).unwrap();
    assert_eq!(m.observed()["breakdown_complete"], true);
    assert_eq!(m.observed()["lanes"]["summary"]["known_usd"], 0.0);
    frame["estimated_usd"] = json!(0.7);
    m.add(&frame);
    assert_eq!(m.observed()["breakdown_complete"], false);
    m.add(&Value::Null);
    assert_eq!(m.observed()["pricing_complete"], false);
    assert_eq!(m.observed()["missing_frames"], 1);
    for count in [0, 3] {
        m.add(&json!({"requests":2,"priced_responses":count,"estimated_usd":100}));
    }
    assert_eq!(m.observed()["known_usd"], 1.2);
    assert_eq!(m.observed()["priced"], 4);
    assert_eq!(m.observed()["requests"], 8);
    assert!(m.summary(false).unwrap().contains("$1.200000 (4/8)"));
}
