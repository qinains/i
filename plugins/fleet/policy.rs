//! Pure routing policy; identity and permission come from the host, never from a model.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    Economy,
    #[default]
    Balanced,
    Quality,
    Speed,
    Local,
    Manual,
}
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layer {
    pub min_quality: Option<u8>,
    pub min_reliability: Option<u8>,
    pub context_tokens: Option<u64>,
    pub routing: Option<bool>,
    pub collaboration: Option<bool>,
    pub delegate: Option<bool>,
    pub child_routing: Option<bool>,
    pub child_model: Option<String>,
    pub evaluation: Option<bool>,
    pub strategy: Option<Strategy>,
    pub work: Option<crate::model_evaluation::Work>,
    pub allow: Option<BTreeSet<String>>,
    pub local_only: Option<bool>,
    pub requests: Option<u64>,
    pub micros: Option<u64>,
    pub concurrency: Option<u64>,
    pub eval_requests: Option<u64>,
}
#[derive(Default, Serialize, Debug, Clone)]
pub struct Policy {
    pub min_quality: u8,
    pub min_reliability: u8,
    pub context_tokens: u64,
    pub routing: bool,
    pub collaboration: bool,
    pub delegate: bool,
    pub child_routing: bool,
    pub child_model: Option<String>,
    pub evaluation: bool,
    pub strategy: Strategy,
    pub work: Option<crate::model_evaluation::Work>,
    pub allow: BTreeSet<String>,
    pub local_only: bool,
    pub requests: u64,
    pub micros: u64,
    pub concurrency: u64,
    pub eval_requests: u64,
}
impl Policy {
    // Grant set and caps are supplied separately from preferences. A workspace cannot grant authority.
    pub fn resolve(host: &Policy, scopes: [&Layer; 4]) -> Self {
        let mut out = Self {
            min_quality: host.min_quality,
            min_reliability: host.min_reliability,
            context_tokens: host.context_tokens,
            allow: host.allow.clone(),
            local_only: host.local_only,
            requests: host.requests,
            micros: host.micros,
            concurrency: host.concurrency,
            eval_requests: host.eval_requests,
            ..Default::default()
        };
        for s in scopes {
            out.min_quality = out.min_quality.max(s.min_quality.unwrap_or_default());
            out.min_reliability = out
                .min_reliability
                .max(s.min_reliability.unwrap_or_default());
            out.context_tokens = out.context_tokens.max(s.context_tokens.unwrap_or_default());
            if let Some(keys) = &s.allow {
                out.allow.retain(|k| keys.contains(k));
            }
            out.local_only |= s.local_only == Some(true) || s.strategy == Some(Strategy::Local);
            out.requests = out.requests.min(s.requests.unwrap_or(u64::MAX));
            out.micros = out.micros.min(s.micros.unwrap_or(u64::MAX));
            out.concurrency = out.concurrency.min(s.concurrency.unwrap_or(u64::MAX));
            out.eval_requests = out.eval_requests.min(s.eval_requests.unwrap_or(u64::MAX));
            // Manual opts out of automatic selection, not out of later constraints.
            if out.strategy != Strategy::Manual {
                out.strategy = s.strategy.unwrap_or(out.strategy);
            }
            out.work = s.work.or(out.work);
            if out.child_model.is_none() {
                out.child_model.clone_from(&s.child_model);
            }
        }
        // A scope may request an authorized feature, but an explicit denial
        // at any level is final. No request means off even with a host grant.
        let enabled = |grant: bool, values: [Option<bool>; 4]| {
            grant && values.contains(&Some(true)) && !values.contains(&Some(false))
        };
        out.routing = enabled(host.routing, scopes.map(|s| s.routing));
        out.collaboration = enabled(host.collaboration, scopes.map(|s| s.collaboration));
        // Offline collaboration alone never authorizes child model requests.
        out.delegate = out.collaboration && enabled(host.delegate, scopes.map(|s| s.delegate));
        out.child_routing = out.routing
            && out.delegate
            && enabled(host.child_routing, scopes.map(|s| s.child_routing));
        out.evaluation = enabled(host.evaluation, scopes.map(|s| s.evaluation));
        out
    }
}
#[derive(Default, Debug, Clone, Serialize)]
pub struct Model {
    pub key: String,
    pub provider: String,
    pub model: String,
    pub generation: String,
    pub effort: String,
    pub tools: Option<bool>,
    pub vision: Option<bool>,
    pub context: Option<u64>,
    #[serde(skip)]
    pub max_output: Option<u64>,
    #[serde(skip)]
    pub unsupported_effort: bool,
    pub prices: Value,
    pub local: bool,
    pub fresh: bool,
    pub authorized: bool,
    pub private_allowed: bool,
    pub quality: u8,
    pub reliability: u8,
    pub verified: Option<(u64, u64)>,
    #[serde(skip)]
    pub(crate) first_passes: Option<u64>,
    #[serde(skip)]
    pub age_cap: Option<f64>,
    #[serde(skip)]
    pub(crate) feedback_cap: Option<f64>,
    #[serde(skip)]
    pub(crate) reference_ms_per_pass: Option<u64>,
    #[serde(skip)]
    pub(crate) reference_per_pass: Option<f64>,
    #[serde(skip)]
    pub(crate) latency_missing: bool,
    pub latency_ms: u64,
    pub cost_micros: Option<u64>,
}
impl Model {
    pub fn catalog(provider: &str, scope: &str, name: &str, effort: &str, report: &Value) -> Self {
        let facts = &report["facts"];
        let generation = report["generation"].as_str().unwrap_or_default();
        Self {
            key: crate::context::digest(&json!([scope, provider, name, generation, effort])),
            provider: provider.into(),
            model: name.into(),
            generation: generation.into(),
            effort: effort.into(),
            tools: facts["supports_tools"].as_bool(),
            vision: facts["supports_vision"].as_bool(),
            context: facts["context_window"].as_u64(),
            max_output: facts["max_output_tokens"].as_u64(),
            unsupported_effort: crate::model_caps::check(facts, Some(effort), false, false)
                .is_err(),
            prices: facts["usd_per_million"].clone(),
            fresh: report["fresh"] == true && !generation.is_empty(),
            ..Default::default()
        }
    }
}
#[derive(Default)]
pub struct Need<'a> {
    pub tools: bool,
    pub vision: bool,
    pub context: u64,
    pub quality: u8,
    pub reliability: u8,
    pub private: bool,
    pub manual: Option<&'a str>,
    pub pinned: Option<&'a str>,
    pub tool_cycle: bool,
    pub escalate: bool,
}
pub fn choose<'a>(p: &Policy, need: &Need, models: &'a [Model]) -> Result<(&'a Model, String)> {
    ensure!(p.requests > 0 && p.concurrency > 0, "budget exhausted");
    let pin = need.pinned.filter(|_| need.tool_cycle || !need.escalate);
    if need.tool_cycle {
        ensure!(
            pin.is_some() && need.manual.is_none_or(|m| Some(m) == pin),
            "finish tool cycle first"
        );
    }
    let fixed = need.manual.or(pin);
    ensure!(
        fixed.is_some() || p.routing && p.strategy != Strategy::Manual,
        "manual model required"
    );
    let context = need.context.max(p.context_tokens);
    let eligible = models.iter().filter(|m| {
        m.authorized
            && m.fresh
            && !m.generation.is_empty()
            && p.allow.contains(&m.key)
            && fixed.is_none_or(|k| k == m.key)
            && (m.local || !p.local_only && p.strategy != Strategy::Local)
            && (!need.private || m.local || m.private_allowed)
            && (!need.tools || m.tools == Some(true))
            && (!need.vision || m.vision == Some(true))
            && (context == 0 || m.context.is_some_and(|n| n >= context))
            && m.quality >= need.quality.max(p.min_quality)
            && m.reliability >= need.reliability.max(p.min_reliability)
            && m.cost_micros.is_some_and(|c| c <= p.micros)
    });
    // Only compare like-for-like host-checked turns. Missing evidence is not a failure.
    let adjusted = p.evaluation
        && p.work.is_some()
        && fixed.is_none()
        && matches!(
            p.strategy,
            Strategy::Economy | Strategy::Quality | Strategy::Balanced | Strategy::Speed
        )
        && eligible
            .clone()
            .all(|m| m.verified.is_some_and(|(passed, n)| n >= 5 && passed <= n));
    // Compare all candidates on the same basis. Historical estimates never
    // replace the host quote for admission.
    let timed = adjusted
        && matches!(p.strategy, Strategy::Speed | Strategy::Balanced)
        && eligible
            .clone()
            .all(|m| m.reference_ms_per_pass.is_some_and(|ms| ms > 0));
    let priced = adjusted
        && matches!(p.strategy, Strategy::Economy | Strategy::Balanced)
        && eligible.clone().all(|m| {
            m.reference_per_pass
                .is_some_and(|usd| usd.is_finite() && usd >= 0.)
        });
    // Rank only already eligible candidates; confidence never grants access.
    let raw = |m: &Model| {
        let (passed, n) = m.verified.unwrap(); // checked for every eligible profile above
        crate::model_evaluation::verified_lower(passed, n).unwrap()
    };
    let rated = adjusted
        && matches!(p.strategy, Strategy::Quality | Strategy::Balanced)
        && eligible.clone().all(|m| m.feedback_cap.is_some());
    // A repaired result is still accepted. Discount its dependence on a retry
    // only for reliability comparisons with complete first-check histories.
    let first = adjusted
        && matches!(p.strategy, Strategy::Quality | Strategy::Balanced)
        && eligible.clone().all(|m| {
            m.first_passes
                .is_some_and(|count| count <= m.verified.unwrap().0)
        });
    let first_bound = |m: &Model| {
        crate::model_evaluation::verified_lower(m.first_passes.unwrap(), m.verified.unwrap().1)
            .unwrap()
    };
    let age = |m: &Model| raw(m).min(m.age_cap.unwrap_or(1.));
    let lower = |m: &Model| {
        let bound = if first {
            age(m).min(first_bound(m))
        } else {
            age(m)
        };
        if rated {
            bound.min(m.feedback_cap.unwrap())
        } else {
            bound
        }
    };
    let confidence = |m: &Model| {
        let mut text = format!(" · Wilson 95% lower {:.1}%", raw(m) * 100.);
        if age(m) < raw(m) {
            text.push_str(&format!(" · age cap {:.1}%", age(m) * 100.));
        }
        if first {
            let (passed, n) = m.verified.unwrap();
            let count = m.first_passes.unwrap();
            text.push_str(&format!(
                " · first-pass {count}/{n} cap {:.1}% · reworked {} · rejected {}",
                first_bound(m) * 100.,
                passed - count,
                n - passed
            ));
        }
        if rated {
            text.push_str(&format!(
                " · feedback cap {:.1}%",
                m.feedback_cap.unwrap() * 100.
            ));
        }
        text
    };
    // Only penalize deterioration relative to the unweighted evidence.
    // Fixed-point units keep quotes integral and bound the worst-case multiplier.
    let mut aged = false;
    let mut ranked = eligible
        .map(|m| {
            let cost = u128::from(m.cost_micros.unwrap());
            let time = u128::from(m.latency_ms);
            let quality = u128::from(100u8.saturating_sub(m.quality));
            let risk = u128::from(100u8.saturating_sub(m.reliability));
            let rank = match p.strategy {
                Strategy::Economy if adjusted => {
                    let (passed, n) = m.verified.unwrap();
                    let quote = cost.saturating_mul(u128::from(n) + 2).saturating_mul(1000)
                        / (u128::from(passed) + 1);
                    let bound = (raw(m) * 1_000_000.).round() as u128;
                    let recent = (lower(m) * 1_000_000.).round() as u128;
                    let quote = if recent < bound && quote > 0 {
                        aged = true;
                        quote.saturating_mul(bound).div_ceil(recent.max(1))
                    } else {
                        quote
                    };
                    if priced {
                        // Both terms are nano-USD, not additional charges.
                        quote.max((m.reference_per_pass.unwrap() * 1e9).ceil() as u128)
                    } else {
                        quote
                    }
                }
                Strategy::Economy => cost,
                Strategy::Quality if adjusted => ((1.0 - lower(m)) * 1_000_000.0).round() as u128,
                Strategy::Quality => quality,
                Strategy::Balanced if adjusted => {
                    // Cap, never boost, the existing quality contribution. Keep the
                    // scale of one quality point at 1000 ranking units.
                    let penalty = ((1.0 - lower(m)) * 100_000.0).round() as u128;
                    // Historical values can raise either penalty independently.
                    // Bound micro-USD to the quote width before summing in u128.
                    let cost = if priced {
                        let micros = (m.reference_per_pass.unwrap() * 1e6).ceil() as u64;
                        cost.max(u128::from(micros))
                    } else {
                        cost
                    };
                    let time = if timed {
                        time.max(u128::from(m.reference_ms_per_pass.unwrap()))
                    } else {
                        time
                    };
                    cost + time + (quality * 1000).max(penalty) + risk * 2000
                }
                Strategy::Speed if timed => u128::from(m.reference_ms_per_pass.unwrap()),
                Strategy::Speed if m.latency_missing => u128::MAX,
                Strategy::Speed => time,
                _ => cost + time + quality * 1000 + risk * 2000,
            };
            ((rank, risk, quality, cost, time, &m.key), m)
        })
        .collect::<Vec<_>>();
    // Same ordering as selection, including stable ties. No second scoring pass.
    ranked.sort_by_key(|(score, _)| *score);
    let &(best, m) = ranked
        .first()
        .context("no authorized model satisfies requirements")?;
    let comparison = if fixed.is_some() {
        String::new()
    } else if let Some(&(next, _)) = ranked.get(1) {
        let reason = if best.0 != next.0 {
            match p.strategy {
                Strategy::Economy if adjusted => "decided by adjusted cost",
                Strategy::Economy => "decided by quote",
                Strategy::Quality if adjusted => "decided by confidence bound",
                Strategy::Quality => "decided by quality",
                Strategy::Speed if timed => "decided by time per pass",
                Strategy::Speed => "decided by latency",
                _ => "decided by combined score",
            }
        } else if best.1 != next.1 {
            "tie-break: reliability"
        } else if best.2 != next.2 {
            "tie-break: quality"
        } else if best.3 != next.3 {
            "tie-break: quote"
        } else if best.4 != next.4 {
            "tie-break: latency"
        } else {
            "tie-break: profile key"
        };
        format!(" · {} eligible · {reason}", ranked.len())
    } else {
        " · only eligible candidate".into()
    };
    let age_note = if aged {
        format!(" · age-adjusted comparison{}", confidence(m))
    } else {
        String::new()
    };
    Ok((
        m,
        format!(
            "{} · {:?} · quality {} reliability {} · {} · {} microUSD{}{age_note}{comparison}",
            if need.manual.is_some() {
                "manual"
            } else if pin.is_some() {
                "pinned"
            } else {
                "automatic"
            },
            p.strategy,
            m.quality,
            m.reliability,
            if m.latency_missing {
                "latency unknown".to_owned()
            } else {
                format!("{}ms", m.latency_ms)
            },
            m.cost_micros.unwrap(),
            m.verified.map_or_else(String::new, |(passed, n)| format!(
                " · {:?} checks {passed}/{n}{}",
                p.work.unwrap_or_default(),
                match (adjusted, p.strategy) {
                    (true, Strategy::Speed) if timed =>
                        format!(" · reference ms/pass {}", m.reference_ms_per_pass.unwrap()),
                    (true, Strategy::Quality) => confidence(m),
                    (true, Strategy::Balanced) => {
                        let mut text = format!("{} quality cap", confidence(m));
                        if priced {
                            text.push_str(&format!(
                                " · max(quote, reference USD/pass ${:.6})",
                                m.reference_per_pass.unwrap()
                            ));
                        }
                        if timed {
                            text.push_str(&format!(
                                " · max(latency, reference ms/pass {})",
                                m.reference_ms_per_pass.unwrap()
                            ));
                        }
                        text
                    }
                    (true, Strategy::Economy) if priced => format!(
                        " · max(adjusted quote, reference USD/pass ${:.6})",
                        m.reference_per_pass.unwrap()
                    ),
                    (true, Strategy::Economy) => " · success-adjusted quote".into(),
                    _ => String::new(),
                }
            ))
        ),
    ))
}
pub(super) fn fixtures() -> [Model; 2] {
    [("mock-a", 80, 1), ("mock-b", 95, 5)].map(|(key, quality, cost)| Model {
        key: key.into(),
        model: key.into(),
        provider: key.into(),
        generation: "v1".into(),
        local: true,
        authorized: true,
        fresh: true,
        quality,
        reliability: 99,
        latency_ms: 10,
        cost_micros: Some(cost),
        ..Default::default()
    })
}
pub(super) fn synthetic_routes() -> Result<(String, String)> {
    let models = fixtures();
    let p = Policy {
        routing: true,
        allow: models.iter().map(|m| m.key.clone()).collect(),
        strategy: Strategy::Economy,
        requests: 1,
        concurrency: 1,
        micros: 5,
        ..Default::default()
    };
    let route = |quality| {
        choose(
            &p,
            &Need {
                quality,
                ..Default::default()
            },
            &models,
        )
        .map(|(m, _)| m.key.clone())
    };
    Ok((route(70)?, route(90)?))
}

#[test]
fn tool_cycle_and_automatic_routes_apply_the_same_capability_floors() -> Result<()> {
    let [mut candidate, _] = fixtures();
    let mut policy = Policy {
        allow: [candidate.key.clone()].into(),
        requests: 1,
        concurrency: 1,
        micros: 1,
        context_tokens: 8192,
        min_reliability: 98,
        strategy: Strategy::Quality,
        ..Default::default()
    };
    let mut need = Need {
        tools: true,
        context: 4096,
        reliability: 99,
        ..Default::default()
    };
    let pick = |p: &Policy, n: &Need, m: &Model| {
        choose(p, n, std::slice::from_ref(m)).map(|(model, _)| model.key.clone())
    };
    candidate.tools = Some(true);
    candidate.context = Some(8192);
    assert!(pick(&policy, &need, &candidate).is_err());
    policy.routing = true;
    for pinned in [None, Some("mock-a")] {
        need.pinned = pinned;
        need.tool_cycle = pinned.is_some();
        assert_eq!(pick(&policy, &need, &candidate)?, "mock-a");
        for tools in [None, Some(false)] {
            candidate.tools = tools;
            assert!(pick(&policy, &need, &candidate).is_err());
        }
        candidate.tools = Some(true);
        for context in [None, Some(8191)] {
            candidate.context = context;
            assert!(pick(&policy, &need, &candidate).is_err());
        }
        candidate.context = Some(8192);
        candidate.reliability = 98;
        assert!(pick(&policy, &need, &candidate).is_err());
        candidate.reliability = 99;
        assert_eq!(pick(&policy, &need, &candidate)?, "mock-a");
    }
    Ok(())
}

#[test]
fn first_pass_history_only_ranks_comparable_eligible_models() -> Result<()> {
    let mut models = fixtures();
    let mut policy = Policy {
        routing: true,
        evaluation: true,
        strategy: Strategy::Quality,
        allow: models.iter().map(|m| m.key.clone()).collect(),
        requests: 1,
        concurrency: 1,
        micros: 5,
        ..Default::default()
    };
    models[0].verified = Some((9, 10));
    models[0].first_passes = Some(8);
    models[1].verified = Some((10, 10));
    models[1].first_passes = Some(2);
    let need = Need::default();
    let (pick, explanation) = choose(&policy, &need, &models)?;
    assert_eq!(pick.key, "mock-b");
    assert!(!explanation.contains("first-pass"));
    policy.work = Some(crate::model_evaluation::Work::Inspect);
    let (pick, explanation) = choose(&policy, &need, &models)?;
    assert_eq!(pick.key, "mock-a");
    assert!(explanation.contains("first-pass 8/10"));
    assert!(explanation.contains("reworked 1 · rejected 1"));
    for invalid in [None, Some(10)] {
        models[0].first_passes = invalid;
        let (pick, explanation) = choose(&policy, &need, &models)?;
        assert_eq!(pick.key, "mock-b");
        assert!(!explanation.contains("first-pass"));
    }
    policy.micros = 1;
    assert_eq!(choose(&policy, &need, &models)?.0.key, "mock-a");
    Ok(())
}

#[test]
fn manual_and_free_models_cannot_skip_admission() -> Result<()> {
    let [mut candidate, _] = fixtures();
    candidate.local = false;
    candidate.vision = Some(true);
    let mut policy = Policy {
        routing: true,
        allow: [candidate.key.clone()].into(),
        requests: 1,
        concurrency: 1,
        micros: 1,
        strategy: Strategy::Manual,
        ..Default::default()
    };
    let mut need = Need {
        private: true,
        vision: true,
        manual: Some("mock-a"),
        ..Default::default()
    };
    let pick = |p: &Policy, n: &Need, m: &Model| {
        choose(p, n, std::slice::from_ref(m)).map(|(_, reason)| reason)
    };
    assert!(pick(&policy, &need, &candidate).is_err());
    candidate.private_allowed = true;
    assert!(pick(&policy, &need, &candidate)?.starts_with("manual"));
    candidate.fresh = false;
    assert!(pick(&policy, &need, &candidate).is_err());
    candidate.fresh = true;
    candidate.generation.clear();
    assert!(pick(&policy, &need, &candidate).is_err());
    candidate.generation = "v2".into();
    policy.requests = 0;
    assert!(pick(&policy, &need, &candidate).is_err());
    policy.requests = 1;
    need.tool_cycle = true;
    assert!(pick(&policy, &need, &candidate).is_err());
    need.tool_cycle = false;
    need.manual = None;
    assert!(pick(&policy, &need, &candidate).is_err());

    policy.strategy = Strategy::Economy;
    policy.work = Some(crate::model_evaluation::Work::Inspect);
    policy.evaluation = true;
    candidate.cost_micros = Some(0);
    candidate.verified = Some((6, 6));
    candidate.age_cap = Some(0.1);
    assert!(pick(&policy, &need, &candidate)?.contains("0 microUSD"));
    candidate.private_allowed = false;
    candidate.local = true;
    assert!(pick(&policy, &need, &candidate).is_ok());
    Ok(())
}
