use super::*;

pub(super) fn entries(manifest: &Value) -> Result<Vec<Value>> {
    let entries = manifest.get("analyses").cloned().unwrap_or(json!([]));
    let entries = entries.as_array().context("invalid analyses")?;
    ensure!(entries.len() <= 32, "at most 32 analysis plugins");
    let mut names = Vec::new();
    for entry in entries {
        let name = field(entry, "name")?;
        ensure!(
            valid_name(name) && !names.contains(&name),
            "invalid/duplicate analysis name"
        );
        names.push(name);
        ensure!(
            entry
                .as_object()
                .is_some_and(|entry| entry.keys().all(|key| matches!(
                    key.as_str(),
                    "name" | "selection" | "exec" | "cwd" | "module"
                ))),
            "invalid analysis entry fields"
        );
        let selection: i::analysis::Selection = serde_json::from_value(entry["selection"].clone())?;
        selection.validate()?;
        let exec: Vec<String> = serde_json::from_value(entry["exec"].clone())?;
        ensure!(
            !exec.is_empty() && exec.iter().all(|part| !part.is_empty()),
            "invalid analysis worker"
        );
        ensure!(
            entry.get("cwd").is_none_or(Value::is_string),
            "invalid analysis cwd"
        );
    }
    Ok(entries.clone())
}
impl Api {
    pub(super) async fn improve_draft(&self, mode: &str) -> Result<()> {
        let instructions: Value =
            serde_json::from_str(include_str!("../../../clients/web/app/improve.json"))?;
        let mut draft = String::new();
        io::stdin().lock().take(65537).read_to_string(&mut draft)?;
        ensure!(
            !draft.trim().is_empty() && draft.len() <= 65536,
            "invalid draft size"
        );
        let messages = [
            json!({"role":"system","content":format!("{} {}",field(&instructions,"instruction")?,field(&instructions,mode)?)}),
            json!({"role":"user","content":draft}),
        ];
        let response = self.complete_analysis(&messages).await?;
        let choice = &response["choices"][0];
        ensure!(
            choice["finish_reason"] == "stop" && tool_calls(&choice["message"])?.is_empty(),
            "incomplete draft"
        );
        let text = field(&choice["message"], "content")?;
        ensure!(
            !text.trim().is_empty() && text.len() <= 65536,
            "invalid draft"
        );
        io::stdout().lock().write_all(text.as_bytes())?;
        Ok(())
    }

    pub(super) async fn analyze(
        &self,
        name: &str,
        history: &[Value],
        roles: &[String],
    ) -> Result<String> {
        let entry = self
            .plugins
            .analyses
            .iter()
            .find(|entry| entry["name"] == name)
            .context("analysis plugin is not installed")?;
        let mut selection: i::analysis::Selection =
            serde_json::from_value(entry["selection"].clone())?;
        if !roles.is_empty() {
            ensure!(
                roles.iter().all(|role| selection.roles.contains(role)),
                "analysis cannot widen declared conversation access"
            );
            selection.roles = roles.to_vec();
        }
        let mut transcript = i::analysis::project(history, &selection)?;
        i::analysis::redact(&mut transcript, &[&self.key]);
        let data = self.plugins.call(
            entry,
            "analysis_prepare",
            json!({"name":name,"transcript":transcript,"model":self.model}),
        )?;
        let summary = if let Some(summary) = data.get("summary") {
            summary
                .as_str()
                .context("invalid analysis summary")?
                .to_owned()
        } else {
            let input = i::analysis::request(field(&data, "prompt")?, &transcript, &json!([]))?;
            i::analysis::response_text(&self.complete_analysis(&input).await?)?
        };
        i::analysis::validate_summary(&summary)?;
        let result = self.plugins.call(
            entry,
            "analysis_result",
            json!({"summary":summary,"state":data["state"]}),
        )?;
        let mut summary = json!(field(&result, "summary")?);
        i::analysis::redact(&mut summary, &[&self.key]);
        let summary = summary.as_str().context("invalid analysis summary")?;
        i::analysis::validate_summary(summary)?;
        Ok(summary.to_owned())
    }

    async fn complete_analysis(&self, input: &[Value]) -> Result<Value> {
        ensure!(
            !self.config.provider_operations,
            "Analysis is not available with provider management enabled"
        );
        {
            let mut usage = self.turn.task_usage.lock().unwrap();
            usage.begin_request()?;
            console_frame(&usage.resource_frame());
        }
        if self.plugins.provider["completion"] == "plugin" {
            return self.complete_with_connection(input, true, false).await;
        }
        let mut plan = self.prepare(input, true, None, self.max_tokens).await?;
        ensure!(
            plan["method"].as_str().unwrap_or("POST") == "POST",
            "Analysis requires a POST completion"
        );
        i::analysis::disable_tools(&mut plan["body"])?;
        let ticket = self.turn.share_budget.reserve()?;
        let response = self
            .send(
                &plan,
                &serde_json::to_vec(&plan["body"])?,
                None,
                Duration::from_secs(180),
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!("Analysis completion failed; check the model connection")
            })?;
        self.observe_usage(&response["usage"], &Value::Null, ticket)?;
        Ok(self.provider("provider_parse", json!({"response":response}))?["response"].take())
    }
}
