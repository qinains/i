use super::*;

impl BrowserHost {
    pub(super) async fn archive_call(&self, request: &Value) -> Result<Value> {
        let archive = self
            .output_archive
            .as_ref()
            .context("session output archive unavailable")?;
        let result = archive
            .call1(&JsValue::NULL, &to_js(request)?)
            .map_err(js_error)?;
        let value = JsFuture::from(Promise::resolve(&result))
            .await
            .map_err(js_error)?;
        crate::platform::wasm::from_js(&value)
    }
    pub(super) async fn approve(&mut self, description: &str, mandatory: bool) -> Result<bool> {
        if self.input.borrow().interrupted() {
            return Ok(false);
        }
        self.emit(agent::lifecycle::Phase::ApprovalRequested.event())?;
        let result = self
            .terminal
            .approval
            .call2(
                &JsValue::NULL,
                &description.into(),
                &JsValue::from_bool(mandatory),
            )
            .map_err(js_error)?;
        Ok(await_with_controller(&result, &self.controller)
            .await
            .map_err(js_error)?
            .as_bool()
            .unwrap_or(false))
    }
    pub(super) async fn persist(
        &mut self,
        history: &[Value],
        journal: Option<&Value>,
    ) -> Result<()> {
        let append = self.delta_checkpoint.get() && history.starts_with(&self.saved);
        self.send_checkpoint(history, journal, append).await?;
        if append {
            self.saved.extend_from_slice(&history[self.saved.len()..]);
        } else {
            self.saved = history.to_vec();
        }
        Ok(())
    }

    async fn send_checkpoint(
        &self,
        history: &[Value],
        journal: Option<&Value>,
        append: bool,
    ) -> Result<()> {
        if let Some(checkpoint) = &self.checkpoint {
            // Only a successful, explicit acknowledgement opts in. Existing
            // embedders continue receiving complete histories on every call.
            self.delta_checkpoint.set(false);
            let mut snapshot = json!({"journal":journal,"context_folds":self.run.fold_snapshot()});
            if append {
                snapshot["history_offset"] = json!(self.saved.len());
                snapshot["history_append"] = json!(&history[self.saved.len()..]);
            } else {
                snapshot["history"] = json!(history);
            }
            let promise = checkpoint
                .call1(&JsValue::NULL, &to_js(&snapshot)?)
                .map_err(js_error)?;
            let ack = JsFuture::from(Promise::resolve(&promise))
                .await
                .map_err(js_error)?;
            self.delta_checkpoint
                .set(ack.as_string().as_deref() == Some("history-delta-v1"));
        }
        Ok(())
    }
    pub(super) async fn update_journal(
        &mut self,
        call: &Value,
        status: &str,
        result: Option<&Value>,
    ) -> Result<()> {
        let mut journal = self.journal.clone().context("missing tool journal")?;
        let item = journal["calls"]
            .as_array_mut()
            .context("invalid tool journal")?
            .iter_mut()
            .find(|item| item["id"] == call["id"])
            .context("unknown journal call")?;
        item["status"] = json!(status);
        if let Some(result) = result {
            item["result"] = result.clone();
        }
        self.send_checkpoint(&self.saved, Some(&journal), self.delta_checkpoint.get())
            .await?;
        self.journal = Some(journal);
        Ok(())
    }
    pub(super) fn recovered(&self) -> Result<Vec<Value>> {
        agent::recovery::recover(&self.saved, self.journal.as_ref())
    }
}
