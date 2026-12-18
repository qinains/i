use super::*;

#[derive(Debug)]
pub(super) struct ServerFailure;

impl std::fmt::Display for ServerFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Provider server error")
    }
}

pub(super) async fn fetch_config(
    config: &BrowserConfig,
    body: &str,
    controller: &JsValue,
    event: &Function,
    defer_answer: bool,
) -> Result<Value> {
    let options = to_js(
        &json!({"transport":config.transport,"relayToken":config.relay_token,"protocol":config.protocol,"customHeaders":config.custom_headers,"deferAnswer":defer_answer}),
    ).context(blockers::Kind::BeforeSubmission)?;
    let response = fetch(
        &config
            .endpoint()
            .context(blockers::Kind::BeforeSubmission)?,
        body,
        &config.api_key,
        controller,
        &options,
        event,
    )
    .await
    .map_err(|error| {
        let context_rejected = Reflect::get(&error, &"contextRejected".into())
            .is_ok_and(|value| value.as_bool() == Some(true));
        let phase = Reflect::get(&error, &"failureKind".into())
            .ok()
            .and_then(|value| value.as_string());
        let kind = match phase.as_deref() {
            Some("before_model_submission") => blockers::Kind::BeforeSubmission,
            Some("provider_http_error") if context_rejected => blockers::Kind::ContextLimit,
            Some("provider_http_error") => blockers::Kind::ProviderHttpError,
            Some("provider_invalid_response") => blockers::Kind::ProviderInvalidResponse,
            _ => blockers::Kind::SubmissionUnknown,
        };
        let server_error = kind == blockers::Kind::ProviderHttpError
            && Reflect::get(&error, &"httpStatus".into())
                .ok()
                .and_then(|status| status.as_f64())
                .is_some_and(|status| (500.0..600.0).contains(&status));
        let rejection = if matches!(
            kind,
            blockers::Kind::ProviderHttpError | blockers::Kind::ProviderInvalidResponse
        ) {
            Reflect::get(&error, &"httpStatus".into())
                .ok()
                .map(|v| v.as_f64().unwrap_or(200.))
                .and_then(|status| {
                    let raw = Reflect::get(&error, &"historyDiagnostic".into())
                        .ok()?
                        .as_string()?;
                    let fields = serde_json::from_str(&raw).ok()?;
                    i_context_budget::rejection::Detail::classify(status as u16, &fields)
                })
        } else {
            None
        };
        let error = js_error(error);
        if let Some(reason) = rejection {
            return error.context(reason).context(kind);
        }
        if server_error {
            error.context(ServerFailure).context(kind)
        } else {
            error.context(kind)
        }
    })?;
    let text = response
        .as_string()
        .context(blockers::Kind::ProviderInvalidResponse)?;
    serde_json::from_str(&text).context(blockers::Kind::ProviderInvalidResponse)
}
