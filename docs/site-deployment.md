# 官网构建与部署

官网和文档由 GitHub Pages 托管在 `https://i.lninl.com`，工作台在 `/app/`。
产物为静态文件，不需要模型后端；自建 Relay 独立部署。

## 本地构建

```sh
npm ci --prefix clients/web/app
sh scripts/build_web.sh
python3 scripts/build_site.py
python3 -m unittest discover -s site -p test_build.py
python3 -m http.server 8090 --directory dist/site
```

打开 `http://localhost:8090/`。构建器校验 `clients/web/app/assets.json` 中的 SHA-256，
只发布清单中的工作台资源，不复制测试、依赖目录或本地数据。

## GitHub Pages

工作流 `.github/workflows/pages.yml` 在默认分支构建并发布 `dist/site`。Pull request
只检查，不部署。合并前确认浏览器 CI 通过；发布前 Pages 会在 Chromium 实测同一份产物，
校验扩展下载和 WASM MIME。
配置 repository Settings → Pages → GitHub Actions。
再绑定 Custom domain 为 `i.lninl.com`，最后在 DNS 提供商配置：

```text
Type: CNAME
Name: i
Value: qinains.github.io
```

使用主机名，不带路径。移除同名冲突的 A/AAAA 记录，解析生效后启用 Enforce HTTPS。
构建成功不能替代公开 HTTPS 验证；发布不需要向仓库添加模型、DNS 或服务器凭据。

## 可选 Caddy 部署

若以后切换回自有服务器，上传完整构建到新的 release 目录，切换 `current` 软链，
保留前一个版本用于回滚。先备份 Caddy 配置，再添加独立站点并 validate 后 reload：

```caddyfile
i.lninl.com {
    root * /srv/lninl/current
    encode zstd gzip
    @wasm path *.wasm
    header @wasm Content-Type application/wasm
    file_server
}
```

不要覆盖无关站点，也不要把仓库根目录设为 Web root。Relay 是另外的授权服务，
如果站点托管在 GitHub Pages，不能假设它自动拥有同源 `/relay` 路由。

## 发布后验收

首页、文档、站内搜索、移动布局、MIT/贡献页面、三套扩展下载、`/app/`、WASM MIME、
PWA scope 与离线资源均需检查。跨托管平台但保留相同 HTTPS origin 时，浏览器
存储身份仍由 origin 决定；不要为“更新”而清除用户站点数据。

GitHub Pages 不提供自定义服务器安全响应头；官网使用 CSP meta，工作台保留自身
预览安全边界。不要声称静态托管提供了任意后端、扩展签名或跨域代理能力。

[GitHub 自定义子域名文档](https://docs.github.com/pages/configuring-a-custom-domain-for-your-github-pages-site/managing-a-custom-domain-for-your-github-pages-site)。
