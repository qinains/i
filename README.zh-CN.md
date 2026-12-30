# i · lninl

[官网与文档](https://i.lninl.com/docs/) · [插件开发教程](docs/plugin-development.md) · [贡献与 PR](CONTRIBUTING.md) · [MIT](LICENSE)

![lninl：突出中间的 i](assets/lninl.svg)

**Small core. Your tools. Your model.**

面向原生终端和浏览器 WASM 的 Rust 编程 Agent。内置工具与插件共用校验和审批流程；原生插件使用有边界的 JSON-line worker，浏览器插件使用 WASM。

文件工具优先减少模型轮次与上下文：内置 `glob/search` 定位，`read.files` 批量读取区间，`edit.edits` 单文件批量修改，默认紧凑输出并提供续查位置。不保留旧参数接口，详见[文件工具](docs/file-tools.md)。

Web/console 支持待发送图片与长文本折叠标记，图片可补充说明或单独发送；Web 草稿支持刷新恢复。操作方式与 console 剪贴板限制见[输入与粘贴](docs/composer.md)。

[English](README.md) · [插件与平台契约](docs/plugins.md)

## 当前能力

- [会话分享](docs/local-session-share.md)：macOS/Linux 用 `i host demo` 启动独立后台执行端。同机可直接接入；跨设备用可选 Node 插件和自建 HTTPS 中继，支持浏览器和 `i join`，优先 WebRTC，默认只读。

- [浏览器 WASM PWA](docs/wasm.md)：工作区、会话恢复、文件预览、流式 Chat Completions/Responses/Messages 和离线启动。默认直连，可选[自建同源 Relay](server/README.md)。浏览器安装 `.hplugin.zip`，不执行 Shell 或原生 worker。
- [任务交接](docs/handoff.md)：原生和网页会话的持久收件箱、接收与结果回执；外部适配器仅用于原生端。

- 可替换的 OpenAI Chat/Responses、DeepSeek、Anthropic provider worker；核心不再包含服务商 wire-format 分支。详见[provider 契约与边界](docs/providers.md)。
- 可显式启用 [DeepSeek Files 上传和作用域内 file_id 复用](docs/provider-files.md)；密钥与 HTTP 留在核心，上传失败不自动重试，默认仍用 Base64。[远端管理](docs/provider-files-management.md)支持列表、查询、强制确认删除和显式恢复映射，不调用模型。另支持 [OpenAI Responses/Anthropic Files 与可选生命周期管理](docs/files-lifecycle.md)，自动清理需单独授权。
- 文件读取、写入、精确编辑、Shell、图片；审批、完整工具调用配对、原子会话保存、有界 I/O。
- 可选 Rust 插件：预算、压缩、提示词、记忆、代码搜索、网页、Skill、缓存统计、交互 steering。
- 同一 argv 与规范化 cwd 复用 worker；失败调用**不自动重放**，后续调用才新建进程。
- 参考资料以快照/增量追加，保持已有前缀；缓存命中以**服务端真实 usage**为准。
- 桌面配置集中在 `~/.i/config/`；持久数据、可删除缓存、临时运行文件分开。

核心没有服务商/模型容量表。正式运行时、插件和控制台全部是 Rust；Python 仅用于开发测试与可选示例。

## 安装与启动

终端启动横幅显示版本号和构建指纹。`i --version` 只显示版本号，
`i --build-version` 也显示当前可执行文件 SHA-256 的前 12 位，可区分版本号相同的本地构建。

从已解压的 bundled 发布包安装，不需要 Cargo：

```sh
./bin/i install       # 默认 ~/.local/bin；--add-to-path 才授权修改 PATH
i setup              # 提供商、URL（官方默认）、模型、Key
i start -C /path/to/project
```

Windows 默认 `%LOCALAPPDATA%\\Programs\\i\\bin`。已有不同版本要求确认或 `--replace`，自动保留备份；PATH 生效前使用输出中的绝对路径。源码用户仍可 `cargo install --path . --locked --features bundled`。详见[安装、凭据和迁移说明](docs/deployment.md)。

完整发布版现在只有一个可执行文件，`i --runtime ...` 提供可选控制台和 worker。仍可用 `cargo build -p i --no-default-features` 构建独立核心，但调用模型需要配置 provider worker 或旁置 `i-plugins`；开发环境保留该独立程序。要求 Rust 1.91+；Linux 构建需 OpenSSL 开发库，运行需系统 OpenSSL/CA 证书。

交互终端直接运行 `i` 会启动控制台；连接配置不完整时先进入向导。向导不调用模型、不猜模型/上下文容量，保留高级设置。缺少已确认容量的新配置明确关闭预算/自动压缩，可用 `--context-window` 启用。`i --runtime init` 仍只创建缺失文件。

新 bundled 配置在启动时从当前可执行文件解析内置 worker，移动安装目录后无需重写默认绑定：

```text
~/.i/config/
  config.json       # 连接设置，引用可移植内置清单
  plugins.json      # 可移植的 profile / disabled 模块选择
  builtin.json      # builtin_profile 描述符，不保存可执行路径
  bindings.json     # 可选的显式自定义 worker 替换
  cache.json        # 默认 observe，不修改服务商缓存选项
```

通常只需运行向导。高级用户采用环境变量凭据时，可手写例如：

```json
{
  "protocol": "openai",
  "base_url": "https://api.deepseek.com",
  "model": "deepseek-flash",
  "api_key_env": "DEEPSEEK_API_KEY",
  "max_tokens": 8192,
  "use_max_tokens": true,
  "plugins": "builtin.json",
  "budget": {"enabled": false},
  "extra_body": {"thinking": {"type": "disabled"}}
}
```

这个例子需要在本机安全设置凭据环境变量。向导另实现了隐藏输入与系统凭据库，只保存随机引用，不把 Key 写进普通 JSON。离线测试未操作个人系统凭据库，实际存取尚未实测。**不要把 Key 写进提示词、记忆、Git、聊天或 CLI 参数**。

```sh
i --runtime console -C /path/to/project --session-name main
```

默认 `lean` 使用按需 Skills、输出分页和可替换的审批与上下文预算。协议根据实际服务商选择。`use_max_tokens: true` 为 Chat 接口选择 `max_tokens` 字段；否则原生 Chat 使用 `max_completion_tokens`。

可不启动控制台而直接使用 CLI；调用模型仍需要 provider worker（bundled 已包含）：

```sh
i --config /path/to/model.json -C /path/to/project \
  --session /path/to/session.json '检查项目并提出一个小范围改动'
```

默认自动发现平台配置目录中的 `config.json`，显式 `--config` 优先。CLI 模型、地址、协议、输出预算、插件清单、凭据变量参数覆盖配置；模型/地址也可取自 `API_MODEL` / `API_BASE_URL`。

仓库 `plugins/` 是指向 `target/debug/i-plugins` 的开发示例，新 bundled 安装不依赖它们。旧 `desktop.json` 可明确运行 `i setup --migrate-builtins --confirm` 迁移；发现自定义修改会拒绝，原文件保留。高级用户仍可生成静态绑定：

```sh
i --runtime manifest lean > /tmp/desktop.json
# 检查后替换 ~/.i/config/desktop.json
```

只有旧式/静态清单需要在移动或改变选择后重新生成。新 `builtin.json` 每次启动读取 profile/disabled 和自定义绑定。自定义 worker 的显式路径仍由用户维护；安装/向导不偷偷重写它们。

## 存储与移动端边界

```text
~/.i/
  config/                         # 配置、插件参数、可选提示词文件
  data/
    workspaces.json               # 规范化项目路径摘要 -> UUID；锁与原子写入
    workspaces/<id>/
      sessions/                   # 桌面控制台的命名会话
      memory.json                 # 可选记忆
      metrics/cache-stats.json    # 持久使用统计，不属于可随意删除的缓存
  cache/                          # 可再生成的本地缓存，目前无必需文件
  runtime/                        # 控制台临时队列/IPC
```

四个绝对路径可分别通过 `I_CONFIG_DIR`、`I_DATA_DIR`、`I_CACHE_DIR`、`I_RUNTIME_DIR` 覆盖。worker 请求也可显式携带 `paths` 和 `workspace_id`，无需依赖 HOME。验证会拒绝持久目录放进临时/缓存目录，包括当前可解析的符号链接别名；这不是文件系统沙箱。

```sh
i --runtime paths -C /path/to/project
```

桌面 ID 绑定规范化项目路径。移动项目不是自动状态迁移；移动端显式提供 ID 也不能替代工作区授权。会话文件仍校验原有工作区绑定。

**两个会话入口不要混淆：**控制台把全局会话路径作为 `--session FILE` 交给核心；低级核心独立使用的 `--session-name NAME`、`--sessions list|show|delete` 便利入口仍使用项目内 `.i/sessions`。需要集中存储时使用控制台或显式路径。项目内 `.agents/skills` / `.i/skills` 是资料来源，不是桌面全局状态。

当前实现的是平台路径/请求契约，**没有实现移动端 App、SDK、FFI 或进程内执行后端**。未来 Android/iOS 应提供应用私有目录、工作区访问授权、Keychain/Keystore 凭据，以及静态链接/平台桥接/可选远程执行后端，不能假设能启动任意桌面插件进程。

## 工具与常驻 worker

统一流程：参数验证、能力查找、审批、执行、文本/图片处理、历史配对；`before_tool` / `after_tool` 包围执行。整批调用先验证，再产生副作用；保存点保持调用与结果完整配对。

- 默认 ask 策略免审批内置 `read`、`view_image`、`list`、`glob`、`search`；写入、编辑、Shell 和外部工具需审批。
- `--yolo`（别名 `--dangerously-skip-permissions`）选择自动审批，旧 `--yes` 已移除。仅用于可信环境；显式 ask/deny 仍生效，不隐式授予 Files 清理权限。
- 路径限制在工作区内；读取拒绝非普通文件；图片校验签名、大小与路径。
- 支持 PNG/JPEG/GIF/WebP；每个任务/工具批次最多8张，每张8 MiB；总传输限制可能更早触发。
- Shell 未指定时限时默认 120 秒，长构建可由模型单独指定时长。`i start --timeout 秒数` 或 `i resume ID --timeout 秒数` 可设置模型不能突破的上限，0 取消宿主时限。连按两次 Esc 停止任务。Windows 使用 `cmd.exe /D /C` 与 Job Objects。
- worker 每次调用15秒，包含阻塞写入；请求/响应帧上限48 MiB。出错即逐出并清理，**不透明重试可能已有副作用的操作**。
- worker 只在当前核心进程内复用，不是跨任务进程的全局 daemon。预算不再依赖内嵌 tokenizer/词表。

复用与故障行为已有测试，**尚未测量性能提升幅度**。JSON、IPC、序列化和网络耗时仍存在。自动生命周期 hook 是可信代码；插件不是沙箱。Shell 继承普通环境但去掉 `I_APPROVAL_TOKEN`；worker 使用环境白名单，不默认继承模型 key 变量。有用户权限的受信任代码仍可能访问文件和其他系统资源。

## 控制台与 Logo

```sh
i --runtime console --bin /path/to/i -C /path/to/project --session-name main
```

- `/steer 文本`：当前工具可以结束，同批未开始的工具跳过，模型根据新要求重新规划。不是急停。
- `/supplement 文本`：补充上下文，不打断正在进行的工具批次。Web 使用这两条显式命令，普通消息仍排队。
- 异步提问分为 `optional`（不阻止完成）、`decision`（默认，只继续独立的内置读取和提问）与 `blocking`（等待作答后才能继续）。本机终端按 Shift+Enter（终端需支持）或输入 `/questions` 打开选择器，亦可 `/reply ID 2`、`/reply ID 自定义回答` 或 `/skip ID`。Web 使用独立问题卡。历史保留原题和选项，另起一条 `↪ Re:` 显示回答。回答不是工具授权。
- 本机终端重启后用 `/recover` 检查工具执行结果，`/questions` 复核未答问题。空闲时的回答只存为草稿，用 `/restore` 复核，按 Enter 才发送。载入编辑器不会删除原件，提交到会话后才确认，也可显式执行 `/restore --discard` 丢弃已恢复的副本。
- 本机 Goal 执行期间，`/goal append` 和 `/goal append-doc` 追加正式版本。到达安全边界后跳过旧计划尚未启动的操作，预算及安全检查允许才按新版重规划。
- `/queue 文本`：排入独立回合；`/queue` 查看队列及最近输入状态。本机非私密队列在重启后只恢复为待复核草稿。详见[事件收件箱与调度边界](docs/harness-events.md)。
- 受管 ChatGPT 请求在可能已提交但响应中断时默认停止。仅本机交互前台可通过 `uncertain_retries` 显式开启有重复计费风险的重试（1–3 次或 `"unlimited"`）；仍受其余预算限制。
- 工具参数生成期间断流时，可另设 `"retry_interrupted_tools": true`，与上述重试共用额度。使用 `"unlimited"` 且未设其他次数上限时，等待网络恢复后自动重新提交当前模型请求，不执行残缺工具调用。按 Esc 取消；`/network` 查看上轮，`/network stats` 查看当前控制台会话累计数据。详见[网络策略](docs/network.md)。
- `/approve` / `/deny`：处理待审批操作。
- `/approval ask|auto`：切换审批模式；`/approval` 查看状态。控制台默认 auto，`i start --ask` 以询问模式启动。可替换策略仍能拒绝或询问，详见[审批插件](docs/approval.md)。
- `/new` 新建会话；`/resume` 用上下键或编号选择当前工作区的会话；`/rename 标题` 修改当前会话的显示标题。这些命令不发起模型请求。
- 交互终端默认使用固定历史视图（Zellij 和部分基础终端回退到内联模式）。直接点击工具调用，拖选文字松手复制，Esc 取消高亮。Ctrl+T 可切换为终端原生选择。
- `/config → Appearance → Screen mode` 可切换 Auto、Fullscreen、Inline，下次启动生效。`--session-name` 和 `/resume` 都显示最近最多四轮对话。全屏模式向上滚动加载更早记录，内联模式按 Page Up 打印更早一页。
- `/exit`：等待当前任务结束后退出；Ctrl-C 中止活动任务并清理控制台子进程。

本机引导、补充和异步回答按会话及轮次保存，只有写入会话后才确认纳入上下文。失败或重启后，未消费的本机输入可用 `/restore` 恢复到编辑器复核，不会自动发给下一任务。Goal 收尾时能关联到原目标的本机指导会保存为目标约束。独立 `/queue`、未回答的问题和编辑器草稿不承诺崩溃恢复。stderr 审批帧带每个子进程独立的认证 token。

```sh
i --runtime logo
i --runtime logo --plain --ascii
i --runtime logo --svg > lninl.svg
i --runtime console --no-logo -C /path/to/project
```

`NO_COLOR` 关闭 ANSI。终端与 SVG 共用字形；Logo 不写入提示词、工具 schema 或会话。

### 中文交互编辑

控制台已修复中文输入与退格，**未新增第三方库**。按 UTF-8 字符边界插入/删除，支持方向键、Home/End、内存历史和括号粘贴；后台输出不会覆盖草稿，任务完成会显示 `[Turn finished]`。支持括号粘贴的终端不会因为粘贴内容中的换行而自动提交。输入行使用水平滚动窗口。

这是按 Unicode 标量编辑，不是完整字素编辑器。复杂 emoji、组合符等未覆盖字符会在编辑行显示为 ASCII 转义，提交保留原文。管道/非 TTY 仍按行读取。正常退出、错误及 Ctrl-C 会恢复终端模式；SIGKILL / panic-abort 无法执行清理。详见[控制台边界与测试](docs/console.md)。

## 预算、压缩与参考资料

上下文预算由用户提供模型限制，不内置容量表。可替换的 `compact` worker 保留完整工具批次并备份旧历史；记忆和 Skills 以不可信快照和增量追加。见[预算设置、worker 替换与 Rust 示例](docs/compaction.md)。

## 可选能力

- **记忆**：`memory_get/set/delete`，工作区独立的锁与原子存储；只记用户要求保存的事实/偏好，不存凭据。
- **Skill**：默认 `.agents/skills` / `.i/skills`，只自动发现名称、描述与来源；正文/引用按需读，脚本不自动执行。默认根不允许符号链接逃逸，外部根必须显式配置。
- **代码搜索**：regex/glob/大小写、行号与片段，有遍历上限，跳过隐藏/构建/符号链接/二进制/超大条目。
- **网页**：可配置 GET/POST JSON 搜索；有界公共 HTTP(S) 文本抓取，校验 DNS/地址/跳转，不使用环境代理、不执行 JS；访问私网必须在可信配置中显式放行。
- **提示词**：内嵌默认文本；`config/prompts.json` 选择 system 提示词，默认压缩器使用 `config/compact.json` 的 `prompt` 路径。手工注册 prompts hook 时仍可使用 `--system` / `--compact`。

`compact.json`、`web.json`、`skills.json`、`prompts.json`、`cache.json` 等设置默认从平台配置目录发现；参数和完整协议见 [docs/plugins.md](docs/plugins.md)。DeepSeek 的缓存用量校验、会话恢复前缀测试及诊断说明见 [docs/cache.md](docs/cache.md)。

## 真实缓存指标与99%目标

`i --runtime cache-report -C /path/to/project` 报告服务商实际返回的缓存用量。默认 `observe` 不改变请求。**99% 是可配置目标，不是保证。** 见[统计口径与诊断](docs/cache.md)。

## DeepSeek 低成本实测

先在本机安全设置新的 `DEEPSEEK_TEST_API_KEY`，不要复用已公开的 key：

```sh
cargo build --workspace --locked
work=$(mktemp -d)
./target/debug/i --config "$PWD/examples/deepseek.smoke.json" \
  -C "$work" --max-steps 1 'Reply only OK.'
./target/debug/i-plugins cache-report -C "$work" \
  --config "$PWD/plugins/smoke-cache.json"
```

该配置关闭思考、移除工具、最多生成32 tokens；若服务端仍返回工具调用，会在执行前拒绝，并独立记录 observe 统计。**真实请求仍可能计费**，单次不能验证99%。可用 `--model` 覆盖模型。参数参考：[DeepSeek Chat Completions](https://api-docs.deepseek.com/api/create-chat-completion/)。

thinking + 图片测试可使用 `examples/deepseek.thinking-vision.json`，配合 `-C 图片目录 --image 文件名`。它仍禁用工具，但允许最多1024个输出 tokens。smoke worker 可显式设 `--output-cap 1..1024`，默认保持32。

## 断网重连、代理与会话恢复

网络故障可重试模型请求，但不重放本地工具。若退避期间有新输入，安全时用最新上下文重新规划；提交状态不明则停止复核。在同一工作区使用 `/resume` 选择会话，检查 `/recover` 后继续。见[代理设置、重试与恢复语义](docs/network.md)。

## 原生发布包

构建与离线校验见[打包指南](docs/packaging.md)；已发布归档与校验值见[下载页](https://i.lninl.com/downloads/)。

## 当前验证范围

具体提交、原生与浏览器 CI 矩阵及未验证边界见[验证记录](docs/verification.md)。集成验证不等于签名发行验收。

### 终端笔记：导入、导出和顺序目标

空输入框按 `Ctrl+P`，左右切换项目/全局。在笔记列表再次按 `Ctrl+P` 后选一个字母：

- `E`：输入**新文件绝对路径**，明文导出整个当前范围，已有文件不覆盖。请使用私人目录。
- `I`：输入 JSON 文件绝对路径，例如文件内容为 `["修复空标题", "核对测试结果"]`。按完整文本去重合并，不替换已有笔记，不自动执行。最多 4096 条、每条 64 KiB、文件 4 MiB。
- `M`：勾选或取消当前条，序号表示执行顺序。保存、切换范围或重新打开会清空选择。
- `G`：空闲时把已选项生成 `/goal --paused --notes` 草稿（最多 48 条，含模板共 8192 字节）。检查后 Enter 只保存到当前会话；保留最后一行 JSON。已有未完成目标请换会话。`/goal tasks` 查看顺序，`/goal resume` 才会把所选内容交给当前模型，遵循现有权限、费用和审批规则。

每条笔记对应一项待办，后一项依赖前一项；原笔记不删除。目标要求模型先澄清需求和验收标准，逐项执行、验证、提交并记录依据。依赖由清单校验，但模型报告不是独立证明；目前没有内置平台播放量查询、后台轮询或逐项强制提交凭证校验。对外发布或提交前明确方式和权限，未达标时用 `/goal pause` 暂停，提供可核实数据后再继续。

**绑定逐项测试（可选）**：保存暂停目标后，先 `/goal tasks` 查看任务 ID，再输入 `/goal test-for 1 cargo test` 或 `/goal test-for 2 python3 -m unittest probe`。绑定适用于未完成的活动清单项，单项一条，最多 48 条。命令最长 256 字节，只接受可识别的单条测试命令。绑定后不能改写，不自动运行或授权；命令明文保存，任务就绪时会发给当前模型，勿包含密钥。通过 `/goal resume` 开始。

绑定项标记完成时，终端从本轮已保存的工具调用和返回值核对：命令必须匹配、独立执行、退出码 0，且未取消、未超时、没有待解决的失败测试。测试后又编辑或执行其他 Shell，须重新测；同批不能跳过前置任务。失败则停止推进，核实并修复后再恢复。先提交测试验收结果，若需要后续 Git 提交请单列一个依赖步骤并明确授权。此处核验进程结果，不检验测试本身是否充分或测试是否被篡改；未绑定任务仍使用普通目标规则。
