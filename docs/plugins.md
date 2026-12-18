# 插件、worker 与平台契约

本页主要描述**原生桌面 NDJSON worker**。浏览器 Rust/WASM 工具插件采用另一套受限协议：
先阅读 [插件开发教程](plugin-development.md) 和 [WASM 插件参考](wasm-plugin-reference.md)。
浏览器 CORS 扩展也不是 worker 或 `.hplugin.zip` 插件。

原生插件使用单一新版协议，没有旧进程协议、旧目录发现或迁移兼容层。原生命令入口位于 `plugins/runtime/`，默认 native 构建包含该入口。独立 `i-plugins` 和 `i --runtime` 复用同一套 worker 协议。外部插件使用清单注册，不需要修改 Agent Core；内置适配器在 `plugins/catalog.rs` 的 `BUILTINS` 表登记名称和处理函数，只有需要工作区存储的适配器才调用 `.persisted()`。命令帮助、清单校验和分发共用注册表，执行前仍须通过宿主策略。核心传输/重试位于 `apps/i/src/worker.rs`、`apps/i/src/net.rs`。provider 架构见 [providers.md](providers.md)。浏览器 WASM 插件采用另一套隔离协议，参见 [WASM 插件参考](wasm-plugin-reference.md)。

## 1. 桌面清单

```json
{
  "tools": [
    {
      "name": "my_tool",
      "description": "Describe the capability and side effects",
      "parameters": {"type":"object","properties":{"text":{"type":"string"}},"required":["text"]},
      "exec": ["/absolute/path/to/worker", "mode"],
      "cwd": "/absolute/path/to/config"
    }
  ],
  "hooks": [
    {"events":["before_turn"],"exec":["/absolute/path/to/worker","mode"]}
  ]
}
```

- `exec` 是 argv 数组，不经 Shell 拼接。可执行名没有路径分隔符时按 PATH 查找，否则相对最终 cwd 解析。
- `cwd` 默认是清单目录；相对 cwd 也相对清单目录。最终目录必须存在并可规范化。
- 工具名1–64个 ASCII 字母/数字/`-`/`_`，不得重复或覆盖内置工具；参数 schema 必须为 object。
- hook 按清单顺序串联，前一个返回的完整 `data` 作为下一个输入；事件可为 `*`。
- 传给模型的 schema 只有公开名称、说明和参数，不包含 exec/cwd。
- 注册是信任决定。hook 自动执行；每个外部工具调用均需审批。

bundled 的 `i --runtime init` 创建 `config/plugins.json`（可移植选择）、`config/bindings.json`（本机 worker 替换）及 `config/builtin.json`（动态内置描述符）。独立 `i-plugins init` 保留供 core-only 使用的 `desktop.json` 静态清单。可移植选择格式：

```json
{"profile":"lean","disabled":[]}
```

`lean` 是默认清单，也是唯一的执行逻辑；选择其他清单只会更改挂载的插件。`lean-no-paging` 是评测脚本临时生成的对照组，不是可选的内置清单。独立可选清单有 `full`、`approval`、`budget`、`compact`、`cache`、`responses`、`responses-budget`、`responses-compact`、`memory`、`search`、`skills`、`web`。`budget` / `responses-budget` 只计量预算，`compact` / `responses-compact` 另外启用压缩。

### 默认 lean Harness

参见[上下文、图片与输出引用](lean-context.md)、[Meter 和请求体审计](lean-meter.md)
及[三组对照与默认值依据](lean-abc.md)。

动态内置安装默认使用 `lean`。旧安装若显式选择了已移除的清单，需要把 `config/plugins.json`
的 `profile` 改为 `lean`；若 `config.json` 仍指向静态 `desktop.json`，先备份并切到
动态 `builtin.json`，保留原模型、连接和会话。也可以用 `i --runtime manifest lean` 生成独立清单。

- 不主动注入 Memory / Skills，不按周期生成摘要或额外反思。原生端已配置上下文预算时，接近上限先折叠
  旧工具批次，再折叠较早的长助手独立回复。自动折叠跳过已被整段折叠覆盖的消息，
  不重复计算节省量；保留最近两个可见回复和工具失败结果。工具批次折叠最多保存 1024 条。
  默认保留本轮最近两批工具输出；仍超硬预算且允许读回原文时，先折叠倒数第二批，再按需折叠
  最后一批。此兜底跳过显式展开、历史回读和归档回读结果。通过预算检查后继续下一步，不重放工具。
  仍超限时执行[硬预算与摘要兜底](compaction.md)，可用 `budget.auto_summary: false` 关闭。状态栏 `Ctx ~%` 表示估算输入占
  可用输入预算的比例（已扣除输出预留和安全余量）。`budget.fold_old_outputs: false` 可禁用
  旧工具输出自动折叠，`budget.fold_old_replies: false` 单独关闭旧回复折叠；显式挂载的摘要插件
  继续走自身策略。未配置时不猜测窗口大小。
  折叠触发线只决定何时尝试折叠；工具输出按硬预算的剩余空间分配，不会在触发线上归零。
- 终端首轮提供 `read/list/glob`，默认延迟加载 `write/search/download`。模型调用
  `runtime_status({"file_tools":true})` 后，后续请求在原内置工具列表末尾追加这三项定义，不改变授权。
  普通插件清单可设置 `defer_file_tools: false` 保持全量；非交互单次任务默认全量，Web 保留文件工具。
- `read_tool_output` 可传 `ranges` 一次读取最多 8 段，`tail:true` 从末尾读取。
  `view_image` 支持 `crop:[x,y,width,height]` 和 `max_side`，不改动原图。
- `context_history` 的 `sizes` 按估算大小列出消息，`batch` 支持 `preview:true` 预览而不提交。
  `batch` 接受 1–16 个折叠/恢复动作，例如
  `{"action":"batch","operations":[{"action":"fold_image","id":"1:0"},{"action":"unfold_reply","index":3}]}`。
  按顺序在临时视图中处理；单项被拒绝、参数无效或最终视图超过已配置的硬预算都不会提交更改。
  返回的估算不包含本次工具结果本身，下一次模型请求仍需通过预算检查。
- `runtime_status` 默认只提供执行环境、上下文概况和本任务用量与限额，不重复发送完整诊断。
  CLI 和 Web 都将 `{"meter":false}` 视为默认查询。可用的布尔参数传 `false` 等同省略；
  `file_tools` 只在启用文件工具延迟加载时可用，不能和 `meter` 同时设为 `true`。
  需要图片计数、前缀变化等信息时用 `runtime_status({"meter":true})`。未报告的数字为
  `null`。短工具输出直接进入会话；长输出或受预算裁剪的文本只给预览，并在有持久会话时按工具批次
  归档。归档不是模型历史，不会自动重新发送。`read_tool_output` 默认每页 3 KiB，可指定字节偏移和页长（4–8192 字节）。
  空间不足时，原生端保留完整的归档引用并缩短预览；读取分页也按实际 JSON 大小缩短，
  仍返回可继续读取的字节偏移。若连引用都无法放入上下文，发请求前的硬上限检查仍会阻止提交。
  持久归档 ID 在恢复该会话后仍有效；未保存会话和临时网页工作区仍使用任务内分页。
  Shell 长输出在已完整保留且预览预算足够时同时展示状态和末尾诊断，省略处标有字节偏移。
  同一任务内再次执行得到完全相同的长结果且可复用同一 ID 时，只返回引用，不重复发送预览；
  工具仍执行并遵守审批。持久归档可用 `context_history({"action":"search_outputs","id":"…","query":"…"})`
  从给定字节偏移搜索到已保留内容末尾，每次最多返回 6 个匹配，有更多匹配才返回非空 `next_offset`。
- `context_history` 可搜索当前会话的用户文本、按消息索引分段读取原始入档文本，也可列出、折叠和展开
  已完成工具批次。折叠只改变请求视图，不删除用户消息、不改写入档文本，也不重放工具；折叠决定随
  会话保存，恢复会话时沿用。`context_history outputs` 查找当前会话的归档 ID。
  用户可用 `/history [--assistant|--tool] [QUERY]` 搜索入档文本，用 `/outputs [ID [OFFSET]]` 查看归档。
  已有工具的采集上限不变；未被工具采集的字节和未完成的流不归档。文件副本和图片不进入文本归档。
  归档每批最多 8 MiB / 64 项，桌面端每会话归档最多 128 MiB / 4096 个文件，主会话检查点仍为 64 MiB。
  小输出可共用归档文件；任一归档配额达到 80% 时，逐批对较旧的输出做 Zstd 无损压缩，保留最近两个文件不压缩。
  原有 ID、字节偏移和模型上下文不变。旧版程序无法读取压缩后的归档，请先升级再恢复。
  写入失败不删除旧记录，也不替换上一个有效检查点。检查点区分等待批准、执行中和已完成；
  等待批准时强退的调用明确标记为未执行，任何情况下都不重用旧批准或自动重放。
  强制退出可能丢失尚未提交批次的全文。
  桌面归档是会话文件旁的私有 `.outputs` 目录，移动会话时要一起移动；Web 使用独立的本地 IndexedDB 存储。
  Web 的分页索引只读归档元数据；查看一条输出时才加载其正文。旧版归档通过数据库升级保留原内容。
  原生会话使用 JSON 快照和同目录的 `.journal-<generation>` 增量日志；搬移或备份会话时须保留
  快照、它引用的日志和 `.outputs` 目录。`i --sessions show --session PATH` 返回合并后的
  消息历史；直接看 JSON 文件只会看到最近一次快照。旧版无日志的会话会在下次保存时迁移。
  工具状态和新增消息追加写入；日志达到约 4 MiB 或 128 条时，在安全边界原子发布新快照。
  从完整写入的记录恢复；仅忽略最后一条未写完的记录，发现完整记录损坏则报错。
  原生检查点可用 `cargo test --locked --profile min-size --bin i measure_session_checkpoints_and_recovery -- --ignored --nocapture`
  测量追加与整份写入的字节数和提交、恢复延迟，不发模型请求。

- Shell 仍未隔离。lean 在 `auto` / `--yolo` 下默认也要求逐次确认原生 Shell；
  显式启动参数 `--allow-unsandboxed-shell` 仅取消本次启动的默认确认，不覆盖显式审批策略。确认允许的是
  本次完整命令，不是路径或系统级权限限制。不要把此清单当沙箱。
- lean 的原生 HTTP 推理只为明确的连接建立失败做退避；收到 HTTP 响应或提交状态未知时
  不重发。等待期间可按 Esc 取消。
- 纯 Web/WASM 默认使用精简提示、独立环境说明和上述上下文工具，不提供本地 Shell。
  可在 Web 设置的 Harness controls 配置 `context_budget`（如
  `{"context_window":500000,"image_tokens":8192}`）；保存时将窗口绑定到当前连接和模型，切换后
  不沿用旧值。也可直接写 `{"connections":{"direct:openai:https://example.com/v1":{"my-model":500000}}}`。
  计量为保守字节估算，不是服务商精确 tokenizer。未配置时窗口余量未知。Web 不直接扫描原生 Skills 目录。
  原生与 Web 共用折叠触发线、硬预算及工具输出分配规则；Web 同样支持
  `fold_old_outputs`、`fold_old_replies`、`pressure_percent`、`compact_ratio`、`safety_ratio` 和 `tool_output_ratio`。
  原生可用 `/model status` 看当前连接及配置窗口，运行时区分正常、触发折叠、硬上限和未知。
  `/model capabilities` 查看[声明、行为评测和本地统计](model-capabilities.md)；`/model check` 仅刷新目录，不调用推理。

### 原生会话维护

```sh
i --sessions backup --session-name work --session-bundle /path/to/work-backup
i --sessions restore --session-name work-restored --session-bundle /path/to/work-backup
i --clean-disk
i --clean-disk --cleanup-age-hours 72 --cleanup-keep-mib 256
i --clean-disk --apply-cleanup
```

备份目录必须不存在。备份在会话锁下合并快照和日志，携带折叠状态、归档正文和 SHA-256 清单。
恢复会先验证再导入一个新会话，不覆盖已有会话，不复用待审批状态。命令用的是校验和，不是签名；
备份未加密，只应放在受保护的位置。不包含工作区文件或独立的连接凭据。
用 `--session PATH` 可以备份或恢复任意显式指定的会话文件。

清理只检查当前工作区管理的会话目录，默认预览。按快照与日志、图片、工具输出分别显示保留字节；附件占比过半时提示先检查和备份。候选仅包括超过 24 小时、且仍能核实存在
有效当前快照和日志的非活动日志代。应用前再次确认，并逐个获取会话锁、复核文件。
`--cleanup-age-hours` 可提高最低年龄（至少 24 小时）。`--cleanup-keep-mib` 仅针对符合条件的旧日志，
优先清理最旧的文件，直到剩余候选不超过指定容量。确认时请保留预览所用的选项，并追加 `--apply-cleanup`。
不删除会话、工具归档、孤立日志、工作区文件或系统缓存。在没有可安全回收的日志时，释放空间为零。

### 任务卡和按需验收（原生端）

任务卡是用户维护的短记录，不是自动摘要。可在新会话开始前设置，也可在已有会话中替换：

```json
{
  "goal": "修复导入时的重复记录",
  "constraints": ["保持现有 API 格式"],
  "done_when": ["新增回归用例通过"],
  "next": ["验证重复导入同一个文件"],
  "evidence": ["tests/import.rs"]
}
```

```sh
i --task-card set --session-name work --task-card-file ./task-card.json
i --task-card show --session-name work
i --task-card clear --session-name work
```

只要求 `goal`，其余字段可省略，整张卡不超过 8 KiB。任务卡随会话备份恢复，启动时作为上下文提供给模型，
不自动读取证据文件、不授予工具权限，也不会覆盖用户更新的明确指令。模型可提出修改建议，不会自动改写任务卡。

原生控制台可用 `/task` 查看、`/task set FILE` 载入上述 JSON（相对当前工作区）、`/task clear` 清除。
`/resume` 同时显示任务卡和已有的恢复提示，不会自动发起续轮。任务卡的下一步由用户维护，
工具结果和中断状态来自检查点；上一轮验收不等于任务卡整体完成。

用 `/meter` 区分上一条已收到的服务商用量和最近一次上下文估算。启用上下文预算后，
底栏标明字节估算或真实用量加增量估算。图片列的是仍参与请求的图片块数和未校准部分的每张预算，
不是计费值。托管 ChatGPT 仅在同一任务内、模型、请求设置、代理和历史前缀都匹配时才使用实测锚点；
新任务、前缀变化或用量缺失时回退本地估算。不会为计量额外发模型请求。

验收是独立开关，只在显式传入 `--verify ./verify.json` 时执行：

```json
{
  "repair_attempts": 1,
  "checks": [
    {"kind": "file_exists", "path": "report.json"},
    {"kind": "file_contains", "path": "report.json", "text": "total"},
    {"kind": "command", "argv": ["cargo", "test"], "timeout_seconds": 120}
  ]
}
```

```sh
i --session-name work --verify ./verify.json "继续当前任务"
```

只检查模型提出完成后的产物，不指定中间步骤。命令用 argv 运行，不经 Shell 解释；仍遵循 Shell 的宿主策略和逐次审批。
默认不把命令输出发给模型，需要时可对该检查设置 `"share_output":true`，只取有限诊断。
修复次数默认 0、最多 2，且计入原有请求和步数预算；拒绝或超时不自动重试。
验收失败以非零状态结束；中断留下待验收状态，恢复时不会自动执行遗留检查。

Web 可显式对单个任务启用验收：在输入框第一行填写 `/verify JSON_PLAN`，下一行开始写任务。
例如：

```text
/verify {"repair_attempts":1,"checks":[{"kind":"file_exists","path":"result.json"},{"kind":"json_schema","path":"result.json","schema":{"type":"object","properties":{"total":{"type":"integer"}},"required":["total"],"additionalProperties":false}}]}
把合计写入 result.json。
```

Web 只读当前浏览器工作区内的文件，不访问 `/tmp`，也不启动任何原生进程。JSON 检查只支持
顶层对象、属性的基本类型、`required` 和 `additionalProperties`；不接受嵌套 schema、远程引用或脚本。
最终答复先做检查，不通过只反馈差异，不回传产物原文。最多 2 次显式配置的修复，
仍受同一任务的请求和步数限额约束。检查本身不发模型请求，也不会授予写文件权限。
嵌入端可直接调用 `BrowserAgent.run_verified(task, imagesJson, planJson)`。

### 工作区约定与交接（原生端）

启动任务时仅加载 `-C` 所选根目录的普通文件 `AGENTS.md`，最多读取前 8 KiB，不向上搜索或自动遍历子目录。
这些是工作区约定而不是操作授权；可用 `--no-project-instructions` 跳过。符号链接和无效文本不加载。

```sh
i --handoff-dir ./review-handoff --handoff-file AGENTS.md --handoff-file docs/project.md
i --handoff-dir ./task-handoff --session-name work --handoff-card --handoff-file docs/results.md
i --handoff-check ./task-handoff
```

交接目录含说明、文件清单及 SHA-256 校验和，可交给其它工具按需读取。默认不带任务卡、完整会话、
工具归档或登录信息；只有指定 `--handoff-card` 才带任务卡。最多选 16 个工作区内的普通文件，
每个 4 MiB、总量 16 MiB，不跟随符号链接，不自动执行或导入。选定文件仍可能含敏感内容，分享前要检查。
`--handoff-check` 只读校验格式、目录清单、SHA-256 和可选任务卡。缺失、多余、篡改或符号链接成员均拒绝。
校验和只能检查包内一致性，不能证明来源、内容可信或无敏感信息。

#### 记忆的共享边界

[Interoperable Context 联名信](https://interoperable-context.org/letter) 鼓励用户选择要复用的资料，
并不要求把对话、记忆或个性化默认同步到不同代理。

- **原始会话和工具输出**是私有恢复数据：按会话保存、折叠、查阅；用户显式操作时才备份。它们不是交接包内容。
- **当前目标和验收条件**写进用户维护的任务卡。只在明确选择 `--handoff-card` 时放进交接包。
- **项目共用知识**写进项目文档、`AGENTS.md` 和经过审阅的 Skills，由用户选定要交接的文件；共享不代表授予权限。
- **个人偏好和长期记忆**与项目知识分开。Lean 默认不加载可选的工作区 Memory 插件，也不跨应用自动同步。
  原生端提供按工作区隔离的私有备忘，须由用户明确保存；不会自动从对话学习。见下方命令。

本地存储不是“永不出机”：当用户选用远程模型时，任务所需的上下文仍会随请求发送给该模型。
交接包和会话备份也未加密，使用前应检查内容和存放位置。

```sh
i --memory add --memory-title "提交习惯" --memory-file ./preference.txt
i --memory list
i --memory show --memory-id ID
i --use-memory ID "检查这次修改"
i --memory delete --memory-id ID
```

新增会显示预览；新增和删除均单独确认，不受 `--yolo` 影响。列表只显示标题、ID、大小和时间，
单条最多 4 KiB。用 `--use-memory` 逐条选择，最多四条且总上下文不超过 8 KiB。备忘正文只作为
当次任务的用户级请求上下文（包括同一任务中的工具后续请求），不自动写进会话、备份、交接包或任务报告。
终端用 `/memory` 选标题，或 `/memory use ID [ID ...]`；`/memory clear` 或 Esc 可移除。Web 的
`/memory` 可在已保存的工作区创建、删除和勾选备忘，输入区显示标题与发送目标；网页备忘仅存在当前浏览器，
不和原生备忘同步。选用只对下一次普通任务生效，不进入排队或草稿存档；切换会话或模型连接后须重新选择。

删除只能移除本地备忘，不能撤回已发出的请求。模型复述的文字仍是正常会话输出，可能留在历史或本地备份中。
原生交接从不自动导出对话；如果会话曾选用私有备忘，从该会话导出任务卡需要先审阅，再显式加
`--handoff-allow-private-card`。Web 交接只发送手工填写的文字，从用过私有备忘的会话提交时会再确认。
手工选入交接的文件、手动复制的回答不属于自动脱敏范围。

如不希望模型复述的内容进入本地会话，可用原生单任务命令：

```sh
i --session-name work --private-turn --use-memory ID
```

在出现的提示符输入任务，可避免把正文放进 Shell 命令历史。该轮读取已有会话和任务卡作为上下文，
但不更新本地会话、输入历史或工具输出归档；普通的下一轮不会继承本轮消息。仍会发送请求给所选模型，
也仍可能显示在终端滚屏、被系统录屏或由受信任的供应商/工具记录。授权的文件修改和外部操作照常生效，
不要把此选项当作沙箱。该开关是原生单任务选项，不适用于 Web 或整个交互控制台。

可用 `scripts/eval_private_memory.mjs` 验证这些边界。脚本用随机生成的假备忘，不读取已有备忘：

```sh
node scripts/eval_private_memory.mjs --plan i
node scripts/eval_private_memory.mjs --local "$(command -v i)"
node scripts/eval_private_memory.mjs --run "$(command -v i)" 3
```

前两种不连接模型。真实模式使用当前 ChatGPT 连接和随机临时工作区，最多三次请求、不开推理重试。
测试分别检查：不选择备忘、明确选择但只输出公开标签、在同一会话下一轮不选择。
已有默认不选用的测试证据时，可将末尾的 `3` 改为 `2`，只跑同会话的两步验证。
私有证明码和存档分开断言，测试结束会删除合成备忘，不改已有备忘。
真实请求的连接错误记为不可判定，不算断言失败，不追加请求。测试报告按已知用量汇总加权缓存命中率和参考成本。
原生集成测试和 Web 浏览器测试直接检查本地模拟模型收到的请求体，无需调用远程模型。

### 请求和费用参考

原生端可加 `--task-report ./task-report.json` 写一份本地报告。报告记录供应商实际回报的用量及费用覆盖，
以及投影后、供应商转换前的输入构成：系统文本、当前输入、历史和工具输出。
构成记录全任务合计和前 32 次请求的字节数，并提供按每 4 字节一个 token 粗估的合计
（不含图片、工具定义和协议开销），不保存原文；
精确用量仍以供应商回报为准。
报告的 `http_body_samples` 另外采集前 32 个实际构造的 HTTP JSON 请求体；包含总字节数、工具
schema、系统指令、当前输入、历史及工具结果的 JSON 字节数，以及与上一样本相同的前导输入项数。
浏览器嵌入端可用 `set_request_audit(true)` 订阅 `request_audit` 本地事件。
它们只记录数字和相同/变化状态，不导出正文、指纹或凭据。首样本没有参照；
按输入项逐项比较，旧样本缺失的部分视为未知。这不等于服务商的 token 或缓存命中。浏览器记录客户端 HTTP 请求，
不假定中继未转换；旧版或不支持该能力的原生 worker、未完成的 ChatGPT 请求可能没有请求体样本。
配置了真正的步数、请求或参考费用上限时，模型会看到稳定的一行限额说明；未配置则不人为加上步数限制。
模型可按需调用 `runtime_status({"meter":true})`。只有上下文进入更高压力档（默认 60/75/85/95% 可用容量）、
请求只剩最后 1 次或参考费用达到限额的 80% 时，下一次工具后请求才附加临时 Meter。
它不写进工具结果、历史或系统提示。连续三次相同的只读参数和输出会触发一次提示；
原生插件清单或 BrowserConfig 设置 `"read_hints": false` 可关闭。
宿主可以通过 `Run::set_advisor` 替换提示器，提示器不参与审批、执行或结果改写。
原生终端使用 `/approval` 设置审批策略，不再解析 `/mode` 别名。
未知指标省略，部分缓存数据标注 partial，费用仅在全部请求都有定价时显示。
报告另按模型流程、工具、审批等待、退避、落盘、验收和其他阶段拆分本地耗时。嵌套阶段不重复计时。
费率已配置时，参考费用拆成未缓存输入、缓存读取、输出和缓存写入；未知用量不计为零。
缓存命中率按有可比较用量的响应合计 `缓存读取 token / 总输入 token`，部分覆盖时标注样本数。
工具部分统计输出原文及进入会话的字节数、最大一项、重复的只读参数模式以及折叠次数。
字节数不是 token 数，重复也不一定是浪费；报告不记录工具参数、正文、凭据或对话，也不触发额外请求。

### 阻塞报告与单次 Shell 超时

原生 `--task-report` 的 `blockers` 分为宿主观测（`host`）、模型自报（`model`）和终止原因
（`terminal`）。工具被拒绝但后来完成任务时，拒绝仍在 `host` 中，`terminal` 则为空。
提交前失败和提交状态未知是不同类别；分类不改变重试策略，也不授权重放。离线审计按类别汇总，
旧报告没有此字段不算作「没有发生阻塞」。

```sh
i --task-report ./run-report.json --report-blockers "完成任务；有阻塞时记录类别"
```

只有显式启用 `--report-blockers` 才向原生模型提供 `report_blocker`。Web 可在高级 Harness JSON 中加入
`"report_blockers": true`，结果显示在本地会话记录。工具只接受有限类别，不接收原文、密码或路径，
每任务最多记录 16 次；调用本身不执行操作、不给权限，也不停止或自行重启任务。

原生模型可在 `shell` 调用中提供 `timeout_seconds`（1–86400 的整数）。两端均未指定时默认 120 秒。
显式指定的正数 `--timeout` 是硬上限；设为 0 时只采用工具指定的时限。超时后部分输出和诊断提示交回模型，不重放命令。默认审批、Esc 取消和
进程组清理保持原样，浏览器端仍不提供 Shell。

原生 API 配置的 `resources`，或网页设置中的同名 JSON，可以限制每任务的逻辑模型请求数：

```json
{
  "resources": {
    "max_requests": 32,
    "max_estimated_usd": 0.25,
    "rates": {
      "fixture-model": {"input": 2, "cached": 0.1, "output": 10}
    }
  }
}
```

`Req` 统计逻辑请求，不把连接建立失败的退避重算为推理。费率按模型精确匹配，单位为每百万 token 的美元；
`Est.` 用服务商回报的输入、缓存输入和输出估算，不是订阅账单。`Priced n/m` 表示
已计价的逻辑请求数，`Soft cap` 表示美元软预算。Anthropic 返回缓存创建用量时还需
`cache_write` 费率。估算费用阈值只在**下一次**请求前检查，不保证单次请求不会超出；缺少用量或费率时
不会猜成本，开启估算费用阈值的任务若已产生无法计价的请求，会挡住后续请求。未配置请求上限时沿用原有步数策略。

### Skills 休眠

原生端 `/skills [--all] [QUERY]` 可搜索技能目录。默认五次已完成任务未使用的已发现技能从活跃列表
隐藏；`skill_list` 的 `include_dormant:true` 或 `/skills --all` 仍能找到。显式读取或技能内容更新会让它
恢复活跃。只记录使用状态，不删除 `SKILL.md`、不自动执行技能，不从历史提示提拔长期规则。
`skills.json` 的 `dormant_after_tasks` 可调整次数，设为 0 关闭。

原生 Lean 默认使用三个专用工具。如只想试用「发现＋通用读取」，在原生配置目录的
`plugins.json` 中加入 `"skills_access": "discovery"`（保留已有字段），然后重启 `i` 控制台。
该模式只向模型暴露 `skill_list`，返回工作区内的相对 `workspace_path`，正文和附件由通用 `read`
读取，仍受原有文件路径和审批约束。工作区外的 Skill 不参与这种发现；如需外部 Skill
或自定义 Skills worker，请保留默认 `dedicated`。发现模式不会把通用读取记成 Skills 使用，
因此不应用或更新休眠账本。删去此字段或改回 `"skills_access": "dedicated"` 即可恢复。
这个选项只影响生成的原生 Lean 清单，不改变 Web 或显式提供的自定义清单。

### A/B 评测

`smoke` 是两个短检索任务；`hard` 有长日志归因（`incident`）、跨文件对账（`ledger`）、会话
恢复推演（`recovery`）、跨平台配置合并（`config-merge`）、构建调度（`build-schedule`）、
缓存用量对账（`usage-audit`）。难题由固定 JSON 答案判分，不按 token 数猜测成功。

```sh
cargo build --bin i --features bundled
node scripts/eval_lean.mjs --plan target/debug/i gpt-5.6-luna --suite hard --only incident
node scripts/eval_lean.mjs --run target/debug/i gpt-5.6-luna --suite hard --only incident --max-requests 24
```

`--plan` 不启动 `i`、不联网。运行时使用当前 ChatGPT 的模型作为第一模型，与指定模型分别跑
`lean-no-paging` / `lean`；轮换哪个清单先跑。单个难题默认每格最多 6 步，最多 24 请求；
六个难题、两模型合计上限 144，需要显式 `--max-requests 144`。可用 `--steps`、`--repeats` 调整，
超出预算在启动前拒绝。使用独立合成工作区、禁用宿主重试、禁止 Shell 和文件修改；连接错误
与答错分开记录。脚本输出本地报告路径。这是只读对照，会占用模型额度，但不承诺固定费用。
只比较指定模型的两套清单时加 `--single-model`；例如单个难题每组 10 步，预算上限为 20 次。
多个指定任务可用 `--only incident,ledger`。加 `--rates scripts/eval_lean_rates.json` 会把已报告的
未缓存输入、缓存输入和输出按指定费率分别估算；费率文件是评测用参考快照，不是 ChatGPT 实扣。
评测读取每次运行的结构化 `--task-report`，不从终端日志推断 token 或费用。汇总列出 token 字段、
已计价响应和请求的覆盖情况。每组的 `recorded_api_equivalent_usd` 是已知费用小计；
只有所有运行和请求都能计价时，才显示 `total_api_equivalent_usd`，包含失败和未完成任务。
`usd_per_correct_result` 用这个总额除以答对题数，零题答对或成本未知时为 null。
按缓存命中、明确为零和未知划分的 `cache_observations` 子组也使用同一口径。
`total_cache_read_discount_usd` 是主机按普通输入与缓存读取价差计算的金额，可能为负，
缺少记录时为 null。总价已按缓存价格计算，不要再减一次；该价差不包含缓存写入费用。
`total_breakdown_usd` 分列未缓存输入、缓存读取、缓存写入和输出；图片输入属于输入的一部分，
不重复收费。缺失分项时不推算，分项与总额冲突时拒绝报告。
配对成本只纳入两边都答对、且两边每次请求都能计价的用例。任务成功但计量文件缺失或无效时，
停止继续请求，并保留已完成的部分报告。

`lean-no-paging` 保留 `lean` 的精简提示、状态查询和历史折叠，但不分页，也不暴露
`read_tool_output`。同一题的两组用相同文件和工作目录，但各自从新会话开始。

报告中的 `decision` 是这批样本的比较结果，不用于自动切换配置或推断统计显著性：

1. 先按模型、题目和重复轮次逐对比较验收结果。`improvements` 和 `regressions` 都非空时，
   标为 `quality_tradeoff`，不给出优胜方。步数耗尽算未完成；计划未跑完、配对不全、
   运行异常或两组均未答对任何题时，不推荐优胜方。
2. 验收结果一致时，比较包含错误和步数耗尽在内的全部请求参考总成本。缓存折扣只计一次，
   计价不全就停止比较。它不是订阅账单；`paired.candidate_savings_ratio` 仅解释双方均正确的子集。
3. 总成本相同时比较请求总数，再比较执行耗时（不含评测脚本读取会话和判分）。
   缓存命中率只用于诊断，不打破平局。

`--suite runtime-ab --baseline-binary OLD` 对比两个构建版本而不是切换分页策略。
两边共用新版的 Lean 清单和只读审批钩子，按题交替先后顺序，用独立的合成会话。
归档题要求检索到指定事件；对账题要求实际调用无参 `runtime_status` 并返回正确的环境和净额。
报告记录两个二进制的 SHA-256。如下只生成计划；换成 `--run` 才会发出真实请求。

```sh
node scripts/eval_lean.mjs --plan NEW gpt-5.6-luna --suite runtime-ab --baseline-binary OLD --steps 6 --max-requests 48 --rates scripts/eval_lean_rates.json
node scripts/eval_lean.mjs --plan NEW deepseek-flash --suite runtime-ab --baseline-binary OLD --deepseek --single-model --steps 6 --max-requests 24 --rates scripts/eval_lean_rates.json
```

DeepSeek 仅使用环境变量 `DEEPSEEK_API_KEY`，固定官方 API、关闭 thinking。
示例费率为 Flash 低峰期美元参考价，高峰时请用相应的 `--rates` 文件。

`--suite exact-sum` 固定同一个构建和同一道合成对账题，比较普通只读组 `plain` 与
`optional-sum`。后者额外提供一个仅限评测的 `sum_ints`，由模型决定是否调用。
它只接受 1–128 个安全整数，用 BigInt 求和，不允许执行任意表达式，也不会放开 Shell 或写权限。
两组使用相同题面、独立会话，交替先后顺序，关闭网络重试。下面只生成计划，不发请求：

```sh
node scripts/eval_lean.mjs --plan target/debug/i gpt-5.6-luna --suite exact-sum --repeats 3 --steps 6 --max-requests 72 --rates scripts/eval_lean_rates.json
node scripts/eval_lean.mjs --plan target/debug/i deepseek-flash --single-model --deepseek --suite exact-sum --repeats 3 --steps 6 --max-requests 36 --rates scripts/eval_lean_rates.json
```

按整题验收，不因调用工具加分。`evidence` 单列 JSON 格式、金额、环境查询证据和求和次数。
只有一次可验证的求和时，`sum_arithmetic_correct` 对照实参复算工具结果，
`sum_inputs_match_net` 对照正确净额；净额相同不保证每条记录都选对。
多次求和可能是分组小计，这两项不作推断。未调用工具时，不把成本变化归功于计算能力。
ChatGPT 使用已绑定的插件，报告记录可获取的 worker 摘要。审计按阶段统计前缀变化；
`http_body_coverage.samples` 为 0 时，主机侧的追加记录不能证明最终 HTTP 请求前缀稳定。

#### 可选脚本和输出输入

原生 CLI 不新增 Python、Node 两套执行器。使用现有 `shell` 和本机已安装的解释器。
清单显式启用 `"shell_output_inputs":true` 时，`shell` 才暴露 `output_ids`，一次可将
1–4 个归档或任务内输出按 `{id:text}` 作为标准输入传给脚本。没有此参数则不提供这些数据。
这不是沙箱；脚本仍使用原有 Shell 执行、取消及授权流程。不要拼接原文到命令行。

外部工具也可显式声明 `"archive_inputs":true`，通过 `files[].output_id` 获取
`data.inputs`。宿主分别检查目标工具、各个文件的 `read` 及各 ID 的
`read_tool_output` 权限。重复 ID 只加载一次，合计不超过 8 MiB，不接受不完整的留存条目。
采集时截断的 Shell 输出不是原始文件。私密轮次、分享任务和关闭分页时隐藏这两种绑定。
独立 Web WASM 不启动本机进程。可选[只读 SQLite 插件和脚本示例](../plugins/script/README.md)
在插件侧限制文件白名单和查询资源，默认不挂载。

#### 可选只读 SQL 对照

`--suite ledger-sql` 使用同一份合成 CSV 和同一题面。普通组 `plain` 可以读取文件，
`optional-sql` 额外提供 `query_sql({sql})`，由模型决定是查明细还是写一条聚合查询。
没有预置对账 SQL，也不要求调用工具才能得分。此组不安装到默认 Lean，不接触用户数据库。

```sh
node scripts/eval_lean.mjs --plan target/debug/i gpt-5.6-luna --suite ledger-sql --repeats 3 --steps 6 --max-requests 72 --rates scripts/eval_lean_rates.json
node scripts/eval_lean.mjs --plan target/debug/i deepseek-flash --single-model --deepseek --suite ledger-sql --repeats 3 --steps 6 --max-requests 36 --rates scripts/eval_lean_rates.json
```

- `--run` 在发模型请求前用本机 Python 3.11+ 和 SQLite 做预检；缺少限额支持时两组都不跑。
  每次查询启动独立进程，只加载内置样例；模型只提交 SQL，不能指定文件路径或数据库连接。
  仅允许单条只读 SELECT（含 WITH）、受限函数和表访问。限制为 4096 字节 SQL、约 25 万条
  SQLite VM 指令、16 MiB SQLite 堆、3 秒进程时间，结果至多 64 行、32 列、16 KiB。
  这是合成数据评测器，不是执行通用脚本或处理生产数据库的沙箱。
- 两组都必须有成功的默认环境查询，且按题意只交付正确的 JSON。附带解释或 Markdown 围栏
  不算完成，用 `fields_correct` 区分字段正确但格式不合格的情况；与 `exact-sum` 的宽松格式
  判分不同，不跨轮直接比较通过率。
- `sql_calls` 和 `sql_successes` 分别统计尝试次数和得到合法结构化结果的次数。
  `sql_named_totals_correct` 只检查最后一次同时返回 `net_cents` 和 `accepted` 的单行查询；
  查明细或使用其他别名时可能为 `null`，不表示 SQL 失败。单次查询成功也不代表对账正确。

`--suite artifact` 对比文件存在验收开关，两边都以实际产物内容评分，只允许写各自合成工作区里的
`artifact.json`。 `--suite toolset-smoke` 对比可选 Skills schema 的暴露开销；它没有技能任务，
不能据此删除生产能力。这些对照清单只在评测中生成，不增加生产 Harness。
浏览器可用 `node scripts/eval_web_harness.mjs target/debug/i 16 MODEL1 MODEL2`
按显式请求上限测试已配置的 ChatGPT 本地连接、拒绝错误产物、修复和 Meter。
Web 的 `summary` 使用与 CLI 相同的计量逻辑，汇总已执行的轮次。每轮的
`accounting_verified` 表示浏览器转发的 POST 数量与运行时逻辑请求数一致，
不表示上游已计费。计量缺失或不一致时中止后续模型评测，保留已有结果。
在 `--expect-limit-stop` 模式下，成功表示验证了按预算停止，不代表产物正确。
离线测试可用 `node --test scripts/test_eval_web_harness.mjs`，只启动本地模拟连接。

另有两组可单独复测的对照：

- `attempt-recovery`：两边从相同的合成历史启动新进程。只给实验组的检查点加入整段尝试折叠，
  禁用自动折叠；实验组必须从对应索引读取原文并答对，不能只凭折叠笔记或猜中答案。
- `skill-required`：只加载合成工作区内的 Skills。包括基础导入、同名新旧流程的选择，以及多份附件约束的对账。
  两边都需先发现正确的 Skill；对照组用专用加载工具，实验组只暴露目录查询并通过工作区读取正文和附件。
  答案正确但读取了错误版本或漏读必需附件，不计通过。

```sh
node scripts/eval_lean.mjs --plan target/debug/i MODEL --single-model --suite attempt-recovery --max-requests 12
node scripts/eval_lean.mjs --plan target/debug/i MODEL --single-model --suite skill-required --only effective-inventory,settlement-references --max-requests 24
node scripts/audit_lean.mjs /path/to/report.json
```

将 `--plan` 换成 `--run` 才会发送请求，两组都要求显式指定请求上限。新 A/B 报告内含 `audit`；
也可对旧 A/B 报告及其同目录计量文件、或单独的 `--task-report` 离线分析。报告分开统计首轮和续轮、
工具 schema、输入前缀、重复读取和费用覆盖率，不输出请求正文，不把缺测算成零。

`long-session` 从同一合成会话快照启动两组，固定工具输出分页并关闭工具批次自动折叠，
只切换旧回复折叠。必须正确使用早期用户约束、找回旧回复中的验证码，并结合新文件算出结果。
报告记录实际触发的折叠次数；它使用合成窗口阈值，不把阈值当作服务商的真实模型规格。
另有 `long-session-stress`：从带多工具批次、已完成的长工具结果及待审批项的会话快照恢复。
报告保存可执行文件、评测控制项、清单和用例的 SHA-256。缓存命中率只用同时报告输入和缓存 token
的响应加权计算。部分响应报告了零、其余未知时，整次运行不标为零命中；
评测不能清空或强制预热外部服务的缓存，因此不把“报告为零”等同于已控制的冷缓存实验。

```sh
node scripts/eval_lean.mjs --plan target/debug/i gpt-5.6-luna --suite long-session \
  --steps 6 --max-requests 48 --rates scripts/eval_lean_rates.json
```

```sh
node scripts/eval_lean.mjs --plan target/debug/i gpt-5.6-luna --single-model \
  --suite hard --only incident,build-schedule \
  --steps 10 --max-requests 40 --rates scripts/eval_lean_rates.json
```

`glob/search` 是跨平台内置工具；原生内置清单不再重复注册外部 `search/find_files`，`search` 清单也不额外注册工具。旧静态清单需重新生成，自定义同名条目需移除；新的 `search` 用 `pattern`，批量读写接口见[文件工具](file-tools.md)。

`i --runtime manifest PROFILE` 使用当前程序绝对路径生成清单，并应用 `bindings.json` 中的模块替换，例如 `{"compact":{"exec":["/absolute/custom-worker"],"cwd":"/absolute/config"}}`。替换会覆盖该模块全部已选 hook/工具入口，不改变工具公开 schema；失败不会回退内置实现。生成项的 `module` 仅用于标识，不发送给模型。该机制不替换核心原生工具或安全校验。

新 `builtin.json` 使用 `{"builtin_profile":"configured","tools":[]}`，每次启动根据当前程序路径和选择/替换配置动态解析，无需保存开发目录路径。只有旧式/静态清单在程序路径或选择改变后需重新生成；初始化不覆盖已有文件。发布包启动器使用全局配置，开发启动器仍生成临时清单。模型/服务地址/预算位于 `config.json`，凭据只存引用，不存 secret；首次配置与旧清单迁移见 [deployment.md](deployment.md)。完整替换契约与 Rust 示例见 [compaction.md](compaction.md)。

清单顶层可包含 `provider: {exec, cwd}`；生成器应用 `bindings.json` 的 provider 绑定。它不是普通 hook，不发送给模型。API 配置中的显式 provider 绑定优先。详见 [providers.md](providers.md)。

## 2. 常驻 NDJSON worker

同一核心进程中，相同 argv 和规范化 cwd 共享一个 worker，顺序调用，不并发复用同一输入流。工作区和桌面环境在该核心进程生命周期内固定。进程退出或失败不会被透明重放；后续显式调用可以新建 worker。

每个请求是**一行 UTF-8 JSON，以换行结束**：

```json
{"id":1,"event":"tool","workspace":"/project","data":{"name":"my_tool","arguments":{"text":"hello"}}}
```

成功响应：

```json
{"id":1,"data":{"output":"result text"}}
```

失败响应：

```json
{"id":1,"error":"failure description"}
```

规则：

1. ID 为无符号整数，响应必须回显同一 ID；ID 只在当前 worker 内关联请求，不是持久全局 ID。
2. 成功 `data` 必须为 object。hook 返回完整数据，不是补丁；不处理的事件通常原样返回 `data`。
3. 必须每帧 flush；stdout 只能包含协议帧，不能输出启动 banner 或日志。
4. stderr 可用于诊断，但核心只做有界消费，不保证回显内容；累计字节受 `io_limit_bytes` 限制。可预期错误应使用错误帧。
5. 单帧最多48 MiB（包含换行）；输入、输出都检查。缺少换行、EOF、无效 JSON、错 ID、非对象 data、错误帧均视为失败。
6. 核心每次调用15秒，包含序列化、阻塞写入与等待响应。超时或错误逐出 worker 并清理进程组；退出正常核心进程时也清理池。
7. **不自动重试失败调用。** 返回错误时工具可能已经产生副作用；批次不是事务，磁盘会话仍保留上一个完整检查点，不回滚已执行的操作。

池键当前为 argv + canonical cwd，不会根据不同 JSON 格式自动猜测协议，也不是跨 CLI 进程的 daemon。预算 worker 不再打包本地 BPE tokenizer 或词表。仍有 JSON 序列化、复制和 IPC；没有实测吞吐提升数据。

环境默认清空，只保留 PATH、固定 `PYTHONUTF8=1`、存在的 SystemRoot/TEMP/TMP/HOME/USERPROFILE，以及四个 `I_*_DIR`。不会自动把 API_KEY、自定义模型凭据变量或 `I_APPROVAL_TOKEN` 传给插件。**这不是恶意插件隔离**：可信程序仍有当前用户的文件/系统权限。Shell 是独立内置工具，继承普通环境，但去掉审批 token。

示例实现：`examples/rust-plugin/src/main.rs`、`examples/word_count.py`。测试中的简写 handler 适配器只用于 fixture，不是生产兼容层。

## 3. 路径上下文与工作区身份

官方 worker 另外接受顶层平台上下文：

```json
{
  "id": 2,
  "event": "tool",
  "workspace": "/authorized/project",
  "workspace_id": "f29127b0-f512-4c6e-9e31-87d476d168ce",
  "paths": {
    "config_dir": "/app/config",
    "data_dir": "/app/data",
    "cache_dir": "/app/cache",
    "runtime_dir": "/app/runtime"
  },
  "data": {"name":"memory_get","arguments":{}}
}
```

- `paths` 存在时不依赖 HOME；四个字段都必须是绝对路径，不允许 `..`。不允许 config/data 位于 cache/runtime 下，校验当前可解析的别名。文件系统变化竞态不属于隔离保证。
- 桌面未提供上下文时，分别用 `I_CONFIG_DIR` / `I_DATA_DIR` / `I_CACHE_DIR` / `I_RUNTIME_DIR` 覆盖 `~/.i/{config,data,cache,runtime}`；Windows 的 HOME 默认源为 USERPROFILE。
- 核心桌面适配目前通过环境传递目录，不能从模型参数中改变顶层 workspace/paths。显式请求上下文供其他宿主使用。
- 未指定 ID 时，桌面用规范化工作区路径的摘要查 `data/workspaces.json`，分配 UUID。注册表有锁、原子写入，最多10000条、读取上限2 MB；已有绑定不会重复重写注册表。
- 指定 ID 必须是 UUID，视为可信宿主提供的绑定。它不是权限授予；移动端仍需验证文档访问 grant、安全作用域和工作区归属。
- 持久工作区状态放在 `data/workspaces/<id>/`，其中 memory 为 `memory.json`，缓存统计为 `metrics/cache-stats.json`。配置不是这些目录中的项目文件，指标也不是可删除 KV 缓存。
- 控制台把这里的 `sessions/<name>.json` 显式交给核心。核心独立 `--session-name` 管理的是项目 `.i/sessions`；两个入口不共享命名空间。核心 `--session FILE` 是宿主无关的存储入口，会话仍校验 workspace。

`i --runtime paths -C PROJECT` 可查看解析结果。改路径、项目移动、跨设备同步不是自动迁移。当前只实现桌面 subprocess 后端；没有移动端 UI、静态插件执行后端、移动端 FFI 或远程执行服务器。

## 4. 配置发现

官方模块优先使用显式 `--config FILE`，否则发现 `config_dir/<module>.json`。显式参数路径按 worker cwd 解析；配置中的相对文件路径按各模块契约解析，通常相对配置文件。具体例外是 cache 的 `stats`，它必须相对工作区**状态根目录**。

- `approval.json`：可选 `mode: ask|auto`、`deny_tools`；可替换审批协议与控制台模式见 [approval.md](approval.md)。
- `cache.json`：mode / target / namespace / stats 等。DeepSeek 建议 observe；前缀稳定性检查、实际用量校验及报告字段见 [cache.md](cache.md)。
- `web.json`：服务地址、GET/POST、参数映射、凭据文件、私网访问选项。
- `skills.json`：`{"roots":["/absolute/root","relative/root"]}`，相对根相对配置文件。
- `prompts.json`：默认清单用 `{"system":"prompts/system.txt"}` 选择 system 提示词；手工注册 `before_compact` 的 prompts hook 仍支持其 `compact` 字段。
- `provider.json`：默认 `{"images":"base64"}`；DeepSeek Files 可显式配置 images/files、account_scope、expires_after_seconds，并需 API 配置 provider_operations=true 双重授权。恢复与本地注册表命令见 [provider-files.md](provider-files.md)；远端管理使用独立 [--provider-action 通道](provider-files-management.md)，普通 DELETE 强制确认且不重试。另有独立授权的 [自动刷新/垃圾回收](files-lifecycle.md)，不会由 yolo 隐式开启。
- `compact.json`：`{"enabled":true,"keep_recent":4,"images":"keep","prompt":"prompts/compact.txt"}`，默认压缩策略的独立配置；相对提示词路径按配置文件解析。
- 预算参数来自核心 API 配置中的 `budget`，不是自动发现预算文件就能改变核心声明的模型容量。

模型 JSON 使用内置 selector `protocol: openai|deepseek|anthropic|responses`（自定义 worker 可解释其他字符串）、可选 `provider` worker 绑定、默认关闭的 `provider_operations` 同源附加请求授权、`base_url`、`model`、`api_key_env`、`max_tokens`、`use_max_tokens`、`plugins`、`io_limit_bytes`、`budget`、`extra_body` 等受校验字段。`use_max_tokens` 只为原生 Chat 选择服务商所需的输出参数字段。不要将 extra_body 用作凭据存储，内置 provider 不允许覆盖其保留控制字段；服务商字段验证由 provider 执行，核心继续验证通用传输与执行边界。

## 5. 工具结果和统一流程

工具请求中的 `data.arguments` 是解析后的 JSON object。核心 `before_tool` hook 接收的 `arguments` 则是原始 JSON 字符串，便于明确替换整次调用。

```json
{
  "id": 3,
  "data": {
    "output": "Image attached",
    "images": [
      {"type":"image_url","image_url":{"url":"data:image/png;base64,..."}}
    ]
  }
}
```

`output` 必须是字符串，`images` 可省略。外部图片与原生图片使用相同签名/大小检查：PNG/JPEG/GIF/WebP、每张8 MiB、每批最多8张，只接受 base64 data URL。结果先经过 `after_tool`，再检查图片并追加带工具调用 ID 标签的 user 图片消息。文本按动态工具预算和资源上限截断。

每批 tool_call 的 ID、名称、字符串 arguments、function 类型与结束原因先验证，再执行任何工具。JSON 参数语义错误会作为工具错误返回。所有工具经过核心审批门禁及可选 `tool_approval` 策略；默认内置 read/view_image 免询问，其他内置工具和所有外部工具需询问（显式 `--yolo` / `--dangerously-skip-permissions` 除外）。策略可返回 allow/ask/deny，非法值或失败不放行；编辑保留审批前内容快照并检查期间变化。不要把这一流程称为任意 JSON Schema 的完整验证器或执行沙箱。

## 6. 生命周期

原生清单在启动 worker 前校验：工具描述、执行程序不得为空；每个 hook 的 `events` 是非空、无重复的事件名列表，或单独一个 `*`。名称限 1–64 个 ASCII 字母、数字、`_` 或 `-`。按声明顺序调用，拒绝审批立即停止后续审批链。声明与按需公开工具都不授予执行权限。

| 事件 | 主要 data / 作用 |
|---|---|
| `session_load` | `messages`；准备本地会话元数据 |
| `system_prompt` | `prompt`；静态提示词选择 |
| `user_input` | `content`；用户输入处理 |
| `before_turn` | `messages`；安全边界 steering、参考资料更新 |
| `context_budget` | 模型、预算、历史、公开工具、待执行数、compact 标记；返回 fits/估算等 |
| `compact_plan` | 预算结果与完整 `history`；插件选择 `cut`（null 表示不压缩）及可选 `state` |
| `before_compact` | 已校验的旧前缀 `messages`、`cut`、`state`、模型与策略；返回 prompt/预处理文本/图片，或直接返回本地 summary |
| `after_compact` | `summary`、`state`；校验/调整摘要 |
| `before_compact_commit` | 恢复快照，再做最终预算校验与提交 |
| `before_request` | `url`、`body`、协议/模型/预算上下文，可附带 `request_meta` |
| `request_retry` | `request_meta`；每次物理重试前通知，返回值不修改请求，缓存模块增加 prepared 计数 |
| `after_response` | 原始 `response` 与对应 `request_meta` |
| `before_tool` | `name`、JSON字符串 `arguments` |
| `tool_approval` | `name`、对象 `arguments`、`external`、`decision: allow/ask/deny`；核心执行最终门禁，见 [approval.md](approval.md) |
| `after_tool` | `name`、`output`、可选 `images`，也覆盖工具错误 |
| `before_save` / `after_save` | `messages`、`path`；保存前校验完整历史，成功保存后确认 steering |
| `finish` | 默认传入完成后的 `messages`。仅需完成通知的 hook 可声明 `"finish_notification":true`，此时只接收 `{}`，返回值不改变后续 hook 的输入，错误仍会上报。默认 lean 配置中的内置 skills 用此方式更新使用计数。 |

核心拒绝 hook 改变模型请求的 origin，不跟随模型 HTTP 重定向；但 hook 是可信代码，可以改变同 origin 请求内容。`request_meta` 不发送给模型。HTTP 成功/错误体最多48 MiB。

缓存观测响应应早于可能拒绝不完整响应的协议适配器；缓存请求准备应在 wire 内容变换后。仓库 `full.json` 已按此排序，包含 Responses。不得在缓存准备后悄悄改写影响前缀的内容而仍相信其预测分类。

## 7. 预算与压缩

`budget` 与 `compact` 是两个独立 worker，可分别替换。未显式挂载压缩插件时，Lean 采用可逆折叠和硬上限兜底。核心保留完整工具批次校验、模型调用、预算及事务提交职责。默认压缩器跟随预算建议，并至少保留最近4条消息，可通过独立配置调整。自定义插件可直接返回摘要，不必调用摘要模型。

预算策略通过配置提供容量、输出预留、阈值、安全比例、工具输出比例与图片规划值；核心不含模型容量表。默认在可用容量的 85% 触发折叠，详见[压力档与显式覆盖](lean-context.md)。默认 safety=.02、工具分配比例=.02。工具预算再按待执行调用数与剩余容量分配。

预算优先采用有效的输入＋输出 usage；锚点必须匹配模型和历史前缀，然后对新增内容和工具 schema 预留保守开销。本地消息顶层 `_` 元数据不参与指纹，但会影响 wire 重放的 `_responses_output` / `_anthropic_content` 参与。首次请求、模型/前缀改变、usage 缺失/不完整/非法/溢出时使用 UTF-8 字节估计，不把未知消耗当0。图片仍需显式 `image_tokens` 规划，因为上一轮 usage 不能预测新图片。

`tiktoken-rs` 及四份 BPE 词表已经移除，不能再选择 `cl100k_base` / `o200k_base` / `p50k_base` / `r50k_base`；显式配置这些值会失败，而非静默降级。`tokenizer` 可省略；显式 `utf8_bytes` 也表示同一个保守估计器。即使用真实 usage 作历史锚点，也不是下一轮服务端精确计数承诺。返回的输出 usage 可能含不全部重放的推理开销，因此整体仍可能高估。

摘要请求同样必须 fits，不计入未使用的工具 schema。压缩候选必须降低可比 token 估算并满足预算；失败不提交，原始历史/备份保留。不能靠字节减少冒充 token 减少。默认插件找不到安全旧前缀时不压缩；后续常规模型请求仍受预算限制。非法裁剪点、空/非法/不缩小摘要或超预算候选明确失败，未实现分块摘要。

`context.rs` 为 memory/skills 维护不可信 full snapshot 和 upsert/remove delta。仅追加，不改 system/历史前缀；内容不变不追加。压缩删除 baseline 时，`before_compact_commit` 先恢复最新 full snapshot，再由核心验证/预算/保存。

## 8. 缓存统计

内置 ChatGPT 连接的普通持久会话独立于通用缓存钩子。默认
`I_CHATGPT_CACHE=both`，使用同一个会话路径摘要派生的 UUID 作为
`prompt_cache_key` 和 `session_id` 请求头；不会把路径发给服务商。
`key`、`header` 可分别单独测试，`off` 关闭。相同路径恢复后复用，
不同会话路径分离；私密轮次、携带私密上下文和压缩请求不附加。
路由提示不保证命中，服务端拒绝时不会重放原请求。终端 `/cache`
显示当前已保存的会话累计值、本轮用量、最近一次响应及本地前缀比较。
会话累计只含已记录轮次；本地前缀相同不等于服务商已命中。

`/cache` 和 `/meter` 也统计本轮相邻主模型请求的首个变化：
系统指令、工具定义、历史、旧图片，或无法判定。首个请求无对照，不计入。
完整相同或只追加（包括追加新图片、工具结果）计为稳定；扫描不完整不推定稳定。
稳定组命中率为同时报告输入和缓存的有效样本的缓存 token 总数除以输入 token 总数。
它不是会话累计值，也不包括跨轮首个请求。按需文件工具成功启用后，
后续从保留该调用及成功结果的会话恢复时继续展示相同工具，审批规则不变。

`node scripts/eval_chatgpt_cache.mjs` 默认不发送请求。显式传
`--live-16 PLUGIN DATA_DIR MODEL` 用指定连接插件及其数据目录发起
最多 16 次真实合成请求，按四种模式交错执行，每组首轮用独立随机开头，
后续只追加。费用使用 eval_lean_rates.json 参考价，不代表账单。

将上述选项改为 `--live-24` 可对照 `header` 和 `both`。各 12 次，约
32K 合成前缀，按轮交错。模型调用 sample_row 时只回传合成数据，
不访问工作区或执行外部工具。warmRatio 排除每组第一次请求。
一次 gpt-6.2-sol 实测中，两组均命中 357376 / 393782 输入 token
（90.75%，排除首轮为 98.66%），各 11/12 次有缓存读取。保留
`both` 默认值。该实验没有无标识对照组，不证明字段的独立效果，
也不能将合成前缀的命中率外推到改写历史或工具列表的真实会话。

`--deepseek-12` 从标准输入读取 API 密钥，最多调用 deepseek-flash 12 次，
不重试。使用同类追加任务、独立随机前缀和服务商自动缓存。一次实测命中
371328 / 406764 输入 token（91.29%，排除首轮为 99.22%），11/12 次
有缓存读取。不同服务商分词、模型设置和计价方式不同，这不是模型质量对比。

```json
{"mode":"observe","namespace":"my-workload","stats":"metrics/cache-stats.json","target_hit_ratio":0.99}
```

- `observe` 不添加服务商缓存字段。
- `openai` 添加稳定64字符 `prompt_cache_key`，可选 `retention: in_memory|24h`；已有请求字段不覆盖。
- `anthropic` 添加顶层 ephemeral `cache_control`，可选 `ttl: 5m|1h`；已有字段不覆盖。
- `enabled:false` 可关闭；`stats` 相对工作区状态根，不能使用绝对路径或 `..`。
- 参数只在相应服务商支持时有效，选择模式是操作者责任。

```sh
i --runtime cache-report -C PROJECT [--config FILE]
```

统计公式为 `Σ cache-read input / Σ all input`。OpenAI/Responses 的 cached 已含在总输入；Anthropic 的普通、read、creation 相加得到总输入，creation 不是命中；DeepSeek 采用 hit/miss 分区。

`observed_token_hit_ratio` 基于已返回的可识别 usage；任何未知 usage 或准备后未观测到响应的请求，都使 `target_met:null`。准备不等于实际已发 HTTP。冷请求、miss、过期都保留，不能用相同前缀推定命中。

`new/append/reset/compact` 是预测分类；保留最近200条记录、256个 stream，累计计数保留。统计锁与原子更新，不存提示词、工具正文或凭据。默认99%是明确工作负载的目标，不是所有会话、单次请求、Windows/mobile 或线上已经达成的结果。

## 9. 搜索、网页、Skill、记忆与提示词

- 搜索返回路径、行号、片段；支持 glob/regex/case，最多遍历10000个文件、20000个条目，跳过隐藏/构建/符号链接/二进制及超大文件。
- 网页文本体上限1 MB、输出上限50000字符、最多5次 HTTP 请求、8秒客户端超时；校验公共地址/DNS/重定向，不用环境代理。默认拒绝私网；显式可信配置可例外。没有 JS 执行。
- 搜索 GET/POST 和 JSON 参数/结果映射可配置，凭据通过显式文件读取，不放进 prompt。见 `examples/web.config.json`。
- Skill 默认根 `.agents/skills`、`.i/skills`，只自动注入名称/描述/来源；外部根必须明确配置。每根最多100个 skill、1000个目录项，文件上限64000字节；name 为1–64 ASCII字母数字/`-`/`_`，description 最多1024字符。YAML metadata 类型受校验，重复名称报错。
- `skill_load` 读正文，`skill_read` 读相对引用且不能逃逸；脚本只作为资料，仍需正常工具审批才执行。
- 记忆工具都需外部工具审批；后台注入只在启用模块时发生。文件有锁和原子写入；不做向量检索，不存 secret。
- 提示词有嵌入默认值，替代文件须1–32000字符，支持 `{{workspace}}`。动态记忆/Skill 不拼回 system。

控制台的中文编辑使用系统终端接口和标准库，不新增 crate；输出统一绘制，非 TTY 保持按行模式。复杂 Unicode 编辑边界、清理与伪终端测试见 [console.md](console.md)。

## 10. 纯 UI 品牌与实测策略

`assets/lninl.svg` 是矢量 Logo，`assets/brand.rs` 是对应的终端字形。`i --runtime logo --plain --ascii` 无 ANSI；`--svg` 输出原始向量文件；`NO_COLOR` 关闭颜色；控制台 `--no-logo` 完全关闭。默认清单不注册品牌模型工具，控制台显示不进入 prompt/schema/history。

`plugins/smoke.json` 是显式低成本连通性策略：移除工具、输出上限32 tokens、拒绝返回的工具调用，缓存只观察并写独立 `metrics/smoke-cache.json`。`examples/deepseek.smoke.json` 指向 DeepSeek 并只引用 `DEEPSEEK_TEST_API_KEY`，不存 key。真实请求仍计费，单次不能证明99%。smoke worker 支持显式 `--output-cap 1..1024`（默认32）；`plugins/smoke-thinking.json` 与 `examples/deepseek.thinking-vision.json` 提供1024上限的 thinking/看图测试配置，仍禁止工具。

见[验证范围](verification.md)。常驻 worker 不等于已实测延迟、吞吐或缓存收益。
