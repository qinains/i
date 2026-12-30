# Fleet：有界递归拆分

这是一条**显式授权的本机任务图**路径。已领取 `agent` 的 worker 可以交回答案，也可以
交回结构化拆分建议。只有宿主能校验并修改图。建议不包含命令、审批或验收授权。
不配置 `expansion` 的图维持原行为；`fleet_delegate` 创建的委派图不接受 CLI 拆分。
参见[任务图与分支](fleet-threads.md)。

## 五节点示例

在仓库根目录执行。需要 POSIX shell 和 `jq`。示例用新建临时目录隔离工作区、配置和数据，
由脚本扮演 worker；不会调用厂商或修改当前会话。打印的临时路径留作复核，包含派发凭据，
请勿分享。

```sh
cargo build --offline --locked --features bundled --bin i
(
  set -eu
  bin="$PWD/target/debug/i"
  tmp="$(mktemp -d)"
  printf 'isolated workspace: %s\n' "$tmp"
  export HOME="$tmp" I_CONFIG_DIR="$tmp/config" I_DATA_DIR="$tmp/data"
  export I_CACHE_DIR="$tmp/cache" I_RUNTIME_DIR="$tmp/runtime"
  mkdir -p "$I_CONFIG_DIR" "$tmp/work"
  cd "$tmp/work"
  fleet() { "$bin" --fleet "$@"; }

  printf '%s\n' '{"global":{"collaboration":true,"requests":9,"concurrency":2},"models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192}' > "$I_CONFIG_DIR/fleet.json"
  jq -n --argjson deadline "$(($(date +%s) + 3600))" '{
    "version":1,"budget":9,"concurrency":2,
    "expansion":{"max_depth":2,"max_fanout":3,"max_nodes":5,
                 "deadline":$deadline,"reserve":2},
    "tasks":[{"id":1,"op":"agent","instruction":"报告待办项总数"}]
  }' > plan.json
  fleet init example plan.json

  fleet pull example planner > root.json
  jq -ce '{ticket, tasks:[{"id":2,"op":"agent","instruction":"统计两个片段"}]}' root.json > first.json
  fleet expand example < first.json

  fleet pull example counter > child.json
  jq -ce '{ticket, tasks:[
    {"id":3,"op":"count","instruction":"TODO","input":"TODO a"},
    {"id":4,"op":"count","instruction":"TODO","input":"TODO b, TODO c"},
    {"id":5,"op":"sum","depends_on":[3,4]}
  ]}' child.json > second.json
  fleet expand example < second.json
  fleet run example

  fleet pull example counter > child-join.json
  jq -e '.ticket.id==2 and .ticket.epoch==2 and .expanded and .dependencies==[[3,"1"],[4,"2"],[5,"3"]]' child-join.json
  jq -c '{ticket,answer:.dependencies[2][1]}' child-join.json > answer.json
  fleet submit example < answer.json
  fleet results example | jq -e 'any(.[]; .id==2 and .state=="review" and .answer=="3")'
  fleet review example 2 2 accept

  fleet pull example planner > root-join.json
  jq -e '.ticket.id==1 and .ticket.epoch==2 and .dependencies==[[2,"3"]]' root-join.json
  jq -c '{ticket,answer:.dependencies[0][1]}' root-join.json > report.json
  fleet submit example < report.json
  fleet results example | jq -e 'any(.[]; .id==1 and .state=="review" and .answer=="3")'
  fleet review example 1 2 accept
  fleet history example 2
  fleet status example | jq -e '
    .complete and .nodes==5 and .expansion.spare==0 and .peak_leases<=2
    and .budget=={"available":2,"reserved":0,"unconfirmed":0,"settled":7}'
)
```

第 1、2 号节点各派发两次：第一次拆分，第二次汇总。三个本机节点各派发一次。
共 7 次派发、5 个逻辑节点，保留 2 个单位。这里取第 5 号节点的和，不把父节点收到的
三个值再次相加。生产使用时，只有独立验证过答复的宿主才应执行 `review … accept`。

## 提案和验收

- `i --fleet expand NAME` 从标准输入读取单个 JSON 对象，必须包含原始 `ticket` 和
  `tasks` 数组，不接受 `answer`。`i --fleet stream NAME WORKER` 也接受相同格式，
  每次只能应答当前一张 ticket。一帧限 65536 字节，流式包含换行。流结束时的
  `received` 包含成功拆分，不表示整张图完成。
- 每个节点最多拆一次。编号为全图唯一的正整数。提案只能依赖本批兄弟节点，不得引入
  环、祖先、外部分支或重复边。相同操作、去首尾空白后的指令、输入及同一依赖集合，
  在同一提案中只接受一份。不能仅靠更换编号或调整依赖顺序重复派发。
- 子节点优先级不会高于父级，继承其显式互斥资源，不能另换资源。父节点原有依赖和
  新增直接子节点合计最多 64 个。`pull` 返回 `depth`、`parent`、`expanded`；
  只有全部直接前置节点都已验收，父节点才可再次领取，且 `epoch` 会递增。
  `dependencies` 按 ID 排序，仅包含已通过验收的直接结果。
- worker 不能提供 `expected`。默认由宿主审核 agent 的自由文本。已知唯一答案时，
  可由宿主在初始化计划的 `expansion` 中配置 `"expected":"3"`，对**新增** agent
  统一做精确匹配；不随工作载荷发送。初始节点按自身的 `expected` 判定。
  不匹配的结果不能强制通过。`count` 与 `sum` 仍由协调器复算。
- 拒绝拆分不会插入部分节点、重复收费或退还原派发。原 ticket 仍有效时可以更正提案
  或提交答案。若断线后不知道是否成功，先核查 `history` 和 `status`；不要重跑外部动作。
  成功拆分后原 ticket 失效，过期或已取消的 ticket 不能拆分。

## 限制和预算

| 计划字段 | 含义 |
|---|---|
| `max_depth` | 1–32，根深度为 0。达到上限后只能答复，不能继续拆分。 |
| `max_fanout` | 每次拆分最多 1–64 个节点。 |
| `max_nodes` | 计入全部初始及新增节点，最多 100000。 |
| `deadline` | 未来的 Unix 时间戳，单位秒。过期后停止新租约、续租、派发、拆分与重试，不自动撤销已发送请求。 |
| `reserve` | 至少 2 个派发单位，留给父线程与验收，不可被拆分、重试动用。 |
| `concurrency` | 计划顶层字段，整图共享 1–128 的租约上限，仍受宿主授权和实际容量约束。 |

根预算不随节点增殖。`expansion.spare` 初值为 `budget - 初始节点数 - reserve`；
新增 N 个节点时减少 N+1，额外的 1 是原节点回到队列汇总的额度。
人工 `review … retry` 还需 1 个单位。`spare` 是同一根预算中可再安排的部分，不是额外余额。
执行中的 `budget.available + reserved + unconfirmed + settled` 恒等于初始 `budget`。
这里计派发次数，不是线上厂商费用，也不代替 Goal 的持久预算。

取消用 `i --fleet cancel NAME`。已派发但未确认的操作保留在 `unconfirmed` 中，
不因取消或重启退款，也不自动重发。重启后在原工作目录、同一套数据目录下继续查询，
用 `run` 处理就绪的本机节点、用 `pull` 或 `stream` 领取 agent。`null` 只表示此刻无可派发任务。
