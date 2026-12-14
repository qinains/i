# Lean 三组对照

默认保留一套 Lean。脚本是可选能力，是否调用由模型决定。分页上限是实验参数，不是另一套运行模式。

| 组 | 清单 | 对照目的 |
|---|---|---|
| A · `lean` | 内置 Lean | 基线 |
| B · `script` | A + 可选只读 SQLite 插件 | 看提供查询能力的净效果 |
| C · `script-preview` | B + `output_preview_bytes:512` | 看缩短**已分页输出**的预览是否有用 |

C 不改变归档全文、短输出、工具定义和分页读取上限。若输出根本没有分页，或动态预算本来就不超过 512 字节，
不能将成本差归因于预览。B/C 都不强迫使用 SQL；它们不测试 Python 和 Node 的速度。后两者另有离线批处理测试。

## 复现

需要 Node 22、Python 3.11+、支持资源限额的 SQLite 和本地构建的 `i`。
完整文件对照使用 POSIX 目录句柄；在不支持的平台上不降低文件校验要求。

```sh
cargo build --locked --bin i
python3 -I -S -B plugins/script/test_worker.py
python3 -I -S -B scripts/test_eval_sqlite.py
I_EVAL_TEST_BINARY=target/debug/i node --test scripts/test_eval_lean.mjs scripts/test_eval_lean_native.mjs scripts/test_audit_lean.mjs
node scripts/eval_lean.mjs --plan target/debug/i gpt-5.6-luna --suite lean-abc --steps 6 --max-requests 288 --rates scripts/eval_lean_rates.json
node scripts/eval_lean.mjs --plan target/debug/i deepseek-flash --single-model --deepseek --suite lean-abc --steps 6 --max-requests 126 --rates scripts/eval_lean_rates.json
```

`--plan` 不发模型请求。核对计划后才把它替换为 `--run`。第一条计划使用已绑定 ChatGPT 的当前模型及指定的第二个模型；
第二条只使用环境变量 `DEEPSEEK_API_KEY`，沿用历史的纯文字题集。这是评测选择，不是模型能力声明。
`--suite lean-abc` 可显式传 `--images on` 加入双图题，或 `--images off` 排除它，两个连接都适用。
第二条命令若加入双图题，6 步完整计划上限由 126 次变为 144 次；原预算不会自动扩大。
也可以加 `--only csv-large,logs-10m` 缩小范围。
每组每题独立工作区、独立会话，同一题面和输入，轮换组顺序。每题最多 6 步，关闭自动重试。
请求上限按模型数 × 题数 × 3 × 重复轮数 × 步数计算，超出显式预算时拒绝运行。
不加载真实项目说明，审批钩子禁用 Shell 和任意写入；报告目录中的合成会话和配置只留本机。

### 小样本能力复检

`plugins/model-evaluation/probe.mjs` 是独立可选的 Node 插件（22.2+，无需 npm 依赖），与 A/B/C 复用合成图片。
可先离线查看上限和协议，或执行带模拟响应的测试：

```sh
node plugins/model-evaluation/probe.mjs --model deepseek-flash --images
node --test plugins/model-evaluation/probe.test.mjs
```

独立插件仅在添加 `--run` 时读取环境变量 `API_KEY` 并向固定的
`https://api.deepseek.com/chat/completions` 发出计费请求。不指定 `--images` 最多 3 次，指定则最多 4 次。
每次限制 128 输出 token，15 秒超时，响应不超过 64 KiB，不重试、不跟随重定向、不执行模型返回的工具。
原生调用使用受信任的系统 Node 绝对路径，隔离当前目录和进程环境。指定代理时只向子进程传递选中的
无凭据 HTTP(S) 代理（`HTTPS_PROXY`），并要求 Node 支持 `--use-env-proxy`；不支持则停止，不会降级直连。
不加载项目、会话或个人提示词。stdout 为一行 JSON，只含模型、测试结果、HTTP 状态和可用的计量；不输出原始响应。

- 前两次共享同一份合成账本前缀，更换问题。严格 JSON 结构与计算正确性分开记录。仅当第二次请求明确报告
  读取缓存才记为 `cache: pass`，并不证明缓存内容完全来自第一次请求；没有命中不是不支持。
- 第三次检查模型能否返回虚构函数及有效参数；`parallel_tools` 仅说明能在同一回复中正确返回两个独立调用，
  不代表主机并发执行。可选图片题检查两张 PNG 读图计数和简短回答。
- `pass` 是样本通过，`fail` 是有回答但不符合要求，`unsupported` 仅用于服务端明确拒绝相关特性。
  网络、认证、限流、数据不足等记 `unknown`，未选择图像为 `skipped`。授权、网络或服务异常会提前停止。
  单次结果不能证明模型版本变更，亦不应据此放宽权限、调整上下文窗口或取代完整的质量和成本对照。

| 场景 | 验收 |
|---|---|
| `csv-large` | 3,000 行，校验过滤后的数量和带符号净额 |
| `logs-10m` | 8 份共 10 MiB，校验重试次数和最大延迟 |
| `config-merge` | 多文件配置合并，对照标准答案 |
| `repair-sql` | 只允许写 `report.sql`，在三组数据上执行并核对列名、结果和空集 |
| `export-coast` | 从已有长对话找回约束，不用真实会话 |
| `image-pair` | 两张合成图分别计数，必须有两次相应的看图结果 |
| `blocking-job` | 工具阻塞 3 秒后给回执，验证等待和实际返回值，不代表数小时压力测试 |
| `archive-incident` | 从已有归档取证，必须有含正确代码的工具结果 |

结果目录保留 `report.json` 和同目录各 `*.task-report.json`。用
`node scripts/audit_lean.mjs /path/to/report.json` 重算计量、分组和两两比较。
`observed_runs` 是有工具证据的轮数；看 `sql_runs`、`sql_result_runs`、`paged_runs` 时同时看这个分母。
无计量不按零成本处理。首个变化、最终请求体覆盖和模型缓存读数是三件不同的事，见[审计说明](lean-meter.md)。

### 区分输出格式与任务失败

每组的 `wrong_by_reason` 只拆分已结束且未通过的 `wrong`，仅列非零项。明细在该轮的
`evidence.failure_reason`。步数耗尽、连接失败和其他未完成的任务仍按 `status` 单列。

- `format_only`：整段回复不满足结构化输出约定，但唯一 JSON 代码块可独立解析，且值与预期完全相同。
- `invalid_format`：无法按约定解析，不能确认值正确。`wrong_value`：可解析但值不对，或纯文本回执不匹配。
- `missing_evidence`：缺必要的工具证据，优先于格式诊断。`artifact`：缺少产物或未通过实际 SQL 验收。
- `unclassified`：旧报告未记录失败原因。不会根据代码块猜测为成功，也不从总成本中扣除这类运行。

### 离线验证长会话恢复

```sh
I_EVAL_TEST_BINARY=target/debug/i node --test --test-name-pattern='long goal' scripts/test_eval_lean_native.mjs
```

使用真实 CLI、临时工作区和仅监听本机的合成模型。复用长会话夹具，在两次文件追加各自完成、下一次请求到达时
执行 `/goal pause`，重启进程查看目标，再用 `/goal resume` 继续。断言查看状态不发请求、两次文件追加各一次、
历史约束保留。总计 5 个本地 HTTP 请求（含 2 个被中断的请求），每次后续请求均完整保留上一请求的消息前缀。
这验证了请求形状和恢复边界，不代表服务端缓存命中，也不覆盖工具执行结果未知时的强制恢复。

## 实测与取舍

本轮按任务质量、含缓存的参考总成本、请求数、累计耗时排序。缓存率按配对 token 加权，仅作诊断，
不重复奖励；每成功任务成本包含失败尝试。先看同模型、同题、同轮是否有质量得失，互有胜负不自动换默认值。
费率取自 `scripts/eval_lean_rates.json`，不是扣款凭证。

首轮 Sol、Luna 各 8 题，Flash 7 题，每题每组 1 次，共 69 次运行。Sol 的 `repair-sql` A 组在提交前连接失败，
下表去掉该题同模型的整组三次，保留步数耗尽和错误答案。原始报告不删除失败记录，也不拿复测替换。

| 组 | 通过 | 参考总额 USD | 请求 | 累计秒 | 缓存率 | USD / 成功任务 |
|---|---:|---:|---:|---:|---:|---:|
| A | 19/22 | 0.144032 | 68 | 234.6 | 26.7% | 0.007581 |
| B | 18/22 | 0.170522 | 75 | 241.5 | 38.6% | 0.009473 |
| C | 18/22 | 0.137824 | 68 | 238.6 | 39.7% | 0.007657 |

- 分模型 A/B/C：Sol 7/7、7/7、7/7；Luna 8/8、8/8、7/8；Flash 4/7、3/7、4/7。
  Flash 有 8 个未通过结果包含正确的 JSON 代码块，但其后还有解释。单独计为格式诊断，
  不修改原始评分。结构化题接受可解析的整段 JSON、末尾代码块或末行 JSON。
- 首轮 B/C 这 44 次运行都没有观察到分页引用，不能据此认定 512 字节更省。默认不挂载 SQL，预览仍动态分配。
- 离线重放首轮 CSV、日志的 69 次 SQL 调用，允许字符串匹配 `glob`、`instr` 和类型检查 `typeof`
  后，拒绝数从 32 降到 3，原有成功结果均相同。独立复测两题 18 次，Luna 有两次提交前连接失败；
  另测 Sol 修复题三组均通过。
- 9 次旧历史变化都落在第 6 次请求的上一条尾部。离线捕获确认倒数第二次的临时提示在下一轮被移除。
  现在只在还剩 1 次请求时提示；上下文和费用预警独立保留。六步离线用例验证完整旧消息序列不变。
  改后 Luna 和 Flash 各复测两题三组，Luna 6/6、Flash 0/6；Flash 的 25 个 HTTP 后续样本和
  Luna 的 13 个主机侧后续样本全是追加。没有证据证明改动提高了正确率或服务端缓存命中。
- A/B/C 使用原安装版 ChatGPT worker，只能观察主机投影。另用新构建的 worker 跑 Sol 三个短请求，
  实际请求体 361 → 667 → 973 字节，两次完整追加，缓存读取仍为 0。Flash 的 HTTP 样本由原生端直接记录。

以上首轮和复测共 102 次运行、344 次请求尝试、341 个响应。另有 3 个独立 worker 探针响应。
合计 344 个有定价响应约 0.700189 USD；3 次提交前失败未计价。样本量小，跨模型缓存行为和任务分布不同，
不要把这些数外推到用户项目或用混合成本决定模型路由。
