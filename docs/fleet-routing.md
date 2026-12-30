# 给 Fleet 子任务选模型

[`fleet_delegate`](fleet-threads.md) 默认沿用父模型。开启子路由后，宿主只在**同一条已授权连接**
的当前模型目录里选择，父会话的固定模型不变。子任务仍是纯文本分析，只收到本节点指令和
用户允许的摘录，不继承父历史、工具或写权限。不能跨厂商、账号或端点自动重试。

## 配置

在原生终端用 `/model history` 查看每个候选模型当前的 `Fleet profile key`。档案键绑定
连接作用域、厂商、模型、目录代次和推理强度。下例是用户配置目录 `fleet.json` 的示意；
请替换两个占位键为实际的 64 位十六进制键，并将值改成对应模型名。不要在工作区放凭据。

```json
{
  "global": {
    "routing": true, "collaboration": true, "delegate": true, "child_routing": true,
    "strategy": "economy", "evaluation": true,
    "requests": 12, "micros": 1000000, "concurrency": 2
  },
  "models": { "<parent-profile-key>": "general", "<text-profile-key>": "analyst" },
  "min_quality": 0, "min_reliability": 0, "context_tokens": 8192
}
```

还须在主配置 `resources.rates` 中给每个模型提供有效报价。目录显示价、历史成功率和历史费用
都不能替代报价。当前支持可核验私有目录的 `chatgpt`、`claude`、`deepseek` 连接；不支持的
连接或无合格候选会拒绝派发，不尝试其他连接。开启全局 `routing` 也会对**父模型**执行路由
与授权检查，父模型必须支持工具；只支持文本的模型可作为子模型。

## 选择与审计

- 用 `/model fleet` 预览生效策略。全局、工作区、会话或 `--fleet-task` 任一层显式关闭
  上述四个开关之一，就无法启用子路由。关闭委派与关闭选模不同：前者不再提供委派，
  后者只允许沿用父模型。要求仅本地处理时，不向远端委派。
- 用户可用 `--fleet-task '{"child_model":"analyst","work":"inspect"}'` 指定子模型。
  各层指定不同子模型会报错。子模型显式指定优先，否则 `--model` 手选或
  `strategy: "manual"` 沿用父模型。手选也不能绕过授权、质量、可靠性、上下文或预算检查。
- 自动选择时，优先使用策略的 `work`，否则使用本批委派参数的 `work`：
  `conversation`、`inspect`、`extension`、`execute` 或 `edit`。这只是分类，不授权执行命令或写文件。
  启用 `evaluation` 且通过准入的候选均有足够同类验收样本时，
  按每个验收成功所消耗的总成本和总时延比较，可靠性同时受首验通过率下界约束。
  同类有效样本不足 5 个时不启用该比较，按[普通策略](agent-fleet.md)排序。
  仅信任宿主实际执行的验收序列和唯一轮次，不接受模型自报或缺少凭据的历史记录。
  区分首验通过、返工后通过、否决与独立故障。同一回执不增加样本，混合费用不计入父模型。
- 每个节点在发送前重新核对授权、目录、连接、胜出档案和报价。条件变化则停止，
  不用新的候选偷偷替换已入图的请求。图的 `origin.routes` 按节点顺序保存模型、档案键、
  类别、预估输入、微美元报价和选择理由，不保存密钥。实际用量按所选模型单独计价，
  `resources.delegate` 已计入总量，不能重复相加。没有回执的请求不视为退款。
  包含委派请求的轮次不写入父模型的成效历史，避免把混合成本与验收结果归到单一模型。
- 失败标签来自宿主类型，不解析模型文本。网络中断、服务错误和限流分别为
  `network`、`service`、`rate_limit`；`tool`、`acceptance`、`model` 区分工具、验收和模型响应问题。
  看到未确认请求时先检查图状态和费用，不自动改派或重放。

## 隔离回归

Unix 上使用临时目录、模拟目录和 Python 3 本地 worker，不需要真实密钥或联网：

```sh
env CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 cargo test --offline --locked --features bundled -p i --test agent fleet_route_cases
```
