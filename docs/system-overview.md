# 系统与模块概览

i 是面向代码和文件任务的 Rust agent，lninl 是项目品牌。它把模型协议、工具执行、
审批与存储分开：替换模型或添加工具，不应绕过完整工具批次校验和副作用确认。

## 三类扩展，不要混用

| 扩展 | 宿主 | 分发 | 用途 |
| --- | --- | --- | --- |
| 原生 worker | 桌面 CLI / console | 可执行程序与 JSON 清单 | 工具、hooks、provider、预算与压缩 |
| Rust/WASM plugin | 浏览器工作台 | `.hplugin.zip` | 经 host broker 读写当前工作区、插件私有 KV |
| lninl helper | Chrome/Edge、Firefox、Safari | 浏览器扩展包 / Safari 容器工程 | 当前提供指定 API 的 CORS 辅助 |

后两者不是相同插件系统。浏览器扩展不能作为 agent 工具安装，WASM 插件也不会授予
浏览器跨域网络访问能力。

## 执行路径

桌面：输入 → agent → provider worker → 模型 → 完整工具批次校验 → 审批 → 内置工具
或 NDJSON worker → 保存会话。原生插件拥有当前用户权限，不是安全沙箱。

浏览器：输入 → WASM agent → 直连、Relay 或本地连接助手 → 模型 → 校验与审批
→ 文件工具或 WASM 插件 → IndexedDB 会话检查点。浏览器不执行 shell。

模型返回半截参数、截断结束原因或错误批次时，不执行待处理工具。不自动重放结果
不确定的工具调用。模型文字、文件、网页和插件输出均不能提升为宿主授权。

## 浏览器中的工作区与会话

- 工作区隔离文件；同一工作区的多个会话共享文件。
- 会话维护独立历史、标题、草稿、队列与选定连接。
- 持久 `/workspace` 位于 OPFS；`/tmp` 只在当前页面内存里，刷新即清空。
- 临时工作区的所有文件和会话均不持久化，重要结果应先下载。
- IndexedDB 保存会话和插件数据，不与 OPFS 构成跨存储原子事务。
- 浏览器会话写入比较修订号：跨标签冲突不覆盖新版本，其他失败保留内存草稿，可在下次保存时重试。
- 同 origin、同工作区的协作读写使用 Web Locks；写入完成以流成功关闭为准。
- localhost 与 127.0.0.1、端口、协议或域名变化，都可能意味着不同的存储 origin。

刷新不应删除持久文件；清除站点数据或浏览器存储回收会删除。锁不能提供多文件回滚。
详见 [OPFS 边界](opfs-concurrency.md)。

原生会话文件按规范路径实行单写者。运行中的进程从读取到最终检查点持有系统文件锁；
另一进程尝试写入或删除时会失败，而不是覆盖工具日志。锁文件位于会话旁的
`.i-session-locks/`，保留空锁文件是正常行为；进程退出会自动释放锁。

## 配置与鉴权

默认只在内存保存浏览器凭据；Remember 使用同源脚本可读的 localStorage。直连将 key
发给配置的 API；Relay 经用户自建服务器；[本地助手](native-connection-helpers.md)
只向浏览器提供独立配对令牌。原生建议使用环境变量或系统凭据引用。见[安全边界](../SECURITY.md)。

## 代码地图

根目录 Cargo.toml 保留命令和 WASM 构建入口，应用源码在 `apps/i`。目录按职责划分，不要求每个目录都独立发布。
`i-agent` 只依赖协议、策略与预算三个本地库，不直接依赖终端、浏览器、网络客户端或 Cordis 宿主。
原生会话由持有租约的 Host 统一排队、执行和发布结果；连接到 Share 的浏览器不是第二个执行者。
独立打开的 Web 工作台则由浏览器宿主管理自己的工作区。插件注册能力不等于获取执行权限。

`cargo test --locked --test architecture` 在 CI 中检查本地依赖方向和跨目录源码引用。新增依赖前先确认它属于宿主、客户端还是共享能力，具体依赖见 [编译边界](CORDIS_ARCHITECTURE.md#compilation-boundaries)。

| 路径 | 职责 |
| --- | --- |
| `apps/i/src/` | CLI、原生服务组装和 WASM 入口 |
| `crates/kernel/` | 原生服务绑定、作用域、事件和生命周期 |
| `crates/protocol/`、`crates/policy/`、`crates/context/` | 协议、工具授权策略、上下文预算 |
| `crates/session/` | 会话锁、日志、归档和 Share Host；独立的 `i-session`，通过回调读取模型目录 |
| `clients/terminal/src/` | 终端输入、对话渲染、命令与状态栏 |
| `plugins/providers/`、`plugins/connections/` | 模型适配器与连接进程 |
| `plugins/context/`、`plugins/memory/`、`plugins/skills/`、`plugins/observers/` | 可选上下文能力、记忆、技能和计量 |
| `plugins/share/` | 远程客户端、发现和传输 |
| `crates/agent/src/`、`plugins/tools/src/` | agent 流程、内置文件工具与归档 |
| `clients/web/src/`、`clients/web/src/wasm.rs` | 浏览器 provider / WASM 桥接 |
| `plugins/catalog.rs`、`plugins/services/` | 内置能力注册、清单解析与审批适配器 |
| `plugins/runtime/` | 原生命令入口与常驻 worker 协议 |
| `plugins/wasm-protocol/`、`plugins/wasm-sdk/` | 浏览器插件协议与 Rust SDK |
| `plugins/wasm-package/` | 包、清单与 WASM 模块校验 |
| `clients/web/app/plugins/` | 插件管理、Worker、host broker、私有存储 |
| `clients/web/app/state/`、`clients/web/app/sessions.js` | 会话日志与恢复 |
| `clients/web/app/task-controller.js` | 浏览器任务准入、取消、审批、队列和执行前保存 |
| `extensions/cors-helper/` | lninl helper 浏览器扩展 |
| `server/` | 可选同源 Relay，不是浏览器工作台的必需服务 |

## 能力与非目标

离线可启动缓存的工作台、操作持久文件、生成 ZIP；AI 仍需网络。HTML 预览使用只读
快照，不是完整后端或任意开发服务器。Safari 工程编译、WebKit viewport 测试都不等于
真实 iPhone 安装和使用验证。项目不承诺所有 API、所有浏览器后台状态或任意插件安全。
