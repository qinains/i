//! Provider names, endpoints and credential scopes shared by setup and wire adapters.
pub(crate) mod compat;

pub struct Preset {
    pub names: &'static [&'static str],
    pub base: &'static str,
    pub key_env: &'static str,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        names: &["bailian-plan"],
        base: "https://coding.dashscope.aliyuncs.com/apps/anthropic",
        key_env: "BAILIAN_PLAN_API_KEY",
    },
    Preset {
        names: &["ark-plan"],
        base: "https://ark.cn-beijing.volces.com/api/plan",
        key_env: "ARK_PLAN_API_KEY",
    },
    Preset {
        names: &["hunyuan"],
        base: "https://api.hunyuan.cloud.tencent.com/v1",
        key_env: "HUNYUAN_API_KEY",
    },
    Preset {
        names: &["stepfun"],
        base: "https://api.stepfun.com/v1",
        key_env: "STEPFUN_API_KEY",
    },
    Preset {
        names: &["mimo"],
        base: "https://api.xiaomimimo.com/v1",
        key_env: "MIMO_API_KEY",
    },
    Preset {
        names: &["longcat"],
        base: "https://api.longcat.chat/openai/v1",
        key_env: "LONGCAT_API_KEY",
    },
    Preset {
        names: &["inclusionai", "ling"],
        base: "https://api.ant-ling.com/v1",
        key_env: "LING_API_KEY",
    },
    Preset {
        names: &["meta", "muse"],
        base: "https://api.meta.ai/v1",
        key_env: "META_API_KEY",
    },
    Preset {
        names: &["gemini", "google"],
        base: "https://generativelanguage.googleapis.com/v1beta/openai",
        key_env: "GEMINI_API_KEY",
    },
    Preset {
        names: &["xai", "grok"],
        base: "https://api.x.ai/v1",
        key_env: "XAI_API_KEY",
    },
    Preset {
        names: &["qwen", "dashscope"],
        base: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        key_env: "DASHSCOPE_API_KEY",
    },
    Preset {
        names: &["kimi", "moonshot"],
        base: "https://api.moonshot.cn/v1",
        key_env: "MOONSHOT_API_KEY",
    },
    Preset {
        names: &["kimi-global"],
        base: "https://api.moonshot.ai/v1",
        key_env: "MOONSHOT_GLOBAL_API_KEY",
    },
    Preset {
        names: &["glm", "zhipu"],
        base: "https://open.bigmodel.cn/api/paas/v4",
        key_env: "ZHIPU_API_KEY",
    },
    Preset {
        names: &["zai"],
        base: "https://api.z.ai/api/paas/v4",
        key_env: "ZAI_API_KEY",
    },
    Preset {
        names: &["minimax"],
        base: "https://api.minimax.cn/v1",
        key_env: "MINIMAX_API_KEY",
    },
    Preset {
        names: &["minimax-global"],
        base: "https://api.minimax.io/v1",
        key_env: "MINIMAX_GLOBAL_API_KEY",
    },
    Preset {
        names: &["doubao", "ark"],
        base: "https://ark.cn-beijing.volces.com/api/v3",
        key_env: "ARK_API_KEY",
    },
    Preset {
        names: &["mistral"],
        base: "https://api.mistral.ai/v1",
        key_env: "MISTRAL_API_KEY",
    },
    Preset {
        names: &["cohere"],
        base: "https://api.cohere.ai/compatibility/v1",
        key_env: "COHERE_API_KEY",
    },
    Preset {
        names: &["groq"],
        base: "https://api.groq.com/openai/v1",
        key_env: "GROQ_API_KEY",
    },
    Preset {
        names: &["openrouter"],
        base: "https://openrouter.ai/api/v1",
        key_env: "OPENROUTER_API_KEY",
    },
    Preset {
        names: &["siliconflow"],
        base: "https://api.siliconflow.cn/v1",
        key_env: "SILICONFLOW_API_KEY",
    },
    Preset {
        names: &["ollama"],
        base: "http://127.0.0.1:11434/v1",
        key_env: "OLLAMA_API_KEY",
    },
];

pub fn names() -> impl Iterator<Item = &'static str> {
    [
        "deepseek",
        "openai",
        "responses",
        "openai-chat",
        "anthropic",
        "claude",
    ]
    .into_iter()
    .chain(PRESETS.iter().flat_map(|p| p.names.iter().copied()))
}

pub fn help() -> String {
    let mut list = String::from("Providers:");
    let mut width = 10;
    for name in names() {
        if width + name.len() + 1 > 76 {
            list.push_str("\n ");
            width = 1;
        }
        list.push(' ');
        list.push_str(name);
        width += name.len() + 1;
    }
    list
}

pub fn find(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.names.contains(&name))
}
pub fn canonical(name: &str) -> &str {
    find(name).map_or(name, |p| p.names[0])
}

#[test]
fn unique_provider_names_and_credential_scopes() {
    let mut names = std::collections::HashSet::new();
    let mut keys = std::collections::HashSet::new();
    for p in PRESETS {
        assert!(keys.insert(p.key_env));
        for n in p.names {
            assert!(names.insert(n));
            assert_eq!(canonical(n), p.names[0]);
        }
        assert!(p.base.starts_with("https://") || p.base.starts_with("http://127.0.0.1:"));
    }
}
