# Lean 请求体与缓存诊断

先看任务是否答对，再看已覆盖计价的总成本；缓存命中率不重复折算成收益。以下读数只描述本机观察到的请求和服务商返回的用量，不证明服务端实际路由。

离线 A/B 评测中，`cache_paired_responses` 是报告的配对响应数，`cache_counted_responses` 是有有效输入及缓存 token 数、实际用于计算命中率的响应数。比如 4 次请求只拿到 2 次完整读数，即使这 2 次命中率为 100%，也不能据此判胜。只有双方读数都覆盖全部请求，且质量、成本、请求数和耗时均打平时，才用命中率决胜。

## 查看

- 终端 `/meter`、`/cache` 和浏览器 Meter：显示主模型响应中有请求体记录的数量、最近一次模型请求的 JSON 字节数、与上次主模型请求的差值、前缀稳定次数及稳定组的服务端命中率。摘要另计，不加入稳定组。
- 模型按需调用 `runtime_status({"meter":true})`，查看 `http_body_bytes`、`http_body_bytes_delta`、`section_json_bytes_delta`、`model_responses` 和 `prefix_stats`。默认无参数只给环境、权限、用量、预算等摘要，不带逐请求诊断。
- `fold_stats` 仅统计下一次主请求前实际改变投影的折叠或恢复。同一请求前的操作合并计算，预览、回滚和净投影不变不计。只比较变化的区间，按字节和图片配置估算减少或恢复的 token；变化区间缺少图片估值时只计变更，不计入 `measured`。这不是计费节省。
- `paired_cache_reads` 仅配对同一任务内变更前后都报告有效缓存读数的相邻主响应，跳过摘要请求。下降和上升分别累计，缺失不按零算。`/model history` 汇总这些数字与前缀变化；前缀变化和缓存下降是同时观察到的现象，不能证明折叠导致缓存失效。
- `prefix_stats.http_body_samples` 是完成响应中有最终请求体记录的次数。例：`0/3` 表示三次响应都没有可用请求体审计，**不是**三次缓存未命中。首次请求没有可比前缀，差值为 `null`；`0` 表示两次 JSON 长度恰好相同，不表示内容相同。
- 对拥有有效输入及缓存读数的稳定组，以缓存 token 总量除以输入 token 总量；无有效读数则不报告比率。稳定指系统和工具不变、已比较的非空旧输入完整一致或只追加。修改旧图片和追加新图片是两种不同情况。扫描不完整不算稳定。

## 离线报告

```sh
node scripts/audit_lean.mjs /path/to/report.json
node scripts/audit_lean.mjs /path/to/run.task-report.json
```

多组对照需要保留同目录下各次任务报告。每组 `http_body_coverage` 的分母为有效报告中的请求次数（含摘要和失败请求），分子为有有效 HTTP 体采样的请求编号数。每次任务最多采样 32 次，所以长任务可能只有部分覆盖；这与界面按已完成主模型响应统计的分母不同。查看 `metered_runs` 确认缺失的报告。

| 阶段 | 记录位置 |
|---|---|
| `native_http_body` | CLI 直连，插件钩子处理完、发送前的 JSON |
| `chatgpt_worker_http_body` | ChatGPT worker 完成模型响应后回传的最终请求体结构 |
| `browser_http_body` | 浏览器直连或向中继发出的 JSON，不代表中继之后的请求 |
| `host_before_plugin` | 主机交给插件的投影，例如旧 worker 无有效审计，或浏览器调用本机连接插件；不计入 HTTP 覆盖 |

浏览器可显式启用 `agent.set_request_audit(true)`，读取 `request_audit` 事件的 `stage`、`kind`、`request`、`data`。任务报告及事件的结构诊断不导出正文、工具名称、认证头、缓存键或内部比较哈希。

各阶段 `first_change_counts` 和 `body_bytes_delta` 只比较同任务、同阶段、连续编号的主模型请求，不跨越缺口或摘要。旧报告可根据相邻的 `body_bytes` 还原差值；没有分区差值则对应中位数为 `null`。分区包括系统、工具定义、当前输入、历史、工具输出和图片；新增或移除的分区在对应一侧按零计算。JSON 包装、参数等未全部分摊，分区之和不一定等于总差值。字节变化既不是 token 增量，也不是网络流量或账单。
