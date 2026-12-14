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

## 发布

[发布工作流](../.github/workflows/release.yml)核对 tag 与版本、构建和校验各平台产物。可选登录助手单独打包，不混入客户端：

```sh
cargo run --locked --manifest-path tools/native-tool/Cargo.toml --target-dir target -- package-connections --verify
```

Homebrew 维护参见 [Tap 模板](../scripts/homebrew/README.md)。比较大小时，请用相同目标、工具链、profile 和 features，分别记录归档和解包后二进制大小。历史验收见[验证记录](verification.md)。
