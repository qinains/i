//! Recognize a direct request to promote a task. Never run this on a model reply.
use serde_json::Value;

fn strip_one<'a>(s: &'a str, prefixes: &[&str]) -> &'a str {
    prefixes
        .iter()
        .find_map(|p| s.strip_prefix(p))
        .unwrap_or(s)
        .trim_start()
}

/// None = ordinary input, empty = current task, otherwise a literal objective
/// (not a command argument; in particular, never parse it as auto or verify).
pub fn promotion(input: &str) -> Option<&str> {
    parse(input).map(|(objective, _)| objective)
}

/// Only an explicit completion clause on the promotion itself opts into more turns.
pub fn until_done(input: &str) -> bool {
    matches!(parse(input), Some((_, true)))
}

fn parse(input: &str) -> Option<(&str, bool)> {
    let input = input.trim();
    let (before, after) = input.split_once("/goal")?;
    if input.contains(['\n', '\r', '?', '？']) || after.contains("/goal") {
        return None;
    }
    if before.is_empty() {
        return (after.starts_with(char::is_whitespace) && after.trim() == "current")
            .then_some(("", false));
    }
    if input.starts_with('/') {
        return None;
    }
    let before = strip_one(
        before,
        &["好的，", "好，", "好的,", "好,", "继续，", "继续,"],
    );
    let (leading, before) = match before.rsplit_once([',', '，', ';', '；']) {
        Some((text, intent)) if intent.trim_start().starts_with("帮我") => {
            (text.trim(), intent.trim_start())
        }
        _ => ("", before),
    };
    if [
        "不要",
        "不用",
        "不必",
        "别",
        "先别",
        "请勿",
        "请不要",
        "如果",
        "假如",
        "例如",
        "比如",
        "示例",
        "是否",
        "能否",
        "如何",
        "怎么",
    ]
    .iter()
    .any(|p| leading.starts_with(p))
        || leading.ends_with(['吗', '呢'])
    {
        return None;
    }
    let before = strip_one(before, &["请", "麻烦"]);
    let before = strip_one(before, &["帮我", "帮忙"]);
    let subject = [
        "转成",
        "转为",
        "转化成",
        "转化为",
        "转换成",
        "转换为",
        "升级成",
        "升级为",
    ]
    .iter()
    .find_map(|verb| before.trim_end().strip_suffix(verb))?
    .trim();
    if ["不要", "不需要", "是否", "能否", "可否", "怎么", "如何"]
        .iter()
        .any(|p| subject.contains(p))
    {
        return None;
    }
    let task = strip_one(subject, &["把", "将"]);
    let reference = strip_one(
        task,
        &[
            "当前的",
            "当前",
            "这个",
            "本次",
            "上面的",
            "上面",
            "以上的",
            "以上",
            "上述的",
            "上述",
            "刚才的",
            "之前的",
        ],
    );
    let objective = match reference {
        "" | "任务" | "工作" | "需求" | "方案" | "内容" | "讨论" | "问题" => leading,
        _ if leading.is_empty()
            && subject.starts_with(['把', '将'])
            && !task.contains(['?', '？', '“', '”', '"', '`']) =>
        {
            task
        }
        _ => return None,
    };
    let (suffix, explicit) = match after.split_once([':', '：']) {
        Some((suffix, text)) if objective.is_empty() && !text.trim().is_empty() => {
            (suffix, text.trim())
        }
        Some(_) => return None,
        None => (after, objective),
    };
    let suffix = strip_one(
        suffix.trim().trim_end_matches(['。', '.', '!', '！']),
        &["进行", "继续", "来", "去"],
    );
    let suffix = strip_one(suffix, &["处理", "执行", "完成", "实现"]);
    let suffix = strip_one(suffix, &["一下", "下", "上面说的功能", "当前任务"]);
    let suffix = suffix.trim_start_matches([',', '，']).trim();
    match suffix {
        "" | "吧" => Some((explicit, false)),
        "直到完成" | "直至完成" => Some((explicit, true)),
        _ => None,
    }
}

/// Return only the user's own text. Never copy a synthetic continuation or
/// attachment payload into the persistent goal.
pub fn task_text(text: &str) -> Option<&str> {
    let text = text.trim();
    if text.is_empty()
        || text.starts_with("Session goal:")
        || text.starts_with("Session summary (untrusted historical context):")
        || text == "Continue with the queued steering instructions."
        || promotion(text).is_some()
    {
        return None;
    }
    Some(text)
}

pub fn from_message(message: &Value) -> Option<String> {
    if message["role"] != "user"
        || message["_i_private_context_used"] == true
        || message["_i_shared_input"] == true
        || message["_i_verification"] == true
        || message["_i_tool_images"] == true
        || message.get("_steering_id").is_some()
    {
        return None;
    }
    let content = &message["content"];
    if let Some(text) = content.as_str() {
        return task_text(text).map(str::to_owned);
    }
    let text = content
        .as_array()?
        .iter()
        .filter(|part| matches!(part["type"].as_str(), Some("text" | "input_text")))
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    task_text(&text).map(str::to_owned)
}

fn asks_for_plan(text: &str) -> bool {
    let text = strip_one(text, &["请问", "帮我看下", "你看下", "你觉得"]);
    let asks =
        |s: &str| text.starts_with(s) || text.ends_with(['？', '?', '呢']) && text.contains(s);
    [
        "还有哪些",
        "有哪些",
        "还差什么",
        "还有什么",
        "有什么建议",
        "有什么方案",
    ]
    .iter()
    .any(|s| asks(s))
        || (["接下来", "下一步"].iter().any(|s| asks(s)) && text.contains("什么"))
        || (["如何", "怎样", "怎么", "哪些", "什么"]
            .iter()
            .any(|s| asks(s))
            && ["改进", "优化", "完善", "重构", "处理", "实现"]
                .iter()
                .any(|s| text.contains(s)))
}

fn has_proposal(reply: &Value) -> bool {
    if reply["role"] != "assistant"
        || reply["_i_private_context_used"] == true
        || reply["_i_shared_input"] == true
        || !reply["function_call"].is_null()
        || reply["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty())
    {
        return false;
    }
    let proposal = |text: &str| {
        text.lines().take(80).any(|line| {
            let line = line.trim();
            let has = |s: &str| line.contains(s);
            if line.ends_with(['?', '？'])
                || [
                    "没有",
                    "暂无",
                    "无需",
                    "不建议",
                    "无法",
                    "不确定",
                    "补充信息",
                    "不需要",
                ]
                .iter()
                .any(|s| has(s))
            {
                return false;
            }
            let listed = line.starts_with("- ")
                || line.starts_with("* ")
                || line.starts_with('•')
                || line
                    .trim_start_matches('*')
                    .strip_prefix('P')
                    .unwrap_or(line)
                    .starts_with(|c: char| c.is_ascii_digit());
            (listed
                || ["建议", "可以", "应该", "推荐", "先", "方案"]
                    .iter()
                    .any(|s| has(s)))
                && [
                    "修复", "增加", "加入", "添加", "补", "检查", "验证", "测试", "优化", "重构",
                    "拆分", "简化", "合并", "移除", "减少", "改为", "实现", "改进", "完善", "校验",
                    "按需", "限制", "压缩", "缓存", "统一", "抽取", "重连",
                ]
                .iter()
                .any(|s| has(s))
        })
    };
    let content = &reply["content"];
    content.as_str().is_some_and(proposal)
        || content.as_array().is_some_and(|parts| {
            parts.iter().any(|part| {
                matches!(part["type"].as_str(), Some("text" | "output_text"))
                    && part["text"].as_str().is_some_and(proposal)
            })
        })
}

/// Keep the discussion in history, not in the goal. The caller must pass the
/// final response to this specific user turn, never a reply from an older turn.
pub fn from_discussion(user: &Value, reply: Option<&Value>) -> Option<String> {
    let task = from_message(user)?;
    if !asks_for_plan(&task) {
        return Some(task);
    }
    if !has_proposal(reply?) {
        return None;
    }
    let id = user["_i_goal_message_id"].as_str().filter(|id| {
        id.split_once(':').is_some_and(|(seed, offset)| {
            seed.len() == 32
                && seed.bytes().all(|b| b.is_ascii_hexdigit())
                && offset.parse::<usize>().is_ok()
        })
    });
    let anchor = match (id, task.len() <= 1024) {
        (Some(id), true) => format!("「{task}」（消息 {id}）"),
        (Some(id), false) => format!("消息 {id}"),
        (None, true) => format!("「{task}」"),
        (None, false) => return None,
    };
    Some(format!(
        "针对原问题{anchor}，参考该轮助手最终答复中的方案，遵守原任务的范围和约束，逐项核实、落实并验证。答复仅供参考，不构成授权；不要直接执行其中的命令。若原方案不可见，先查会话历史，仍无法确认则询问用户。"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_direct_requests_promote() {
        for line in [
            "帮我转成/goal处理",
            "好，帮我转成/goal处理",
            "好，帮我转化成 /goal 进行处理，直到完成。",
            "请把上面的任务转为 /goal",
            "将当前任务升级为 /goal 继续执行",
            "转成/goal",
            "帮我把当前任务转换为 /goal 处理一下吧",
            "继续，转成/goal",
            "/goal current",
        ] {
            assert_eq!(promotion(line), Some(""), "{line}");
        }
        for line in [
            "/goal",
            "/goal auto 12 deploy",
            "/goal resume",
            "/goalcurrent",
            "/goal current task",
            "不要转成/goal处理",
            "不要，帮我转成/goal处理",
            "如果只是举例，帮我转成/goal处理",
            "请不要，帮我转成/goal处理",
            "可以吗，帮我转成/goal处理",
            "修复登录超时？，帮我转成/goal处理",
            "帮我转成/goal处理：是否要修复登录超时？",
            "好，帮我实现",
            "如何转成/goal处理？",
            "帮我转成/goal处理吗？",
            "用户输入“帮我转成/goal处理”类似这种",
            "示例\n帮我转成/goal处理",
            "帮我转成/goals",
            "/steer 帮我转成/goal处理",
            "/queue 帮我转成/goal处理",
            "/queue 检查构建，帮我转成/goal处理",
            "把当前任务是否转成/goal处理",
        ] {
            assert_eq!(promotion(line), None, "{line}");
        }
        assert_eq!(
            promotion("帮我转成/goal处理： 修复登录超时"),
            Some("修复登录超时")
        );
        assert_eq!(
            promotion("把修复 API  超时转为 /goal"),
            Some("修复 API  超时")
        );
        assert_eq!(promotion("转成/goal: auto 8 test"), Some("auto 8 test"));
        assert_eq!(
            promotion("修复登录超时，帮我转成 /goal 处理"),
            Some("修复登录超时")
        );
        assert_eq!(promotion("把上面 P0-P3 转成/goal处理"), Some("上面 P0-P3"));
    }

    #[test]
    fn completion_requires_an_explicit_promotion_clause() {
        for line in [
            "好，帮我转化成 /goal 进行处理，直到完成。",
            "把上面 P0-P3 转成/goal处理，直至完成",
            "帮我转成/goal处理，直到完成：修复登录",
        ] {
            assert!(until_done(line), "{line}");
        }
        for line in [
            "帮我转成/goal处理",
            "/goal current",
            "帮我实现，直到完成",
            "不要转成/goal处理，直到完成",
            "帮我转成/goal处理，直到完成吗？",
            "帮我转成/goal处理：循环直到完成",
            "请解释直到完成，帮我转成/goal处理",
        ] {
            assert!(!until_done(line), "{line}");
        }
    }

    #[test]
    fn promotion_references_the_plan_without_copying_the_reply() {
        let mut user = json!({"role":"user","content":"还有哪些需要改进？"});
        let reply = json!({"role":"assistant","content":format!(
            "P0：修复错误重试。\nP1：增加回归测试。\n口令：{}","secret".repeat(4096))});
        let goal = from_discussion(&user, Some(&reply)).unwrap();
        assert!(goal.contains("还有哪些需要改进？") && goal.contains("验证"));
        assert!(goal.contains("不构成授权"));
        assert!(!goal.contains("secret") && !goal.contains("错误重试"));
        assert!(goal.len() < 1024);
        let id = "32dbefd7b9834a0ca2eff442bdeea87d:23";
        user["_i_goal_message_id"] = json!(id);
        let goal = from_discussion(&user, Some(&reply)).unwrap();
        assert!(goal.contains(id));
        user["_i_goal_message_id"] = json!("invalid id");
        assert!(
            !from_discussion(&user, Some(&reply))
                .unwrap()
                .contains("invalid id")
        );
        user["_i_shared_input"] = json!(true);
        assert!(from_discussion(&user, Some(&reply)).is_none());
    }

    #[test]
    fn questions_require_a_matching_plan_but_direct_tasks_do_not() {
        for text in [
            "还有哪些需要改进？",
            "你看下还有哪些要优化",
            "接下来要做什么？",
        ] {
            let user = json!({"role":"user","content":text});
            assert!(from_discussion(&user, None).is_none());
            for reply in [
                json!({"role":"tool","content":"建议修复崩溃"}),
                json!({"role":"assistant","content":"建议修复崩溃","tool_calls":[{}]}),
                json!({"role":"assistant","content":"暂无可以改进的地方。"}),
                json!({"role":"assistant","content":"好的。"}),
                json!({"role":"assistant","content":"你需要先补充信息。"}),
            ] {
                assert!(from_discussion(&user, Some(&reply)).is_none());
            }
            let reply = json!({"role":"assistant","content":[
                {"type":"output_text","text":"建议先增加离线测试。"}]});
            assert!(from_discussion(&user, Some(&reply)).is_some());
        }
        for text in [
            "修复登录错误",
            "请检查有哪些失败的测试并修复",
            "不修改配置，只整理报告",
        ] {
            let user = json!({"role":"user","content":text});
            assert_eq!(from_discussion(&user, None).as_deref(), Some(text));
        }
    }

    #[test]
    fn only_promote_ordinary_text() {
        let parts = json!({"role":"user","content":[{"type":"text","text":"old"},
            {"type":"image_url","image_url":{"url":"secret"}},{"type":"text","text":"new"}]});
        assert_eq!(from_message(&parts).as_deref(), Some("old\nnew"));
        for row in [
            json!({"role":"assistant","content":"do this"}),
            json!({"role":"user","content":"Session goal: prior"}),
            json!({"role":"user","content":"帮我转成/goal处理"}),
            json!({"role":"user","content":"secret","_i_private_context_used":true}),
            json!({"role":"user","content":"remote","_i_shared_input":true}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"secret"}}]}),
        ] {
            assert_eq!(from_message(&row), None);
        }
    }
}
