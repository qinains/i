# Fleet 本地补丁：生成、独立检查与人工交接

此路径默认只接受本机手动建立的 [Fleet 图](fleet-threads.md) 中仍为 `review` 的 `agent`
节点。普通 `fleet_delegate` 分析不能写入。唯一的额外入口是明确标记的前台替换提案：
在标准本地会话中为单个任务指定 `proposal:true` 和本轮已读的 `evidence`。
默认答复是仅涉及所选文件的完整替换 JSON。对相同代码片段也可以只生成一次替换文本。
两种答复都不授予写入许可。

操作员先检查 `i --fleet results NAME` 中的原始 `answer` 字符串，**不要先做 review accept**。
只有在下方独立的本地写授权里指定该图、`owner:"native"` 和
`delegate_reply_sha256`（解码后的原始答复 UTF-8 字节的 SHA-256，不能额外加换行），
且父会话、委派授权、Goal、证据版本、基线及路径仍有效，才可进入同一套隔离 stage/check/approve。
有 Goal 清单时，交接还会在 Goal 锁内检查选定的任务 ID、内容和依赖。任务被替换、已完成或
前置条件不再满足会阻止交接；无关任务的进展不单独使该提案失效。
可在写授权中显式设置 `retire_worktrees:true`：批准记录持久化后清理已登记且无未知改动的
工作树，保留补丁和证据；`cleaned:false` 需人工核查，不得再次批准。默认仍手动 clean。
`--allow-all`、父线程审批、已完成的文字建议均不能授权此命令。缺少任一授权默认拒绝。
示例均应先在临时 Git 仓库试用。

## 同一段代码只生成一次

例如，六个适配器的前四行是同一个旧函数，后面的业务代码各不相同。父线程先用
`read` 读取六个文件的第 1–4 行，收到结果后再调用 `fleet_delegate`：

```json
{
  "proposal": true,
  "tasks": ["把本地 key 函数换成从 ../shared/key.mjs 导入 key"],
  "evidence": [{
    "path": "orders/api.mjs", "start_line": 1, "end_line": 4,
    "also": ["accounts/api.mjs", "events/api.mjs", "products/api.mjs",
             "suppliers/api.mjs", "reports/api.mjs"]
  }]
}
```

- 只接受一个前台任务、一轮、一个不带 `task` 的行范围。含样例在内共 2–16 个不同文件。
  每个文件必须在本轮读过指定范围，行号与内容相同（LF 和 CRLF 等价）。
  不满足时整批停止；将例外另行检查，不会跳过例外后宣告整批成功。
- 宿主只把首个文件的选段发给子任务。答复只能是
  `{"replacement":"import {key} from \"../shared/key.mjs\";"}`，不得指定路径、带行号或末尾换行。
  多行用 `\n` 分隔。保留各文件其余字节、原换行风格和文件末尾是否有换行。
  不接受空白替换、无变化、选段内混合换行、二进制或替换前后超过 8192 字节的文件。
- 写授权的 `paths` 必须与整批目标完全相同，且每个文件都要有独立检查。
  宿主核对各文件完整版本与授权的 Git 基线，即使只修改选段外的内容也会阻止交接。
  后续仍按下文的 `stage → check → approve → clean` 操作，主工作区不自动写入。
- 如需另一位 Agent 复核，可在独立检查后[提取精简差异](#精简复核输入)，不会自动追加付费请求。

## 精简复核输入

在 `check` 通过后、清理工作树前执行：

```sh
i --fleet patch demo brief 1 1
```

此命令只在本机核对授权、来源、两棵工作树、封存补丁和已有的检查记录，不重跑业务测试，
不请求模型，也不批准补丁。核对返回的 `patch`、`evidence` 摘要与 `check` 一致。
**精简不是脱敏**。先确认所有内容允许外发，再在有额度的轮次调用 `fleet_delegate`，
设置 `review:true`，仅将返回的 `context` 字符串作为同名参数，把验收要求放入唯一的
`tasks` 项。不要把完整补丁和精简版一起发出。复核只是建议，不能替代逐文件检查和人工审批。

- `compact:true` 表示标准 Git 文本差异中，正文行数相同的最大一组文件至少有两个，
  且有共同变更行。该组公共行只出现一次。每个独占一行的 `?` 对应一个差异位置，
  按顺序填入每个 `file 路径` 下 `index` 之后的各行。不同长度的 `full 路径` 条目
  自带完整差异正文，不套用模板。所有文件都保留原始顺序、独立路径、Git 索引和差异。
- 单文件、超过 16 个文件、非标准格式、无可共享变更或精简后不更短时，`compact:false`，返回原文。
  结果超过 8192 UTF-8 字节时拒绝导出，不截断。模型上下文和费用仍需单独满足授权。
- 若父线程已经持有完整补丁，单轮 `review:true` 也会自动尝试精简纯 Git diff 的
  `context`。先用 `brief` 或获授权的 `patch_ref`，还能避免父线程首次输出整份差异。
  Git 应用、独立检查和批准始终以原始补丁为准。
- 启用委派的 `openai` 普通聊天请求也会精简父线程历史：前台单项复核工具调用和结果配对
  后，内联标准补丁可用等价 brief 表示。若后续零变化回执指向同一段可见历史里的上一份
  复核，且文件数量、补丁内容和图名都吻合，则重复的 `context` 只显示
  `[history: same patch as auto-...]`。这不是可执行的补丁引用，不要复制到新请求中。
  不跨用户或系统消息引用；首份补丁不可见、配对不完整、签名调用或错误回执不做上述引用。
  工具结果、原始会话和恢复记录不改写。

## 只传补丁引用

对同一标准会话内的原生 `proposal:true` 提案，父线程可只传 `check` 返回的 **evidence** 摘要，
不必生成整段 `context`。引用不是外发许可，授权外发也不是批准补丁。

1. 在 `fleet.json` 中启用 `analysis.peer_reviews:true`，完成原有的独立写授权、`stage`
   和 `check`。操作员在本机用 `brief` 或直接检查补丁，确认内容允许发给指定服务和模型。
   若需要先删去部分内容，不要使用引用，改为自行提供已脱敏的摘录。
2. 在仓库外的用户配置目录创建独立的 `fleet-patch-review.json`。将 `fleet` 设成原提案图名，
   `patch` 与 `evidence` 分别填入同次 `check` 返回的两个完整 SHA-256。使用工作区真实绝对路径、
   与当前连接完全一致的基础 URL、实际复核子模型名、短期 Unix 秒数截止时间。不要填写密钥。
   下例默认过期：

```json
{
  "review": true,
  "workspace": "/absolute/path/to/repo",
  "fleet": "auto-0123456789abcdef0123456789abcdef",
  "patch": "PATCH_SHA256",
  "evidence": "EVIDENCE_SHA256",
  "base_url": "https://provider.example/v1",
  "model": "review-model",
  "expires": 0
}
```

3. 父线程在原会话中用 `fleet_delegate` 请求复核。若有 Goal 清单，仍须绑定原提案的就绪任务。
   可同时设置下节的 `since`。不要再附上补丁正文。

```json
{"review":true,"tasks":["核对所提供模块的 API 是否保持不变"],"patch_ref":"EVIDENCE_SHA256"}
```

仅支持原生 HTTP、非私密、单轮、前台、单任务。宿主按配置查找已检查的图与封存补丁，
复用本地 `brief` 校验和 8192 字节限制；在报价前解析差异，派发前和结果交付前复查授权及封存内容。
无匹配授权、跨会话、过期、文件漂移或摘要不符时停止，不回退为其他付费调用。
引用只省去父线程重复传递的文本，子任务仍会收到允许外发的差异，模型回复也可能引用代码。
一次只授权一份检查记录。移除授权文件即可撤销后续引用；已发请求不能追回，仍需结算。
复核完成后仍按原流程独立审批、清理工作树。

## 只复核变化的文件

在受信任的 Git 工作区、同一非私密标准会话中开启 `analysis.peer_reviews:true`。
这不会自动派发或接受复核。首次用 `review:true`、单个任务和完整补丁（或上节的
`context`）做前台单轮复核。先核对建议，再通过 `i --fleet review NAME 1 1 accept`
接纳这条**文字建议**，这不是补丁审批。

同一轮中，重复提交相同任务与相同标准补丁（包括在原始 diff、规范 brief 和已授权的
`patch_ref` 之间切换）不需要指定 `since`。宿主只查本轮相同派发标识的图。
对可逐文件还原、路径唯一的标准补丁，仅在计算派发标识时按路径排序，文件换序不发起新复核。
已有原顺序的派发记录时优先检查该记录。发给模型的文件顺序及历史不重排。
复核任务若针对某个文件，请用路径而非“第一个文件”等位置描述。
已接纳且范围与逐文件摘要都匹配时，返回 `delta` 和空的 `results`，不重发复核建议、
不再请求子模型。已有图未接纳或范围已变化时拒绝重复派发，不算命中。引用仍须通过独立授权。

下一版仍提供完整的**当前**差异（或上述 `patch_ref` 代替 `context`），保持原任务描述不变，
并用 `since` 指向已接纳的图：

```json
{
  "review": true,
  "since": "auto-0123456789abcdef0123456789abcdef",
  "tasks": ["核对所提供模块的 API 是否保持不变"],
  "context": "<替换为本次完整 Git diff 或 brief 返回的 context>"
}
```

- 宿主按路径和整段文件差异的摘要比对，包含 Git 索引和上下文行，最多 16 个文件。
  基线建议列有证据且没有风险、待办项时，通常只发新增或变化的文件。
  子任务不会继承上一轮的建议。父线程仍需提供完整当前输入；
  不能只粘贴自己认为有变化的文件。只适用于前述标准文本补丁，不支持重命名或二进制补丁。
- 若原建议缺失证据、列出风险或遗留事项，原本只发部分文件的复核改发完整**当前**补丁
  （`delta.scope: "full"`，`reason: "baseline_incomplete"`）。新增或修改受识别的依赖清单、
  锁文件或 `migrations/` 下的文件也按完整范围复核（`cross_file_change`）。
  两者仍只请求一次，按实际输入检查预算；不能授权整份补丁时不要使用 `since`。
  这些规则只会扩大范围，不能识别所有跨文件风险。
- `delta` 列出基线图名与 `added / changed / unchanged / removed` 数量。`removed`
  表示退出当前复核范围，并非删除文件。若没有新增或变化，返回 `results:[]`，
  不创建新图、不发子请求，也不代表原建议已解决。仍需独立验收原始补丁。
- 有新复核时，可在人工接纳后将新图用作下一轮基线。基线未接纳、授权关闭、Git HEAD、
  任务、会话、Goal 窗口、策略或连接不匹配，或差异无法解析时拒绝，不回退到付费全量复核。
  不可同时带 `peer`、`reuse`、`evidence` 或后台模式。原有 8192 字节限制仍适用。
- 这是对提交给工具的文本进行比对，不是自动读取工作区。若修改涉及跨文件依赖、
  安全边界或整体行为，请在新一轮去掉 `since`，让复核者重新检查完整变更。

## 信任与权限

- 本机协调器和宿主用户持有配置、工作区数据库及 Git 仓库。仅向 worker 提供任务帧，
  不给它宿主命令执行权、Git 访问权、应用配置或工作区数据目录的写权限。
  worker 名是宿主指定的派发记录，不是远程身份认证。审核人必须独立于生成者；
  比较时去除首尾空白并转为小写。本机操作人仍须确认两个不同名字确属不同人员。
  Git worktree 共享对象库，**不是安全沙箱**。只在受信任的本机 Git、仓库配置和磁盘上使用；
  不支持多个不可信系统用户同时修改配置、Git 元数据或托管目录的场景。
- 需要普通 `fleet.json` 的 `collaboration` 权限和相应限额，以及用户配置目录下
  独立的 `fleet-patches.json`。请使用仓库根目录真实绝对路径、`git rev-parse HEAD`
  输出的完整提交 ID 和短期 Unix 秒数截止时间。勿在项目内放置授权文件；工作区
  数据根也必须在仓库外。示例中的 0 表示已过期。
- 每个申请最多替换 16 个**现有**已跟踪的普通文本文件，不接受新建、删除、路径穿越、
  符号链接、隐藏路径、任意补丁头或 shell 命令。路径使用 ASCII 字母、数字、
  点、下划线、短横线和目录分隔符 `/`；长度最多 256 字节。worker 整个字符串回复
  仍受 8192 字节限制。每个改动文件都必须有至少一项独立检查。
- 同时检查本机 `config.json`、工作区与父会话的读写策略。匹配 `read`、`write`、
  `edit` 的禁止或强制确认规则时停止；独立补丁授权不替代交互确认。

```json
{
  "write": true,
  "workspace": "/absolute/path/to/repo",
  "fleet": "demo",
  "owner": "maker",
  "base": "FULL_COMMIT_ID",
  "expires": 0,
  "paths": ["src/note.txt"],
  "checks": [
    {"path":"src/note.txt","contains":"ready"},
    {"path":"src/note.txt","contains":"TODO","absent":true}
  ]
}
```

## 从任务回执产出补丁

1. 用 `i --fleet init demo plan.json` 建立普通图。节点例：
   `{"id":1,"op":"agent","instruction":"Return the revised note as a files object."}`。
   不提供 `expected`；`i --fleet pull demo maker` 取出输入及 ticket。
2. `i --fleet submit demo` 从标准输入接收 `ticket` 和 `answer`。后者为字符串，
   **字符串内容**例如 `{"files":{"src/note.txt":"ready\n"}}`。保持图内状态为
   `review`，不要先执行文字答复的 `review accept`。通过 `i --fleet results demo`
   核对节点 ID 和本次 epoch。下例两者都是 1。
3. `i --fleet patch demo stage 1 1` 在固定基线创建 detached 编辑工作树，
   只写入授权路径，输出 `change.patch` 的位置和 SHA-256。审阅补丁；主目录的
   未提交内容不会复制到工作树，主目录不改动。不同任务可以对同一文件独立提出补丁。
4. `i --fleet patch demo check 1 1` 在另一个全新 detached 工作树应用封存补丁，
   比较两个工作树的补丁、改动路径和目标内容。独立 Git 子进程执行 `git diff --check`
   和每条声明式 `git grep -F -q` 检查，要求必需串退出 0、禁止串退出 1。保存命令、
   参数、实际和预期退出码、输出摘要、补丁摘要、任务来源及 Goal 检查点。
   失败时返回非零，保留目录中的 `evidence.json`；不能用模型自评替换检查。
   这是有限的文本验收，不等价于完整项目构建或业务测试。
5. 独立审核人检查补丁文件和证据文件，核对两个 SHA-256。将 `check` 返回的 `patch`
   与 `evidence` 摘要及独立的短期审批写入本机配置目录 `fleet-patch-approval.json`。
   审批截止时间不得晚于写授权截止时间，以下示例默认过期。

```json
{"reviewer":"local-reviewer","patch":"PATCH_SHA256","evidence":"EVIDENCE_SHA256","expires":0}
```

6. `i --fleet patch demo approve 1 1` 复核授权、原始回执、父检查点、Goal 快照、
   基线和补丁，重跑检查。目标文件有未提交或已暂存修改、证据不匹配、同一基线与路径
   已批准，均阻止交接。只在主工作区执行只读 `git apply --check` 校验和只读查询，
   **不应用，不提交，不合并，不推送**。成功返回 `applied:false` 和待审补丁路径。
   每个工作区的同一基线与路径只发放一次交接记录，交接不自动完成节点或 Goal。
   人工处理时须再次核对当前分支、文件状态、授权和补丁摘要；本工具无法约束后续手动 Git 操作。
7. `i --fleet patch demo clean 1 1` 只尝试释放登记过的工作树，保留补丁和证据。
   可在中断后重试；不会调用强制删除、全局 prune 或还原主目录。若发现内容未知、
   未登记、暂存、未跟踪、忽略文件、路径或登记身份异常，保留相关目录供人工检查。
   创建或落盘过程中崩溃且没有完整登记或补丁时，也不推测所有权。已登记的干净树
   或修改精确等于封存补丁的树可清理。清理后不能继续原检查流程。

证据、登记与交接记录在工作区数据目录 `patches/` 及
`patches/NAME-ID-EPOCH/`。策略、Goal 或任务版本变化后旧方案失效，复核并重新授权
新的尝试；不要修改旧证据以恢复任务。配置撤销会阻止后续写入和批准，不会回滚已经
执行的操作。Git worktree 增删会更新 Git 管理元数据，但不会更改主工作区文件或分支。

## 可选的四阶段验收

默认的文本检查不运行代码。需要独立验证时，由宿主维护 `fleet-verification.json`，
把该文件原始字节的 SHA-256 写入 `fleet-patches.json` 顶层 `verify_sha256`。
任何 shell 禁止或强制确认规则均阻止无人值守执行。不要让 worker 提供验收源代码。

验证文件要求 `authorize_execution:true`、`timeout_seconds`（每项 1–30 秒）及
`compile`、`lint`、`regression`、`coverage` 四项，每项为
`{ "runtime":"ruby", "source":"…宿主固定的检查逻辑…", "expected_stdout":"…精确的预期输出…" }`。
仅支持固定路径的系统 Ruby（禁用 gems）或 Python 3（隔离模式）；解释器、沙箱不可用时
拒绝，不回退到普通 shell。每阶段重查授权，在只读临时快照中运行独立进程，不向其提供
用户环境、网络或原仓库。快照只含与固定基线补丁逐字节核对过的替换文件，不是整仓构建。
宿主须保证验收器独立，不能把待测程序自行输出的“通过”作为证据；应先验证允许的语法，
再对受约束的代码使用固定输入、断言和覆盖率阈值。真实示例见 `scripts/check_fleet_patches.mjs`。

任一阶段超时、非零退出或输出不符即停止，证据绑定计划、补丁和本次尝试。返工需显式
`review NAME ID EPOCH retry` 且仍有预算，下一次另建隔离树。人工批准时重跑并比对证据；
文本模式的 `verify_sha256:null` 不代表四项检查通过。

## 隔离复测

```sh
cargo test --offline --locked --features bundled -p i --bin i fleet::patches
cargo build --offline --locked --features bundled --bin i
node scripts/check_fleet_patches.mjs target/debug/i
```

所有仓库和图均由临时夹具创建；只有测试代码在一次性仓库中模拟人工应用，
随后验证重放失败。未调用付费模型，也不使用用户仓库作为测试对象。
CLI 脚本检查缺省拒绝、显式授权、独立验收、摘要、重复审批和清理；可传入其他
CLI 路径和绝对路径的 `LLVM_PROFILE_FILE`。脚本本身不应用补丁。
