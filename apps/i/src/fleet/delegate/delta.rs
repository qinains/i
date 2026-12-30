//! Skip only byte-identical file diffs from an accepted review in this scope.
use super::*;
use std::collections::BTreeMap;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}

pub(super) struct Review {
    pub index: Value,
    pub summary: Option<Value>,
}

// These changes can affect unchanged callers. This is a widening hint only,
// not a claim that other paths are independent.
fn coupled(path: &str) -> bool {
    matches!(
        path.rsplit('/').next(),
        Some(
            "Cargo.toml"
                | "Cargo.lock"
                | "go.mod"
                | "go.sum"
                | "package.json"
                | "package-lock.json"
                | "pnpm-lock.yaml"
                | "yarn.lock"
                | "pyproject.toml"
                | "requirements.txt"
        )
    ) || path.split('/').any(|part| part == "migrations")
}

// Only the fence is order independent. Keep the original file order for
// the analyst and history, and never displace an existing exact dispatch.
pub(super) fn dispatch(
    batch: &Batch,
    turn: &str,
    store: &Path,
    context: &str,
    files: &[(String, String)],
) -> Result<String> {
    let exact = batch.dispatch_name(turn, Some(context))?;
    if files.is_sorted_by(|a, b| a.0 <= b.0)
        || state::inside(store, Path::new(&format!("fleets/{exact}.sqlite")))?.try_exists()?
    {
        return Ok(exact);
    }
    let mut sorted: Vec<_> = files.iter().collect();
    sorted.sort_unstable_by_key(|(path, _)| path);
    let patch: String = sorted
        .into_iter()
        .map(|(_, section)| section.as_str())
        .collect();
    let canonical = super::super::patches::compact(&patch).unwrap_or(patch);
    batch.dispatch_name(turn, Some(&canonical))
}

pub(super) fn prepare(
    store: &Path,
    scope: Value,
    files: Vec<(String, String)>,
    dispatch: &str,
    since: Option<&str>,
    context: &mut String,
) -> Result<Review> {
    let scope = digest(&serde_json::to_vec(&scope)?);
    let mut previous = BTreeMap::<String, String>::new();
    // Implicit lookup is confined to this turn's exact dispatch key. Never
    // search past graphs or infer a partial baseline from similar tasks.
    let name = since.unwrap_or(dispatch);
    let path = state::inside(store, Path::new(&format!("fleets/{name}.sqlite")))?;
    let compare = since.is_some() || path.try_exists()?;
    let baseline = if compare {
        ensure!(
            !store.join("fleets").is_symlink() && path.symlink_metadata()?.is_file(),
            "missing baseline"
        );
        let graph = Graph::open(&path)?;
        let status = graph.status()?;
        let origin = &status["origin"];
        let index = &origin["review_index"];
        ensure!(
            status["complete"] == true
                && origin["delegate"] == true
                && origin["review"] == true
                && index["scope"] == scope,
            "no matching accepted patch review"
        );
        previous = serde_json::from_value(index["files"].clone())?;
        ensure!(
            (1..=16).contains(&previous.len()),
            "invalid review baseline"
        );
        Some(graph)
    } else {
        None
    };
    let mut hashes = BTreeMap::new();
    let mut selected = String::new();
    let mut cross_file = false;
    let (mut added, mut changed, mut unchanged) = (0, 0, 0);
    for (path, section) in files {
        let key = digest(path.as_bytes());
        let hash = digest(section.as_bytes());
        if compare {
            let old = previous.remove(&key);
            if old.as_ref() == Some(&hash) {
                unchanged += 1;
            } else {
                changed += usize::from(old.is_some());
                added += usize::from(old.is_none());
                selected.push_str(&section);
                cross_file |= coupled(&path);
            }
        }
        hashes.insert(key, hash);
    }
    let summary = if let Some(graph) = baseline {
        let removed = previous.len();
        ensure!(
            since.is_some() || added + changed + removed == 0,
            "review inputs changed"
        );
        let mut summary = json!({"since":name,"added":added,"changed":changed,"unchanged":unchanged,"removed":removed});
        if selected.is_empty() {
            context.clear();
        } else if cross_file {
            summary["scope"] = json!("full");
            summary["reason"] = json!("cross_file_change");
        } else if unchanged > 0 {
            // Acceptance is not a clean bill of health. Prior advice can
            // widen the current review, never suppress a changed section.
            let report: Value = serde_json::from_str(&analysis::output(&graph, name)?)?;
            let review = &report["results"][0]["review"];
            if review["evidence"].as_array().is_some_and(|e| !e.is_empty())
                && review["risks"] == json!([])
                && review["remaining"] == json!([])
            {
                let text = super::super::patches::compact(&selected).unwrap_or(selected);
                *context = format!(
                    "Partial diff: {added} added, {changed} changed, {unchanged} unchanged omitted, {removed} dropped from scope. Review only the supplied files.\n{text}"
                );
                ensure!(context.len() <= 8192, "incremental review exceeds context");
            } else {
                summary["scope"] = json!("full");
                summary["reason"] = json!("baseline_incomplete");
            }
        }
        Some(summary)
    } else {
        None
    };
    Ok(Review {
        index: json!({"scope":scope,"files":hashes}),
        summary,
    })
}

#[cfg(test)]
fn accepted(graphs: &Path, name: &str, origin: &Value) -> Result<Graph> {
    let plan = serde_json::from_value(json!({
        "version":1,"budget":1,"concurrency":1,
        "tasks":[{"id":1,"op":"agent","instruction":"inspect"}]
    }))
    .unwrap();
    let mut graph = Graph::create(&graphs.join(format!("{name}.sqlite")), plan, origin)?;
    let row = graph.pull("native")?.unwrap();
    graph.submit(serde_json::from_value(row["ticket"].clone())?, "ok", false)?;
    graph.review(1, 1, true)?;
    assert_eq!(graph.status()?["complete"], true);
    Ok(graph)
}

#[test]
fn existing_dispatch_in_original_order_still_fences_a_retry() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = dir.path();
    let batch = Batch::parse(&json!({"tasks":["inspect"],"review":true,"context":"ba"}))?;
    let files = vec![("b".into(), "b".into()), ("a".into(), "a".into())];
    let exact = batch.name("turn")?;
    let canonical = dispatch(&batch, "turn", store, "ba", &files)?;
    assert_ne!(canonical, exact);
    assert_eq!(canonical, batch.dispatch_name("turn", Some("ab"))?);
    fs::create_dir(store.join("fleets"))?;
    fs::write(store.join(format!("fleets/{exact}.sqlite")), b"incomplete")?;
    assert_eq!(dispatch(&batch, "turn", store, "ba", &files)?, exact);
    Ok(())
}

#[test]
#[cfg(unix)]
fn linked_review_directory_cannot_supply_a_baseline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = dir.path();
    let other = store.join("other");
    fs::create_dir(&other)?;
    std::os::unix::fs::symlink(&other, store.join("fleets"))?;
    let path = other.join("batch.sqlite");
    fs::write(&path, b"untouched")?;
    let mut context = "current diff".to_owned();
    let result = prepare(store, Value::Null, vec![], "batch", None, &mut context);
    assert_eq!(result.err().unwrap().to_string(), "missing baseline");
    assert_eq!(context, "current diff");
    assert_eq!(fs::read(path)?, b"untouched");
    Ok(())
}

#[test]
fn implicit_review_never_treats_an_index_mismatch_as_a_partial_review() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = dir.path();
    let graphs = store.join("fleets");
    fs::create_dir(&graphs)?;
    let original = vec![("note".to_owned(), "first".to_owned())];
    let mut context = "current diff".to_owned();
    let initial = prepare(store, Value::Null, original, "batch", None, &mut context)?;
    let origin = json!({"delegate":true,"review":true,"review_index":initial.index});
    let graph = accepted(&graphs, "batch", &origin)?;
    let changed = vec![("note".to_owned(), "changed".to_owned())];
    assert!(prepare(store, Value::Null, changed, "batch", None, &mut context).is_err());
    assert_eq!(context, "current diff");
    assert_eq!(graph.status()?["complete"], true);
    Ok(())
}

#[test]
fn incremental_review_rejects_completed_non_review_graphs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = dir.path();
    let graphs = store.join("fleets");
    fs::create_dir(&graphs)?;
    for (name, delegate) in [("local", false), ("analysis", true)] {
        let origin = json!({"delegate":delegate,"review":!delegate});
        accepted(&graphs, name, &origin)?;
        let mut context = "current diff".to_owned();
        assert!(prepare(store, Value::Null, vec![], "new", Some(name), &mut context).is_err());
        assert_eq!(context, "current diff");
    }
    Ok(())
}
