# 可替换审批策略与控制台模式

可选的 `approval` worker 提供工具审批策略；核心负责最终授权、路径约束、执行和检查点。审批不是模型登录，模型凭据不进入审批事件或 worker 环境。

## 控制台模式

| 命令 | 作用 |
|---|---|
| `/approval` | 直接回车查看当前审批模式，不修改设置 |
| `/approval ask` | 默认策略对修改、Shell、外部工具询问；内置 read/view_image/list/glob/search 默认免询问 |
| `/approval auto` | 默认策略自动允许未被策略拒绝的工具；无沙箱 Shell 默认仍须逐次确认 |

控制台默认 auto；用 `i start --ask` 启动询问模式，或输入 `/approval ask` 切换。网页端仍用 `/mode`。独立核心的命令行仍默认询问，`--yolo` 与 `--dangerously-skip-permissions` 是同义参数，旧 `--yes` 已移除。
模式仅在当前控制台及其后续任务内保留，新控制台重新使用默认值/显式参数。
这些控制命令和审批回答不进入输入历史，也不作为任务/steering 发给模型。

如果信任当前工作目录和任务输入，可以用 `i start --allow-unsandboxed-shell` 启动：在 auto 下，内置 Shell 不再默认逐次确认。此选项仅对本次启动生效，不保存、不适用于 Web。Shell 仍以当前用户权限执行，没有沙箱；显式拒绝、强制确认规则以及策略返回的 ask 仍有效。用 `--ask` 启动或在控制台切到 `/approval ask`，可让后续 Shell 调用重新询问。
交互终端的 `/share` 创建免配对控制链接，任何持有链接的人均可提交任务和审批操作。`/share view` 仅允许查看实时输出。显示名由用户填写，不是身份凭据。两种链接最多有效七天，停止、重新分享或退出主机后失效。停止分享不撤回已提交的任务。
默认开启控制分享会切到 ask；仅当所有者以 `i --allow-all` 启动时保留本机模式。auto 下当前终端输入（含 `/queue`）和持控制链接的人新提交的任务免工具确认。远程沙箱、预算和拒绝规则不变。后台 Host 和恢复的队列不继承此授权。切到 ask、停止或更换分享会撤销后续自动批准。


在交互终端可以简写为 `i --allow-unsandboxed-shell`。独立 CLI 单任务也可显式传入 `--allow-unsandboxed-shell`；仅传 `--yolo` 不会跳过 Shell 的默认确认。

**本次启动全部工具免确认**：`i --allow-all`（等同于 `i start --allow-all`）。auto 模式下预先批准所有工具确认，包括无沙箱 Shell、高风险插件、显式确认规则、插件的 ask 和下载覆盖。deny、无效策略、路径检查仍生效。此选项不保存，不自动回答模型提问、删除会话或批准远端管理操作。独立 CLI 也可显式使用。

启动或切换会话的优先级为 `--ask` > `--allow-all` > 会话保存的模式。启动参数不改写已保存的模式。以 `--allow-all` 恢复本机控制台时，不会自动重放中断的命令；新发起的工具调用使用当前模式，不再因为上次中断而整轮询问。若上次操作结果未知，仍应先检查实际状态，避免模型再次发起相同操作。

控制台用 `/approval ask` 恢复询问。停止分享并检查排队任务后，可用 `/approval auto` 重新启用本次启动的本机授权。仅向可信设备授予 Control：操作员仍可自行批准修改工作区文件。

共享队列任务的 Shell、命令验收和外部工具进程使用只读快照、清空继承环境并隔离网络。Shell 默认看不到项目文件；可用 `I_SHARE_SANDBOX_FILES` 指定文件。隔离失败不回退到本机执行。原生文件工具、主机策略钩子和模型连接不在此进程沙箱内。详见 [Share](local-session-share.md)。

控制台在私有运行时临时目录原子写入 `{"mode":"ask"}` / `{"mode":"auto"}`。
每个被选中的 approval worker 会收到 `--mode-file ABSOLUTE_PATH`；内置策略每次重新读取（最多4096字节）。
文件缺失、损坏、未知模式或配置错误导致本次工具调用失败，不能沿用之前的 auto 决定。
控制台会注入 approval 模块，即使使用较旧或不含该模块的清单；有 `module:"approval"` 的入口会复用并应用本机替换。
这与控制台注入 steering 类似，不表示独立核心必须加载此插件。

**模式不等于强制放行。** 替换策略仍能在 auto 下返回 ask 或 deny；控制台不会无条件代答 `y`。
原生会话恢复例外：若任务启动时发现中断的工具批次日志，恢复这一轮的写入、Shell 和外部工具需要重新确认，即使启用了 `--allow-all`。已完成的结果从日志恢复，执行状态不明的操作不会自动重放。请先核对实际结果，再决定是否批准新请求。没有输入时不会默认放行。

切换只影响后续审批请求：已经显示的询问仍须 `/approve`、`/deny` 或 y/n 回答，不会自动放行，也不能撤销已经开始的操作。

本机交互任务等待工具审批时，`/steer` 或已接受的 Goal 正式修订会使旧询问失效（`ApprovalSuperseded`，不是拒绝）。未启动的调用跳过，按最新输入重新规划；旧审批不能授权新的调用。`/supplement` 不撤销询问。该机制需要控制台和工作进程都支持按请求 ID 应答，不适用于私密任务、Share 队列或管理操作。审批事件只记录关联 ID 和状态，不保存审批凭据或命令正文。

暂不提供“只读规划/沙箱”模式，避免对可信但有完整系统权限的插件作出错误保证。

## 策略协议

使用原有常驻 NDJSON 协议和15秒调用期限，没有新传输层。每次已识别的工具调用，包括内置读取，都会触发 `tool_approval`：

```json
{"id":1,"event":"tool_approval","workspace":"/project","data":{"name":"write","arguments":{"path":"a.txt","content":"hello"},"external":false,"decision":"ask"}}
```

`arguments` 已解析为对象，不同于 `before_tool` 中的 JSON 字符串。输入 decision 是默认决定：
独立核心 `--yolo`（或其长别名）、显式放行的内置 Shell 或内置 read/view_image/list/glob/search 为 allow，其余为 ask。只读工具仍经过策略 hook，可被明确拒绝或要求确认。

worker 返回同一 ID，推荐保留输入 data，只修改 decision：

```json
{"id":1,"data":{"name":"write","arguments":{"path":"a.txt","content":"hello"},"external":false,"decision":"deny"}}
```

- `allow`：通过策略审批，随后仍执行核心路径、参数、I/O 等检查；未显式设置 `--allow-unsandboxed-shell` 时，内置 Shell 仍须人工确认。
- `ask`：要求人工确认；即使独立核心带了 `--yolo`，策略的 ask 仍会询问。
- `deny`：不执行工具。缺失/非字符串/未知 decision 同样不能执行。
- worker 启动失败、错误、超时、错 ID 或非法帧都不回退默认放行，也不自动重试该调用。
- 核心只采用返回的 decision，不用该事件返回的 name/arguments 替换实际调用。
- 拒绝/失败作为工具错误返回，仍保留完整工具批次配对；模型后续显式再发起调用会重新经过审批，不是后台重放。

hook 按清单顺序串联，最终 decision 由核心执行。内置策略保留已有 deny；配置多个自定义策略时，部署者必须审查顺序及组合规则。
注册 hook/替换 worker 是本机信任操作，不是任意代码沙箱。策略可看到工具参数（其中可能含用户提供的敏感数据），不要无意记录或转发。
核心原生的手工会话删除命令仍使用自身询问/`--yolo`，不属于模型工具审批事件。

### 宿主强制确认与拒绝

在原生 API 配置（或网页 Harness controls）可声明独立于模型和审批 worker 的规则：

```json
{
  "tool_policy": {
    "require_confirmation": [
      {"tool":"sql_query"},
      {"tool":"data_action","when":{"operation":"delete"}}
    ],
    "deny": [{"tool":"data_action","when":{"scope":"production","operation":"delete"}}]
  }
}
```

规则只匹配最终执行工具的名字和顶层标量参数，使用精确匹配。无 `when` 就匹配该工具所有调用。
对于自由格式 SQL、Shell 或接受同义操作名的适配器，不要靠关键词判断权限：应把整个工具加入强制确认，
或由适配器先把动作规范化并验证它接受的结构。原生 manifest 也能为外部工具声明 `"risk":"high"`。
拒绝优先；显式强制确认规则不能被 auto、`--yolo`、`--allow-unsandboxed-shell` 或 worker 的 allow 覆盖。宿主确认不授予额外的操作系统权限，
也不是用来防御已被信任但恶意的本地插件代码的沙箱。

## 默认策略配置

自动发现 `config_dir/approval.json`，也可显式传 `--config FILE`：

```json
{"mode":"ask","deny_tools":["shell"]}
```

`mode` 可省略（无模式文件时继承核心默认决定）；显式 ask 可收紧独立核心的 `--yolo`。
控制台模式文件优先于配置 mode，但不能绕过 deny_tools 或输入的 deny。
`deny_tools` 为精确工具名数组；未知配置字段、非法类型或模式会报错，避免拼写错误静默削弱策略。
没有配置文件时不自动创建或覆盖用户配置。

## 替换实现

在本机 `bindings.json` 中指定绝对 argv，可选绝对 cwd：

```json
{"approval":{"exec":["/absolute/custom-approval"],"cwd":"/absolute/config"}}
```

控制台会为所选 approval 入口应用此绑定，并追加 `--mode-file ABSOLUTE_PATH`。
替换者需要理解该参数，并明确规定模式如何影响自己的策略；不能仅凭“auto”绕过自己的硬性拒绝规则。
需要人工长时间等待时返回 ask，由核心处理输入，不要阻塞15秒的 worker 请求。

独立运行可用 `i --runtime manifest approval` 生成清单，或手工注册：

```json
{"tools":[],"hooks":[{"events":["tool_approval"],"exec":["/absolute/custom-approval"],"module":"approval"}]}
```

`lean` / `full` 清单也包含默认 approval 模块。独立核心没有策略 hook 时仍可运行，保留核心默认审批规则。
生成清单不会改写现有配置；替换配置改变后重新生成独立核心使用的清单。

## 验证范围

离线测试覆盖 allow/ask/deny、`--yolo` 下强制 ask、读取/Shell/外部工具拒绝、非法返回和 worker 失败不回退、绑定替换、模式文件实时更新及损坏失败。
macOS arm64 PTY 检查覆盖 `/approval`、运行中切换及不绕过已待确认请求。没有使用真实模型服务或付费请求；不据此声称 Windows/Linux 终端已执行验证。
