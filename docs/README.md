# 项目文档索引

## 📚 核心文档

### 架构与设计

- [系统概览](system-overview.md) - 整体架构和组件说明
- [Cordis 架构](CORDIS_ARCHITECTURE.md) - 插件优先的架构框架
- [网络架构](network.md) - 网络通信和协议
- [部署指南](deployment.md) - 部署和运维

### 核心功能

- [插件系统](plugins.md) - 插件开发和生命周期
- [插件开发](plugin-development.md) - 插件开发指南
- [WASM 插件](wasm.md) - WebAssembly 插件支持
- [WASM 插件参考](wasm-plugin-reference.md) - WASM 插件 API 参考
- [工作区隔离](opfs-concurrency.md) - 工作区文件锁与存储边界

### 工具和功能

- [文件工具](file-tools.md) - 文件操作工具
- [Provider 文件管理](provider-files.md) - Provider 文件管理
- [Provider 文件深入](provider-files-management.md) - Provider 文件管理详解
- [Composer](composer.md) - 组件组合系统
- [缓存系统](cache.md) - 缓存机制
- [压缩系统](compaction.md) - 数据压缩

### 浏览器和 PWA

- [浏览器 WASM](wasm.md) - 浏览器端 WASM 支持
- [OPFS 并发](opfs-concurrency.md) - Origin Private File System 并发
- [CORS 扩展](cors-extension.md) - CORS 扩展处理
- [站点与 PWA 部署](site-deployment.md)

---

## 🛠️ 开发文档

### 快速开始

- [贡献指南](../CONTRIBUTING.md) - 如何贡献代码
- [安全策略](../SECURITY.md) - 安全报告和政策
- [跨平台验证](verification.md) - CI 结果、依赖检查与打包验证
- [第三方许可与声明](licenses.md)

### 高级主题

- [审批系统](approval.md) - 操作审批机制
- [国际化](i18n.md) - 多语言支持
- [站点部署](site-deployment.md) - 站点部署指南
- [打包](packaging.md) - 软件打包

---

## 📋 项目信息

### 概述文档

- [README](../README.md) - 项目说明
- [中文 README](../README.zh-CN.md) - 中文版本
- [许可证](../LICENSE) - MIT 许可证
- [更新日志](../CHANGELOG.md) - 版本历史

### 示例和配置

- [API 配置示例（OpenAI）](../examples/api.openai.json)
- [API 配置示例（Anthropic）](../examples/api.anthropic.json)
- [原生插件配置示例](../examples/rust-plugin.json)

---

## 🔧 技术文档

### 验证和测试

- [输入、附件与恢复](composer.md)
- [跨平台验证](verification.md)

### 架构决策

- [Cordis 运行时](cordis-runtime.md) - 架构取舍和回归边界
- [OPFS 并发与持久化](opfs-concurrency.md)
- [WASM 插件参考](wasm-plugin-reference.md)

---

## 🎯 快速导航

### 新用户

1. 阅读 [README](../README.md) 了解项目
2. 查看 [系统概览](system-overview.md) 了解架构
3. 参考 [贡献指南](../CONTRIBUTING.md) 开始贡献
4. 查看 [模型配置](providers.md) 或 [原生登录指南](chatgpt-login.md)

### 插件开发者

1. 阅读 [插件系统](plugins.md) 了解概念
2. 参考 [插件开发](plugin-development.md) 学习开发
3. 查看 [WASM 插件](wasm.md) 了解 WASM 支持
4. 参考 [WASM 插件参考](wasm-plugin-reference.md) 了解 API

### 运维人员

1. 阅读 [部署指南](deployment.md) 了解部署
2. 查看 [站点部署](site-deployment.md) 了解站点部署
3. 参考 [浏览器工作台](wasm.md) 了解 PWA
4. 查看 [缓存系统](cache.md) 了解缓存配置

---

## 📝 文档维护

### 文档结构

```
docs/                    # 主要文档目录
├── README.md           # 本文件（文档索引）
├── system-overview.md  # 系统概览
├── CORDIS_ARCHITECTURE.md  # Cordis 架构
└── ...                 # 其他文档

根目录                  # 项目文件
├── README.md          # 项目说明
├── CONTRIBUTING.md    # 贡献指南
└── ...
```

### 文档更新指南

- 保持文档简洁明了
- 提供实际代码示例
- 及时更新过时内容
- 使用一致的格式
- 添加适当的交叉引用

---

**维护者**: Core Team
**许可证**: MIT
