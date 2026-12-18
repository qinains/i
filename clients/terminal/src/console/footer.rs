use super::{
    activity::Meters,
    codex_usage::Window,
    statusline::{self, Bottom},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) enum Event {
    Start,
    Finish,
    Change,
    Meter,
}

#[derive(Default)]
pub(super) struct Snapshot {
    metadata: Value,
    loaded: Option<Instant>,
    running: Option<(String, String)>,
}

impl Snapshot {
    pub fn refresh(&self, event: Event) -> bool {
        !matches!(event, Event::Meter)
            || self
                .loaded
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
    }

    pub fn update(&mut self, event: Event, model: String, effort: String, mut metadata: Value) {
        match event {
            Event::Start => self.running = Some((model.clone(), effort.clone())),
            Event::Finish => self.running = None,
            _ => {}
        }
        let next = (&model, &effort);
        let current = self.running.as_ref().map(|(m, e)| (m, e)).unwrap_or(next);
        metadata["model"] = json!(current.0);
        metadata["effort"] = json!(current.1);
        if current != next && !model.is_empty() {
            metadata["next"] = json!({"model":model,"effort":effort});
        }
        self.metadata = metadata;
        self.loaded = Some(Instant::now());
    }

    pub fn items(
        &mut self,
        meters: &Meters,
        quota: &[Window],
        fields: &[Bottom],
    ) -> Vec<(Bottom, String)> {
        let data = &mut self.metadata;
        data["slots"] = json!(meters.slots);
        data["context"] = json!(meters.context);
        data["resources"] = json!(meters.resources);
        data["codex_usage"] = json!(quota);
        let mut items = statusline::items(data, fields);
        if let Some(next) = data.get("next")
            && let Some((_, label)) = items.iter_mut().find(|(kind, _)| *kind == Bottom::Model)
            && let Some((_, pending)) = statusline::items(next, &[Bottom::Model]).first()
        {
            label.push_str(" → ");
            label.push_str(pending);
        }
        items
    }
}

#[test]
fn switch_keeps_current_until_finish() {
    let mut snapshot = Snapshot::default();
    for (event, name, expected) in [
        (Event::Start, "a", "a auto"),
        (Event::Change, "b", "a auto → b auto"),
        (Event::Finish, "b", "b auto"),
    ] {
        snapshot.update(event, name.into(), "auto".into(), json!({}));
        assert!(!snapshot.refresh(Event::Meter));
        assert!(snapshot.refresh(Event::Change));
        assert_eq!(
            snapshot.items(&Meters::default(), &[], &[Bottom::Model])[0].1,
            expected
        );
    }
}
