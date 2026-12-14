use super::*;

impl Host {
    #[cfg(test)]
    pub(super) fn start_turn(&mut self) -> Result<u64> {
        self.begin_turn(None, false, "").map(|(turn, _)| turn)
    }

    pub(super) fn begin_turn(
        &mut self,
        submission: Option<uuid::Uuid>,
        private: bool,
        text: &str,
    ) -> Result<(u64, Option<uuid::Uuid>)> {
        ensure!(self.active_turn().is_none(), "a turn is already active");
        let key = (!private).then(uuid::Uuid::new_v4);
        // Advance the turn and attach its claimed input in the same journal record.
        let (turn, receipt) = self.commit(|journal| {
            journal.last_turn = journal
                .last_turn
                .checked_add(1)
                .context("turn counter exhausted")?;
            let turn = journal.last_turn;
            let receipt = submission
                .map(|id| journal.apply(id, turn, key))
                .transpose()?;
            Ok((turn, receipt))
        })?;
        self.goals.reset();
        self.active = Some(ActiveTurn { id: turn, key });
        if let Some(receipt) = receipt {
            self.emit(HostEvent::Receipt { receipt })?;
        }
        self.emit(HostEvent::Started {
            start: turn,
            text: text.into(),
        })?;
        Ok((turn, key))
    }

    #[cfg(test)]
    pub(super) fn end_turn(&mut self, turn: u64) -> Result<()> {
        self.finish_turn(turn, 0, &[])
    }

    pub(super) fn finish_turn(&mut self, turn: u64, status: i32, pending: &[Value]) -> Result<()> {
        ensure!(self.active_turn() == Some(turn), "stale turn");
        if self.journal.entries.iter().any(|entry| {
            entry.receipt.delivery == (Delivery::Applied { turn })
                || entry.input.intent == (Intent::Steer { turn })
                    && matches!(entry.receipt.delivery, Delivery::Queued | Delivery::Claimed)
        }) {
            let receipts = self.commit(|journal| {
                let mut receipts = Vec::new();
                for entry in &mut journal.entries {
                    if entry.receipt.delivery == (Delivery::Applied { turn }) {
                        let marker = steering_marker(entry.completion_key, entry.input.id)
                            .simple()
                            .to_string();
                        entry.receipt.delivery =
                            if matches!(entry.input.intent, Intent::Steer { .. })
                                && pending.iter().any(|item| item["id"] == marker)
                            {
                                Delivery::Interrupted
                            } else {
                                Delivery::Completed { turn, status }
                            };
                    } else if entry.input.intent == (Intent::Steer { turn })
                        && matches!(entry.receipt.delivery, Delivery::Queued | Delivery::Claimed)
                    {
                        entry.receipt.delivery = Delivery::Interrupted;
                    } else {
                        continue;
                    }
                    receipts.push(entry.receipt);
                }
                Ok(receipts)
            })?;
            for receipt in receipts {
                self.emit(HostEvent::Receipt { receipt })?;
            }
        }
        if self.question.take().is_some() {
            self.emit(HostEvent::Question { question: None })?;
        }
        self.reply = None;
        self.gate = None;
        self.goals.reset();
        self.interrupt = false;
        self.decision = None;
        if self.active.take().is_some_and(|turn| turn.key.is_some()) {
            if self.finished_turns.len() == MAX_SUBMISSIONS {
                self.finished_turns.pop_front();
            }
            self.finished_turns.push_back((turn, status));
            self.emit(HostEvent::Finished { finished: status })?;
            self.wake.notify_all();
        }
        Ok(())
    }
}
