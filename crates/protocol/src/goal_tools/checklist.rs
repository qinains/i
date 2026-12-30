//! Model-reported milestones. These are notes, not authority to execute or verify work.
use serde::{Deserialize, Serialize};

#[derive(Clone, Default)]
pub struct Checklist(pub(super) Vec<Item>, Option<Archive>);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    head: String,
    high: usize,
}
impl Serialize for Checklist {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.1 {
            None => self.0.serialize(s),
            Some(archive) => serde_json::json!({"archive":archive,"active":self.0}).serialize(s),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Item {
    #[serde(default)]
    pub(super) id: usize,
    pub(super) task: String,
    status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) requirement_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) failure_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) depends_on: Vec<usize>,
    #[serde(default)]
    note: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Todo,
    #[serde(rename = "in_progress")]
    InProgress,
    Done,
    Blocked,
}

// Only persisted lists have positional IDs. An update carries raw items:
// zero there always means append, never replace the first saved task.
impl<'de> Deserialize<'de> for Checklist {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Legacy(Vec<Item>),
            Window { archive: Archive, active: Vec<Item> },
        }
        let mut items = match Saved::deserialize(input)? {
            Saved::Legacy(items) => items,
            Saved::Window { archive, active } => {
                if archive.high <= active.len()
                    || archive.high > usize::MAX / 100
                    || active.len() > 48
                    || archive.head.len() != 64
                    || !archive.head.bytes().all(|b| b.is_ascii_hexdigit())
                    || active.iter().any(|t| t.id == 0 || t.id > archive.high)
                    || active.windows(2).any(|w| w[0].id >= w[1].id)
                {
                    return Err(serde::de::Error::custom("invalid archived checklist"));
                }
                let list = Self(active, Some(archive));
                list.validate(&list).map_err(serde::de::Error::custom)?;
                return Ok(list);
            }
        };
        for (index, item) in items.iter_mut().enumerate() {
            if item.id != 0 && item.id != index + 1 {
                return Err(serde::de::Error::custom(
                    "saved goal task ID disagrees with position",
                ));
            }
            item.id = index + 1;
        }
        Ok(Self(items, None))
    }
}

impl Item {
    pub(super) fn needs_ready_requirement(&self) -> bool {
        matches!(self.status, Status::InProgress | Status::Done)
    }
}

impl Checklist {
    pub fn high(&self) -> usize {
        self.1.as_ref().map_or(self.0.len(), |a| a.high)
    }
    pub fn head(&self) -> Option<&str> {
        self.1.as_ref().map(|a| a.head.as_str())
    }
    pub fn active(&self) -> serde_json::Value {
        serde_json::json!(self.0)
    }
    pub fn archived(&self) -> usize {
        self.high() - self.0.len()
    }
    pub(super) fn append(&mut self, mut item: Item) {
        item.id = self.high() + 1;
        if let Some(a) = &mut self.1 {
            a.high = item.id;
        }
        self.0.push(item);
    }
    pub(super) fn position(&self, id: usize) -> Option<usize> {
        self.0.binary_search_by_key(&id, |t| t.id).ok()
    }
    pub(super) fn compact(&mut self) -> anyhow::Result<Option<(String, serde_json::Value)>> {
        use sha2::{Digest, Sha256};
        if self.0.len() <= 48 && serde_json::to_vec(&self)?.len() <= 8192 {
            return Ok(None);
        }
        let high = self.high();
        // Freeze the entire completed subgraph. No frozen node may depend on live work.
        let done: Vec<_> = self.0.iter().filter(|t| t.status == Status::Done).collect();
        anyhow::ensure!(
            !done.is_empty(),
            super::ChecklistCapacity("active checklist full; finish work or shorten notes")
        );
        let page = serde_json::json!({"previous":self.head(),"items":done});
        let head = format!("{:x}", Sha256::digest(serde_json::to_vec(&page)?));
        self.0.retain(|t| t.status != Status::Done);
        self.1 = Some(Archive {
            high,
            head: head.clone(),
        });
        anyhow::ensure!(
            self.0.len() <= 48,
            super::ChecklistCapacity("more than 48 simultaneous open tasks")
        );
        Ok(Some((head, page)))
    }
    pub(super) fn validate(&self, next: &Self) -> Result<(), &'static str> {
        self.validate_batch(next, 48)
    }
    pub(super) fn validate_batch(&self, next: &Self, limit: usize) -> Result<(), &'static str> {
        const INVALID: &str = "invalid goal checklist; review before resuming";
        if next.high() == 0 || next.0.len() > limit || next.0.len() < self.0.len() {
            return Err(INVALID);
        }
        for (i, item) in next.0.iter().enumerate() {
            if item.requirement_id.is_some_and(|id| id <= 0) || item.task.trim().is_empty() || item.task.trim() != item.task
                || (matches!(item.status,Status::Done|Status::Blocked) && item.note.trim().is_empty())
                || item.task.chars().chain(item.note.chars()).any(|c| c.is_control() || matches!(c, '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
                || self.0.get(i).is_some_and(|old| old.id != item.id)
                || next.0[..i].iter().any(|old| old.task == item.task)
            { return Err(INVALID); }
        }
        let mut resolved = vec![false; next.0.len()];
        for item in &next.0 {
            let mut ids = std::collections::HashSet::new();
            if item
                .depends_on
                .iter()
                .any(|&id| id == 0 || id > next.high() || id == item.id || !ids.insert(id))
            {
                return Err(
                    "invalid prerequisite: use distinct existing task IDs, excluding the task itself",
                );
            }
        }
        // Bounded topological check, including forward references in this batch.
        for _ in 0..next.0.len() {
            let Some(i) = next.0.iter().enumerate().position(|(i, item)| {
                !resolved[i]
                    && item
                        .depends_on
                        .iter()
                        .all(|id| next.position(*id).is_none_or(|j| resolved[j]))
            }) else {
                return Err("cyclic task dependencies");
            };
            resolved[i] = true;
        }
        if next.0.iter().any(|item| {
            matches!(item.status, Status::InProgress | Status::Done)
                && next.waiting(item).next().is_some()
        }) {
            return Err(
                "unfinished prerequisites: keep dependent tasks todo until prerequisites are done",
            );
        }
        Ok(())
    }

    fn waiting<'a>(&'a self, item: &'a Item) -> impl Iterator<Item = usize> + 'a {
        item.depends_on.iter().copied().filter(|id| {
            *id == 0
                || *id > self.high()
                || self
                    .position(*id)
                    .is_some_and(|i| self.0[i].status != Status::Done)
        })
    }

    pub fn requirement_links(&self) -> impl Iterator<Item = (usize, i64)> + '_ {
        self.0
            .iter()
            .filter_map(|task| Some((task.id, task.requirement_id?)))
    }

    /// Completed links still allow independent acceptance of the requirement.
    pub fn stalled_requirement(&self, entry: i64, ready: &[usize]) -> bool {
        let mut unfinished = self
            .0
            .iter()
            .filter(|task| task.requirement_id == Some(entry) && task.status != Status::Done)
            .peekable();
        unfinished.peek().is_some() && unfinished.all(|task| !ready.contains(&task.id))
    }

    pub fn ready_ids(&self) -> Vec<usize> {
        self.0
            .iter()
            .filter(|item| {
                matches!(item.status, Status::Todo | Status::InProgress)
                    && self.waiting(item).next().is_none()
            })
            .map(|item| item.id)
            .collect()
    }

    pub fn unfinished(&self) -> bool {
        self.0.iter().any(|item| item.status != Status::Done)
    }

    pub fn counts(&self) -> Option<(usize, usize)> {
        (self.high() > 0).then(|| {
            (
                self.0
                    .iter()
                    .filter(|item| item.status == Status::Done)
                    .count()
                    + self.archived(),
                self.high(),
            )
        })
    }

    /// Prefer the last reported work in progress to a merely eligible task.
    pub fn focus(&self) -> Option<(usize, &str, bool)> {
        let eligible = |item: &&Item| self.waiting(item).next().is_none();
        let item = self
            .0
            .iter()
            .filter(eligible)
            .find(|item| item.status == Status::InProgress)
            .or_else(|| {
                self.0
                    .iter()
                    .filter(eligible)
                    .find(|item| item.status == Status::Todo)
            })?;
        Some((item.id, &item.task, item.status == Status::InProgress))
    }

    pub fn summary(&self) -> Option<String> {
        let (done, total) = self.counts()?;
        let blocked = self
            .0
            .iter()
            .filter(|item| item.status == Status::Blocked)
            .count();
        let mut text = format!("{done}/{total} ({}%)", 100 * done / total);
        if blocked > 0 {
            text.push_str(&format!(" · {blocked} blocked"));
        }
        let waiting = self
            .0
            .iter()
            .filter(|item| item.status == Status::Todo && self.waiting(item).next().is_some())
            .count();
        if waiting > 0 {
            text.push_str(&format!(" · {waiting} waiting"));
        }
        Some(text)
    }

    pub fn display(&self) -> String {
        let Some(summary) = self.summary() else {
            return String::new();
        };
        let mut text = format!("\nTasks (AI): {summary}");
        for item in &self.0 {
            let mark = match item.status {
                Status::Todo => ' ',
                Status::InProgress => '▶',
                Status::Done => 'x',
                Status::Blocked => '!',
            };
            text.push_str(&format!("\n[{mark}] #{} {}", item.id, item.task));
            let waiting = self
                .waiting(item)
                .map(|id| format!("#{id}"))
                .collect::<Vec<_>>();
            if !waiting.is_empty() {
                text.push_str(&format!(" · waiting for {}", waiting.join(", ")));
            }
            if !item.note.is_empty() {
                text.push_str(&format!(" · {}", item.note));
            }
        }
        text
    }
}

#[test]
fn goal_focus_skips_blockers_and_prefers_in_progress() {
    let mut list: Checklist = serde_json::from_str(
        r#"[
        {"id":1,"task":"device","status":"blocked","note":"offline"},
        {"id":2,"task":"deploy","status":"todo","depends_on":[1]},
        {"id":3,"task":"docs","status":"todo"},
        {"id":4,"task":"lint","status":"in_progress"}]
    "#,
    )
    .unwrap();
    assert_eq!(list.focus(), Some((4, "lint", true)));
    list.0.pop();
    assert_eq!(list.focus(), Some((3, "docs", false)));
    list.0.pop();
    assert_eq!(list.focus(), None);
}

#[test]
fn saved_milestones_cannot_disappear_or_override_blockers() {
    let list: Checklist = serde_json::from_str(
        r#"[{"task":"build","status":"blocked","note":"device"},{"task":"lint","status":"todo"}]"#,
    )
    .unwrap();
    assert!(list.unfinished());
    assert!(!list.ready_ids().is_empty());
    for invalid in [
        "[]",
        r#"[{"task":"lint","status":"done","note":"ok"}]"#,
        r#"[{"task":"build","status":"done","note":"\u001b"},{"task":"lint","status":"todo"}]"#,
    ] {
        assert!(
            list.validate(&serde_json::from_str(invalid).unwrap())
                .is_err()
        );
    }
    assert!(list.display().contains("[!] #1 build · device"));
    let list: Checklist=serde_json::from_str(r#"[{"task":"build","status":"blocked","note":"device"},{"task":"lint","status":"done","note":"clean"}]"#).unwrap();
    assert!(list.ready_ids().is_empty());
    assert!(list.display().contains("1/2 (50%) · 1 blocked"));
}

#[test]
fn dependencies_validate_the_whole_batch_before_commit() {
    use serde_json::json;
    let graph = |edges: Vec<Vec<usize>>| -> Checklist {
        serde_json::from_value(serde_json::Value::Array(edges.into_iter().enumerate().map(|(i,deps)|json!({"id":i+1,"task":format!("T{i}"),"status":"todo","depends_on":deps})).collect())).unwrap()
    };
    for invalid in [
        vec![vec![0]],
        vec![vec![2]],
        vec![vec![1]],
        vec![vec![2, 2], vec![]],
        vec![vec![2], vec![3], vec![1]],
    ] {
        assert!(Checklist::default().validate(&graph(invalid)).is_err());
    }
    let mut list = graph(vec![vec![2, 3], vec![], vec![], vec![1]]);
    assert!(Checklist::default().validate(&list).is_ok());
    assert_eq!(list.ready_ids(), vec![2, 3]);
    list.0[0].note = "premature".into();
    for status in [Status::Done, Status::InProgress] {
        list.0[0].status = status;
        assert!(Checklist::default().validate(&list).is_err());
    }
    list.0[0].status = Status::Todo;
    for i in [1, 2] {
        list.0[i].status = Status::Done;
        list.0[i].note = "ok".into();
    }
    assert!(Checklist::default().validate(&list).is_ok());
    assert_eq!(list.ready_ids(), vec![1]);
}

#[test]
fn archived_windows_reject_corrupt_bounds_and_never_renumber_live_tasks() -> anyhow::Result<()> {
    use serde_json::json;
    let rows = (2..=49)
        .map(|id| json!({"id":id,"task":format!("row {id}"),"status":"todo","note":"","requirement_id":id,"depends_on":[1]}))
        .collect::<Vec<_>>();
    let saved = json!({"archive":{"head":"a".repeat(64),"high":49},"active":rows});
    let list: Checklist = serde_json::from_value(saved.clone())?;
    assert_eq!(list.archived(), 1);
    assert_eq!(list.ready_ids(), (2..=49).collect::<Vec<_>>());
    for (field, invalid) in [
        ("/archive/high", json!(48)),
        ("/archive/high", json!(usize::MAX / 100 + 1)),
        ("/archive/head", json!("0".repeat(63))),
        ("/archive/head", json!("g".repeat(64))),
        ("/active/0/id", json!(0)),
        ("/active/0/id", json!(3)),
        ("/active/47/id", json!(50)),
        ("/active/0/task", json!(" row 2")),
        ("/active/0/requirement_id", json!(0)),
        ("/active/0/status", json!("blocked")),
        ("/active/0/depends_on", json!([50])),
    ] {
        let mut corrupt = saved.clone();
        *corrupt.pointer_mut(field).unwrap() = invalid;
        assert!(
            serde_json::from_value::<Checklist>(corrupt).is_err(),
            "{field}"
        );
    }
    let mut overfull = saved.clone();
    overfull["archive"]["high"] = json!(50);
    overfull["active"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":50,"task":"extra","status":"todo"}));
    assert!(serde_json::from_value::<Checklist>(overfull).is_err());
    assert_eq!(serde_json::to_value(&list)?, saved);
    Ok(())
}

#[test]
fn saved_zero_ids_are_repaired_without_retargeting_new_tasks() {
    use serde_json::json;
    let saved = json!([
        {"task":"first","status":"done","note":"checked"},
        {"id":0,"task":"second","status":"blocked","note":"missing usage","depends_on":[1]},
        {"id":3,"task":"third","status":"todo","depends_on":[2]}
    ]);
    let old: Checklist = serde_json::from_value(saved.clone()).unwrap();
    let delta: super::Update =
        serde_json::from_value(json!({"status":"active","evidence":"verified","tasks":[
            {"id":2,"task":"second","status":"done","note":"verified"},
            {"id":0,"task":"fourth","status":"todo"}
        ]}))
        .unwrap();
    let next = delta.merge(&old, 0).unwrap();
    assert_eq!(next.ready_ids(), [3, 4]);
    assert_eq!(next.0[1].depends_on, [1]);
    let restored: Checklist = serde_json::from_value(serde_json::to_value(next).unwrap()).unwrap();
    assert_eq!(
        restored.0.iter().map(|t| t.id).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    let mut conflicting = saved;
    conflicting[1]["id"] = json!(3);
    assert!(serde_json::from_value::<Checklist>(conflicting).is_err());
}
