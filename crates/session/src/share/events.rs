//! Bounded live events. Only transport adapters encode/decode the wire format.
use super::{Access, MAX_INPUT_BYTES, Receipt};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Arc};

const MAX_EVENTS: usize = 256;
const MAX_EVENT_BYTES: usize = 256 * 1024;
const MAX_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const MAX_PAGE_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostEvent {
    Started { start: u64, text: String },
    User { user: String },
    Output { stdout: String },
    OutputEnd,
    ApprovalChanged,
    Meter { meter: Value },
    Tool { tool: Value },
    Finished { finished: i32 },
    Question { question: Option<Value> },
    Receipt { receipt: Receipt },
    Notice { notice: String },
}

impl HostEvent {
    pub fn output(bytes: &[u8]) -> Self {
        use base64::Engine;
        Self::Output {
            stdout: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    fn bounded(mut self) -> Self {
        if let Self::Started { text, .. } | Self::User { user: text } = &mut self {
            text.truncate(text.floor_char_boundary(MAX_INPUT_BYTES));
        }
        self
    }
}

impl Event {
    fn visible(&self, access: Access) -> Option<Self> {
        if matches!(
            self.payload.as_ref(),
            HostEvent::ApprovalChanged | HostEvent::Meter { .. }
        ) && access != Access::Control
        {
            return None;
        }
        if access == Access::View
            && let HostEvent::Tool { tool } = self.payload.as_ref()
        {
            if tool["type"] != "tool" {
                return None;
            }
            let name = tool["name"].as_str().unwrap_or("running");
            return Some(Self {
                cursor: self.cursor,
                payload: Arc::new(HostEvent::Tool {
                    tool: json!({"type":"tool","name":name}),
                }),
            });
        }
        Some(self.clone())
    }
}

pub(super) struct EventLog {
    latest: Cursor,
    entries: VecDeque<(usize, Event)>,
    bytes: usize,
}

impl EventLog {
    pub(super) fn new() -> Self {
        Self {
            latest: Cursor {
                generation: uuid::Uuid::new_v4(),
                sequence: 0,
            },
            entries: VecDeque::new(),
            bytes: 0,
        }
    }

    pub(super) fn cursor(&self) -> Cursor {
        self.latest
    }

    pub(super) fn push(&mut self, payload: HostEvent) -> Result<Cursor> {
        let payload = payload.bounded();
        let size = serde_json::to_vec(&payload)?.len();
        ensure!(size <= MAX_EVENT_BYTES, "share event too large");
        let sequence = self
            .latest
            .sequence
            .checked_add(1)
            .context("event counter exhausted")?;
        while self.entries.len() >= MAX_EVENTS || self.bytes + size > MAX_BUFFER_BYTES {
            self.bytes -= self
                .entries
                .pop_front()
                .context("missing buffered event")?
                .0;
        }
        self.latest.sequence = sequence;
        self.entries.push_back((
            size,
            Event {
                cursor: self.latest,
                payload: Arc::new(payload),
            },
        ));
        self.bytes += size;
        Ok(self.latest)
    }

    pub(super) fn page(&self, cursor: Cursor, access: Access) -> Events {
        let latest = self.latest;
        if cursor.generation != latest.generation
            || cursor.sequence > latest.sequence
            || self
                .entries
                .front()
                .is_some_and(|(_, first)| cursor.sequence < first.cursor.sequence - 1)
        {
            return Events::SnapshotRequired { latest };
        }
        let mut bytes = 0;
        let mut end = cursor;
        let mut events = Vec::new();
        for (size, event) in &self.entries {
            if event.cursor.sequence <= cursor.sequence {
                continue;
            }
            let Some(visible) = event.visible(access) else {
                // Skipped items must not cause another long poll at the same cursor.
                end = event.cursor;
                continue;
            };
            bytes += size + 160;
            if bytes > MAX_PAGE_BYTES {
                break;
            }
            end = event.cursor;
            events.push(visible);
        }
        Events::Page {
            events,
            cursor: end,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Cursor {
    pub generation: uuid::Uuid,
    pub sequence: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Event {
    pub cursor: Cursor,
    pub payload: Arc<HostEvent>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Events {
    Page { events: Vec<Event>, cursor: Cursor },
    SnapshotRequired { latest: Cursor },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share::Host;
    #[test]
    fn typed_events_round_trip_and_require_kind() {
        for event in [
            HostEvent::Question {
                question: Some(json!({"id":"q"})),
            },
            HostEvent::Question { question: None },
            HostEvent::Receipt {
                receipt: Receipt {
                    sequence: 1,
                    delivery: crate::share::Delivery::Interrupted,
                },
            },
            HostEvent::Started {
                start: 1,
                text: "中文".into(),
            },
            HostEvent::User {
                user: "steer".into(),
            },
            HostEvent::output(b"hi"),
            HostEvent::OutputEnd,
            HostEvent::Tool {
                tool: json!({"type":"tool"}),
            },
            HostEvent::Finished { finished: 0 },
            HostEvent::Notice {
                notice: "notice".into(),
            },
        ] {
            let bytes = serde_json::to_vec(&event).unwrap();
            assert_eq!(serde_json::from_slice::<HostEvent>(&bytes).unwrap(), event);
        }
        assert!(serde_json::from_value::<HostEvent>(json!({"finished":0})).is_err());
        assert_eq!(
            serde_json::to_value(HostEvent::output(b"hi")).unwrap(),
            json!({"kind":"output","stdout":"aGk="})
        );
    }

    #[test]
    fn authorized_pages_share_storage_and_unauthorized_pages_never_copy_secrets() {
        let mut log = EventLog::new();
        let start = log.cursor();
        log.push(HostEvent::Tool {
            tool: json!({"type":"tool","name":"read","args":"private"}),
        })
        .unwrap();
        let page = |access| {
            let Events::Page { mut events, .. } = log.page(start, access) else {
                panic!()
            };
            events.remove(0).payload
        };
        let owner = page(Access::Owner);
        assert!(Arc::ptr_eq(&owner, &page(Access::Control)));
        let reader = page(Access::View);
        assert!(!Arc::ptr_eq(&owner, &reader));
        assert_eq!(
            reader.as_ref(),
            &HostEvent::Tool {
                tool: json!({"type":"tool","name":"read"})
            }
        );
    }
    #[test]
    fn paged_output_advances_across_hidden_events_without_skipping_visible_bytes() -> Result<()> {
        let mut log = EventLog::new();
        let start = log.cursor();
        // Two fit on a page; the third stays queued even if we skipped a hidden event.
        let output = |c: char| HostEvent::Notice {
            notice: c.to_string().repeat(200 * 1024),
        };
        let a = log.push(output('a'))?;
        let b = log.push(output('b'))?;
        let hidden = log.push(HostEvent::ApprovalChanged)?;
        let c = log.push(output('c'))?;
        let end = log.push(HostEvent::Meter {
            meter: json!({"value":42}),
        })?;
        let page = |from, access| -> Result<_> {
            let Events::Page { events, cursor } = log.page(from, access) else {
                anyhow::bail!("unexpected snapshot");
            };
            Ok((
                events
                    .into_iter()
                    .map(|event| event.cursor)
                    .collect::<Vec<_>>(),
                cursor,
            ))
        };
        assert_eq!(page(start, Access::View)?, (vec![a, b], hidden));
        assert_eq!(page(hidden, Access::View)?, (vec![c], end));
        assert_eq!(page(c, Access::View)?, (vec![], end));
        assert_eq!(page(b, Access::Control)?, (vec![hidden, c, end], end));
        let future = Cursor {
            sequence: end.sequence + 1,
            ..end
        };
        assert_eq!(
            log.page(future, Access::View),
            Events::SnapshotRequired { latest: end }
        );
        assert!(
            log.push(HostEvent::Notice {
                notice: "x".repeat(MAX_EVENT_BYTES)
            })
            .is_err()
        );
        assert_eq!(log.cursor(), end);
        // Byte pressure evicts old pages well before the count limit.
        for _ in 0..10 {
            log.push(output('d'))?;
        }
        assert_eq!(
            log.page(start, Access::Control),
            Events::SnapshotRequired {
                latest: log.cursor()
            }
        );
        assert!(log.bytes <= MAX_BUFFER_BYTES);
        // The small trailing meter still fits alongside the ten new notices.
        assert_eq!(
            log.entries.front().map(|(_, event)| event.cursor),
            Some(end)
        );
        assert_eq!(log.entries.len(), 11);
        let Events::Page { events, .. } = log.page(c, Access::View) else {
            anyhow::bail!("cursor immediately before the oldest event is still valid");
        };
        assert_eq!(events[0].cursor.sequence, end.sequence + 1);
        Ok(())
    }

    #[test]
    fn sustained_stream_bounds_memory_and_hides_operator_only_status() {
        let mut log = EventLog::new();
        let start = log.cursor();
        for _ in 0..100_000 {
            log.push(HostEvent::OutputEnd).unwrap();
        }
        assert!(log.bytes <= MAX_BUFFER_BYTES && log.entries.len() <= MAX_EVENTS);
        assert!(matches!(
            log.page(start, Access::Control),
            Events::SnapshotRequired { .. }
        ));
        let cursor = log.cursor();
        log.push(HostEvent::Meter {
            meter: json!({"requests":1}),
        })
        .unwrap();
        log.push(HostEvent::ApprovalChanged).unwrap();
        for access in [Access::View, Access::Submit, Access::Control] {
            let Events::Page {
                events,
                cursor: end,
            } = log.page(cursor, access)
            else {
                panic!()
            };
            assert_eq!(end, log.cursor());
            assert_eq!(events.len(), if access == Access::Control { 2 } else { 0 });
        }
    }

    #[test]
    fn event_cursor_pages_and_signals_a_gap() {
        let directory = tempfile::tempdir().unwrap();
        let mut host = Host::open(directory.path().join("submissions.json")).unwrap();
        let start = host.cursor();
        for n in 0..MAX_EVENTS {
            host.emit(HostEvent::Finished { finished: n as i32 })
                .unwrap();
        }
        assert!(
            matches!(host.events.page(start,Access::Owner), Events::Page { events, .. } if events.len() == MAX_EVENTS)
        );
        host.emit(HostEvent::OutputEnd).unwrap();
        assert_eq!(
            host.events.page(start, Access::Owner),
            Events::SnapshotRequired {
                latest: host.cursor()
            }
        );
        assert!(
            matches!(host.events.page(host.cursor(),Access::Owner), Events::Page { events, .. } if events.is_empty())
        );
        assert!(
            host.emit(HostEvent::Notice {
                notice: "x".repeat(MAX_EVENT_BYTES)
            })
            .is_err()
        );
    }
}
