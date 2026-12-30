# P9：Fleet 的任务质量与单位成本

2026-12-26，macOS arm64，Rust 1.97.1，Node 26.13.1。基线为本次开始时
**包含未提交修改的 P8.6 工作树**（HEAD `edaed70`），不是该提交的干净检出。
先保存源码快照，再在同一路径、同一编译配置分别构建。见[逐任务结果及二进制指纹](fleet-quality.bench.json)。
以下均为本地模拟厂商的协议测试，衡量的是给定策略的请求量与模拟成本，不是生产账单、真实模型质量或延迟保证。

## P9.1–3 决策与计量

1. **P9.1** 只在允许共享的 Auto 前台分组中比较更少的请求。没有时间定价时，
   用实际序列化的子请求历史估算固定输入，节省量须覆盖最大组的增量，峰值最多增加 25%。
   保留至少两组、原顺序、每组最多三项和 2048 字节指令限制，再走原上下文、路由、
   审批和预算检查。已有时间定价时仍走原报价策略。只配置了正的协调开销时，
   若上批可选、单轮、付费分析全部成功且回执完整，扣除协调开销后没有净重叠时间，
   普通后续工作转父线程（`no_overlap`）。不撤销已派发工作，不挡住独立复核或合规复用。
   不改变手动模式、明确要求分开、Goal 窗口或未授权的任务。
2. **P9.2** 新鲜前台复核的 `risks` 可逐条精确预测 `check:1` 至 `check:8`。
   每个编号只与下一次完整的宿主检查对照一次；失败记命中，通过记未复现。其余同号预测
   记重复，散文、越界、未执行、取消、拒批、检查文件失效及被追加消息取代的预测记未验证。
   返工不重复计分；新的未验证答复被撤回不会影响上一轮已结算结果。非本机输入可使预测
   失效，不能打开委派。报告仅含计数，不从后台收取、复用或崩溃回放重复记分。
   命中仅说明该编号失败，不证明根因、版本一致或建议有效；未复现也可能是已提前修复。
   这些计数不参与审批、复核豁免、验收或 Goal 完成判定。
3. **P9.3** `node scripts/fleet_quality.mjs REPORT1.json REPORT2.json ...` 只读显式给出的
   v1 `--task-report`。每次尝试一个文件，失败也要传入。P9.3 拒绝重复路径或同一文件的硬链接，
   P9.4 另查报告标识（见下文）；调用方须保证任务集、费率、检查和取样口径一致。
   仅 `completed + verified + passed` 计成功。分子为全组所有尝试的总消耗，已含父线程、
   子请求、复核、修复及失败，不再加子账；分母为验收成功数。缺回执、待结算或定价不全
   不给出单位金额；缺失的 token 或时长分别标为 null。无成功时不计算单位值。
   `findingReports` 表示带计数的报告数，不是复核次数；旧报告没有这些数据，不能当成零。

## P8.6 与 P9.3 配对复测

保留两份对应工作树，各自使用下列构建参数，复制各自的 `i` 到不同路径作为 BEFORE、AFTER。
已知脏基线不能只用 HEAD 还原。使用至少两个可用并发槽，脚本不绕过宿主资源限制。

```sh
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
cargo +1.97.1 build --offline --locked --features bundled -p i --bin i
node scripts/check_fleet_quality.mjs "$BEFORE" "$AFTER" 4
node scripts/check_fleet_coding.mjs "$BEFORE"
node scripts/check_fleet_coding.mjs "$AFTER"
```

每对交替先后顺序，各自新建临时 HOME、配置、工作区和回环 HTTP 服务。每版在一个
会话中连续处理四份不同的 CSV 库存表，实际读取、分工计算六行可用库存、写文件、
前台复核和执行 `--verify`。模拟父线程在普通分工仍可用时请求额外两项重算；
不论是否允许重算，必须完成一次复核。第二份故意出错且只允许一次返工，第四份故意
出错且不可返工。独立的文件包含及存在检查之外，脚本逐字核对原文件、结果文件、
失败退出码、复核内容及账目。固定上限每项 20 请求、2,000,000 微美元、4 路，
`overhead_ms=1500`，无时间定价。按每个请求正文和回复分别向上取整，4 字节一个模拟
token，输入/输出每 token 2/10 微美元，无缓存折扣。每项总量与 HTTP 端计数逐一核对。

下表为每组四项的结果。四对的非时间字段完全一致；共 16 项/版，12 项验收通过，
16 次复核、4 次返工、4 次最终失败。每对分别断言单位输入和金额严格下降。

| 每组指标 | P8.6 | P9 |
| --- | ---: | ---: |
| 首次通过 / 最终通过 | 2/4 → 3/4 | 2/4 → 3/4 |
| 主计算子请求 / 附加重算 / 必要复核 | 8 / 8 / 4 | 8 / 0 / 4 |
| 全部请求 / 子请求 | 47 / 20 | 35 / 12 |
| 含返工的第二项 / 最终失败项（微美元） | 46,518 / 53,834 | 37,388 / 39,952 |
| 整组微美元 / 未知费用项 | 174,136 / 0 | 134,540 / 0 |
| 每成功项输入 / 输出 token | 26,282.67 / 548 | 20,138.33 / 457 |
| 每成功项微美元 | 58,045.33 | 44,846.67 |
| 预测命中 / 未复现 / 重复 / 未验证 | N/A | 2 / 4 / 2 / 4 |

单位输入下降 **23.38%**，单位模拟成本下降 **22.74%**。本机内存压力下两版六项均已分为两组，
节省来自不再派发无净重叠收益的重算、少一次父线程往返及后续更短的历史；不是把三组降到两组的实测。
四路容量、5–8 项的紧凑分组由单测验证；耗时只记录任务报告值，不作性能门槛。
P9 对自身的负对照金额相同，按预期在基线重算次数断言处拒绝。独立的
`check_fleet_coding.mjs` 对照两版 Solo 和 Auto 各 5/5 成功，首过 4/5、各返工一次，
请求和微美元分别保持 15 / 92,822 和 29 / 111,244，说明不触发此策略时不一定有收益。
另两项生命周期检查保持 Goal 改向后不做旧编辑、丢回执后保留未结算并禁止重放。

## P9.1–3 质量检查

在隔离源码副本使用独立 Cargo target；常规构建不插桩。执行：

```sh
cargo +1.97.1 fmt --all -- --check
git diff --check
cargo +1.97.1 clippy --offline --locked --features bundled -p i --lib --bin i --test agent --no-deps -- -D warnings
cargo +1.97.1 build --offline --locked --manifest-path tools/test-fixtures/Cargo.toml --target-dir "$FIXTURES"
I_TEST_FIXTURE_BIN="$FIXTURES/debug/i-test-fixtures" cargo +1.97.1 test --offline --locked --features bundled -p i --bin i --test agent --no-fail-fast -- --test-threads=4
cargo +1.97.1 test --offline --locked -p i-agent --lib -- --test-threads=2
node --test scripts/test_fleet_quality.mjs
```

编译、格式、静态检查通过，无新增死代码告警；三个新增 JS 文件均通过 `node --check`。
常规 Rust 测试 247 + 260 + 107 = 614 通过，5 个原有忽略项（会话检查及离线基准）未运行；
Node 汇总测试 4/4。额外核查未跟踪文件的行尾空白。先红后绿：只设协调开销仍重复付费、
远端输入后仍计旧预测、未重新验收的答复被替换却撤销上一轮命中。还验证了审批拒绝无命令
副作用、检查文件变化、返工、后台复核结算、预算不足不建图及实际验证期间改向（两次本地检查、一次复核）。

同口径覆盖率：上述 Rust 二进制和 agent 集成测试加过滤器
`-- fleet:: fleet_delegate_cases:: verification:: capabilities:: --test-threads=4`，
基线 106 + 70、候选 114 + 73 通过。独立 target，`RUSTC_BOOTSTRAP=1`，
`RUSTFLAGS="-C instrument-coverage -Zcoverage-options=branch"`，LLVM 22
`llvm-profdata merge -sparse` 后对 CLI 和两个测试程序联合 `llvm-cov export -format=lcov`。
行按 LH/LF，改动按 `git diff --no-index --unified=0` 相对开工快照的新增行与 DA 交集。
含内联测试和所列集成测试，不含生成代码；非暂存区对 HEAD 的提交门禁。

| Rust 文件（默认相对 apps/i/src） | 基线行 | 候选行 | 改动行 | 基线分支 | 候选分支 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `fleet/delegate.rs` | 1391/1416 | 1403/1429 | 20/21 | 443/484 | 448/488 |
| `fleet/delegate/planning.rs` | 154/155 | 233/234 | 75/75 | 30/32 | 42/44 |
| `fleet/delegate/inquiry.rs` | 195/196 | 205/206 | 11/11 | 46/50 | 46/50 |
| `fleet/delegate/analysis.rs` | 119/120 | 119/120 | N/A | 32/34 | 32/34 |
| `fleet/execution.rs` | 619/630 | 624/635 | 17/17 | 150/166 | 152/168 |
| `native_host.rs` | 866/1410 | 900/1415 | 5/5 | 194/494 | 197/494 |
| `verification.rs` | 248/326 | 363/400 | 74/74 | 38/92 | 57/96 |
| `tests/fleet_delegate_cases/planning.rs` | 106/107 | 289/291 | 177/178 | 11/14 | 15/18 |
| `fleet/execution/gain.rs` | 159/159 | 196/196 | 43/43 | 34/36 | 45/46 |
| `fleet/execution/findings.rs` | N/A | 110/110 | 110/110 | N/A | 12/12 |
| `capabilities.rs` | 772/907 | 835/954 | 54/54 | 122/196 | 127/194 |
| 合计 | 4629/5426 | 5277/5990 | 586/588 | 1100/1598 | 1173/1644 |

Rust 改动行 99.66%，各有可执行改动的文件均 ≥95%。未命中 `delegate.rs:641` 的错误传播和
集成测试 `planning.rs:144` 的失败诊断；`analysis.rs` 只改常量。分支表用 BRH/BRF；
LLVM 的逐条 BRDA 与汇总不同（1125/1594 → 1197/1640，改动记录 60/60）。
两次导出均有一个 Tokio mpsc block offset 的 profile mismatch，不在所列文件。
Node 测试运行器 `--experimental-test-coverage --test-reporter=lcov` 合并汇总测试和
一对显式指定次数的回环测试，按 Node 源码行口径：三个新文件
`fleet_quality.mjs` 75/75 行、62/62 分支，`test_fleet_quality.mjs` 99/99、22/22，
`check_fleet_quality.mjs` 152/152、58/59（未走默认对数）。合计 326/326、142/143。

该局部范围未达到 80% 总分支目标，宿主、验证和能力文件也仍低于关键模块整体
95% 行、90% 分支目标，不能将改动行达标解释成整个模块达标。未测全仓整体 85/80、
全平台、万节点耐久、真实服务、生产费率或真实评审准确率。未提交，提交前仍须按仓库规则
复查实际暂存范围和未达标项；如需例外应由维护者明确批准。

## P9.4：单通道派发与报告核对

### 派发前判断

Auto 自主决定的跨模块前台分工，通过原有预算和时间收益检查后，如果有多个任务、
实际只有一个可用槽且总报价为正，就不建图、不发这批子请求，交给父线程处理。
与执行完一批才观察到的 `no_overlap` 不同，`agent.route.reason: "serial_capacity"`
不需要历史样本。`quote_micros` 是未执行批次的报价，不能计入费用。
独立复核和经校验的免费复用仍可用；显式要求分开、手动模式、Goal、后台工作、
单项和零报价批次不由此规则拦截。后续验收触发返工时，最终原因可为 `verifier_repair`。

### 汇总输入

- 新的 v1 `--task-report` 每次生成独立的 `attempt_id`：随机 UUID v4 的 32 个小写
  十六进制字符，不编码会话、路径或任务。标识的是一次尝试，不是同一需求的所有重试。
  文件改名或复制不会改变 ID。离线汇总时，同一个文件传两次、不同文件中 ID 重复
  （即使内容不同）或显式 ID 格式错误都会拒绝整组，不挑选有利记录。
  旧 v1 缺少 ID 时仍逐份计入，并增加 `unidentifiedAttempts`，不按内容猜测重复；
  调用方仍须排除无标识的副本。标识不能证明文件真实性或输入集合完整。
- `model`、`summary`、`cache_refresh`、`delegate` 四条通道分别核对请求与响应，
  再与总量核对。缺通道、请求冲突、待结算、仍有预留或交付状态未知，都不能计算
  该组单位费用和 token。定价不全、交付金额与总额不符或各通道金额之和对不上时，
  `unknownCosts` 增加且 `perAccepted.micros` 为 `null`，不把差额当零；
  仅容许浮点求和舍入误差，最多半微美元。输入和输出 token 分别核对，单项缺报
  不抹去其他完整指标。核对失败不删除该次尝试，也不改变宿主验收结果。

### 单通道配对复测

使用上文相同的离线构建参数，分别保存 P9.3 和 P9.4 的二进制。
这里的 `BEFORE` **不是** P8.6。使用 P9.4 脚本运行：

```sh
node --test --experimental-test-coverage scripts/test_fleet_quality.mjs
node scripts/check_fleet_quality.mjs "$BEFORE" "$AFTER" 4 --serial
```

[四对匿名结果与二进制指纹](fleet-quality-serial.bench.json)。仍使用上述四项 CSV 任务、
费率、独立检查和交替顺序，但设 `concurrency:1`、`related:false`，不测试共享分组。
P9.3 每项先串行派六个分析子请求；P9.4 由父线程根据实际读取的 CSV 计算。
两边均无附加重算，且每项都必须单独复核一次。下表每列为一组四项，四轮非时间数据相同。

| 每组指标 | P9.3 | P9.4 |
| --- | ---: | ---: |
| 首次通过 / 最终通过 | 2/4 → 3/4 | 2/4 → 3/4 |
| 主计算子请求 / 必要复核 | 24 / 4 | 0 / 4 |
| 全部请求 / 子请求 | 51 / 28 | 27 / 4 |
| 返工项 / 最终失败项（微美元） | 38,604 / 41,378 | 34,984 / 36,696 |
| 整组微美元 / 未知费用项 | 139,326 / 0 | 125,208 / 0 |
| 每成功项输入 / 输出 token | 20,896 / 465 | 18,703 / 433 |
| 每成功项微美元 | 46,442 | 41,736 |
| 预测命中 / 未复现 / 重复 / 未验证 | 2 / 4 / 2 / 4 | 2 / 4 / 2 / 4 |
| 无尝试标识的报告 | 4 | 0 |

每版共 16 项，验收通过 12 项、必要复核 16 次、返工 4 次、最终失败 4 次。
计入返工和失败后，单位输入下降 **10.49%**，单位模拟成本下降 **10.13%**。
四对中两对的单位耗时更长，不宣称提速。本轮只覆盖上述单通道模拟场景，
不与此前多通道降幅叠加，不代表生产收益；上文 P9.1–3 的行、分支覆盖率不含本轮改动。

### P9.4 局部回归范围

基线为 P9.3 工作树，改动行与该快照比较，不是相对上个发行标签。包括测试代码。

- Rust 1.97.1、LLVM 22，使用 `-C instrument-coverage -Zcoverage-options=branch`，
  `cargo test --offline --locked --features bundled -p i --bin i --test agent -- fleet:: fleet_delegate_cases:: turn:: task_report`。
  命中 98 个单元和 77 个集成测试，包含独立进程的 Goal、显式分工、复核和复用。
  统计 `turn.rs`、`session_meter.rs`、Fleet 的 `execution.rs`、`execution/gain.rs`
  和 `fleet_delegate_cases/planning.rs`：行 1,416/1,534 → 1,523/1,641，
  LLVM 分支 273/344 → 286/354。改动行 106/107，未命中的是 Goal 测试中
  成功调用的错误传播路径；导出时 LLVM 报告 1 个函数的 profile 不匹配。
- 单独运行 `cargo test --offline --locked --features bundled -p i -p i-session --lib -- session_meter`，
  `session_meter.rs` 计入自身单元测试后，行 114/118 → 122/126，改动行 8/8，
  分支两版均为 12/16，仍低于关键模块分支目标。不与上行重复相加。
- Node 26 的 `--experimental-test-coverage` 合并汇总器测试和两种离线对照运行，
  三个 `*fleet_quality.mjs` 文件行 326/326 → 482/482，分支 142/143 → 218/218，
  改动行 188/188、分支 96/96。以上不是全仓或整个发布候选的覆盖率。
