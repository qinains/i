//! Turn-local disclosure and cost limits. The host grant remains authoritative,
//! including for outstanding receipts and Goal accounting in a solo turn.
use super::dispatch_state::DispatchState;
use anyhow::{Context, Result, ensure};
use i_services::fleet::mode::Preference;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Component, Path};
mod findings;
mod gain;
pub(super) mod history;

#[derive(Default, PartialEq)]
enum Scope {
    #[default]
    Local,
    Independent,
    MultipleAreas,
}

struct GoalWindow {
    ready: Option<Vec<usize>>,
    stamp: [u8; 32],
    tasks: std::collections::BTreeMap<usize, Value>,
}

impl GoalWindow {
    // Include the full active prerequisite closure, not the entire checklist.
    // Archived prerequisites are immutable; crossing the archive boundary is
    // conservatively a change. Never drop a missing or no-longer-ready root.
    fn fingerprint(&self, ids: &[usize]) -> Result<Value> {
        let mut pending = ids.to_vec();
        let mut selected = std::collections::BTreeMap::new();
        while let Some(id) = pending.pop() {
            if selected.contains_key(&id) {
                continue;
            }
            if let Some(task) = self.tasks.get(&id) {
                selected.insert(id, task);
                for dep in task["depends_on"].as_array().into_iter().flatten() {
                    pending.push(serde_json::from_value(dep.clone())?);
                }
            } else {
                ensure!(!ids.contains(&id), "missing goal task");
            }
        }
        Ok(json!(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(self.stamp, ids, selected))?)
        )))
    }
}

#[derive(Default)]
pub(crate) struct Plan {
    preference: Preference,
    scope: Scope,
    findings: findings::Findings,
    route: Option<gain::Route>,
    separate: bool,
    first_area: Option<String>,
    expanded: bool,
    used_tool: bool,
    pending: bool,
    full_schema: bool,
    dispatch: DispatchState,
    goal: Option<GoalWindow>,
    observations: std::collections::VecDeque<Value>,
    cached: usize,
    uneconomical: bool,
    stalled: Option<String>,
    last_tool: Option<([u8; 32], u8)>,
}

impl Plan {
    pub(crate) fn local(preference: Preference) -> Self {
        Self {
            preference,
            ..Self::default()
        }
    }

    pub(crate) fn start(
        preference: Preference,
        task: &str,
        root: &Path,
        session: Option<&Path>,
        goal: bool,
    ) -> Result<Self> {
        let mut plan = Self::local(preference);
        plan.dispatch = DispatchState::load(root, session)?;
        let native_session = session
            .and_then(Path::parent)
            .is_some_and(|dir| dir.ends_with("sessions"));
        if goal && (native_session || task.starts_with("Session goal: ")) {
            let snapshot = Self::goal(session)?;
            plan.initial(
                snapshot["objective"]
                    .as_str()
                    .context("missing goal objective")?,
            )?;
            for constraint in snapshot["constraints"].as_array().into_iter().flatten() {
                plan.initial(constraint.as_str().context("invalid goal instruction")?)?;
            }
            plan.goal = Some(Self::window(&snapshot)?);
        } else {
            plan.initial(task)?;
        }
        Ok(plan)
    }

    fn goal(session: Option<&Path>) -> Result<Value> {
        // Same prerequisite, archive and requirement checks as the native goal tool.
        let snapshot = i_services::goal::tool_call(
            session.context("missing goal session")?,
            "get_goal",
            &json!({}),
        )?;
        Ok(serde_json::from_str(
            snapshot["output"]
                .as_str()
                .context("missing goal snapshot")?,
        )?)
    }

    fn window(snapshot: &Value) -> Result<GoalWindow> {
        // Exclude the clock and usage: charging the parent is not an amendment.
        let binding = [
            "objective",
            "constraints",
            "turn",
            "document_version",
            "status",
            "done",
        ]
        .map(|k| &snapshot[k]);
        Ok(GoalWindow {
            tasks: snapshot["tasks"]
                .as_array()
                .context("missing goal tasks")?
                .iter()
                .map(|task| Ok((serde_json::from_value(task["id"].clone())?, task.clone())))
                .collect::<Result<_>>()?,
            ready: (snapshot["last_task_id"] != 0)
                .then(|| serde_json::from_value(snapshot["ready_ids"].clone()))
                .transpose()?,
            stamp: Sha256::digest(serde_json::to_vec(&binding)?).into(),
        })
    }

    fn ready(&self) -> Option<&[usize]> {
        self.goal.as_ref()?.ready.as_deref()
    }

    // A missed inbox notification must not keep an old checklist spendable.
    fn current_window(&self, session: Option<&Path>) -> Result<Option<GoalWindow>> {
        if let Some(window) = &self.goal {
            let live = Self::window(&Self::goal(session)?)?;
            ensure!(
                live.stamp == window.stamp && live.ready.is_some() == window.ready.is_some(),
                "goal changed; recheck get_goal"
            );
            Ok(Some(live))
        } else {
            Ok(None)
        }
    }

    pub(super) fn applicable(&self, session: Option<&Path>, ids: &[usize]) -> Result<bool> {
        let Some(live) = self.current_window(session)? else {
            return Ok(ids.is_empty());
        };
        let initial = self.goal.as_ref().unwrap();
        Ok(ids
            .iter()
            .all(|id| live.ready.as_ref().is_some_and(|r| r.contains(id)))
            && initial.fingerprint(ids)? == live.fingerprint(ids)?)
    }

    pub(crate) fn check_window(&self, session: Option<&Path>, ids: &[usize]) -> Result<Value> {
        if let Some(ready) = self.ready() {
            ensure!(
                !ids.is_empty() && ids.iter().all(|id| ready.contains(id)),
                "expected current ready goal_task_ids; recheck get_goal"
            );
        } else {
            ensure!(ids.is_empty(), "no active goal checklist");
        }
        ensure!(
            self.applicable(session, ids)?,
            "goal task changed; recheck get_goal"
        );
        self.goal
            .as_ref()
            .map(|g| g.fingerprint(ids))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn initial(&mut self, text: &str) -> Result<()> {
        self.classify(text, false)
    }

    pub(crate) fn input(&mut self, local: Option<&str>) -> Result<()> {
        self.findings.discard_pending();
        let Some(text) = local else {
            return Ok(());
        };
        self.route = None;
        self.classify(text, true)
    }

    fn classify(&mut self, text: &str, steering: bool) -> Result<()> {
        let text = text.to_ascii_lowercase();
        let any = |signals: &[&str]| signals.iter().any(|s| text.contains(s));
        self.separate |= any(&[
            "独立",
            "分别",
            "并行",
            "分开",
            "不要合并",
            "交叉复核",
            "independent",
            "separate",
            "parallel",
            "cross-check",
            "do not merge",
            "don't merge",
        ]);
        if any(&[
            "不要并行",
            "不要委派",
            "停止委派",
            "不要再并行",
            "不要派发",
            "单代理",
            "do not delegate",
            "don't delegate",
            "no subagents",
            "stop delegating",
        ]) {
            if steering || !self.dispatch.controlled() {
                self.dispatch.set_paused(true)?;
            }
        } else if steering && matches!(text.trim(), "恢复委派" | "resume delegation") {
            self.dispatch.set_paused(false)?;
            self.scope = Scope::Independent;
        } else if any(&[
            "并行分析",
            "并行处理",
            "并行检查",
            "并行审查",
            "并行对比",
            "分别复核",
            "分别分析",
            "独立复核",
            "跨模块",
            "全仓审查",
            "in parallel",
            "independently review",
            "cross-check",
            "across modules",
            "repository-wide",
        ]) {
            self.scope = Scope::Independent;
        }
        Ok(())
    }

    pub(super) fn may_group(&self) -> bool {
        self.preference == Preference::Auto && !self.separate && self.goal.is_none()
    }

    pub(super) fn prefer_parent<T>(&mut self, reason: &str) -> Result<T> {
        self.uneconomical = true;
        self.observe(json!({"decision":"parent","reason":reason}));
        anyhow::bail!("No economical grouping ({reason}). Continue locally, do not retry.")
    }

    pub(crate) fn may_delegate(&self) -> bool {
        if self.dispatch.takeover()
            || self.dispatch.paused()
            || self.dispatch.exhausted()
            || self.uneconomical
        {
            return false;
        }
        if let Some(ready) = self.ready() {
            if ready.is_empty() {
                return false;
            }
            if self.preference == Preference::Auto {
                return ready.len() >= 2 && self.dispatch.batches() == 0;
            }
        }
        match self.preference {
            Preference::Solo => false,
            Preference::Parallel => self.dispatch.batches() == 0,
            Preference::Fleet => true,
            Preference::Auto => {
                self.scope == Scope::Independent
                    || (self.scope == Scope::MultipleAreas && self.dispatch.batches() == 0)
            }
        }
    }

    pub(crate) fn brief_schema(&self) -> bool {
        self.preference == Preference::Auto && !self.full_schema && self.may_delegate()
    }

    pub(crate) fn expand_schema(&mut self) -> Result<()> {
        ensure!(self.brief_schema(), "no abbreviated tool schemas");
        self.full_schema = true;
        Ok(())
    }

    pub(crate) fn allows(&self, name: &str) -> bool {
        match name {
            super::delegate::TOOL => self.may_delegate(),
            super::delegate::COLLECT => self.may_delegate() || self.pending,
            _ => true,
        }
    }

    pub(crate) fn check(&self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(self.allows(name), crate::blockers::Kind::PolicyDenied);
        Ok(())
    }

    pub(crate) fn tool_started(&mut self) {
        self.used_tool = true;
    }

    pub(crate) fn progress(
        &mut self,
        name: &str,
        args: &str,
        output: &str,
        failed: bool,
    ) -> Result<()> {
        if self.preference != Preference::Auto || self.dispatch.takeover() {
            return Ok(());
        }
        if !failed && !matches!(name, "read" | "search" | "edit" | "write" | "apply_patch") {
            self.last_tool = None;
            return Ok(());
        }
        let mut h = Sha256::new();
        h.update(serde_json::to_vec(&(name, args, failed))?);
        h.update(output.as_bytes());
        let key = h.finalize().into();
        let count = self
            .last_tool
            .filter(|(k, _)| *k == key)
            .map_or(1, |(_, n)| n + 1);
        self.last_tool = Some((key, count));
        if count >= 3 {
            self.take_over()?;
        }
        Ok(())
    }

    pub(crate) fn claim(&mut self) -> Result<()> {
        self.check(super::delegate::TOOL)?;
        self.dispatch.claim(
            self.preference == Preference::Parallel
                || (self.preference == Preference::Auto
                    && (self.ready().is_some() || self.scope == Scope::MultipleAreas)),
        )
    }

    pub(crate) fn take_over(&mut self) -> Result<()> {
        self.dispatch.take_over()
    }

    pub(super) fn observe(&mut self, sample: Value) {
        self.observations.push_front(sample);
        self.observations.truncate(32);
    }

    pub(super) fn cached(&mut self) {
        self.cached += 1;
    }

    pub(super) fn duplicate(&mut self, name: &str) -> Result<()> {
        if self.stalled.as_deref() == Some(name) {
            self.take_over()?;
        }
        self.stalled = Some(name.to_owned());
        Ok(())
    }

    pub(super) fn lanes(&self, limit: usize, jobs: usize, background: bool) -> usize {
        let last = self
            .observations
            .iter()
            .filter_map(|s| s["elapsed_ms"].as_u64())
            .take(3);
        let available = if last.filter(|&ms| ms >= 2000).count() >= 2 {
            limit.div_ceil(2)
        } else {
            limit
        };
        // Use the smallest peak that preserves the predicted wave count.
        // Background batches already reserve a separate parent slot.
        if self.preference == Preference::Auto && !background && jobs > available {
            jobs.div_ceil(jobs.div_ceil(available))
        } else {
            available
        }
    }

    // Price the entire wave against the time saved by overlapping independent
    // jobs. User-chosen modes and explicit second opinions are not speed bets.
    pub(super) fn value(
        &mut self,
        policy: i_services::fleet::settings::Analysis,
        quotes: &[u64],
        lanes: usize,
        reliability: u8,
        history: &history::History,
    ) -> Result<Value> {
        let n = quotes.len();
        if self.preference != Preference::Auto || n < 2 {
            return Ok(Value::Null);
        }
        let reliability = reliability.min(history.reliability.unwrap_or(100));
        let mut samples: Vec<_> = self
            .observations
            .iter()
            .filter(|s| s["calls"] == 1 && s["ok"] == true)
            .filter_map(|s| s["elapsed_ms"].as_u64())
            .collect();
        samples.sort_unstable();
        let task_ms = if samples.len() >= 3 {
            samples[samples.len() / 2]
        } else {
            history.median_ms.unwrap_or(u64::from(policy.task_ms))
        };
        let saved = task_ms
            .saturating_mul((n - n.div_ceil(lanes)) as u64)
            .saturating_sub(u64::from(policy.overhead_ms));
        let worth =
            u128::from(saved) * u128::from(policy.micros_per_second) * u128::from(reliability)
                / 100_000;
        let price = quotes.iter().map(|q| u128::from(*q)).sum::<u128>();
        let estimate = price.max(u128::from(history.median_micros.unwrap_or_default()) * n as u128);
        let score = json!({"saved_ms":saved,"value_micros":worth,"quote_micros":price,"lanes":lanes,"reliability":reliability,
            "samples":history.count,"median_micros":history.median_micros});
        let priced = policy.micros_per_second != 0;
        // Merely reading across components is a weak signal. Don't speculate
        // on a cold route or if observed coordination swallows the gain.
        let speculative = self.scope == Scope::MultipleAreas && self.ready().is_none();
        if (priced && worth <= estimate)
            || (!priced
                && (history.reliability.is_some_and(|r| r < 75)
                    || (speculative && (history.median_ms.is_none() || saved == 0))))
        {
            self.uneconomical = true;
            self.observe(score);
            anyhow::bail!("Parallel gain does not cover the quote. Continue locally, do not retry.")
        }
        self.check_serial_split(n, lanes, price)?;
        Ok(if priced || history.count > 0 {
            score
        } else {
            Value::Null
        })
    }

    pub(crate) fn track_reads(&self) -> bool {
        self.preference != Preference::Solo
            && !self.dispatch.exhausted()
            && !self.dispatch.takeover()
            && !self.dispatch.paused()
    }

    // Only inspect native page metadata. Failed ranges, out-of-workspace reads,
    // shell output and analyst text are not evidence of independent work.
    pub(crate) fn read_page(&mut self, raw: &str) {
        if self.preference != Preference::Auto
            || self.scope != Scope::Local
            || self.expanded
            || self.ready().is_some()
        {
            return;
        }
        #[derive(Deserialize)]
        struct Page {
            results: Vec<Range>,
        }
        #[derive(Deserialize)]
        struct Range {
            path: String,
            total_lines: Option<usize>,
        }
        let Ok(page) = serde_json::from_str::<Page>(raw) else {
            return;
        };
        for row in page.results {
            let path = Path::new(&row.path);
            if row.total_lines.is_none()
                || !path
                    .components()
                    .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
            {
                continue;
            }
            let mut parts = path.iter().filter(|part| *part != ".");
            let (Some(dir), Some(package)) = (parts.next(), parts.next()) else {
                continue;
            };
            // A test, fixture or README is not a second work item. Treat packages
            // within a monorepo as separate components, not every subdirectory.
            let dir = dir.to_string_lossy();
            if matches!(
                dir.as_ref(),
                "tests" | "test" | "docs" | "fixtures" | "examples" | "target" | "build"
            ) || dir.starts_with('.')
            {
                continue;
            }
            let area = if matches!(
                dir.as_ref(),
                "packages" | "crates" | "apps" | "services" | "clients"
            ) && parts.next().is_some()
            {
                format!("{dir}/{}", package.to_string_lossy())
            } else {
                dir.into_owned()
            };
            if self.first_area.get_or_insert_with(|| area.clone()) != &area {
                self.expanded = true;
                break;
            }
        }
    }

    // Never let one tool call enable an unadvertised sibling in the same response.
    pub(crate) fn before_request(&mut self, pending: bool) {
        self.findings.commit_attempt();
        self.pending = pending;
        if self.expanded && self.scope == Scope::Local {
            self.scope = Scope::MultipleAreas;
        }
    }

    pub(crate) fn report(&self) -> Value {
        let batches = self.dispatch.batches();
        let peak = match batches {
            0 if self.used_tool => "solo",
            0 => "direct",
            1 => "parallel",
            _ => "fleet",
        };
        let reason = match self.scope {
            _ if self.uneconomical => "cost_tradeoff",
            _ if self.dispatch.takeover() => "parent_takeover",
            _ if self.dispatch.paused() => "solo_requested",
            _ if self.ready().is_some() => "goal_ready",
            _ if self.preference != Preference::Auto => "manual",
            Scope::Local => "local",
            Scope::Independent => "independent",
            Scope::MultipleAreas => "multiple_areas",
        };
        let mut result = json!({"preference":self.preference.as_str(),"peak":peak,"batches":batches,"reason":reason});
        self.route_report(&mut result);
        self.findings.report(&mut result);
        if !self.observations.is_empty() {
            result["recent"] = json!(self.observations);
        }
        if self.cached > 0 {
            result["reused"] = json!(self.cached);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::delegate::{COLLECT, TOOL};

    #[test]
    fn goal_stamp_includes_transitive_dependencies_not_other_branches() -> Result<()> {
        let mut data = json!({"objective":"build","last_task_id":5,"ready_ids":[4,5],"tasks":[
            {"id":1,"task":"prepare"},{"id":2,"depends_on":[1]},{"id":3,"depends_on":[1]},
            {"id":4,"depends_on":[2,3]},{"id":5,"task":"unrelated"}
        ]});
        let stamp = |data: &Value| Plan::window(data)?.fingerprint(&[4]);
        let initial = stamp(&data)?;
        data["tasks"][4]["task"] = json!("independent");
        assert_eq!(initial, stamp(&data)?);
        data["tasks"][0]["task"] = json!("rebuild");
        assert_ne!(initial, stamp(&data)?);
        data["tasks"][0]["id"] = json!(7);
        assert_ne!(initial, stamp(&data)?);
        assert!(Plan::window(&data)?.fingerprint(&[8]).is_err());
        Ok(())
    }

    #[test]
    fn speculative_gain_and_stall_checks_are_local_and_bounded() -> Result<()> {
        let mut plan = Plan::local(Preference::Auto);
        plan.scope = Scope::MultipleAreas;
        let mut history = history::History::default();
        let mut cold = Plan::local(Preference::Auto);
        cold.scope = Scope::MultipleAreas;
        assert!(
            cold.value(Default::default(), &[1, 2], 2, 100, &history)
                .is_err()
        );
        assert!(!cold.may_delegate());
        history.median_ms = Some(500);
        history.count = 4;
        history.reliability = Some(80);
        assert_eq!(
            plan.value(Default::default(), &[1, 2], 2, 100, &history)?["saved_ms"],
            500
        );
        history.reliability = Some(50);
        assert!(
            cold.value(Default::default(), &[1, 2], 2, 100, &history)
                .is_err()
        );
        for output in ["a", "a", "b", "b"] {
            plan.progress("read", "x", output, false)?;
        }
        plan.progress("shell", "x", "b", false)?;
        for _ in 0..2 {
            plan.progress("shell", "x", "failed", true)?;
        }
        assert!(plan.may_delegate());
        plan.progress("shell", "x", "failed", true)?;
        assert!(!plan.may_delegate());
        assert_eq!(plan.report()["reason"], "parent_takeover");
        plan.progress("shell", "x", "failed", true)?;
        Ok(())
    }

    #[test]
    fn explicit_separation_survives_later_scope_changes() -> Result<()> {
        let mut plan = Plan::local(Preference::Auto);
        plan.input(Some("migrate across modules"))?;
        assert!(plan.may_group());
        plan.input(Some("分别复核"))?;
        plan.input(Some("migrate across modules"))?;
        assert!(!plan.may_group());
        for mode in [Preference::Parallel, Preference::Fleet, Preference::Solo] {
            assert!(!Plan::local(mode).may_group());
        }
        Ok(())
    }

    #[test]
    fn decisions_use_observed_latency_and_never_raise_the_host_limit() -> Result<()> {
        let policy = i_services::fleet::settings::Analysis {
            task_ms: 10,
            overhead_ms: 500,
            micros_per_second: 1000,
            ..Default::default()
        };
        let mut plan = Plan::local(Preference::Auto);
        plan.input(Some("in parallel"))?;
        assert_eq!(plan.lanes(3, 3, false), 3);
        assert_eq!(plan.lanes(4, 6, false), 3);
        assert_eq!(plan.lanes(4, 6, true), 4);
        assert_eq!(Plan::local(Preference::Fleet).lanes(4, 6, false), 4);
        for jobs in 1usize..=8 {
            for cap in 1..=jobs {
                let lanes = plan.lanes(cap, jobs, false);
                assert!((1..=cap).contains(&lanes));
                assert_eq!(jobs.div_ceil(lanes), jobs.div_ceil(cap));
            }
        }
        for ms in [3000, 3500, 2000] {
            plan.observe(json!({"ok":true,"calls":1,"elapsed_ms":ms}));
        }
        assert_eq!(plan.lanes(3, 3, false), 2);
        assert_eq!(plan.lanes(1, 3, false), 1);
        let history = history::History::default();
        let result = plan.value(policy, &[100, 200, 300], 2, 50, &history)?;
        assert_eq!(result["value_micros"], 1250);
        assert!(
            plan.value(policy, &[101, 201, 301], 2, 10, &history)
                .is_err()
        );
        assert!(!plan.may_delegate());
        assert_eq!(plan.report()["reason"], "cost_tradeoff");
        let mut forced = Plan::local(Preference::Fleet);
        assert!(forced.value(policy, &[500, 500], 1, 1, &history)?.is_null());
        forced.duplicate("a")?;
        forced.duplicate("b")?;
        assert!(forced.may_delegate());
        forced.duplicate("b")?;
        assert!(!forced.may_delegate());
        for i in 0..40 {
            forced.observe(json!({"id":i}));
        }
        assert_eq!(forced.observations.len(), 32);
        assert_eq!(forced.observations[31]["id"], 8);
        Ok(())
    }

    #[test]
    fn goal_template_and_long_single_scope_text_do_not_open_delegation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let session = dir.path().join("sessions/demo.json");
        std::fs::create_dir(dir.path().join("goals"))?;
        std::fs::write(
            dir.path().join("goals/demo.json"),
            json!({
                "objective":"explain code","done":false,"constraints":["no subagents"]
            })
            .to_string(),
        )?;
        let task = "Session goal: inspect\nacross modules\nCheck progress first.";
        let goal = Plan::start(Preference::Auto, task, dir.path(), Some(&session), true)?;
        assert!(!goal.may_delegate());
        assert!(goal.dispatch.paused());
        let mut plan = Plan::local(Preference::Auto);
        plan.initial(&"explain code\n".repeat(500))?;
        assert!(!plan.may_delegate());
        plan.input(Some(task))?;
        assert!(plan.may_delegate());
        let mut manual = Plan::local(Preference::Fleet);
        assert!(manual.may_delegate());
        manual.input(Some("停止委派"))?;
        manual.input(Some("请并行分析"))?;
        assert!(!manual.may_delegate());
        manual.input(Some("恢复委派"))?;
        assert!(manual.may_delegate());
        manual.take_over()?;
        assert!(!manual.may_delegate());
        Ok(())
    }

    #[test]
    fn monorepo_packages_are_units_not_every_nested_directory() {
        let mut plan = Plan::local(Preference::Auto);
        for (path, allowed) in [
            ("crates/a/src/a.rs", false),
            ("crates/a/tests/b.rs", false),
            ("./crates/b/src/f.rs", true),
        ] {
            plan.read_page(&json!({"results":[{"path":path,"total_lines":10}]}).to_string());
            plan.before_request(false);
            assert_eq!(plan.may_delegate(), allowed);
        }
        plan.claim().unwrap();
        assert!(!plan.track_reads());
    }

    #[test]
    fn only_a_new_request_can_use_cross_directory_evidence() {
        let mut plan = Plan::local(Preference::Auto);
        plan.read_page("not a page");
        let read = |plan: &mut Plan, path| {
            plan.read_page(
                &json!({"results":[{
                    "path":path,"total_lines":5,"content":"in parallel"
                }]})
                .to_string(),
            )
        };
        for path in [
            "./web/a",
            "web/b",
            "top.md",
            "../lib/a",
            "/tmp/file",
            "lib/../web/a",
        ] {
            read(&mut plan, path);
        }
        plan.before_request(false);
        assert!(!plan.may_delegate());
        let mut solo = Plan::local(Preference::Solo);
        solo.input(Some("in parallel")).unwrap();
        read(&mut solo, "web/a");
        read(&mut solo, "lib/a");
        solo.before_request(false);
        assert!(solo.first_area.is_none());
        assert!(solo.check(TOOL).is_err());
        read(&mut plan, "lib/a");
        read(&mut plan, "third/b");
        assert!(!plan.may_delegate());
        plan.before_request(false);
        assert!(plan.may_delegate());
        plan.claim().unwrap();
        plan.before_request(true);
        assert!(!plan.allows(TOOL));
        assert!(plan.allows(COLLECT));
        plan.before_request(false);
        assert!(!plan.allows(COLLECT));
        plan.input(Some("independently review more")).unwrap();
        assert!(!plan.may_delegate());
        plan.input(Some("do not delegate")).unwrap();
        plan.before_request(true);
        assert!(!plan.may_delegate());
        assert!(plan.allows(COLLECT));
        assert!(!plan.report().to_string().contains("lib"));
    }
}
