# iShare 匿名连接测试

在 i.lninl.com 源码工作区以 `I_SHARE_URL=https://i.test.lninl.com/s/` 启动使用本插件的客户端，再新建分享。不要复用生产邀请或把链接片段记入日志。未设置时，保留原配置和本机自托管行为。测试环境不需要另起 i-share 服务；Caddy 只发布 viewer.json 列出的资源，连接到 Connect 的房间路由。浏览器要求 HTTPS。测试站不使用 Relay 账号、Cookie 。TURN 签发仅由 Connect 使用服务端密钥。

- 在 `plugins/share` 内运行 `node deploy/sync-connect.mjs --check` 核对共享 SDK；更新时去掉 `--check`。可通过 CONNECT_REPO、ICE_REPO 指定同级源仓库。SDK 的 MQTT 编解码、房间重连、协商和 Rust 房间服务在 Connect 维护；探测缓存来自 ICE。iShare 保留设备密钥校验、分享授权、端到端加密与输入处理。
- `npm test` 使用独立本机 Rust 进程和浏览器。`node deploy/check-connect-test.mjs` 使用一次性合成只读房间和 Chromium 验证测试站，不挂载真实工作区。需要已安装 Web 客户端的 Playwright 和本插件依赖。
- 测试站先试 WebRTC + STUN；失败时仅走 `ice.test.lninl.com:3479` 的 TURN UDP/TCP。界面显示 `TURN`，输入输出仍在端到端加密的 DataChannel 内。WebSocket 只用于握手、授权和信令，不用作测试版的输入输出备用通道。TURN 也不可用时不接收输入，按原断线流程重试，不自动重发提交。
- 不再向主机分发长期密钥。匿名房间需完成主机批准才会向访客签发短期凭据，共用房主公网 IPv4 或 IPv6 /64 的匿名预算。同一网络最多 5 个活动房间，每个房间最多 4 位访客。TURN 配额按分配计，不保证全部访客同时走 TURN。
- 用 `I_SHARE_TEST_FORCE_TURN=1 node deploy/check-connect-test.mjs` 验证真实中继和 MQTT 重连。账本和会员管理见 ICE 的 `quota/README.md`。

## 正式站

正式发布使用 `deploy/archive.sh --viewer`，仅打包清单内的静态文件。受限账号的强制命令为 `deploy/activate-viewer.sh`，在 `/opt/i-share-prod/site` 切换 `current`，逐个核对 HTTPS 响应，失败自动回滚。`/opt/i-share-prod/viewer` 指向 `site/current`。不重启服务。`deploy/activate.sh` 仅用于独立自托管部署。

两端唯一入口均为 `/s/`；`/share` 和 `/share/` 仅 308 到 `/s/`。CLI 不覆盖用户的本机/自托管设置；使用公网时配置 `I_SHARE_URL=https://i.lninl.com/s/`。使用新插件创建新邀请，旧协议的邀请不会因跳转而恢复。`node deploy/check-connect-test.mjs --production` 验证正式连接；设置 `I_SHARE_TEST_FORCE_TURN=1` 强制 TURN，或 `I_SHARE_TEST_QUOTA_NOTICE=1` 仅在本次浏览器测试模拟额度耗尽，不改真实账本。

正式 Caddy 只从 `/opt/i-share-prod/viewer` 发布 viewer.json 清单内容。`connect.lninl.com` 连接隔离的 `connect-prod`，仅监听 127.0.0.1:18793，不提供账号路由。ICE 正式地址为 `ice.lninl.com:3478`，独立中继端口池 49224–49287/UDP。旧的 `i-share-web`、`i-share-stun` 与本部署互斥。不要再从旧 Node 发布脚本启动它们。
