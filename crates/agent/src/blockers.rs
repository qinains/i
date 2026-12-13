use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const TOOL: &str = "report_blocker";
const MODEL_KINDS: [&str; 5] = [
    "missing_input",
    "permission",
    "tool_failure",
    "verification",
    "other",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Cancelled,
    StepLimit,
    RequestLimit,
    WorkerAttemptLimit,
    ContextLimit,
    CostLimit,
    CostIncomplete,
    VerificationFailed,
    ApprovalDenied,
    PolicyDenied,
    MissingInput,
    ToolFailure,
    ToolTimedOut,
    BeforeSubmission,
    SubmissionUnknown,
    ProviderHttpError,
    ProviderInvalidResponse,
    ShutdownIncomplete,
    Other,
}

impl Kind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::StepLimit => "step_limit",
            Self::RequestLimit => "request_limit",
            Self::WorkerAttemptLimit => "worker_attempt_limit",
            Self::ContextLimit => "context_limit",
            Self::CostLimit => "cost_limit",
            Self::CostIncomplete => "cost_incomplete",
            Self::VerificationFailed => "verification_failed",
            Self::ApprovalDenied => "approval_denied",
            Self::PolicyDenied => "policy_denied",
            Self::MissingInput => "missing_input",
            Self::ToolFailure => "tool_failure",
            Self::ToolTimedOut => "tool_timed_out",
            Self::BeforeSubmission => "before_model_submission",
            Self::SubmissionUnknown => "model_submission_unknown",
            Self::ProviderHttpError => "provider_http_error",
            Self::ProviderInvalidResponse => "provider_invalid_response",
            Self::ShutdownIncomplete => "shutdown_incomplete",
            Self::Other => "other",
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "cancelled",
            Self::StepLimit => "step limit exceeded",
            Self::RequestLimit => "task request budget exhausted; no new model request sent",
            Self::WorkerAttemptLimit => {
                "managed worker attempt limit reached; no new attempt started"
            }
            Self::ContextLimit => "context budget exhausted; no new model request sent",
            Self::CostLimit => "reference cost soft limit reached; no new model request sent",
            Self::CostIncomplete => "reference cost is incomplete; no new model request sent",
            Self::VerificationFailed => "completion checks failed; task not verified",
            Self::ApprovalDenied => "user denied action",
            Self::PolicyDenied => "tool denied by host policy",
            _ => self.code(),
        })
    }
}

impl std::error::Error for Kind {}

#[derive(Default)]
pub struct Ledger {
    host: BTreeMap<&'static str, u64>,
    model: BTreeMap<&'static str, u64>,
    model_reports: u8,
}

impl Ledger {
    pub fn host(&mut self, kind: Kind) {
        let count = self.host.entry(kind.code()).or_default();
        *count = count.saturating_add(1);
    }

    pub fn tool_error(&mut self, error: &anyhow::Error) {
        let kind = error.downcast_ref::<Kind>().copied().unwrap_or_else(|| {
            match error
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind)
            {
                Some(std::io::ErrorKind::NotFound) => Kind::MissingInput,
                _ => Kind::ToolFailure,
            }
        });
        self.host(kind);
    }

    pub fn model_report(&mut self, args: &Value) -> Result<Value> {
        let kind = args["kind"]
            .as_str()
            .and_then(|kind| MODEL_KINDS.iter().copied().find(|value| *value == kind));
        ensure!(
            args.as_object().is_some_and(|args| args.len() == 1) && kind.is_some(),
            "report_blocker accepts one known kind and no details"
        );
        ensure!(
            self.model_reports < 16,
            "model blocker report limit reached"
        );
        let kind = kind.expect("valid kind");
        self.model_reports += 1;
        *self.model.entry(kind).or_default() += 1;
        Ok(json!({"recorded":true,"source":"model","kind":kind}))
    }

    pub fn snapshot(&self, terminal: Option<Kind>) -> Value {
        json!({"host":self.host,"model":self.model,"terminal":terminal.map(Kind::code)})
    }
}

pub fn schema() -> Value {
    json!({"type":"function","function":{"name":TOOL,
        "description":"Record a local, model-reported blocker category. No free text, permission change, retry or task stop.",
        "parameters":{"type":"object","properties":{"kind":{"type":"string","enum":MODEL_KINDS}},
        "required":["kind"],"additionalProperties":false}}})
}

pub fn terminal(error: &anyhow::Error) -> Kind {
    error.downcast_ref::<Kind>().copied().unwrap_or(Kind::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_cannot_add_text_or_impersonate_the_host() {
        let mut ledger = Ledger::default();
        assert!(
            ledger
                .model_report(&json!({"kind":"permission","detail":"SECRET"}))
                .is_err()
        );
        assert!(
            ledger
                .model_report(&json!({"kind":"before_model_submission"}))
                .is_err()
        );
        ledger.host(Kind::ApprovalDenied);
        for _ in 0..16 {
            ledger.model_report(&json!({"kind":"permission"})).unwrap();
        }
        assert!(ledger.model_report(&json!({"kind":"other"})).is_err());
        assert_eq!(
            ledger.snapshot(Some(Kind::StepLimit)),
            json!({
                "host":{"approval_denied":1},"model":{"permission":16},"terminal":"step_limit"
            })
        );
    }
}
