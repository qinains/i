//! Fingerprints are advisory only: never a cache, receipt, or execution gate.
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Default)]
pub(super) struct Progress {
    recent: VecDeque<(u64, u64)>,
    warned: bool,
    pub(super) pending: usize,
    observed: u64,
    unchanged: u64,
    unchanged_bytes: u64,
    changed: u64,
    cycles: u64,
}

fn signature(name: &str, args: &str, text: &str) -> Option<(u64, u64)> {
    if !matches!(name, "read" | "search" | "glob" | "list")
        || args.len() > 8192
        || text.len() > 65536
    {
        return None;
    }
    let page: Value = serde_json::from_str(text).ok()?;
    if page["truncated"] != false
        || page["skipped"] != 0
        || !page["next"].is_null()
        || page["results"]
            .as_array()?
            .iter()
            .any(|r| r.get("error").is_some() || r.get("delta").is_some())
    {
        return None;
    }
    let args: Value = serde_json::from_str(args).ok()?;
    let mut key = DefaultHasher::new();
    (name, args).hash(&mut key);
    let mut result = DefaultHasher::new();
    text.hash(&mut result);
    Some((key.finish(), result.finish()))
}

impl Progress {
    pub(super) fn observe(&mut self, name: &str, args: &str, result: &Value) {
        let text = result["output"].as_str().unwrap_or_default();
        let Some((key, value)) = signature(name, args, text) else {
            self.recent.clear();
            self.warned = false;
            self.pending = 0;
            return;
        };
        self.observed += 1;
        let prior = self.recent.iter().rev().find(|r| r.0 == key);
        if prior.is_some_and(|r| r.1 == value) {
            self.unchanged += 1;
            self.unchanged_bytes += text.len() as u64;
        } else {
            self.changed += u64::from(prior.is_some());
            self.warned = false;
            self.pending = 0;
        }
        if self.recent.len() == 8 {
            self.recent.pop_front();
        }
        self.recent.push_back((key, value));
        if self.warned {
            return;
        }
        let rows = self.recent.make_contiguous();
        for width in 2..=rows.len() / 2 {
            let (left, right) = rows.split_at(rows.len() - width);
            if left.ends_with(right)
                && right
                    .iter()
                    .enumerate()
                    .all(|(i, r)| right[..i].iter().all(|p| p.0 != r.0))
            {
                self.cycles += 1;
                self.warned = true;
                self.pending = 2 * width;
                break;
            }
        }
    }

    pub(super) fn snapshot(&self) -> Value {
        json!({"observed":self.observed,"unchanged":self.unchanged,"unchanged_bytes":self.unchanged_bytes,
            "changed":self.changed,"cycles":self.cycles})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::Run;

    fn page(value: i32) -> Value {
        json!({"output":json!({"truncated":false,"skipped":0,"next":null,"results":[{"value":value}]}).to_string()})
    }

    #[test]
    fn bounded_cycles_and_progress() {
        for width in 1..=5 {
            let mut p = Progress::default();
            for i in 0..width * 4 {
                p.observe(
                    "search",
                    &format!(r#"{{"q":{}}}"#, i % width),
                    &page(i % width),
                );
            }
            assert_eq!(p.cycles, u64::from((2..=4).contains(&width)));
            assert_eq!(p.unchanged, (width * 3) as u64);
            assert!(p.unchanged_bytes > 0 && p.recent.len() <= 8);
        }
        let mut p = Progress::default();
        for i in [1, 2, 1] {
            p.observe("read", "{}", &page(i));
        }
        assert_eq!((p.changed, p.unchanged), (2, 0));
    }

    #[test]
    fn barriers_and_changed_results_do_not_trigger() {
        assert!(signature("read", &" ".repeat(8193), "{}").is_none());
        assert!(signature("read", "{}", &" ".repeat(65537)).is_none());
        for (name, result) in [
            ("edit", page(1)),
            ("shell", page(1)),
            ("read", json!({"output":"ERROR: failed"})),
            ("read", json!({"output":r#"{"truncated":true}"#})),
            (
                "read",
                json!({"output":r#"{"skipped":0,"truncated":false,"next":2,"results":[]}"#}),
            ),
            (
                "read",
                json!({"output":r#"{"skipped":0,"truncated":false,"results":[{"error":"missing"}]}"#}),
            ),
            (
                "read",
                json!({"output":r#"{"skipped":0,"truncated":false,"results":[{"delta":true}]}"#}),
            ),
        ] {
            let mut p = Progress::default();
            for _ in 0..2 {
                p.observe("read", "{}", &page(1));
                p.observe("search", "{}", &page(2));
                p.observe(name, "{}", &result);
            }
            assert_eq!((p.cycles, p.observed, p.unchanged), (0, 4, 0));
        }
        let mut p = Progress::default();
        for i in 0..4 {
            p.observe("read", "{}", &page(i));
            p.observe("search", "{}", &page(2));
        }
        assert_eq!(p.cycles, 0);
    }

    #[test]
    fn note_is_transient_and_respects_user_boundary_and_opt_out() {
        for enabled in [false, true] {
            let mut run = Run::new();
            if !enabled {
                run.set_advisor(None);
            }
            let mut history = Vec::new();
            for name in ["read", "search", "read", "search"] {
                run.begin_batch(&Default::default());
                run.observe_read(name, "{}", &page(1));
                history.push(json!({"role":"tool","content":"ok"}));
            }
            assert_eq!(run.progress()["cycles"], 1);
            assert_eq!(run.request_view(&history).len(), 4 + usize::from(enabled));
            history[1] = json!({"role":"user","content":"new"});
            assert_eq!(*run.request_view(&history), history);
            run.begin_batch(&Default::default());
            assert_eq!(run.progress.pending, 0);
        }
    }
}
