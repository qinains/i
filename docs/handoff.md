# 任务交接

交接不转移会话历史、模型凭据或审批权限。接收方确认后，发送方可查看接收回执与结果；回执不会启动新任务。

## 网页

输入 `/handoff`（或从「会话历史」打开「任务交接」），选择已保存的目标会话并发送。接收方点「接收任务」，可将正文载入空输入框，检查后再发送，也可以直接填写结果。交接不覆盖草稿或打断正在执行的任务。

同一站点、同一浏览器配置的标签页共享收件箱；其他浏览器配置、站点或本机 CLI 不互通。关闭页面后收件箱仍在，但不会后台执行任务。清除该站点数据会删除它。

## 原生

在双方各自的工作区注册一次。名称用小写字母、数字、连字符或下划线；已注册名称不能改绑。

```sh
# 在发送方工作区
i handoff register review review-session
# 在接收方工作区
i handoff register build build-session

# 在发送方工作区
i handoff send review build '构建测试版；不要部署。'
# 在接收方工作区：从 inbox 取任务 ID
i handoff inbox build
i handoff accept build TASK_ID
i handoff reply build TASK_ID completed '测试通过；产物见 CI。'
# 在发送方工作区：查看原任务与两种回执
i handoff inbox review
```

队列保存在应用的持久数据目录，不在工作区或缓存目录。命令返回 JSON，无需配置模型；接收方在自己的会话内处理，不会自动启动目标终端。自动化发送方重试时应重用原 UUID：`i handoff send FROM TO TEXT ID`。

## 可选原生适配器

在 `review` 所属工作区运行 `i handoff register-adapter codex review`，生成仅显示一次的令牌。由受信适配器进程通过 `I_HANDOFF_TOKEN` 持有，不写进提示词或仓库。默认只能接收、提交状态和回复自己的任务。若还要允许它向 `review` 派新任务，注册时追加接收别名：`i handoff register-adapter codex review review`。注册时只能指定同一工作区的接收者，后续也只有所属工作区能用 `rotate-adapter` 轮换。工作区限制不是 OS 沙箱；同一 OS 用户仍可直接访问自己的应用数据。

适配器通过 `i handoff adapter PEER` 在 stdin 写一个 JSON 请求，stdout 读 JSON 回执：

| `op` | 参数 | 说明 |
|---|---|---|
| `inbox` | 无 | 查看该适配器的收件和发件 |
| `send` | `to, text, id?` | 向明确授权的本地别名派新任务 |
| `claim` | `id` | 原子领取外部派发权，只有 `claimed: true` 才可启动 |
| `submitted` | `id` | 已提交到外部，但未确认开工 |
| `accept` | `id` | 对方确认接收或执行已经开始 |
| `reply` | `id, outcome, text` | 回传结果；可选 `completed`、`blocked`、`failed`、`cancelled` |

参考 Codex 适配器：`node adapters/codex/run.mjs codex TASK_ID /path/to/worktree`。它为指定任务启动独立的只读 `codex exec --json`，仅在收到开工事件时回执，并在确认正常完成后回传最终摘要。不向正在运行的 Codex 会话插话，不把适配器令牌传给 Codex。若进程中断在派发阶段，先核对外部结果，不自动重放。Claude Code 和 WorkBuddy 可走相同协议，但仓库尚未提供各自的适配器。
