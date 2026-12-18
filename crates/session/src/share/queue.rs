use super::*;

impl Host {
    pub fn submit(&mut self, input: Input) -> Result<Receipt> {
        self.submit_from(input, false)
    }

    pub(super) fn submit_from(&mut self, input: Input, control: bool) -> Result<Receipt> {
        ensure!(
            !input.id.is_nil()
                && !input.text.trim().is_empty()
                && input.text.len() <= MAX_INPUT_BYTES,
            "invalid submission"
        );
        ensure!(
            input.png.as_ref().is_none_or(|data| data.len() <= 360000),
            "invalid attachment"
        );
        ensure!(
            !input.text.trim_start().starts_with('/')
                && !input
                    .text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\t')),
            "only plain text is accepted"
        );
        // An exact retry only reads a receipt. After a rebind the available
        // models and attachment permissions may differ from the original host.
        if let Some((_, digest, receipt)) = self.journal.recent.iter().find(|row| row.0 == input.id)
        {
            ensure!(
                *digest == input_digest(&input)?,
                "submission ID already used for different input"
            );
            return Ok(*receipt);
        }
        if let Some(entry) = self
            .journal
            .entries
            .iter()
            .find(|entry| entry.input.id == input.id)
        {
            ensure!(
                *entry.input == input,
                "submission ID already used for different input"
            );
            return Ok(entry.receipt);
        }
        if let Some(id) = &input.model {
            ensure!(
                self.shared_input() && input.intent == Intent::FollowUp && self.models.contains(id),
                "unavailable model"
            );
        }
        if let Some(data) = &input.png {
            use base64::Engine;
            ensure!(
                self.shared_input() && input.intent == Intent::FollowUp,
                "invalid attachment"
            );
            let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
            ensure!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "expected PNG");
        }
        if let Intent::Steer { turn } = input.intent {
            ensure!(self.active_turn() == Some(turn), "stale turn");
        }
        let background = self.shared_input();
        self.commit(|journal| {
            if journal.entries.len() >= MAX_SUBMISSIONS
                || journal.entries.iter().any(|e| e.input.png.is_some())
            {
                let mut active = Vec::new();
                for entry in journal.entries.drain(..) {
                    if matches!(
                        entry.receipt.delivery,
                        Delivery::Completed { .. } | Delivery::Interrupted
                    ) {
                        journal.recent.push_back((
                            entry.input.id,
                            input_digest(&entry.input)?,
                            entry.receipt,
                        ));
                        if journal.recent.len() > 1024 {
                            journal.recent.pop_front();
                        }
                    } else {
                        active.push(entry);
                    }
                }
                journal.entries = active;
            }
            ensure!(
                journal.entries.len() < MAX_SUBMISSIONS,
                "share submission journal full"
            );
            journal.last_sequence = journal
                .last_sequence
                .checked_add(1)
                .context("submission counter exhausted")?;
            let receipt = Receipt {
                sequence: journal.last_sequence,
                delivery: Delivery::Queued,
            };
            journal.entries.push(Entry {
                input: input.into(),
                receipt,
                completion_key: None,
                control,
                background,
            });
            Ok(receipt)
        })
    }

    pub fn has_queued(&self, intent: Intent) -> bool {
        self.journal
            .entries
            .iter()
            .any(|entry| entry.input.intent == intent && entry.receipt.delivery == Delivery::Queued)
    }

    pub fn claim(&mut self, intent: Intent, limit: usize) -> Result<Vec<Input>> {
        match intent {
            Intent::Steer { turn } => ensure!(self.active_turn() == Some(turn), "stale turn"),
            Intent::FollowUp => ensure!(self.active_turn().is_none(), "a turn is already active"),
        }
        if limit == 0 || !self.has_queued(intent) {
            return Ok(Vec::new());
        }
        let key = self.active_key();
        self.commit(|journal| {
            Ok(journal
                .entries
                .iter_mut()
                .filter(|entry| {
                    entry.input.intent == intent && entry.receipt.delivery == Delivery::Queued
                })
                .take(limit)
                .map(|entry| {
                    entry.receipt.delivery = Delivery::Claimed;
                    entry.completion_key = key;
                    (*entry.input).clone()
                })
                .collect())
        })
    }
}
