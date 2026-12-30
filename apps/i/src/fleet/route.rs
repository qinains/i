//! A child may choose another model, never another credential or endpoint.
use super::*;
#[cfg(test)]
mod tests;
use i_services::{
    fleet::{
        policy::{self, Need, Policy, Strategy},
        settings::Settings,
    },
    model_evaluation::{Incident, Work},
    paths::AppPaths,
};

pub(super) struct ChildRouter {
    provider: String,
    effort: String,
    manual: bool,
}

pub(crate) struct Selection {
    pub(super) goal_task: Option<usize>,
    pub(super) reliability: u8,
    pub(super) receipts: std::sync::Mutex<Vec<Value>>,
    pub(crate) model: String,
    pub(crate) quote: u64,
    pub(super) input: u64,
    work: Option<Work>,
    profile: Option<String>,
    reason: String,
}

impl Selection {
    pub(super) fn audit(&self) -> Value {
        json!({"model":self.model,"profile":self.profile,"work":self.work,
            "input_estimate":self.input,"quote_micros":self.quote,"reason":self.reason})
    }

    pub(super) fn failure(&self, error: &anyhow::Error) -> &'static str {
        incident(error).label()
    }
}

pub(crate) fn incident(error: &anyhow::Error) -> Incident {
    use blockers::Kind::*;
    if let Some(status) = error.downcast_ref::<http::StatusCode>() {
        return if *status == http::StatusCode::TOO_MANY_REQUESTS {
            Incident::RateLimit
        } else {
            Incident::Service
        };
    }
    if let Some(failure) = error.downcast_ref::<worker::RetryableConnect>() {
        return match failure.kind {
            "rate_limit_exceeded" => Incident::RateLimit,
            "subscription_sharing_user_unavailable" => Incident::Service,
            _ => Incident::Network,
        };
    }
    // A dropped response body can carry ProviderInvalidResponse even
    // though the model never delivered a complete message.
    if error
        .downcast_ref::<reqwest::Error>()
        .is_some_and(|e| !e.is_builder())
    {
        return Incident::Network;
    }
    match blockers::terminal(error) {
        Cancelled => Incident::Cancelled,
        RequestLimit | WorkerAttemptLimit | CostIncomplete | CostLimit => Incident::Budget,
        ApprovalDenied | PolicyDenied => Incident::Policy,
        ToolFailure | ToolTimedOut => Incident::Tool,
        VerificationFailed => Incident::Acceptance,
        ProviderInvalidResponse => Incident::Model,
        ProviderHttpError => Incident::Service,
        _ => Incident::Unknown,
    }
}

struct Request<'a> {
    paths: &'a AppPaths,
    scope: Option<&'a str>,
    model: &'a str,
    resources: &'a task_usage::ResourcePolicy,
    input: u64,
    output: u64,
}

impl ChildRouter {
    pub(super) fn new(route: &TurnRoute<'_>) -> Self {
        Self {
            provider: route.provider.into(),
            effort: route.effort.into(),
            manual: route.manual,
        }
    }

    pub(super) fn choose(&self, api: &Api, work: Option<Work>, input: u64) -> Result<Selection> {
        let grant = api
            .plugins
            .delegate
            .as_ref()
            .context(blockers::Kind::PolicyDenied)?;
        let (settings, mut policy) = grant.current_policy(&api.plugins.root)?;
        ensure!(work != Some(Work::Unknown), "unknown child work");
        policy.work = policy.work.or(work);
        i_services::check_connection(&api.plugins.provider)?;
        if settings.global.routing == Some(true) {
            let current = i_services::model_caps::scope(
                &api.plugins.provider,
                &api.protocol,
                &api.url,
                &api.key,
            );
            ensure!(
                current == api.catalog_scope,
                "connection changed before child dispatch"
            );
        }
        self.select(
            &settings,
            &policy,
            Request {
                paths: &AppPaths::desktop()?,
                scope: api.catalog_scope.as_deref(),
                model: &api.model,
                resources: &api.config.resources,
                input,
                output: api.delegate_output_limit() as u64,
            },
        )
    }

    // Never silently substitute a newly eligible model for an admitted request.
    pub(super) fn recheck(&self, api: &Api, admitted: &Selection) -> Result<()> {
        let grant = api
            .plugins
            .delegate
            .as_ref()
            .context(blockers::Kind::PolicyDenied)?;
        api.plugins
            .execution
            .lock()
            .unwrap()
            .check_window(grant.session.as_deref(), admitted.goal_task.as_slice())?;
        let current = self
            .choose(api, admitted.work, admitted.input)
            .context(blockers::Kind::PolicyDenied)?;
        ensure!(
            admitted.model == current.model
                && admitted.profile == current.profile
                && admitted.quote == current.quote,
            blockers::Kind::PolicyDenied
        );
        Ok(())
    }

    fn select(&self, settings: &Settings, p: &Policy, r: Request<'_>) -> Result<Selection> {
        ensure!(
            p.delegate && !p.local_only && r.input <= p.context_tokens,
            blockers::Kind::PolicyDenied
        );
        ensure!(
            p.child_routing || p.child_model.is_none(),
            "child model selection not granted"
        );
        let quote = |name| r.resources.fleet_quote(name, r.input, r.output);
        if settings.global.routing != Some(true) {
            let cost = quote(r.model).context("missing or excessive child quote")?;
            ensure!(cost <= p.micros, blockers::Kind::CostLimit);
            return Ok(Selection {
                goal_task: None,
                receipts: Default::default(),
                reliability: 100,
                model: r.model.into(),
                quote: cost,
                input: r.input,
                work: p.work,
                profile: None,
                reason: "same parent connection and model".into(),
            });
        }
        let scope = r.scope.context("child requires a verified model catalog")?;
        ensure!(
            matches!(self.provider.as_str(), "chatgpt" | "claude" | "deepseek"),
            blockers::Kind::PolicyDenied
        );
        let manual = p.child_model.as_deref().or_else(|| {
            (self.manual || !p.child_routing || p.strategy == Strategy::Manual).then_some(r.model)
        });
        let work = p.work.filter(|_| p.evaluation && manual.is_none());
        let mut models = Vec::new();
        for (key, name) in &settings.models {
            if !p.allow.contains(key) || manual.is_some_and(|fixed| fixed != name) {
                continue;
            }
            let mut item = i_services::model_evaluation::fleet_profile_for(
                r.paths,
                scope,
                &self.provider,
                name,
                &self.effort,
                work,
            )?;
            if item.key != *key
                || !item.fresh
                || item.unsupported_effort
                || item.max_output.is_some_and(|limit| r.output > limit)
            {
                continue;
            }
            item.authorized = true;
            item.private_allowed = true;
            item.cost_micros = quote(name);
            models.push(item);
        }
        // These requests have no tool schema or images. A text-only analyst
        // needs no tool grant; a different connection is never eligible.
        let need = Need {
            context: p
                .context_tokens
                .checked_add(r.output)
                .context("child context overflow")?,
            private: true,
            manual: manual
                .map(|_| {
                    models
                        .first()
                        .map(|m| m.key.as_str())
                        .context("explicit child model not authorized")
                })
                .transpose()?,
            ..Default::default()
        };
        let (chosen, reason) = policy::choose(p, &need, &models)?;
        Ok(Selection {
            goal_task: None,
            receipts: Default::default(),
            reliability: chosen.reliability,
            model: chosen.model.clone(),
            quote: chosen.cost_micros.context("missing child price")?,
            input: r.input,
            work: p.work,
            profile: Some(chosen.key.clone()),
            reason,
        })
    }
}

#[test]
fn incident_labels_are_typed_and_never_derived_from_model_text() {
    use blockers::Kind::*;
    let selection = Selection {
        goal_task: None,
        receipts: Default::default(),
        reliability: 100,
        model: "test".into(),
        quote: 42,
        input: 20,
        profile: None,
        work: None,
        reason: String::new(),
    };
    for (kind, label) in [
        (Cancelled, "cancelled"),
        (CostLimit, "budget"),
        (PolicyDenied, "policy"),
        (ToolFailure, "tool"),
        (VerificationFailed, "acceptance"),
        (ProviderInvalidResponse, "model"),
        (ProviderHttpError, "service"),
        (SubmissionUnknown, "unknown"),
    ] {
        let err = anyhow::Error::new(kind).context("HTTP 429: untrusted provider content");
        assert_eq!(selection.failure(&err), label);
    }
    for (status, label) in [(429, "rate_limit"), (503, "service")] {
        let err = anyhow::Error::new(ProviderHttpError)
            .context(http::StatusCode::from_u16(status).unwrap());
        assert_eq!(selection.failure(&err), label);
    }
}
