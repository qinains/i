use super::*;

pub(super) async fn fetch_config(
    config: &BrowserConfig,
    body: &Value,
    controller: &JsValue,
    event: &Function,
    defer_answer: bool,
) -> Result<Value> {
    let options = to_js(
        &json!({"transport":config.transport,"relayToken":config.relay_token,"protocol":config.protocol,"customHeaders":config.custom_headers,"deferAnswer":defer_answer}),
    )?;
    let response = fetch(
        &config.endpoint()?,
        &body.to_string(),
        &config.api_key,
        controller,
        &options,
        event,
    )
    .await
    .map_err(|error| {
        let context_rejected = Reflect::get(&error, &"contextRejected".into())
            .is_ok_and(|value| value.as_bool() == Some(true));
        if context_rejected {
            js_error(error).context(blockers::Kind::ContextLimit)
        } else {
            js_error(error)
        }
    })?;
    Ok(serde_json::from_str(
        &response.as_string().context("expected model JSON")?,
    )?)
}
