//! Weighted, bounded multiplexing for a single authorized local coordinator.
//! No DB or Goal guard spans a pipe read, and a wave belongs to one graph.
use super::*;
use i_services::fleet::graph::MAX_WAVE;
use std::time::Instant;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    lanes: usize,
    graphs: Vec<Source>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    name: String,
    weight: u8,
}

struct Queue {
    source: Source,
    graph: Graph,
    limits: (i64, i64),
    completed: u64,
    drained: bool,
    service: Duration,
}

impl Queue {
    fn rank(&self) -> u128 {
        // Virtual finish of the next unit. Charge actual work, not the
        // requested wave size: a short tail must not pay for unused slots.
        ((u128::from(self.completed) + 1) << 32) / u128::from(self.source.weight)
    }
}

struct Window {
    cap: usize,
    limit: usize,
    fast: usize,
}

impl Window {
    fn observe(&mut self, elapsed: Duration) {
        if elapsed >= Duration::from_secs(2) {
            self.limit = self.limit.div_ceil(2);
            self.fast = 0;
        } else if elapsed <= Duration::from_millis(750) {
            self.fast += 1;
            if self.fast >= 2 {
                self.limit = self.cap.min(self.limit + 1);
                self.fast = 0;
            }
        } else {
            self.fast = 0;
        }
    }
}

fn frame<T: serde::de::DeserializeOwned>(reader: &mut impl BufRead, limit: u64) -> Result<T> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(limit + 1)
        .read_until(b'\n', &mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit && bytes.last() == Some(&b'\n'),
        "invalid or lost pool frame; do not replay"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(serde::Serialize)]
struct Dispatch<'a> {
    graph: &'a str,
    first_lane: u64,
    #[serde(flatten)]
    work: &'a Value,
}

pub(super) fn run(
    root: &Path,
    config: &Path,
    store: &Path,
    worker: &str,
    mut reader: impl BufRead,
    mut output: impl Write,
) -> Result<Value> {
    let Config { lanes, graphs } = frame(&mut reader, 65536)?;
    ensure!(
        (1..=MAX_WAVE).contains(&lanes) && (1..=32).contains(&graphs.len()),
        "invalid pool capacity"
    );
    let mut names = std::collections::HashSet::new();
    let mut queues = Vec::with_capacity(graphs.len());
    let mut origin = None;
    let dir = state::inside(store, Path::new("fleets"))?;
    ensure!(!dir.is_symlink(), "unexpected fleet directory link");
    for source in graphs {
        valid(&source.name)?;
        ensure!(
            source.weight > 0 && names.insert(source.name.clone()),
            "invalid pool source"
        );
        let path = state::inside(&dir, Path::new(&format!("{}.sqlite", source.name)))?;
        let graph = Graph::open_stream(&path)?;
        let from = graph.pool_origin()?;
        ensure!(
            origin.as_ref().is_none_or(|o| o == &from),
            "incompatible pool scope"
        );
        let limits = graph.limits()?;
        Access {
            root,
            config,
            store,
            from: &from,
            limits,
        }
        .authorize()?;
        origin = Some(from);
        queues.push(Queue {
            source,
            graph,
            limits,
            completed: 0,
            drained: false,
            service: Duration::ZERO,
        });
    }
    let from = origin.context("empty pool")?;
    let mut window = Window {
        cap: lanes,
        limit: lanes,
        fast: 0,
    };
    let mut completed = 0u64;
    let started = Instant::now();
    while let Some(q) = queues
        .iter_mut()
        .filter(|q| !q.drained)
        .min_by_key(|q| q.rank())
    {
        let access = Access {
            root,
            config,
            store,
            from: &from,
            limits: q.limits,
        };
        // A lane is a logical ticket, not a local worker process. Limit
        // transport to four tickets per live worker; SQLite caps leases.
        let workers = i_services::fleet::live_lanes(window.limit.div_ceil(4));
        let width = window.limit.min(workers * 4);
        let Some(wave) = q.graph.wave(worker, width, &access)? else {
            q.drained = true;
            continue;
        };
        let work = wave.frame();
        let count = work["jobs"].as_array().context("missing jobs")?.len() as u64;
        let start = Instant::now();
        serde_json::to_writer(
            &mut output,
            &Dispatch {
                graph: &q.source.name,
                first_lane: completed % lanes as u64,
                work,
            },
        )?;
        writeln!(output)?;
        output.flush()?;
        let answers: Vec<Submission> = frame(&mut reader, 65536 * count)?;
        let elapsed = start.elapsed();
        wave.settle(answers.into_iter().map(|s| (s.ticket, s.answer)).collect())?;
        q.service += elapsed;
        window.observe(elapsed);
        q.completed += count;
        completed += count;
    }
    let reports = queues
        .iter()
        .map(|q| -> Result<Value> {
            Ok(
                json!({"graph":q.source.name,"received":q.completed,"weight":q.source.weight,
            "service_us":q.service.as_micros(),"availability":q.graph.availability()?,
            "metrics":q.graph.metrics()}),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let elapsed = started.elapsed();
    Ok(
        json!({"received":completed,"elapsed_us":elapsed.as_micros(),
        "per_second":completed as f64/elapsed.as_secs_f64().max(f64::EPSILON),"graphs":reports}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_consumer_backs_off_and_recovers_gradually() {
        let mut window = Window {
            cap: 5,
            limit: 5,
            fast: 0,
        };
        for expected in [3, 2, 1, 1] {
            window.observe(Duration::from_secs(2));
            assert_eq!(window.limit, expected);
        }
        window.observe(Duration::ZERO);
        window.observe(Duration::from_secs(1));
        for expected in [1, 2, 2, 3, 3, 4, 4, 5, 5, 5] {
            window.observe(Duration::from_millis(750));
            assert_eq!(window.limit, expected);
        }
    }

    #[test]
    fn preflight_is_all_or_nothing_and_a_lost_reply_is_not_replayed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let db = root.join("fleets");
        fs::create_dir(&db)?;
        let create = |name: &str, origin: &Value| {
            Graph::create(
                &db.join(format!("{name}.sqlite")),
                serde_json::from_value(json!({"version":1,"budget":1,"concurrency":1,
                "tasks":[{"id":1,"op":"agent","instruction":"one","expected":"ok"}]}))?,
                origin,
            )
        };
        let g = create("a", &Value::Null)?;
        let other = create("b", &json!({"through":1}))?;
        fs::write(
            root.join("fleet.json"),
            json!({"global":{"collaboration":true,"concurrency":1,"requests":1},
            "models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192})
            .to_string(),
        )?;
        let status = g.status()?;
        let a = json!({"name":"a","weight":1});
        let invalid = |v: Value| -> Result<()> {
            let mut out = Vec::new();
            assert!(run(root, root, root, "w", format!("{v}\n").as_bytes(), &mut out).is_err());
            assert!(out.is_empty());
            assert_eq!(g.status()?, status);
            assert_eq!(other.status()?["spent"], 0);
            Ok(())
        };
        invalid(json!({"lanes":0,"graphs":[a]}))?;
        invalid(json!({"lanes":1,"graphs":[]}))?;
        invalid(json!({"lanes":1,"graphs":[a,a]}))?;
        invalid(json!({"lanes":1,"graphs":[a,{"name":"b","weight":1}]}))?;
        assert!(frame::<Value>(&mut &b"{}\n"[..], 2).is_err());
        let cfg = format!("{}\n", json!({"lanes":1,"graphs":[a]}));
        let mut out = Vec::new();
        assert!(run(root, root, root, "w", cfg.as_bytes(), &mut out).is_err());
        let work: Value = serde_json::from_slice(&out)?;
        assert_eq!(work["graph"], "a");
        assert_eq!(g.status()?["budget"]["unconfirmed"], 1);
        out.clear();
        assert_eq!(
            run(root, root, root, "restart", cfg.as_bytes(), &mut out)?["received"],
            0
        );
        assert!(out.is_empty());
        assert_eq!(g.status()?["spent"], 1);
        Ok(())
    }
}
