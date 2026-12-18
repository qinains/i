//! Wire policies for the built-in adapters. Unknown gateways keep their own options.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Wire {
    Chat,
    Responses,
    Messages,
}
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Effort {
    Native,
    Omit,
    Toggle,
    Qwen,
    Router,
    Ladder,
    Required,
    DefaultOrNone,
    Extended,
}
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Replay {
    Native,
    All,
    Calls,
    Strict,
    ShortIds,
}
pub(crate) struct Policy {
    pub wire: Wire,
    pub effort: Effort,
    pub replay: Replay,
    pub text_only: bool,
}
pub(crate) fn policy(protocol: &str, model: &str) -> Option<Policy> {
    use Effort::*;
    use Wire::*;
    let kind = super::canonical(protocol);
    let name = model.rsplit('/').next()?.to_ascii_lowercase();
    let m = name.as_str();
    let wire = match kind {
        "responses" | "xai" => Responses,
        "anthropic" | "bailian-plan" | "ark-plan" => Messages,
        "openai" | "deepseek" => Chat,
        _ if super::find(kind).is_some() => Chat,
        _ => return None,
    };
    let replay = match kind {
        "mimo" | "deepseek" => Replay::All,
        "kimi" | "kimi-global" => Replay::Calls,
        "groq" => Replay::Strict,
        "mistral" => Replay::ShortIds,
        _ => Replay::Native,
    };
    let effort = match kind {
        "qwen"
            if m.starts_with("qwen3-") && (m.contains("-thinking") || m.contains("-instruct")) =>
        {
            Omit
        }
        "qwen" if m == "qwen-max" || m.starts_with("qwen2") => Omit,
        "qwen" => Qwen,
        "kimi" | "kimi-global"
            if m.starts_with("moonshot-v1") || m.starts_with("kimi-k2-thinking") =>
        {
            Omit
        }
        "kimi" | "kimi-global" | "glm" | "zai" | "mimo" => Toggle,
        "openrouter" => Router,
        "groq" if m == "qwen3.6-27b" => DefaultOrNone,
        "groq" if m.starts_with("qwen") => Ladder,
        "groq" if m.starts_with("llama-") => Omit,
        "groq" | "openai" if m.starts_with("gpt-oss-") => Required,
        "openai" | "responses"
            if m == "gpt-4o" || m.starts_with("gpt-4o-") || m.starts_with("gpt-4.1") =>
        {
            Omit
        }
        "gemini" if m.starts_with("gemini-1.") || m.starts_with("gemini-2.0-") => Omit,
        "xai" => grok(m),
        _ => Native,
    };
    let text_only = matches!(kind, "qwen" | "bailian-plan")
        && (m == "qwen-max" || m.starts_with("qwen3-coder-"))
        || matches!(kind, "groq" | "openai") && m.starts_with("gpt-oss-");
    Some(Policy {
        wire,
        effort,
        replay,
        text_only,
    })
}

fn grok(model: &str) -> Effort {
    let m = model.replace("grok-4-", "grok-4.");
    if m.ends_with("reasoning") || m.contains("composer") {
        return Effort::Omit;
    }
    let family = |id: &str| m == id || m.strip_prefix(id).is_some_and(|tail| tail.starts_with('-'));
    if ["grok-4.6", "grok-4.7", "grok-4.20-multi-agent"]
        .into_iter()
        .any(family)
    {
        Effort::Extended
    } else if [
        "grok-latest",
        "grok-3-mini",
        "grok-4.3",
        "grok-4.4",
        "grok-4.5",
    ]
    .into_iter()
    .any(family)
    {
        Effort::Required
    } else {
        Effort::Omit
    }
}
