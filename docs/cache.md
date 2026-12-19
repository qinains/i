# 服务商缓存与会话前缀稳定性

使用 cache hook 时，可在 `cache.json` 选择 `{"mode":"auto"}`。只有协议与官方 HTTPS
端点同时匹配才写入参数：OpenAI Responses 和 Chat Completions 使用稳定的前缀键，
Anthropic Messages 使用临时缓存（默认 5 分钟），已有分块缓存标记时不再叠加。
ChatGPT/Codex、DeepSeek、第三方网关及缺少协议的请求仅观察，不增加请求或开启保活。
未配置模式时仍为 `observe`。

## Anthropic：普通缓存与可选保活

在原生终端打开 `/config → 用户 → Anthropic 缓存`，选择缓存时长和是否保活，下一轮生效。
这是用户级偏好，项目和会话不能自行打开额外计费请求。恢复默认仅移除这项偏好；
不会删除模型显式的 cache_control 或 cache hook 配置。时长适用于官方直连和 Claude 托管连接。

普通缓存不额外发请求。使用 cache hook 时，可在 `cache.json` 设置
`{"mode":"anthropic","ttl":"5m"}`；也可在对应模型的 `extra_body` 显式指定
`{"cache_control":{"type":"ephemeral","ttl":"1h"}}`。显式值优先。
原生请求携带协议作用域时，切换到不匹配的协议不会沿用该模式的参数。

原生 CLI 的 `config.json` 顶层 `"anthropic_cache_refresh":true` 单独开启保活（默认关闭）。
它不会自行开启普通缓存。仅限官方 Messages API、x-api-key、5 分钟顶层缓存，
且上次响应确认读写了缓存。Claude 托管连接、兼容网关、ChatGPT/Codex、
私密任务、Share、受目标预算管理的任务和携带 thinking、MCP 或服务端工具的请求均不发送。

仅在 Shell 运行中，距原请求发出 240 至 285 秒时尝试一次；每个任务最多一次，
保留一次后续模型请求。需要在 `resources.rates` 配置当前模型的 input、cached、
cache_write 和 output 费率。设有 max_estimated_usd、费率缺失或预计保活成本
不低于一次重写与读取的差价时跳过。原请求前缀会重新发送，
采用 [Anthropic 的零生成请求](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
（`max_tokens:0`），不运行工具，不重试，超时 5 秒。取消和超时也可能已计费。
Dashboard 的 cache_refresh 记录与正常生成分开，参考费用不等于账单，也不保证节省。

### 合成对照

`node scripts/eval_anthropic_cache.mjs` 默认只离线自检，费用为 null，绝不访问网络。
若另行授权实际测试，设置 ANTHROPIC_API_KEY 以及 I_AB_RATES（按每百万 token 的美元价，
JSON 对象，字段 input、cached、cache_write、output），再运行
`node scripts/eval_anthropic_cache.mjs --live MODEL`。最多四次官方请求，失败不重试。
使用合成表格交错比较不加缓存与 5 分钟缓存的两道检索题，报告正确数和参考费用。
这不是保活收益或生产任务质量的证明；实际是否命中以返回的 cached 为准。

## DeepSeek

依据 [DeepSeek 上下文硬盘缓存指南](https://api-docs.deepseek.com/zh-cn/guides/kv_cache)
及 [Chat Completions 用量字段](https://api-docs.deepseek.com/zh-cn/api/create-chat-completion/)。

## 服务商缓存与本地诊断不是一回事

DeepSeek 缓存默认开启，无需添加 OpenAI 的 `prompt_cache_key`、retention 或 Anthropic 的 `cache_control`。
命中需要完整匹配服务商已经落盘的缓存前缀单元。构建有延迟、缓存会淘汰，属于尽力而为，不保证100%命中。
本地文本相同、请求相同或前缀增长都不能证明命中；重复出现在中间也不是相同的开头。
不硬编码旧公告的64-token粒度来预测当前命中数，不以重复付费请求预热缓存。

推荐 `~/.i/config/cache.json`（或 `I_CONFIG_DIR/cache.json`）：

```json
{"mode":"observe","target_hit_ratio":0.99}
```

`observe` 不修改请求体；0.99只是统计目标，不会强制达标或触发重试/预热。
此文件不会补齐模型配置或凭据，也不意味着所有自定义清单自动加载 cache hook。
`full` 已包含 cache；默认 `lean` 不自动加载 cache worker，核心仍统计 provider 用量。已有个人清单不会被更新程序自动覆盖。

## 历史保存与请求生成

会话仍使用原子 JSON 快照。当前解析/输出使用 serde_json 的稳定对象键排序，数组顺序不变。
消息文本与 Chat Completions 工具 `arguments` 字符串原样保留，不为了稳定哈希而重新解析、排序或排版字符串内部的 JSON。
HTTP 请求结构中的键顺序与服务商的模型 token 序列不是同一概念。

测试覆盖：

- 多次 JSON 快照保存/恢复后，原生 OpenAI、Anthropic 请求构造器输出字节一致。
- `lean` 组合独立 `cache` worker 及本地 HTTP fixture：
  工具循环、退出进程、改变会话文件排版、恢复后继续请求，旧 messages 前缀字节一致且 tools 不变。
- 带空格的工具参数字符串、中文和工具结果文本不会被会话排版改变。
- 修改文本或请求设置能触发本地差异诊断；统计元数据不发送给模型。

这些是离线回归，不是 DeepSeek 实测命中率。更改提示词、参考资料、工具顺序、模型或压缩历史仍可能改变前缀。
不能为了缓存而丢弃用户修改、冻结过期记忆或关闭必要的压缩。

## Thinking、图片与多轮对话

依据 [思考模式](https://api-docs.deepseek.com/zh-cn/guides/thinking_mode)、
[图像理解](https://api-docs.deepseek.com/zh-cn/guides/vision) 和
[多轮对话](https://api-docs.deepseek.com/zh-cn/guides/multi_round_chat)。以下针对原生 Chat Completions 和显式启用的 cache worker，不泛化到其他协议适配器。

- thinking 通过 API 配置 `extra_body.thinking` 透传，未显式配置时遵循服务商默认。
- 当前官方规则区分是否携带 tools：带 tools 时历史 reasoning_content 应完整回传，即使某次回答没有调用工具；不带 tools 时回传的该字段会被忽略。
- 核心保存完整 assistant 消息，保留 reasoning_content、content、tool_calls；普通请求只剔除本地 `_` 元数据。
  恢复会话或进入下一轮用户问题时，不自动删除仍保留的 assistant 消息中的推理字段。
- 正常控制台回答只打印 content，不主动展示 reasoning_content；但会话文件确实保存该字段，应按敏感历史保护。
- Chat Completions 无状态，服务商缓存不代替历史回传。
- 原生 `--image` / `view_image` 使用本地 PNG/JPEG/GIF/WebP 的 Base64 data URL，保存在 user 消息内容块中。
  工具图片保留对应 tool 文本结果，图片另附 user 消息；不把图片块直接放进 tool.content。
- 历史图片随会话保存和恢复，不因“上一轮看过”而省略。历史中保存的是当时图片字节，不在恢复时重新读取同名文件。
- 默认仍为内联图片，每次随请求发送；KV 命中不代表省去上传流量。可显式启用 [DeepSeek Files](provider-files.md)：同一作用域复用 file_id，减少上传传输，但不保证降低图片 tokens 或提高 KV 命中。缓存观察转换后的最终模型请求；附加上传不纳入模型 token/cache 统计。换传输方式、凭据或 ID 可能改变前缀。
- 推理与图片影响的输入计算仍按服务商总 usage 统计；没有提供分项字段时，不臆测“图片命中率”或“推理命中率”。
  上一轮新生成的推理属于那次输出，不因属于 thinking 就被计成输入缓存命中；下一次回传时是否计入输入以服务商规则/usage 为准。
- 压缩会替换旧片段及原始前缀。内置图片策略 keep 保留原图，describe 只保留本次摘要提取的视觉描述，omit 不保留被压缩片段的原图。
  仍保留的 assistant 消息继续保留推理字段；被摘要替换的消息不再逐字回传。不能承诺压缩后仍保持原缓存或全部细节。

新增离线回归覆盖显式 thinking enabled、首次图片输入、view_image 工具结果、工具调用及最终回答中的 reasoning_content、
进程重启后的下一轮问题，验证原图和推理内容仍在请求历史中且旧前缀不变；同时验证推理正文、图片 Base64 不进入 cache-report。
该测试验证传输/持久化，不证明真实服务商图片理解能力或缓存命中率。预算中的 image_tokens 仍只是用户配置的估计，不是服务商精确图片计量。

## 用量校验

离线配对报告先比较逐题验证结果，再比较所有运行的总成本（含失败尝试）、
请求数、耗时。仅在上述指标相同且两组所有请求均有配对用量时，才用加权缓存命中率打破平局。
向 `scripts/eval_lean_summary.mjs` 的 `reportSummary` 传入已对账记录时，
可为每条运行记录提供 `billed_usd`（含缓存折扣的美元净额，零有效）。
只要有一条提供了账单金额，就要求全部运行都有有效金额，不与参考价混算。
未提供时仅使用参考价；不会自动访问账单或把订阅折算为实际费用。
直接汇总时，同一模型、题目、重复编号下，每个方案必须恰好有一条记录。
任一方重复时，该配对不计入节省率，也不按记录顺序挑选价格。其他唯一配对仍可查看，
各方案汇总保留全部记录的费用，但整份对照不推荐优胜方案。

已有逐次运行的净额时，可离线对账。用 `shasum -a 256 REPORT.json` 获取原始 v2 报告的摘要，
在本地准备脱敏的 `INVOICE.json`（下例仅含一个模型、一题、一次重复、两组）：

```json
{
  "report_sha256": "替换为原始文件的 SHA-256",
  "total_usd_micros": 12000,
  "runs": [
    {"model":"fixture","profile":"lean-no-paging","task":"first","repeat":1,"net_usd_micros":8000},
    {"model":"fixture","profile":"lean","task":"first","repeat":1,"net_usd_micros":4000}
  ]
}
```

运行 `node scripts/reconcile_lean.mjs REPORT.json INVOICE.json`。每条金额是该次运行所有请求的
折后净额，单位为百万分之一美元；重复编号从 1 开始。只接受完整且唯一匹配的计划和准确的总额。
输出全局及各模型的对照结果，`billed_usd_per_correct_result` 为净额总和除以正确次数。
脚本不联网，也不能验证账单来源；只有月度总价或订阅额度时，不要自行分摊。
`paired.cost_basis` 标明配对成本口径。配对节省率只统计双方都答对的题；
实付金额缺失或无效时不显示实付汇总，基准费用为零时不计算节省比例。
优选结论仍计入失败尝试的费用，因此不一定与配对节省率同向。

实际命中率采用返回字段：

```
input_tokens = prompt_tokens
cache_read_tokens = prompt_cache_hit_tokens
uncached_input_tokens = prompt_tokens - prompt_cache_hit_tokens
observed_token_hit_ratio = 累计命中输入 tokens / 累计输入 tokens
```

当 `prompt_cache_miss_tokens` 存在时，必须是非负整数且满足 hit + miss = prompt_tokens。
如果同时返回 `prompt_tokens_details.cached_tokens`，必须与 hit 相等。
负数、非法类型、溢出、数值矛盾均记作未知用量，不当作0，也不继续宣称目标达成。
兼容仅返回命中字段的响应；缺失 miss 不假设其为0。已确认用量的 miss 可由总量减 hit 得到。
冷请求、重试准备记录及未收到响应的请求仍计入统计，不能只挑选命中的轮次。

## 查看前缀诊断

```sh
i --runtime cache-report -C /absolute/project
```

报告的 `recent` 条目增加：

- `request_hash`：cache hook 观察到的请求体 JSON 的 SHA-256，不保存正文。
- `prefix_diagnostic`：
  - `previous_message_prefix_preserved`：先前请求的完整消息数组仍是当前数组的前缀，且其他请求设置相同。
  - `history_changed`：旧消息前缀不再完整保留。
  - `request_settings_changed`：完整 URL 或消息数组之外的请求设置改变。
  - `no_previous_request` / `compaction_request`：没有基线或属于压缩请求。
- `uncached_input_tokens`：该响应确认的未命中输入数；用量无效时为 null。

设置变化是保守诊断，例如输出上限变化不一定改变模型输入前缀，不能等同于缓存失效。
完整请求哈希在正常追加消息时也会变化；比较前缀应看 prefix_diagnostic，而不是要求整包哈希相等。
只存哈希和计数，不把提示词、历史正文、凭据写进缓存统计；哈希不等于匿名化，已知候选内容可能通过猜测比对识别，不应对外随意分享。

`full` 把 cache 的 before_request 放在请求处理链最后。自定义清单应同样把它放在所有改写请求的 hook 之后；
否则它只能描述自己观察到的中间请求，不能代表之后被其他插件改写的最终请求。核心不会为了诊断新增传输或日志必需逻辑。
已有统计仍保留；此次请求设置指纹算法升级后，同一旧 stream 第一次可能显示一次 reset，不能将它解释为实际缓存未命中。
## 用托管 ChatGPT 验证固定长前缀

`node scripts/eval_cache_prefix.mjs --plan` 只预览测试计划，不调用模型。真实模式必须显式提供尝试预算：

```sh
node scripts/eval_cache_prefix.mjs --run "$(command -v i)" --attempt-budget 4 --report ./fresh.json
node scripts/eval_cache_prefix.mjs --run "$(command -v i)" --same-session --attempt-budget 4 --report ./continuation.json
```

第一条在同一临时工作区中新建四个会话，复用一段合成长前缀，只改短后缀。预算等于轮数，不允许重试。
跨会话模式也可加 `--turns 3 --attempt-budget 3`，与同会话模式对齐为首轮加两次续轮。
第二条在一个临时会话内最多推理三次，首轮发长前缀，后两轮只发短指令。多出的一次尝试只可用于
明确未提交推理的临时错误，在同一个模型步骤内原样重试，不重新写入用户输入。每轮最多两次尝试；
提交状态不明、尝试计数缺失或达到预算时停止。Ctrl-C 可取消退避并保留部分报告。

报告用新文件逐轮保存，区分首轮和后续轮、明确回报为零与未知用量。命中率仅按主机确认配对的
输入 token 加权；没有 `cache_paired` 标记的旧报告不能用于命中率对比。
`recorded_reference_usd` 是已知费用小计，只有区间内每轮都能计价时才显示总额 `reference_usd`。
测试不读取真实备忘、项目指令或历史会话，不改代理设置。
这是一次冒烟测试，不代表生产环境一定命中。离线回归：`node --test scripts/test_eval_cache_prefix.mjs`。

用 `node scripts/compare_cache_prefix.mjs ./fresh.json ./continuation.json` 离线对照两份报告。
只比较两边同样多的续轮，不拿不同轮数的总成本直接相减。缺样本、模型或构建不一致时不出差值；
费率快照不一致时不比较参考成本。两次独立运行不是配对实验，差值仅供描述观察结果。

报告也记录已配置的连接 worker 的二进制 SHA-256（不记录路径或凭据）。worker 缺少指纹或两份指纹
不同，不计算差值；如果评测过程中 worker 文件发生变化，则停止并保留已观测用量。
当前交互控制台每个任务都启动独立的 CLI 子进程，与脚本的续轮一样不会跨任务保留 worker；
同一任务的多个模型步骤才可能复用连接。不要把同会话评测当成跨任务复用 TCP/TLS 的实验。

### 计量与上下文校准

原生 ChatGPT 在已选账号、已验证插件、代理、模型和工具定义均未变化时，允许同一个会话跨任务和恢复后继续用服务端输入量校准预算。Web 直连也可以复用保存的计量锚点，但必须匹配连接及实际请求前缀；无法确定上游账号的 Web 中继或本地桥接保守回退。预估只用于预算保护，不代表缓存命中。

只有服务端明确报告了单图请求的图片 token 数、并且之后仍能确认请求前缀及图片完全一致时，才用该样本估算重复的同一张图。新图、未知字段和不同图片细节继续用已配置的图片估值。不通过总输入减去文本估算来推断图片账单。

CLI 和 Web 都可用 `/meter` 分看任务与自动摘要的请求数、实际报告的缓存命中及参考成本。前缀比较按请求结构给出共享项和变化位置，同实际缓存命中分开显示；默认不保存完整请求副本。

用 `node scripts/compare_request_audit.mjs before.json after.json` 离线比较已有的 CLI
`--task-report` 或 Web 审计结果。脚本只读取两个指定的本地报告，输出请求结构、
上下文预算、折叠与工具计数的差异；不会重发请求、执行工具或打印原始提示。
