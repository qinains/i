# 原生客户端打包

已发布归档及 SHA-256 见[下载页](https://i.lninl.com/downloads/)。本地打包只面向当前 Rust 主机目标；跨平台发布由[发布工作流](../.github/workflows/release.yml)的原生 runner 构建。

## 快速开始

在仓库根目录运行：

```sh
cargo run --locked --features packaging --bin i-package -- --profile min-size
```

Unix 也可用 `./scripts/package.sh`。打包默认构建 bundled 客户端，内置 worker 共用一个 `i` 可执行文件。

- `--profile release`：使用标准 release profile，默认是 `min-size`。
- `--skip-build`：使用该 profile 下已有的 bundled 二进制。可先运行 `cargo build --locked --features bundled --bin i --profile min-size`。
- `--outline`：仅用于 AArch64 的 `min-size` 构建，不能与 `--skip-build` 合用。

## 产物与验证

归档位于 `dist/`。原生发布工具在 Unix 生成 `.tar.gz`，Windows 生成 `.zip`；每个归档均有 `.sha256`。Python 验证工具还会生成 `.tar.xz`。包内含可执行文件、配置示例、启动脚本、许可、`BUILD.json` 和 `SHA256SUMS`。

新版 Release 工作流手动执行只做演练。先确认所选分支包含手动禁止发布的条件，再输入 Cargo.toml 对应的版本（带 v）。只有推送版本标签才进入发布步骤。演练检查六个平台的主程序和连接助手各一份及其 SHA-256，合计 24 个文件；排除 CI 测试产物，缺失、多余或校验失败均停止。演练产物 `release-verified` 保留一天。

```sh
python3 scripts/check_package.py PATH_TO_NEW_ARCHIVE
```

传入本次生成的实际路径，避免误验旧包。在兼容主机上，验证器会检查完整性及解包后的安装、搬迁和运行。Unix 兼容打包脚本为 `scripts/package.py`；已打包的客户端不需要 Python。

## 安装、升级与故障恢复

1. 选择与系统和 CPU 对应的包，从可信发布渠道核对归档 SHA-256。先解压到空目录，再按包内 `SHA256SUMS` 核对程序。**归档与可执行文件是两个不同的哈希。** 下文的 `BIN_SHA256` 指已核实的可执行文件哈希，不是压缩包哈希。
2. 首次安装从解压目录运行 `./i install --bin-dir "$HOME/.local/bin" --sha256 "$BIN_SHA256"`。Windows PowerShell 使用 `.\i.exe install --bin-dir "$HOME\bin" --sha256 "$BIN_SHA256"`。将目标目录加入用户 PATH，打开新终端后用 `command -v i` 或 `Get-Command i` 核对路径，再运行 `i doctor`。
3. 升级前退出所有写入者（含 Share Host），保存旧程序的哈希并备份配置、会话及对应日志、图片、工具输出。保留文件权限。先核对当前安装路径，只有目标目录正确才在上述命令中追加 `--replace`。确认生成 `i.backup-*`（Windows 为 `i.exe.backup-*`）。不要删除备份直到验证完毕。
4. 重启后在相同工作区用 `/resume` 核对最近一次输入与结果。失败时先停止写入，将新状态单独留存，再一起恢复升级前的数据和已核对的旧程序。不要用旧程序直接打开升级后的数据。[隔离演练及验收步骤](verification.md#upgrade-and-rollback-gate)。

| 现象 | 先做什么 |
|---|---|
| 文件占用或拒绝访问 | 检查旧进程、目录权限和目标路径，不要强删正在运行的程序。 |
| 空间不足 | 在报错所在卷释放空间，保留会话目录和日志。若已退出，恢复后先核实最后一项工具的副作用。 |
| 连接中断或请求状态未知 | 按[网络恢复说明](network.md)区分首次发送前失败与已可能提交的请求。不要重放结果未知的写操作。 |
| 找不到历史或登录 | 先检查用户、工作区、配置和数据目录是否与升级前一致，避免用空目录覆盖原状态。 |

## 发布

[发布工作流](../.github/workflows/release.yml)核对 tag 与版本、构建和校验各平台产物。可选登录助手单独打包，不混入客户端：

```sh
cargo run --locked --manifest-path tools/native-tool/Cargo.toml --target-dir target -- package-connections --verify
```

Homebrew 维护参见 [Tap 模板](../scripts/homebrew/README.md)。比较大小时，请用相同目标、工具链、profile 和 features，分别记录归档和解包后二进制大小。历史验收见[验证记录](verification.md)。
