use crate::{agent::history::tool_calls, platform::Capabilities, workspace::tool_schemas};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextBudget {
    context_window: Option<u64>,
    connections:
        Option<std::collections::BTreeMap<String, std::collections::BTreeMap<String, u64>>>,
    pub image_tokens: Option<u64>,
    pub fold_old_outputs: Option<bool>,
    pub fold_old_replies: Option<bool>,
    pub auto_summary: Option<bool>,
    #[serde(default)]
    pub compaction: i_context_budget::compaction::Policy,
    pub compact_ratio: Option<f64>,
    #[serde(default)]
    pub pressure_percent: i_context_budget::PressureThresholds,
    pub safety_ratio: Option<f64>,
    pub tool_output_ratio: Option<f64>,
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserConfig {
    pub read_hints: bool,
    pub report_blockers: bool,
    pub resources: crate::agent::usage::ResourcePolicy,
    pub tool_policy: crate::agent::policy::ToolPolicy,
    pub context_budget: Option<ContextBudget>,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub protocol: String,
    pub max_tokens: usize,
    pub max_steps: Option<usize>,
    pub use_max_tokens: bool,
    pub transport: String,
    pub stream: bool,
    pub relay_token: String,
    pub reasoning_effort: String,
    pub custom_headers: String,
    pub language: String,
}
impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            read_hints: true,
            report_blockers: false,
            resources: crate::agent::usage::ResourcePolicy::default(),
            tool_policy: crate::agent::policy::ToolPolicy::default(),
            context_budget: None,
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            protocol: "openai".into(),
            max_tokens: 8192,
            max_steps: None,
            use_max_tokens: true,
            transport: "direct".into(),
            stream: true,
            relay_token: String::new(),
            reasoning_effort: "default".into(),
            custom_headers: String::new(),
            language: "en".into(),
        }
    }
}
impl BrowserConfig {
    pub fn budget_identity(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        // The local/relay endpoint cannot prove which upstream account will handle the next request.
        if self.transport != "direct" || (!self.api_key.is_empty() && self.api_key.len() < 32) {
            return None;
        }
        let scope = json!([
            env!("CARGO_PKG_VERSION"),
            "browser-direct-prefix-v1",
            self.base_url,
            self.protocol,
            self.model,
            self.max_tokens,
            self.use_max_tokens,
            self.reasoning_effort,
            self.stream,
            self.custom_headers,
            self.language,
            self.context_budget
                .as_ref()
                .and_then(|budget| budget.image_tokens),
            self.api_key
        ]);
        Some(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&scope).ok()?)
        ))
    }

    pub fn context_limits(&self) -> Option<i_context_budget::Limits> {
        let budget = self.context_budget.as_ref()?;
        i_context_budget::Limits::new(
            self.context_window()?,
            self.max_tokens as u64,
            budget.compact_ratio,
            budget
                .safety_ratio
                .unwrap_or(i_context_budget::SAFETY_RATIO),
            budget.pressure_percent,
        )
    }
    pub fn context_window(&self) -> Option<u64> {
        let budget = self.context_budget.as_ref()?;
        if let Some(connections) = &budget.connections {
            let scope = format!(
                "{}:{}:{}",
                self.transport,
                self.protocol,
                self.base_url.trim_end_matches('/')
            );
            return connections.get(&scope)?.get(&self.model).copied();
        }
        budget.context_window
    }
    pub fn validate(&self) -> Result<()> {
        self.tool_policy.validate()?;
        if let Some(budget) = &self.context_budget {
            ensure!(
                (budget.context_window.is_some() ^ budget.connections.is_some())
                    && budget
                        .image_tokens
                        .is_none_or(|value| (1..=1_000_000).contains(&value))
                    && budget.compact_ratio.is_none_or(|v| v > 0.0 && v < 1.0)
                    && budget.pressure_percent.valid()
                    && budget.compaction.valid()
                    && budget.safety_ratio.is_none_or(|v| (0.0..1.0).contains(&v))
                    && budget.tool_output_ratio.is_none_or(|v| v > 0.0 && v < 1.0)
                    && self
                        .context_window()
                        .is_none_or(|window| (1024..=1_000_000_000).contains(&window)
                            && self.context_limits().is_some()),
                "invalid browser context budget or output reservation"
            );
        }
        ensure!(
            matches!(self.protocol.as_str(), "openai" | "anthropic" | "responses"),
            "unsupported browser protocol"
        );
        ensure!(
            match self.protocol.as_str() {
                "responses" => matches!(
                    self.reasoning_effort.as_str(),
                    "default" | "none" | "low" | "medium" | "high" | "xhigh"
                ),
                _ => matches!(
                    self.reasoning_effort.as_str(),
                    "default" | "none" | "low" | "high" | "max"
                ),
            },
            "invalid reasoning_effort"
        );
        ensure!(
            matches!(self.transport.as_str(), "direct" | "relay" | "plugin"),
            "invalid transport"
        );
        if self.transport == "plugin" {
            self.validate_connection_plugin()?;
        }
        ensure!(
            matches!(
                self.language.as_str(),
                "en" | "zh-CN"
                    | "zh-TW"
                    | "ja"
                    | "ko"
                    | "fr"
                    | "de"
                    | "es"
                    | "pt"
                    | "ru"
                    | "ar"
                    | "it"
                    | "nl"
                    | "pl"
                    | "tr"
                    | "vi"
                    | "th"
            ),
            "invalid language"
        );
        ensure!(
            self.transport != "relay" || !self.relay_token.is_empty(),
            "relay token is required"
        );
        ensure!(!self.model.trim().is_empty(), "model is required");
        ensure!(
            self.max_tokens > 0 && self.max_steps.is_none_or(|steps| (1..=32).contains(&steps)),
            "invalid max_tokens or max_steps (1..32)"
        );
        ensure!(
            self.max_tokens as u128 <= 9_007_199_254_740_991,
            "max_tokens must be a safe integer"
        );
        ensure!(
            !self.is_deepseek()
                || !matches!(self.model.as_str(), "deepseek-flash" | "deepseek-v4-pro")
                || self.max_tokens <= 393216,
            "DeepSeek max_tokens exceeds model maximum"
        );
        self.validate_custom_headers()?;
        self.endpoint()?;
        Ok(())
    }
    fn validate_connection_plugin(&self) -> Result<()> {
        let url = url::Url::parse(&self.base_url).context("invalid local helper URL")?;
        let port = url
            .port()
            .filter(|port| *port > 0)
            .context("local helper requires an explicit port")?;
        let path = match self.protocol.as_str() {
            "responses" => "/v1/responses",
            "anthropic" => "/v1/messages",
            _ => anyhow::bail!("unsupported local helper protocol"),
        };
        ensure!(
            self.base_url == format!("http://127.0.0.1:{port}{path}")
                && self.stream
                && self.custom_headers.trim().is_empty()
                && self.relay_token.is_empty()
                && (32..=256).contains(&self.api_key.len())
                && self
                    .api_key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "invalid local connection plugin"
        );
        Ok(())
    }
    pub fn endpoint(&self) -> Result<String> {
        ensure!(
            matches!(self.protocol.as_str(), "openai" | "anthropic" | "responses"),
            "unsupported browser protocol"
        );
        let mut url = url::Url::parse(&self.base_url)?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "base_url must be an HTTP(S) URL without credentials, query or fragment"
        );
        let path = url.path().trim_end_matches('/').to_owned();
        ensure!(
            url.scheme() == "https"
                || matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
            "HTTPS is required except on loopback"
        );
        if self.protocol == "anthropic" && !path.ends_with("/v1/messages") {
            url.set_path(&format!(
                "{path}{}",
                if path.ends_with("/v1") {
                    "/messages"
                } else {
                    "/v1/messages"
                }
            ));
        } else if self.protocol == "responses" && !path.ends_with("/responses") {
            url.set_path(&format!(
                "{path}{}",
                if path.is_empty() {
                    "/v1/responses"
                } else {
                    "/responses"
                }
            ));
        } else if self.protocol == "openai" && !path.ends_with("/chat/completions") {
            url.set_path(&format!("{path}/chat/completions"));
        } else {
            url.set_path(&path);
        }
        Ok(url.into())
    }
    pub fn body(&self, history: &[Value]) -> Result<Value> {
        self.body_with_tools(history, &[])
    }

    pub fn analysis_body(&self, history: &[Value]) -> Result<Value> {
        let mut body = self.body(history)?;
        crate::analysis::disable_tools(&mut body)?;
        Ok(body)
    }

    pub fn analysis_response_text(&self, response: Value) -> Result<String> {
        crate::analysis::response_text(&self.normalize_response(response)?)
    }

    pub fn body_with_tools(&self, history: &[Value], extra: &[Value]) -> Result<Value> {
        self.body_with_profile(history, extra, true)
    }

    pub(crate) fn body_with_profile(
        &self,
        history: &[Value],
        extra: &[Value],
        files_loaded: bool,
    ) -> Result<Value> {
        self.validate()?;
        let mut view = std::borrow::Cow::Borrowed(history);
        i_protocol::working::Format::from_protocol(&self.protocol).project(&mut view);
        let history = view.as_ref();
        let Value::Array(schemas) = tool_schemas(Capabilities::BROWSER) else {
            anyhow::bail!("invalid browser tool schemas");
        };
        // Discovery may only append schemas. Do not shift the existing
        // harness/plugin prefix or change the discovery schema itself.
        let (mut definitions, deferred): (Vec<_>, Vec<_>) = schemas
            .into_iter()
            .partition(|d| matches!(d["function"]["name"].as_str(), Some("read" | "write")));
        definitions.extend_from_slice(extra);
        if files_loaded {
            definitions.extend(deferred);
        }
        if self.protocol == "anthropic" {
            return super::anthropic::body(self, history, &definitions);
        }
        if self.protocol == "responses" {
            return super::responses::body(self, history, &definitions);
        }
        let history: Vec<_> = history
            .iter()
            .cloned()
            .map(strip_private_metadata)
            .collect();
        let mut body =
            json!({"model":self.model,"messages":history,"tools":definitions,"stream":self.stream});
        body[if self.use_max_tokens || self.is_deepseek() {
            "max_tokens"
        } else {
            "max_completion_tokens"
        }] = json!(self.max_tokens);
        if self.is_deepseek() && self.reasoning_effort != "default" {
            body["reasoning_effort"] = json!(self.reasoning_effort);
            body["thinking"] = json!({"type":if self.reasoning_effort == "none" { "disabled" } else { "enabled" }});
        }
        Ok(body)
    }

    pub fn normalize_response(&self, response: Value) -> Result<Value> {
        self.normalize_response_with_tools(response, &[])
    }

    pub fn normalize_response_with_tools(
        &self,
        mut response: Value,
        extra: &[Value],
    ) -> Result<Value> {
        if self.protocol == "anthropic" {
            return super::anthropic::normalize_response(response, extra);
        }
        if self.protocol == "responses" {
            return super::responses::normalize_response(response, extra);
        }
        ensure!(self.protocol == "openai", "unsupported browser protocol");
        let choice = response["choices"]
            .as_array_mut()
            .and_then(|choices| choices.first_mut())
            .context("missing completion choice")?;
        let reason = choice["finish_reason"]
            .as_str()
            .context("missing finish_reason")?;
        ensure!(
            matches!(reason, "stop" | "tool_calls"),
            "incomplete OpenAI response: unsupported finish_reason"
        );
        let message = &choice["message"];
        ensure!(message["role"] == "assistant", "invalid assistant response");
        let calls = tool_calls(message)?;
        ensure!(
            (reason == "tool_calls") != calls.is_empty(),
            "incomplete OpenAI tool batch"
        );
        let definitions = tool_schemas(Capabilities::BROWSER);
        let definitions = definitions
            .as_array()
            .context("invalid browser tool schemas")?;
        for call in &calls {
            let name = call["function"]["name"]
                .as_str()
                .context("missing tool name")?;
            ensure!(
                definitions
                    .iter()
                    .chain(extra)
                    .any(|tool| tool["function"]["name"] == name),
                "unsupported tool in browser: {name}"
            );
        }
        choice["message"] = strip_private_metadata(message.clone());
        Ok(response)
    }

    fn is_deepseek(&self) -> bool {
        self.protocol == "openai"
            && url::Url::parse(&self.base_url).is_ok_and(|url| {
                url.scheme() == "https" && url.host_str() == Some("api.deepseek.com")
            })
    }

    fn validate_custom_headers(&self) -> Result<()> {
        let raw = self.custom_headers.trim();
        if raw.is_empty() {
            return Ok(());
        }
        let value: Value = serde_json::from_str(raw).context("invalid custom headers JSON")?;
        for (name, value) in value
            .as_object()
            .context("custom headers must be a JSON object")?
        {
            let key = name.to_ascii_lowercase();
            let text = value
                .as_str()
                .context("custom header values must be strings")?;
            ensure!(
                !key.is_empty()
                    && key
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                    && !text.contains(['\r', '\n']),
                "invalid custom header"
            );
            ensure!(
                !matches!(
                    key.as_str(),
                    "authorization"
                        | "proxy-authorization"
                        | "host"
                        | "cookie"
                        | "origin"
                        | "content-type"
                        | "accept"
                        | "content-length"
                        | "connection"
                        | "x-api-key"
                        | "x-i-local-token"
                        | "anthropic-version"
                        | "anthropic-dangerous-direct-browser-access"
                ) && !["x-harness-", "sec-", "proxy-"]
                    .iter()
                    .any(|prefix| key.starts_with(prefix)),
                "reserved custom header"
            );
        }
        Ok(())
    }
}

fn strip_private_metadata(mut message: Value) -> Value {
    if let Some(fields) = message.as_object_mut() {
        fields.retain(|key, _| !key.starts_with('_'));
    }
    message
}

#[test]
fn browser_pressure_uses_scoped_capacity_and_does_not_change_provider_identity() {
    let mut config: BrowserConfig = serde_json::from_value(json!({
        "base_url":"https://example.com/v1","model":"test","max_tokens":36000,
        "context_budget":{"connections":{"direct:openai:https://example.com/v1":{"test":200000}},
            "pressure_percent":{"fold":80}}
    }))
    .unwrap();
    config.validate().unwrap();
    let identity = config.budget_identity().unwrap();
    assert_eq!(config.context_limits().unwrap().trigger, 128000);
    config.context_budget.as_mut().unwrap().compact_ratio = Some(0.8);
    assert_eq!(config.context_limits().unwrap().trigger, 160000);
    assert_eq!(config.budget_identity().unwrap(), identity);
    config.model = "unconfigured".into();
    assert!(config.context_limits().is_none());
    config
        .context_budget
        .as_mut()
        .unwrap()
        .pressure_percent
        .fold = 75;
    assert!(config.validate().is_err());
}
