//! Budgeted evaluation queue, separate from work requests. Only numeric tasks
//! are accepted; anonymous review never executes text or grant-bearing tools.
use super::*;
use policy::Model;
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Pass,
    Fail,
    /// Confirmed safe to submit a fresh attempt. Ambiguous submissions are Uncertain.
    Transport,
    RateLimited,
    ToolEnvironment,
    Uncertain,
    InvalidPanel,
}
#[derive(Debug)]
pub struct Ticket {
    id: i64,
    receipt: String,
    subject: String,
    author: String,
    reviewer: String,
    problem: (i64, i64),
    difficulty: u8,
}
impl Ticket {
    pub fn anonymous(&self, answer: i64) -> Value {
        json!({"operands":self.problem,"answer":answer,"operation":"sum"})
    }
    pub fn participants(&self) -> (&str, &str, &str) {
        (&self.subject, &self.author, &self.reviewer)
    }
}
#[derive(Clone, Copy)]
pub enum Trigger<'a> {
    Periodic { period_seconds: i64 },
    Manual { request_id: &'a str },
}
pub struct Exams(Connection);
impl Exams {
    pub fn open(path: &Path, budget: i64, parallel: i64) -> Result<Self> {
        ensure!(budget >= 0 && parallel > 0, "invalid evaluation limits");
        let mut db = Connection::open(path)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS limits(id INTEGER PRIMARY KEY,remaining INTEGER,cap INTEGER);CREATE TABLE IF NOT EXISTS sample(id INTEGER PRIMARY KEY,subject TEXT,cycle TEXT,skill TEXT,difficulty INTEGER,status TEXT,author TEXT,reviewer TEXT,UNIQUE(subject,cycle,skill,difficulty));")?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS exam_receipt(sample_id INTEGER PRIMARY KEY, token TEXT NOT NULL)")?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS exam_usage(id INTEGER PRIMARY KEY, reserved INTEGER NOT NULL)")?;
        // A sample can be retried; its mutable status cannot serve as fault history.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS exam_incident(
            sample_id INTEGER NOT NULL, stage TEXT NOT NULL, kind TEXT NOT NULL,
            occurrences INTEGER NOT NULL, PRIMARY KEY(sample_id,stage,kind))",
        )?;
        let fresh = tx.execute(
            "INSERT OR IGNORE INTO limits VALUES(1,?,?)",
            params![budget, parallel],
        )?;
        // Pre-ledger databases cannot prove how many transport retries were charged.
        // Keep scores and outstanding tickets readable, but don't grant new calls.
        let initialized = tx.execute(
            "INSERT OR IGNORE INTO exam_usage VALUES(1,?)",
            [if fresh == 1 { 0 } else { i64::MAX }],
        )?;
        ensure!(fresh == 0 || initialized == 1, "missing evaluation limits");
        ensure!(tx.execute(
            "UPDATE limits SET remaining=min(remaining,max(0,?-(SELECT reserved FROM exam_usage WHERE id=1))),cap=min(cap,?) WHERE id=1 AND EXISTS(SELECT 1 FROM exam_usage WHERE id=1)",
            params![budget, parallel],
        )? == 1, "evaluation limits not applied");
        tx.commit()?;
        Ok(Self(db))
    }
    pub fn reserve(
        &mut self,
        participants: [&Model; 3],
        trigger: Trigger,
        now: i64,
        difficulty: u8,
    ) -> Result<Option<Ticket>> {
        let [subject, author, reviewer] = participants;
        ensure!(
            now >= 0 && (1..=3).contains(&difficulty),
            "invalid evaluation"
        );
        for (i, m) in participants.iter().enumerate() {
            ensure!(
                m.fresh
                    && m.authorized
                    && !m.generation.is_empty()
                    && !m.key.is_empty()
                    && !m.model.is_empty(),
                "not authorized"
            );
            ensure!(
                participants[..i]
                    .iter()
                    .all(|other| m.key != other.key && m.model != other.model),
                "self grading forbidden"
            );
        }
        // A catalog score alone is not independent acceptance evidence.
        for judge in [author, reviewer] {
            let lower = judge.verified.and_then(|(passed, samples)| {
                crate::model_evaluation::verified_lower(passed, samples)
            });
            ensure!(
                (90..=100).contains(&judge.quality)
                    && lower.is_some_and(|p| p >= 0.90)
                    && judge.age_cap.is_none_or(|cap| (0.90..=1.0).contains(&cap)),
                "unverified author or reviewer"
            );
        }
        let cycle = match trigger {
            Trigger::Periodic { period_seconds } => {
                ensure!(period_seconds > 0, "invalid interval");
                format!("auto:{period_seconds}:{}", now / period_seconds)
            }
            Trigger::Manual { request_id } => {
                ensure!(
                    !request_id.is_empty() && request_id.len() <= 128,
                    "invalid manual id"
                );
                format!("manual:{request_id}")
            }
        };
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Reserve three requests for generation, solving and cross-review. An
        // interrupted round remains held, not implicitly free on process restart.
        let ok:bool=tx.query_row("SELECT remaining>=3 AND (SELECT COUNT(*) FROM sample WHERE status='held')<cap FROM limits WHERE id=1",[],|r|r.get(0))?;
        if !ok {
            return Ok(None);
        }
        let changed=tx.execute("INSERT INTO sample(subject,cycle,skill,difficulty,status,author,reviewer) VALUES(?,?,'calculation',?,'held',?,?) ON CONFLICT(subject,cycle,skill,difficulty) DO UPDATE SET status='held',author=excluded.author,reviewer=excluded.reviewer WHERE sample.status IN ('transport','rate_limited','tool_environment')",params![subject.key,cycle,difficulty,author.key,reviewer.key])?;
        if changed == 0 {
            return Ok(None);
        }
        let id = tx.query_row(
            "SELECT id FROM sample WHERE subject=? AND cycle=? AND skill='calculation' AND difficulty=?",
            params![subject.key, cycle, difficulty],
            |r| r.get(0),
        )?;
        let receipt = uuid::Uuid::new_v4().to_string();
        ensure!(
            tx.execute(
                "INSERT OR REPLACE INTO exam_receipt VALUES(?,?)",
                params![id, receipt],
            )? == 1,
            "evaluation receipt not saved"
        );
        ensure!(
            tx.execute(
                "UPDATE limits SET remaining=remaining-3 WHERE id=1 AND remaining>=3",
                []
            )? == 1,
            "evaluation budget not debited"
        );
        ensure!(
            tx.execute(
                "UPDATE exam_usage SET reserved=reserved+3 WHERE id=1 AND reserved<=?",
                [i64::MAX - 3]
            )? == 1,
            "missing evaluation accounting"
        );
        tx.commit()?;
        let variant = || (uuid::Uuid::new_v4().as_u128() % 10000) as i64;
        let problem = if difficulty == 1 {
            (23, 19)
        } else {
            (variant(), variant() * i64::from(difficulty))
        };
        Ok(Some(Ticket {
            id,
            receipt,
            subject: subject.key.clone(),
            author: author.key.clone(),
            reviewer: reviewer.key.clone(),
            problem,
            difficulty,
        }))
    }
    /// One explicit sweep, newest first. The cycle index stays host-side.
    /// Each slot gets one atomic reservation attempt, never a retry loop.
    pub fn run_window(
        &mut self,
        participants: [&Model; 3],
        now: i64,
        period_seconds: i64,
        periods: u8,
        difficulty: u8,
        mut dispatch: impl FnMut(i64, &Model, Value) -> Result<Value, Outcome>,
    ) -> Result<Vec<(i64, Outcome)>> {
        ensure!(
            now >= 0 && period_seconds > 0 && (1..=32).contains(&periods),
            "invalid evaluation window"
        );
        let current = now / period_seconds;
        let first = (current - i64::from(periods) + 1).max(0);
        let mut results = Vec::new();
        for cycle in (first..=current).rev() {
            if let Some(outcome) = self.run_round(
                participants,
                Trigger::Periodic { period_seconds },
                cycle * period_seconds,
                difficulty,
                |model, input| dispatch(cycle, model, input),
            )? {
                results.push((cycle, outcome));
            }
        }
        Ok(results)
    }

    /// One host-authorized round. The dispatcher must not retry. Only typed
    /// integers and a verdict cross roles; never relay raw model text.
    pub fn run_round(
        &mut self,
        participants: [&Model; 3],
        trigger: Trigger,
        now: i64,
        difficulty: u8,
        mut dispatch: impl FnMut(&Model, Value) -> Result<Value, Outcome>,
    ) -> Result<Option<Outcome>> {
        let Some(mut t) = self.reserve(participants, trigger, now, difficulty)? else {
            return Ok(None);
        };
        let [subject, author, reviewer] = participants;
        let mut stage = "author";
        let result = (|| {
            let proposal = dispatch(
                author,
                json!({"task":"propose_sum","difficulty":t.difficulty,"return":"two integers 0..9999"}),
            )?;
            let pair = proposal
                .as_array()
                .filter(|v| v.len() == 2)
                .ok_or(Outcome::InvalidPanel)?;
            let operand = |v: &Value| {
                v.as_i64()
                    .filter(|n| (0..10000).contains(n))
                    .ok_or(Outcome::InvalidPanel)
            };
            let (x, y) = (operand(&pair[0])?, operand(&pair[1])?);
            // Fixed benchmark at level one; combine proposals with host randomness otherwise.
            if difficulty > 1 {
                let range = if difficulty == 2 { 1000 } else { 10000 };
                t.problem = ((t.problem.0 + x) % range, (t.problem.1 + y) % range);
            }
            stage = "subject";
            let answer = dispatch(
                subject,
                json!({"operation":"sum","operands":t.problem,"return":"integer"}),
            )?;
            let Some(n) = answer.as_i64() else {
                return Ok((0, false));
            };
            stage = "reviewer";
            let verdict = dispatch(reviewer, t.anonymous(n))?
                .as_bool()
                .ok_or(Outcome::InvalidPanel)?;
            Ok((n, verdict))
        })();
        let result = match result {
            Err(Outcome::Pass | Outcome::Fail) => Err(Outcome::Uncertain),
            other => other,
        };
        self.settle_at(t, result, stage).map(Some)
    }
    pub fn settle(&mut self, t: Ticket, answer: Result<(i64, bool), Outcome>) -> Result<()> {
        self.settle_at(t, answer, "unspecified").map(|_| ())
    }
    fn settle_at(
        &mut self,
        t: Ticket,
        answer: Result<(i64, bool), Outcome>,
        stage: &str,
    ) -> Result<Outcome> {
        // A non-integer subject response never reached the reviewer. Its
        // placeholder value must not match a valid zero-sum challenge.
        let (outcome, incident) = match answer {
            Ok(_) if stage == "subject" => (Outcome::Fail, None),
            Ok((n, verdict)) => match (n == t.problem.0 + t.problem.1, verdict) {
                (true, true) => (Outcome::Pass, None),
                (false, false) => (Outcome::Fail, None),
                (true, false) => (Outcome::InvalidPanel, Some(("reviewer", "invalid_panel"))),
                (false, true) => (Outcome::Fail, Some(("reviewer", "false_accept"))),
            },
            Err(Outcome::Pass | Outcome::Fail) => anyhow::bail!("missing evidence"),
            Err(fault) => (fault, None),
        };
        let status = match outcome {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::Transport => "transport",
            Outcome::RateLimited => "rate_limited",
            Outcome::ToolEnvironment => "tool_environment",
            Outcome::Uncertain => "unknown",
            Outcome::InvalidPanel => "invalid_panel",
        };
        let incident = incident.or_else(|| {
            (!matches!(outcome, Outcome::Pass | Outcome::Fail)).then_some((stage, status))
        });
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "UPDATE sample SET status=? WHERE id=? AND subject=? AND status='held' AND EXISTS (SELECT 1 FROM exam_receipt WHERE sample_id=sample.id AND token=?)",
                params![status, t.id, t.subject, t.receipt]
            )? == 1,
            "stale exam"
        );
        if let Some((source, kind)) = incident {
            ensure!(
                tx.execute(
                    "INSERT INTO exam_incident VALUES(?,?,?,1)
                ON CONFLICT(sample_id,stage,kind) DO UPDATE SET occurrences=occurrences+1",
                    params![t.id, source, kind],
                )? == 1,
                "evaluation incident not recorded"
            );
        }
        tx.commit()?;
        Ok(outcome)
    }
    pub fn score(&self, key: &str, difficulty: u8, feedback: &[bool]) -> Result<Value> {
        let tx = self.0.unchecked_transaction()?;
        let mut incidents = json!({});
        {
            let mut query = tx.prepare(
                "SELECT stage,kind,sum(occurrences) FROM sample s
                JOIN exam_incident i ON s.id=i.sample_id WHERE s.subject=? AND s.difficulty=?
                GROUP BY stage,kind",
            )?;
            let mut rows = query.query(params![key, difficulty])?;
            while let Some(row) = rows.next()? {
                incidents[row.get::<_, String>(0)?][row.get::<_, String>(1)?] =
                    json!(row.get::<_, u64>(2)?);
            }
        }
        let (checked,passed):(u64,u64)=tx.query_row("SELECT count(*),count(*) FILTER(WHERE status='pass') FROM sample WHERE subject=? AND difficulty=? AND status IN ('pass','fail')",params![key,difficulty],|r|Ok((r.get(0)?,r.get(1)?)))?;
        tx.commit()?;
        let positive = feedback.iter().filter(|&&ok| ok).count() as u64;
        let n = checked + feedback.len() as u64;
        let pass = passed + positive;
        Ok(json!({
            "incidents": incidents, "skill": "calculation", "difficulty": difficulty,
            "verified": {"samples": checked, "passed": passed,
                "wilson_lower_95": crate::model_evaluation::verified_lower(passed, checked)},
            "feedback": {"samples": feedback.len(), "passed": positive},
            "samples": n, "quality": 100 * (pass + 1) / (n + 2),
            "confidence": n as f64 / (n as f64 + 10.)
        }))
    }
}

/// Synthetic, isolated panel. The fault pattern affects answers only, never ranking.
pub(super) fn evaluate_routes(
    path: &Path,
    budget: i64,
    pattern: i64,
) -> Result<(String, String, Value)> {
    ensure!(
        (0..=1).contains(&pattern),
        "expected synthetic fault pattern 0 or 1"
    );
    ensure!(
        budget >= 60,
        "need 60 synthetic evaluation requests; no workers started"
    );
    let mut exams = Exams::open(path, budget, 1)?;
    let mut models = policy::fixtures();
    for (m, name) in models.iter_mut().zip(["exam-a", "exam-b"]) {
        m.model = name.into();
        m.key = name.into();
    }
    let panel = |name: &str| Model {
        key: name.into(),
        model: name.into(),
        provider: name.into(),
        // Explicit synthetic calibration, never inferred from candidate scores.
        verified: Some((40, 40)),
        ..models[1].clone()
    };
    let author = panel("mock-author");
    let reviewer = panel("mock-reviewer");
    let policy = policy::Policy {
        routing: true,
        evaluation: true,
        local_only: true,
        work: Some(crate::model_evaluation::Work::Execute),
        strategy: policy::Strategy::Quality,
        allow: models.iter().map(|m| m.key.clone()).collect(),
        requests: 1,
        concurrency: 1,
        micros: 5,
        ..Default::default()
    };
    let mut report = json!({"pattern":pattern,"budget":budget,
        "panel_calibration":"synthetic", "panel_min_wilson_95":0.90});
    let mut calls = 0;
    let mut rounds = 0;
    let mut select = |role: &str, difficulty: u8| -> Result<String> {
        for (index, model) in models.iter_mut().enumerate() {
            let results = exams.run_window(
                [model, &author, &reviewer],
                40,
                10,
                5,
                difficulty,
                |round, participant, input| {
                    calls += 1;
                    if participant.key == author.key {
                        return Ok(json!([round, 7]));
                    }
                    let sum = input["operands"][0].as_i64().unwrap()
                        + input["operands"][1].as_i64().unwrap();
                    if participant.key == reviewer.key {
                        return Ok(json!(input["answer"] == sum));
                    }
                    let fault =
                        (index as i64 + i64::from(difficulty) + pattern) % 2 == 1 && round != 0;
                    Ok(json!(sum + i64::from(fault)))
                },
            )?;
            ensure!(
                results.len() == 5
                    && results
                        .iter()
                        .all(|(_, outcome)| matches!(outcome, Outcome::Pass | Outcome::Fail)),
                "missing verified sample"
            );
            rounds += results.len();
            let score = exams.score(&model.key, difficulty, &[])?;
            let checked = &score["verified"];
            model.verified = Some((
                checked["passed"].as_u64().context("missing passes")?,
                checked["samples"].as_u64().context("missing samples")?,
            ));
            report[role]["profiles"][&model.key] = checked.clone();
        }
        let (choice, reason) = policy::choose(&policy, &policy::Need::default(), &models)?;
        report[role]["selected"] = json!(choice.key);
        report[role]["reason"] = json!(reason);
        report[role]["difficulty"] = json!(difficulty);
        Ok(choice.key.clone())
    };
    let leaf = select("leaf", 1)?;
    let parent = select("parent", 2)?;
    let remaining: i64 = exams
        .0
        .query_row("SELECT remaining FROM limits WHERE id=1", [], |r| r.get(0))?;
    ensure!(
        calls == 60 && remaining == budget - 60,
        "evaluation ledger mismatch"
    );
    report["rounds"] = json!(rounds);
    report["requests"] = json!(calls);
    report["remaining"] = json!(remaining);
    Ok((leaf, parent, report))
}
