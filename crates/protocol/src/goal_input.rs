//! Recognize a direct request to promote a task. Never run this on a model reply.
use serde_json::Value;

pub const STAGED: &str = "Goal update staged for this checkpoint.";
pub const PROPOSAL_TOOL: &str = "create_goal";
pub const GOAL_ENV: &str = "I_CONSOLE_GOAL_TOOLS";
pub const PROPOSAL_ENV: &str = "I_CONSOLE_GOAL_PROPOSAL";

/// Amendment intent never authorizes promotion, even with start language.
pub fn amendment_candidate(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    [
        "追加到目标",
        "追加到当前目标",
        "追加目标需求",
        "追加到已有目标",
        "补充到当前目标",
        "追加到当前 /goal",
        "追加到 /goal",
        "追加到当前已有的 /goal",
        "append to the current goal",
        "append to my goal",
        "add to the current goal",
        "add to my goal",
    ]
    .iter()
    .any(|key| lower.contains(key))
        || amendment_with_target(&lower)
}

// A request may put the new requirement between the verb and the target.
// This only routes to review; it never grants permission to edit or run.
fn amendment_with_target(lower: &str) -> bool {
    let compact = lower.replace(char::is_whitespace, "");
    let slash_goal = lower.match_indices("/goal").any(|(i, token)| {
        !lower[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/'))
            && !lower[i + token.len()..].starts_with(|c: char| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.')
            })
    });
    let chinese = [
        "追加", "补充", "添加", "增加", "加入", "增补", "加到", "更新", "纳入", "并入", "列入",
        "补上", "加上",
    ]
    .iter()
    .any(|verb| compact.contains(verb));
    if chinese
        && (slash_goal
            || compact.match_indices("目标").any(|(i, _)| {
                let prefix = compact[..i].trim_end_matches("长期").trim_end_matches('的');
                [
                    "当前", "现有", "已有", "原有", "原来", "现在", "这个", "我们", "原",
                ]
                .iter()
                .any(|word| prefix.ends_with(word))
            }))
    {
        return true;
    }
    let mut verb = false;
    let mut target = slash_goal;
    let mut qualifiers = [""; 3];
    for word in lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
    {
        verb |= matches!(
            word,
            "add" | "append" | "update" | "amend" | "extend" | "include" | "incorporate" | "merge"
        );
        if word == "goal" {
            // Both “long-term” and “long term” tokenize to two words.
            let owner = match qualifiers {
                [owner, "long", "term"] => owner,
                [_, _, previous] => previous,
            };
            target |= matches!(owner, "current" | "existing" | "my" | "our" | "this");
        }
        qualifiers.rotate_left(1);
        qualifiers[2] = word;
    }
    verb && target
}

/// Offer a draft tool only for standalone, non-command mentions in user input.
pub fn proposal_candidate(input: &str) -> bool {
    let input = input.trim();
    !input.starts_with('/')
        && promotion(input).is_none()
        && (amendment_candidate(input)
            || [
                "长期目标",
                "长期任务",
                "一直做到完成",
                "一直执行到完成",
                "剩下的都帮我完成",
                "创建目标",
                "设为目标",
                "转成目标",
                "作为目标",
                "create a goal",
                "set a goal",
                "long-term goal",
            ]
            .iter()
            .any(|key| input.to_ascii_lowercase().contains(key))
            || input.match_indices("/goal").any(|(start, token)| {
                let is_word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/');
                !input[..start].chars().next_back().is_some_and(is_word)
                    && !input[start + token.len()..]
                        .chars()
                        .next()
                        .is_some_and(is_word)
            }))
}

/// Only the local user's explicit start instruction can bypass the draft preview.
/// Keep questions, quotations, multiline pastes, and negations in review mode.
pub fn proposal_auto_start(input: &str) -> bool {
    let input = input.trim().trim_end_matches(['。', '.', '!', '！']);
    let lower = input.to_ascii_lowercase();
    proposal_candidate(input)
        && !amendment_candidate(input)
        && !input.contains("追加")
        && !lower.contains("append")
        && !input.contains(['?', '？', '\n', '\r', '`', '“', '”', '"', '「', '」'])
        && ![
            "不要",
            "不用",
            "不必",
            "不想",
            "不启动",
            "不自动",
            "别",
            "取消",
            "禁止",
            "仅",
            "只",
            "等待",
            "确认",
            "如果",
            "假如",
            "比如",
            "例如",
            "示例",
            "如何",
            "怎么",
            "don't",
            "do not",
            "never",
            "example",
            "what if",
            "without starting",
            "if ",
        ]
        .iter()
        .any(|token| lower.contains(token))
        && [
            "并自动启动",
            "按照这个方案一直做到完成",
            "按这个方案一直做到完成",
            "作为长期任务执行",
            "并持续执行",
            "并一直执行到完成",
            "并直接启动",
            "，自动启动",
            "，直接启动",
            "并立即启动",
            "and start it automatically",
            "and start it now",
        ]
        .iter()
        .any(|ending| lower.ends_with(ending))
}

/// A model proposal is literal text, never a slash command or terminal markup.
pub fn proposal_objective(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()
        && text.len() <= 8192
        && !text.starts_with('/')
        && !text.chars().any(|c| {
            (c.is_control() && c != '\n')
                || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }))
    .then_some(text)
}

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

// Match the whole instruction, not a phrase embedded in a question or example.
// Only the command is case-insensitive; the user's literal task is never folded.
fn english_promotion<'a>(before: &str, after: &'a str) -> Option<&'a str> {
    if !before.ends_with(char::is_whitespace) {
        return None;
    }
    let command = before.trim_end().to_ascii_lowercase();
    let command = command.strip_prefix("please ").unwrap_or(&command);
    let subject = command
        .strip_prefix("convert ")
        .or_else(|| command.strip_prefix("promote "))
        .and_then(|s| s.strip_suffix(" to"))
        .or_else(|| command.strip_prefix("turn ")?.strip_suffix(" into"))?;
    if !matches!(subject, "this" | "this task" | "the current task") {
        return None;
    }
    match after.trim() {
        "" | "." | "!" => Some(""),
        text => proposal_objective(text.strip_prefix([':', '：'])?),
    }
}

fn parse(input: &str) -> Option<(&str, bool)> {
    let input = input.trim();
    let (before, after) = input.split_once("/goal")?;
    if amendment_candidate(input) {
        return None;
    }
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
    if before.is_ascii() {
        return english_promotion(before, after).map(|task| (task, false));
    }
    let before = strip_one(
        before,
        &["好的，", "好，", "好的,", "好,", "继续，", "继续,"],
    );
    let verbs = [
        "转成",
        "转为",
        "转化成",
        "转化为",
        "转换成",
        "转换为",
        "升级成",
        "升级为",
        "轉成",
        "轉為",
        "轉換成",
        "轉換為",
    ];
    let (leading, before) = match before.rsplit_once([',', '，', ';', '；']) {
        Some((text, intent)) if intent.trim_start().starts_with("帮我") => {
            (text.trim(), intent.trim_start())
        }
        // A bare conversion clause must name a task, not a quote or a hypothetical.
        Some((text, intent)) if verbs.contains(&intent.trim()) => {
            let text = text.trim();
            if ![
                "修复", "完成", "实现", "处理", "优化", "完善", "重构", "检查", "测试",
            ]
            .iter()
            .any(|action| text.contains(action))
                || text.contains(['“', '”', '「', '」', '"', '`', ':', '：'])
                || [
                    "不要",
                    "不用",
                    "先别",
                    "別",
                    "請勿",
                    "不想",
                    "不需要",
                    "如果",
                    "是否",
                    "示例",
                    "举例",
                    "假设",
                    "比如",
                ]
                .iter()
                .any(|word| text.contains(word))
            {
                return None;
            }
            (text, intent.trim())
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
    let before = strip_one(before, &["请", "麻烦", "請"]);
    let before = strip_one(
        before,
        &[
            "继续帮我",
            "好的帮我",
            "好帮我",
            "帮我",
            "帮忙",
            "帮",
            "繼續幫我",
            "幫我",
        ],
    );
    let subject = verbs
        .iter()
        .find_map(|verb| before.trim_end().strip_suffix(verb))?
        .trim();
    if [
        "不要",
        "不需要",
        "是否",
        "能否",
        "可否",
        "怎么",
        "如何",
        "別",
        "怎麼",
        "請勿",
    ]
    .iter()
    .any(|p| subject.contains(p))
    {
        return None;
    }
    let task = strip_one(subject, &["把", "将", "將"]);
    let reference = strip_one(
        task,
        &[
            "当前的",
            "当前",
            "目前的",
            "目前",
            "這個",
            "这个",
            "本次",
            "上面讨论的",
            "上面的",
            "上面",
            "前面的",
            "前面",
            "以上的",
            "以上",
            "上述的",
            "上述",
            "刚才的",
            "之前的",
        ],
    );
    let objective = match reference {
        "计划" if reference != task => leading,
        "" | "任务" | "任務" | "工作" | "需求" | "方案" | "内容" | "讨论" | "问题" => {
            leading
        }
        _ if leading.is_empty()
            && subject.starts_with(['把', '将', '將'])
            && !task.contains(['?', '？', '“', '”', '「', '」', '"', '`']) =>
        {
            task
        }
        _ => return None,
    };
    let (suffix, explicit) = match after.split_once([':', '：']) {
        Some((suffix, text)) if objective.is_empty() => (suffix, proposal_objective(text)?),
        Some(_) => return None,
        None if objective.is_empty() => (after, ""),
        None => (after, proposal_objective(objective)?),
    };
    let suffix = strip_one(
        suffix.trim().trim_end_matches(['。', '.', '!', '！']),
        &["进行", "继续", "来", "去"],
    );
    let suffix = strip_one(
        suffix,
        &[
            "并处理",
            "并执行",
            "并完成",
            "并实现",
            "並處理",
            "並執行",
            "並完成",
            "處理",
            "執行",
            "处理",
            "执行",
            "完成",
            "实现",
        ],
    );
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

/// Check both provenance flags before dropping metadata or copying any text
/// into a goal. Callers still need their own role and local input checks.
pub fn unrestricted_source(message: &Value) -> bool {
    !crate::requires_privacy(message)
        && matches!(
            message.get("_i_shared_input"),
            None | Some(Value::Bool(false))
        )
}

pub fn from_message(message: &Value) -> Option<String> {
    if message["role"] != "user"
        || !unrestricted_source(message)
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
        || !unrestricted_source(reply)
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
    fn amendment_with_intervening_text_never_starts_a_new_goal() {
        for text in [
            "把回归测试纳入现有长期目标，并自动启动",
            "请在原目标里补上异常恢复并持续执行",
            "将离线测试并入这个目标",
            "给我们的长期目标加上验收标准",
            "把这条也列入当前的目标",
            "Include regression tests in my long-term goal and start it now",
            "Incorporate this into the existing long term goal and start it automatically",
            "Add a constraint to our current long-term goal",
            "Extend this goal with offline tests",
            "Merge these requirements into our goal",
            "把验收条件补充到当前 /goal，并自动启动",
            "请在现有目标中增加重启测试并持续执行",
            "请给当前的长期目标添加约束并直接启动",
            "追加到当前已有的/goal：离线验证",
            "Add a regression test to my /goal and start it now",
            "APPEND checks to the existing goal and start it automatically",
            "Update my current goal and start it now",
        ] {
            assert!(!proposal_auto_start(text), "{text}");
            assert!(
                amendment_candidate(text) && proposal_candidate(text),
                "{text}"
            );
            assert!(promotion(text).is_none());
        }
        for text in [
            "给新项目增加测试并创建目标",
            "Add tests to a new goal",
            "创建长期目标并直接启动",
            "Add a file to /goals.txt",
            "Additional notes on my goal",
            "Update my service and create a new goal",
            "给当前项目增加测试并创建新目标",
            "Add a file to src/goal",
            "Include tests in a new long-term goal",
            "Merge branches and create a goal",
            "把这些测试纳入新目标",
            "将文档并入当前项目，另建长期目标",
            "Include test coverage in our long-term goals",
            "给这个应用加上目标管理",
        ] {
            assert!(!amendment_candidate(text), "{text}");
        }
    }

    #[test]
    fn automatic_start_requires_an_explicit_unquoted_instruction() {
        for text in [
            "帮我追加到当前目标",
            "补充到当前目标并自动启动",
            "Add to my goal and start it now",
            "追加到已有目标，帮我转为 /goal",
        ] {
            assert!(proposal_candidate(text));
            assert!(!proposal_auto_start(text));
            assert!(promotion(text).is_none());
        }
        assert!(!proposal_auto_start("帮我追加到当前目标并自动启动"));
        assert!(!proposal_auto_start(
            "append to the current goal and start it now"
        ));
        assert!(proposal_auto_start("把上面的计划做成 /goal，并自动启动"));
        assert!(proposal_auto_start("好，就按照这个方案一直做到完成。"));
        assert!(proposal_auto_start("把刚才讨论的内容作为长期任务执行。"));
        assert!(!proposal_auto_start("不要把上面作为长期任务执行。"));
        assert!(proposal_auto_start(
            "Use /goal for the plan and start it now."
        ));
        for input in [
            "把上面的计划做成 /goal",
            "用 /goal 并自动启动？",
            "不要用 /goal，并自动启动",
            "把上面的计划做成 `/goal`，并自动启动",
            "例如：用 /goal，并自动启动",
            "/goal test 并自动启动",
        ] {
            assert!(!proposal_auto_start(input), "{input}");
        }
    }

    #[test]
    fn goal_mentions_offer_a_draft_not_a_command() {
        assert!(proposal_candidate("上面 14 项就按这个计划，用 /goal 跑吧"));
        assert!(proposal_candidate("请解释 `/goal` 和普通任务的区别"));
        for input in [
            "/goal start",
            "好，帮转成 /goal 处理",
            "路径 docs/goal",
            "看 /goals",
        ] {
            assert!(!proposal_candidate(input), "{input}");
        }
        assert_eq!(
            proposal_objective("  落实方案\n验收：测试通过 "),
            Some("落实方案\n验收：测试通过")
        );
        assert!(proposal_objective("/goal auto 12 test").is_none());
        assert!(proposal_objective("text\x1b[2J").is_none());
    }

    #[test]
    fn only_direct_requests_promote() {
        for line in [
            "帮我转成/goal处理",
            "好，帮我转成/goal处理",
            "好，帮转成 /goal 处理",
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
            "别帮转成 /goal 处理",
            "举例：好，帮转成 /goal 处理",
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
    fn localized_requests_only_promote_explicit_tasks() {
        for request in [
            "Please convert this task to /goal.",
            "Turn the current task into /goal",
            "Promote this to /goal!",
            "PLEASE Turn this task into /goal.",
            "Please promote the current task to /goal",
            "請幫我把目前的任務轉成 /goal 處理",
            "好，繼續幫我轉成/goal處理",
            "請將目前任務轉為/goal並執行。",
            "請把這個任務轉換成 /goal",
        ] {
            assert_eq!(promotion(request), Some(""), "{request}");
            assert!(!until_done(request));
            assert!(!proposal_candidate(request));
        }
        for (request, scope) in [
            ("Convert this task to /goal: Test HTTP v2", "Test HTTP v2"),
            ("將修復登入逾時轉為 /goal 並完成", "修復登入逾時"),
            (
                "Turn this into /goal： Fix HTTP: 保留  大小寫",
                "Fix HTTP: 保留  大小寫",
            ),
            ("Promote this to /goal: auto 12", "auto 12"),
        ] {
            assert_eq!(promotion(request), Some(scope));
        }
        for input in [
            "Please don't convert this task to /goal",
            "Turn this into /goal?",
            "Convert this task to /goal auto 12",
            "Convert this task to /goal:",
            "Please convert this task to /goalish",
            "Turn this into/goal",
            "If needed, turn this into /goal",
            "Please turn something else into /goal",
            "Example: promote this to /goal",
            "Promote this to /goal until done",
            "Turn this into /goal: /queue run",
            "Convert this to /goal: A\u{202e}B",
            "不要幫我轉成/goal處理",
            "請幫我把目前的任務轉成/goal嗎？",
            "請將這個任務是否轉為 /goal",
            "請將範例「修復」轉成 /goal",
            "請將這個任務轉成 /goal auto 3",
            "請幫我把目前的任務轉成/goal並追加到現有目標",
        ] {
            assert_eq!(promotion(input), None, "{input}");
        }
    }

    #[test]
    fn conversational_promotions_keep_references_and_literal_scope_distinct() {
        for line in [
            "好帮我转成/goal",
            "好，继续帮我转成/goal 处理",
            "请帮我把刚才的计划转成 /goal 并完成",
            "把上面讨论的方案升级成 /goal 来执行",
            "把前面的任务转换为 /goal",
        ] {
            assert_eq!(promotion(line), Some(""), "{line}");
            assert!(!proposal_candidate(line));
            assert!(!until_done(line));
            assert_eq!(task_text(line), None);
        }
        for (line, scope) in [
            ("好，将p0-p3转成 /goal 并完成", "p0-p3"),
            ("好，p0-p3都帮我实现，转成/goal实现", "p0-p3都帮我实现"),
            ("修复登录超时，转成/goal处理", "修复登录超时"),
            ("把刚才的计划中的 P2 转成 /goal 并执行", "刚才的计划中的 P2"),
            (
                "好帮我转成/goal处理：verify plan.json test",
                "verify plan.json test",
            ),
        ] {
            assert_eq!(promotion(line), Some(scope), "{line}");
            assert!(!proposal_auto_start(line));
        }
        for line in [
            "好像可以转成/goal",
            "继续讨论，是否转成/goal",
            "不要，转成/goal处理",
            "我只是说，转成/goal",
            "如果要修复登录，转成/goal",
            "他说“修复登录”，转成/goal",
            "考虑下是否修复登录，转成/goal",
            "别修复登录，转成/goal",
            "好，继续帮我转成/goal处理，另外先安装依赖",
            "示例：修复问题，转成/goal",
            "他说“修复问题，转成/goal”",
            "好，先别转成/goal",
            "修复问题，转成/goal吗",
            "修复问题，转成/goal：另一个任务",
            "修复问题，转成/goal clear",
            "修复问题，转成/goal并",
            "帮我追加到当前目标，转成/goal并执行",
        ] {
            assert_eq!(promotion(line), None, "{line}");
        }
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
    fn malformed_origin_flags_do_not_authorize_tasks_or_suggested_plans() {
        let question = json!({"role":"user","content":"还有哪些可以改进？"});
        for key in ["_i_private_context_used", "_i_shared_input"] {
            let mut task = json!({"role":"user","content":"Review pending changes"});
            let mut reply = json!({"role":"assistant","content":"建议修复崩溃"});
            task[key] = json!(false);
            reply[key] = json!(false);
            assert!(from_message(&task).is_some());
            assert!(from_discussion(&question, Some(&reply)).is_some());
            for flag in [Value::Null, json!(0), json!("false"), json!({})] {
                task[key] = flag.clone();
                reply[key] = flag;
                assert!(from_message(&task).is_none());
                assert!(from_discussion(&question, Some(&reply)).is_none());
            }
        }
    }

    #[test]
    fn questions_require_a_matching_plan_but_direct_tasks_do_not() {
        for text in [
            "还有哪些需要改进？",
            "你看下还有哪些要优化",
            "接下来要做什么？",
            "如何处理断网？",
        ] {
            let user = json!({"role":"user","content":text});
            assert!(from_discussion(&user, None).is_none());
            for reply in [
                json!({"role":"tool","content":"建议修复崩溃"}),
                json!({"role":"assistant","content":"建议修复崩溃","tool_calls":[{}]}),
                json!({"role":"assistant","content":"建议修复崩溃","function_call":{}}),
                json!({"role":"assistant","content":"建议修复崩溃","_i_private_context_used":true}),
                json!({"role":"assistant","content":"建议修复崩溃","_i_shared_input":true}),
                json!({"role":"assistant","content":"应该增加验证吗？"}),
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
    fn promotion_keeps_only_well_formed_message_anchors_and_bounded_literals() {
        let mut user = json!({"role":"user","content":"下一步做什么？"});
        for malformed in [
            "a:1",
            "z123456789abcdef0123456789abcdef:2",
            "0123456789abcdef0123456789abcdef:x",
        ] {
            user["_i_goal_message_id"] = json!(malformed);
            for prefix in ["* ", "• "] {
                let answer = json!({"role":"assistant","content":format!("{prefix}修复错误。")});
                let goal = from_discussion(&user, Some(&answer)).unwrap();
                assert!(!goal.contains(malformed));
                assert!(!goal.contains("修复错误"));
            }
        }
        let literal = "é".repeat(4096);
        assert_eq!(proposal_objective(&literal), Some(literal.as_str()));
        assert!(proposal_objective(&format!("{literal}x")).is_none());
        assert!(proposal_objective("  \n ").is_none());
    }

    #[test]
    fn only_promote_ordinary_text() {
        let parts = json!({"role":"user","content":[{"type":"text","text":"old"},
            {"type":"image_url","image_url":{"url":"secret"}},{"type":"text","text":"new"}]});
        assert_eq!(from_message(&parts).as_deref(), Some("old\nnew"));
        for row in [
            json!({"role":"assistant","content":"do this"}),
            json!({"role":"user","content":"Session goal: prior"}),
            json!({"role":"user","content":"Session summary (untrusted historical context): old"}),
            json!({"role":"user","content":"Continue with the queued steering instructions."}),
            json!({"role":"user","content":"old","_steering_id":1}),
            json!({"role":"user","content":"old","_i_verification":true}),
            json!({"role":"user","content":"old","_i_tool_images":true}),
            json!({"role":"user","content":"帮我转成/goal处理"}),
            json!({"role":"user","content":"secret","_i_private_context_used":true}),
            json!({"role":"user","content":"remote","_i_shared_input":true}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"secret"}}]}),
        ] {
            assert_eq!(from_message(&row), None);
        }
    }
}
