pub mod accounting;
pub mod compaction;
pub mod prefix;
pub mod rejection;
pub mod request_audit;
pub mod stream_diagnostic;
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

pub const SAFETY_RATIO: f64 = 0.02;
pub const TOOL_RATIO: f64 = 0.02;

/// Percentages of usable input capacity, not of cumulative usage or full window.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PressureThresholds {
    pub notice: u8,
    pub advise: u8,
    pub fold: u8,
    pub urgent: u8,
}

impl Default for PressureThresholds {
    fn default() -> Self {
        Self {
            notice: 60,
            advise: 75,
            fold: 85,
            urgent: 95,
        }
    }
}

impl PressureThresholds {
    pub fn valid(self) -> bool {
        0 < self.notice
            && self.notice < self.advise
            && self.advise < self.fold
            && self.fold < self.urgent
            && self.urgent < 100
    }

    pub fn band(self, percent: u64) -> u8 {
        [self.notice, self.advise, self.fold, self.urgent]
            .into_iter()
            .filter(|n| percent >= u64::from(*n))
            .count() as u8
    }
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub window: u64,
    pub capacity: u64,
    pub trigger: u64,
    pub safety: u64,
    pub pressure: PressureThresholds,
    legacy: bool,
}

impl Limits {
    pub fn new(
        window: u64,
        output: u64,
        compact_ratio: Option<f64>,
        safety: f64,
        pressure: PressureThresholds,
    ) -> Option<Self> {
        if !pressure.valid()
            || !(0.0..1.0).contains(&safety)
            || compact_ratio.is_some_and(|v| !(v > 0.0 && v < 1.0))
        {
            return None;
        }
        let safety = (window as f64 * safety).ceil() as u64;
        let capacity = window.checked_sub(safety)?.checked_sub(output)?;
        capacity.checked_mul(100)?;
        let trigger = match compact_ratio {
            // Existing explicit compact_ratio settings are fractions of the full window.
            Some(ratio) => ((window as f64 * ratio).floor() as u64).min(capacity),
            None => (capacity * u64::from(pressure.fold)).div_ceil(100),
        };
        (capacity > 0).then_some(Self {
            window,
            capacity,
            trigger,
            safety,
            pressure,
            legacy: compact_ratio.is_some(),
        })
    }

    pub fn fold_target(self, used: u64) -> u64 {
        if !self.legacy
            && used.saturating_mul(100) >= self.capacity * u64::from(self.pressure.urgent)
        {
            (self.capacity * u64::from(self.pressure.advise)).div_ceil(100)
        } else {
            self.trigger
        }
    }

    pub fn image_target(self, used: u64) -> u64 {
        // At the hard limit, rescue only as much as necessary to fit the request.
        if self.legacy || used >= self.capacity {
            self.capacity
        } else {
            self.fold_target(used)
        }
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
        let limits =
            Limits::new(1000, 100, None, SAFETY_RATIO, PressureThresholds::default()).unwrap();
        assert_eq!(limits.state(810), "fold_threshold");
        assert_eq!(limits.tool_bytes(810, 2, TOOL_RATIO), 20);
        assert_eq!(limits.state(880), "hard_limit");
        assert_eq!(limits.tool_bytes(880, 2, TOOL_RATIO), 0);
    }

    #[test]
    fn pressure_is_relative_to_usable_input_and_explicit_ratio_keeps_the_old_basis() {
        let limits = Limits::new(
            500_000,
            65_536,
            None,
            SAFETY_RATIO,
            PressureThresholds::default(),
        )
        .unwrap();
        assert_eq!(limits.capacity, 424_464);
        assert_eq!(limits.trigger, 360_795);
        assert_eq!(limits.state(360_794), "within_budget");
        assert_eq!(limits.state(360_795), "fold_threshold");
        assert_eq!(limits.fold_target(403_240), 360_795);
        assert_eq!(limits.fold_target(403_241), 318_348);
        assert_eq!(limits.image_target(403_241), 318_348);
        assert_eq!(limits.image_target(424_464), 424_464);
        let old = Limits::new(
            500_000,
            65_536,
            Some(0.8),
            SAFETY_RATIO,
            PressureThresholds::default(),
        )
        .unwrap();
        assert_eq!(old.trigger, 400_000);
        assert_eq!(old.fold_target(420_000), old.trigger);
        assert_eq!(old.image_target(420_000), old.capacity);
    }

    #[test]
    fn pressure_bands_include_the_boundary_and_reject_ambiguous_limits() {
        let p = PressureThresholds::default();
        assert_eq!(
            [59, 60, 74, 75, 84, 85, 94, 95, 100].map(|n| p.band(n)),
            [0, 1, 1, 2, 2, 3, 3, 4, 4]
        );
        for invalid in [
            PressureThresholds { notice: 0, ..p },
            PressureThresholds {
                advise: p.notice,
                ..p
            },
            PressureThresholds {
                fold: p.advise,
                ..p
            },
            PressureThresholds {
                urgent: p.fold,
                ..p
            },
            PressureThresholds { urgent: 100, ..p },
        ] {
            assert!(Limits::new(100, 10, None, 0.0, invalid).is_none());
        }
        for (ratio, safety) in [(None, f64::NAN), (Some(0.0), 0.0), (Some(1.0), 0.0)] {
            assert!(Limits::new(100, 10, ratio, safety, p).is_none());
        }
        assert!(Limits::new(100, 98, None, SAFETY_RATIO, p).is_none());
        assert!(Limits::new(u64::MAX, 0, None, 0.0, p).is_none());
    }

    #[test]
    fn projection_stats_count_folds_without_exposing_history() {
        let folds = serde_json::json!({
            "12":"private","14":"private","prefix_summary":{"cut":4,"text":"private"},
            "reply_folds":{"9":"private"},"input_folds":{"1":{},"3":{}},
            "image_folds":[],"attempt_folds":{"0":{}}
        });
        let stats = ProjectionStats::from_snapshot(18, &folds);
        assert_eq!(
            stats,
            ProjectionStats {
                original_messages: 18,
                summary_cut: Some(4),
                folded_tool_batches: 2,
                folded_replies: 1,
                folded_inputs: 2,
                folded_images: 0,
                folded_attempts: 1,
            }
        );
        assert!(!serde_json::to_string(&stats).unwrap().contains("private"));
        assert_eq!(
            ProjectionStats::from_snapshot(0, &serde_json::Value::Null).summary_cut,
            None
        );
    }
}
