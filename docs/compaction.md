# Replaceable compaction and built-in worker bindings

Compaction is an optional **`compact` worker module**, separate from `budget`.
The built-in module is a default policy, not a required implementation. A
replacement can choose retention, prompts, image handling and postprocessing,
or return a locally produced summary without a summary-model request.

## Enable or replace

- `full` includes both budgeting and compaction; the default `lean` uses budgeting without automatic compaction.
- `compact` includes budget + compact; `responses-compact` also includes Responses.
- `budget` and `responses-budget` now provide budgeting **without** compaction.
- Portable `plugins.json` can use `"disabled":["compact"]` to remove compaction
  while retaining budget checks. Lean can fold old evidence locally without
  using a summary model; if that is insufficient, it stops before model HTTP.

For the built-in policy, `config_dir/compact.json` accepts:

```json
{"enabled":true,"keep_recent":4,"images":"keep","prompt":"prompts/compact.txt"}
```

All fields are optional. `keep_recent` is 1..10000 and is a minimum; complete
recent tool batches can retain more. The module follows the budget's `compact`
recommendation. `prompt` is relative to this configuration file; absent it, an
embedded default is used (or a prompt supplied by an earlier hook). Prompts are
bounded to 32000 characters and support `{{workspace}}`. `images` is
`keep`, `omit` or `describe`; absent it, the API budget's model-specific `images`
setting is used, otherwise `keep`. Budget image planning still requires
`image_tokens`. `enabled:false` disables this policy without disabling budgeting.

**Replace an implementation** in the host-specific
`~/.i/config/bindings.json` (or `$I_CONFIG_DIR/bindings.json`):

```json
{
  "compact": {
    "exec": ["/absolute/path/to/my-compactor", "--my-option"],
    "cwd": "/absolute/path/to/plugin-config"
  }
}
```

`cwd` is optional; ordinary generated workers default to the platform config
directory. Executable and explicit cwd paths must be absolute. `exec` is an argv
array, never a shell command. Unknown module names, invalid bindings and worker
failures are errors: **there is no silent fallback to the built-in module**.
Do not put credentials in argv or JSON settings.

This mechanism also replaces selected built-in workers such as `budget`,
`memory`, `cache`, `search`, `skills`, `prompts`, `web` and `responses`. Every
selected hook/tool entry belonging to that module receives the same binding;
tool names/schemas and lifecycle event declarations remain unchanged. A module
replacement must implement those interfaces, not just one tool. These bindings
do not replace the mandatory core tools, core safety checks, or the console/logo
frontend code. The console's injected steering worker is also replaceable; it
receives an appended `--queue PATH` argument and must implement that queue
contract. Profile disabling does not remove this console dependency.

Keep executable paths out of portable `plugins.json`. After changing bindings
or upgrading from the former budget-owned compaction implementation, generate
and inspect a new desktop manifest:

```sh
i --runtime manifest compact > /tmp/i-desktop.json
# Inspect it, then replace config_dir/desktop.json with this file.
```

`init` preserves existing files, including customized bindings/manifests. The
source and packaged `start.sh` launchers generate fresh temporary manifests, so
they pick up the new bindings automatically. Explicit hand-written manifests
remain authoritative rather than being rewritten. Removing a binding and
regenerating restores the default implementation.

## Worker contract

Use the existing persistent NDJSON protocol with matching unsigned request IDs,
`event`, `workspace` and object `data`. Return a complete updated `data` object,
preserving unrelated fields. Transport limits, the 15-second worker deadline,
environment isolation, failure eviction and **no worker replay** are unchanged.
These are trusted programs, not sandboxed code.

1. **`compact_plan`** receives budget output (including recommendation, estimates,
   model/policy metadata) plus the authoritative full `history`. Budget providers
   must preserve their input metadata. Core initializes `cut` to null, so an
   absent compactor cannot accidentally inherit a cutoff from a budget provider.
   Return `cut:null` to decline, or an unsigned absolute history index `cut` and
   optional opaque `state`. A replacement may choose its own trigger rather than
   following the default recommendation.
2. Core checks **`2 <= cut < history.len()`** and that `history[cut].role` is
   `user` or `assistant`. The already-validated history cannot be cut inside a
   tool-result batch. Core also requires a comparable pre-compaction estimate.
3. **`before_compact`** receives `messages = history[1..cut]`, `cut`, `state`,
   the configured `model` and budget `policy`. The system message and recent
   suffix are not delegated for rewriting.
   - For model-assisted summarization, return `prompt`, prepared `messages`,
     optional `summary_images` and `retained_images`. Strip private adapter
     state/base64 from the transcript as appropriate. The core supplies the
     untrusted-transcript wrapper and makes the model request itself.
   - Alternatively return a **nonempty string `summary`**, plus optional
     `retained_images`, to skip the summary-model request. Presence of `summary`
     selects this route; malformed/empty values fail rather than falling back.
4. **`after_compact`** receives `summary` and the `state` returned by preparation.
   It can postprocess the summary. Final output must still be a nonempty string.
5. Core constructs an untrusted user-summary message after the existing system
   message, appends the untouched recent suffix, then runs
   `before_compact_commit` for reference snapshot restoration and validates the
   candidate. It must fit the budget and reduce comparable content estimates.
   On success the old history is saved to `.precompact.json` and the candidate is
   saved through the normal checkpoint hooks. A replacement does not get to
   bypass those checks. Preparation/worker/validation failures do not commit a
   compressed candidate or replay tools; the earlier user/tool checkpoint remains.

The core owns API credentials, transport, retries, tool-call pairing, history
validation and checkpoint execution. A model-generated summary must finish
normally without tool calls; summary requests are budget-checked before HTTP.
The plugin never needs the model key. Local compaction skips that model request,
not the next normal agent request. Missing/comparable budget data cannot be
invented by the compactor: the baseline is captured before planning.

## Runnable Rust replacement example

```sh
cargo build --release --locked --manifest-path examples/rust-plugin/Cargo.toml
```

Bind `compact.exec` to the absolute path of
`examples/rust-plugin/target/release/i-plugin-example` (add `.exe` on Windows),
with `"--compact"` as the next argv element. This uses the same framed worker
protocol and existing serde_json dependency; no new production crate is added.

The demonstration returns **local extractive notes**, capped at 2048 UTF-8 bytes,
and deliberately omits old image attachments and private adapter fields. It is
lossy and **not a semantically equivalent replacement for model summarization**.
The host may reject it if it does not reduce the history or fit the budget. It
is an implementation starting point, not a promise of compaction quality.

Tests cover replacement through generated bindings, local-summary request counts,
state roundtrips, persistent reuse, invalid cuts, tool-batch splits, malformed or
oversized/nonreducing summaries, worker failure without fallback, and budgeting
without a compactor. All use local fixtures, not paid model requests.

## 旧长输入的原生投影

可在原生 API 配置的 `budget` 中设置 `"fold_old_inputs": true`（默认关闭）。
达到上下文软阈值时，先按已有规则折叠旧工具输出和旧回复；仍需要空间才折叠至少 8 KiB 的旧纯文本用户输入。
保留头尾各至多 512 字节和可查回的消息索引。最新输入、多模态输入和本地原文不变。
模型可用 `context_history read` 及返回的 `next_offset` 分页读取原文；禁用此选项后不投影已存的输入折叠。
旧工具输出折叠后，已知的会话归档 ID 仍可直接用于 `read_tool_output`，不必先取回旧预览。

## Lean 长会话恢复

CLI 和 Web 有已配置的上下文窗口及图片估算，且允许恢复图片时，在文本折叠后仍触及[折叠线](lean-context.md)的情况下，按需折叠旧图。显式 `compact_ratio` 保留旧行为，仅在硬预算不足时自动折叠旧图。当前轮的附件和工具截图不参与自动折叠。折叠只改变请求视图，不删除会话原图；`context_history` 提供 `list_images`、`fold_image` 和 `unfold_image`，展开后恢复到原位置。空间不足时，展开会被拒绝。

无损折叠后仍触及硬预算时，如果把较早历史换成摘要后预计能放下，Lean 最多发一次独立、无工具的摘要请求。它不发送当前任务、历史图片像素或私有备忘。支持输出上限的连接会请求最多 1024 token（也不超过模型配置的输出上限）；ChatGPT 订阅连接不透传该字段，只要求短摘要并在本地拒绝过长结果，不保证服务端输出量。摘要计入现有请求和成本预算；至少要留出摘要与继续任务两次请求的额度。摘要只是请求视图，只有确认缩小且符合预算才保存；完整历史仍可通过 `context_history` 读取。若最新输入本身放不下，不发摘要请求。

原生用 `budget.auto_summary: false`，Web 用 `context_budget.auto_summary: false` 禁止生成新自动摘要；不影响已保存的摘要投影，也不关闭无损折叠。显式安装的 `compact` 插件仍走自己的策略。

自动摘要会按近期内容权重采样多个完整轮次的切点，逐个用实际请求预算验算，优先选择能保留更多原文的切点。当前输入和未完成的工具批次始终不进入摘要。

首个任务请求在本地超限时，交互界面保留未发送的输入和附件，不在正式历史里留下重复输入。已发起任务请求或执行过工具的任务不会被当成未发送草稿。对于明确返回 `context_length_exceeded` 的 HTTP 400/422，只有在能实际缩小请求时，Lean 才在原有请求预算内重试一次；普通 400、HTTP 413 和提交状态不明不走这个流程。

## 手动折叠一次历史尝试

可以让模型用 `context_history list_attempts` 查看已结束的旧轮次，再明确执行
`{"action":"fold_attempt","start":1,"end":7,"note":"本次尝试的结论和限制","evidence":[3,6]}`。
索引对应**原始会话**，`end` 不含在范围内，必须指向后续用户消息。
允许合并多个相邻且已结束的旧轮次，不允许跨到当前轮次、切断工具调用、覆盖未结束验收或与已有折叠重叠。

原文不改写、不自动总结。模型只能看到范围、带证据索引的非可信备注和后续上下文。
可用 `context_history read` 核对原文；`{"action":"unfold_attempt","start":1}` 移除这一层折叠，
其他已设置的工具或回复折叠保持不变。重启后会校验折叠对应的原文，索引或内容不匹配就不应用该折叠。
折叠不会撤销已发生的工作区修改；不要把仍需遵守的用户约束或待处理的结果折起来。

### 先测量，再折叠

用 `runtime_status {"meter":true}` 查看当前窗口、图片引用、请求预算和用量。
缓存命中率来自服务端用量，未报告不等于 0。新版逐段比较全部消息指纹；旧连接若只提供前 128 项，超出部分标为未知。
`first_changed_item` 从 0 开始，`image_changed` 仅比较该位置的图片部分；
旧连接未提供图片指纹时返回未知。前缀变化不是服务端缓存失效的证明。

在 `context_history` 的 `batch` 参数中加上 `"preview":true`，可先查看预计节省量、
图片引用变化和受影响的前缀，不修改活跃历史。估算值不是实际计费 token。
核对保留的用户约束后，再去掉预览标记提交相同操作。
可比较多个预览的 `shared_prefix_estimate` 和 `changed_suffix_before_estimate`，
优先保留更多稳定前缀。已折叠轮次中的图片也可单独用 `unfold_image` 调回。

例如 `{"action":"unfold_image","id":"1:2","detail":"low"}` 会在请求视图中以低细节提示恢复指定旧图。可选值为 `low`、`high`、`auto`；省略时保留原始设置。它不会改写原图或历史记录，不代表本地缩图或保证节省费用；实际支持取决于 Provider。摘要或折叠轮次内恢复的多张图按原消息和内容块的数字顺序显示，而非按 ID 字符串排序。
可用容量占用达到 75% / 90% 时，长工具输出预览上限降为 512 / 256 字节，
不影响归档保留量。压力提示无法附到纯文本时，只在下一次请求视图中附上主机计量信息，不写入原始记录。

切换模型时优先使用配置和模型目录中明确的能力信息，窗口取两者较小值。
明确不支持的工具、图片或推理强度会在请求前拦截；缺失信息不能保证兼容。
