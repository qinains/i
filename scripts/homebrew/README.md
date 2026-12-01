# Homebrew Tap 模板

[i.rb](i.rb) 是 macOS arm64 模板，含旧版本示例和占位 SHA-256，不是可直接安装的发布 Formula。

1. 将模板复制到自己的 tap 的 `Formula/i.rb`。
2. 从[下载页](https://i.lninl.com/downloads/)取得对应目标的归档 URL 与 SHA-256，更新 `version`、`url` 和 `sha256`。其他平台需各自匹配 URL 和校验值。
3. 提交前在目标平台验证安装：

```sh
brew tap OWNER/TAP
brew install OWNER/TAP/i
brew test OWNER/TAP/i
i --version
```

本地构建与归档检查见[打包指南](../../docs/packaging.md)。
