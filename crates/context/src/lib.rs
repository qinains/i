pub mod accounting;
pub mod prefix;
pub mod request_audit;
pub mod weight;

/// Numeric portion of /context, safe to expose without summaries or history.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProjectionStats {
    pub original_messages: usize,
    pub summary_cut: Option<u64>,
    pub folded_tool_batches: usize,
    pub folded_replies: usize,
    pub folded_inputs: usize,
    pub folded_images: usize,
    pub folded_attempts: usize,
}

impl ProjectionStats {
    pub fn from_snapshot(original_messages: usize, folds: &serde_json::Value) -> Self {
        let count = |key: &str| folds[key].as_object().map_or(0, serde_json::Map::len);
        Self {
            original_messages,
            summary_cut: folds["prefix_summary"]["cut"].as_u64(),
            folded_tool_batches: folds.as_object().map_or(0, |rows| {
                rows.keys()
                    .filter(|key| key.parse::<usize>().is_ok())
                    .count()
            }),
            folded_replies: count("reply_folds"),
            folded_inputs: count("input_folds"),
            folded_images: count("image_folds"),
            folded_attempts: count("attempt_folds"),
        }
    }
}
/// Display-only metadata; never part of a provider request.
pub const SAVED_TOOL_DIFF: &str = "_i_tool_diff";

pub const FOLD_RATIO: f64 = 0.8;
pub const SAFETY_RATIO: f64 = 0.02;
pub const TOOL_RATIO: f64 = 0.02;

#[derive(Clone, Copy)]
pub struct Limits {
    pub window: u64,
    pub capacity: u64,
    pub trigger: u64,
    pub safety: u64,
}

impl Limits {
    pub fn new(window: u64, output: u64, fold: f64, safety: f64) -> Option<Self> {
        let safety = (window as f64 * safety).ceil() as u64;
        let capacity = window.checked_sub(safety)?.checked_sub(output)?;
        (capacity > 0).then_some(Self {
            window,
            capacity,
            trigger: ((window as f64 * fold).floor() as u64).min(capacity),
            safety,
        })
    }

    pub fn tool_bytes(self, used: u64, pending: u64, ratio: f64) -> u64 {
        ((self.window as f64 * ratio).floor() as u64)
            .min(self.capacity.saturating_sub(used).saturating_sub(1) / pending.max(1))
    }

    pub fn state(self, used: u64) -> &'static str {
        if used >= self.capacity {
            "hard_limit"
        } else if used >= self.trigger {
            "fold_threshold"
        } else {
            "within_budget"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tool_capacity_is_not_the_folding_trigger() {
        let limits = Limits::new(1000, 100, FOLD_RATIO, SAFETY_RATIO).unwrap();
        assert_eq!(limits.state(810), "fold_threshold");
        assert_eq!(limits.tool_bytes(810, 2, TOOL_RATIO), 20);
        assert_eq!(limits.state(880), "hard_limit");
        assert_eq!(limits.tool_bytes(880, 2, TOOL_RATIO), 0);
    }
}
