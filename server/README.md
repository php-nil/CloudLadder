# cld-server（dufs fork）

`server/` 是 [sigoden/dufs](https://github.com/sigoden/dufs) v0.47 的 fork，在其基础上扩展为一个面向团队文件共享的服务端：

- **SQLite 账号体系**：用户、目录权限（读写/只读）、会话管理、操作日志全部存于 `cld-server.db`，不再使用 dufs 原有的 `--auth` 规则。
- **`/.cld/api` JSON 管理接口**：供 Web 前端与脚本调用（用户/权限/日志管理、回收站/版本/共享/分块上传/配额/设备/变更日志等）；**`/.cld/share/<token>`** 公开分享；**`/.cld/health`** 健康检查；**`/.cld/ext/v1`** 扩展接口（预留）。
- **`/.cld/web` Budding Web 前端**：内置的文件管理与后台界面，页面入口为 `/`（直接 200 返回 `index.html`）。
- **内嵌 SMB 网关（可选，默认关闭）**：`server/src/smb/` Rust 自研 SMB2 功能验证级子集（2.0.2/2.1 + NTLMv2，无签名/加密/oplock/租约），config `[smb]` 启用；SMB 账号独立（`[[smb.accounts]]` `map-to` 映射服务端用户），文件语义统一经 `FileService`；设计与限制见 `../docs/smb-oracle-shim.md` §0。
- **Windows 路径兼容**：按大小写不敏感匹配真实目录项名，避免 Explorer / WebDAV 客户端以不同大小写访问时被误判 403。
- **数据文件保护**：数据库 / 日志 / 配置文件位于共享目录内时拒绝启动。

上游 README（含 demo 图、安装方式、`--auth` 用法等）已移除，改以仓库根目录 [README.md](../README.md) 与 [docs/install-deploy.md](../docs/install-deploy.md) 为准。上游的 LICENSE-MIT / LICENSE-APACHE 保留，本 fork 继续以 MIT OR Apache-2.0 双许可发布。

## 保留的上游能力

标准 WebDAV（PROPFIND / GET / PUT / MKCOL / DELETE / MOVE / PATCH 续传）、断点续传、zip 打包下载（`?zip`）、`?hash` 校验、TLS 等能力继承自上游，客户端（`clients/windows-winfsp/`）当前只依赖其中标准 WebDAV 部分。

dufs 原生页面已移除（不再内置 `assets/index.*`、`noscript`、`--render-*`、`--assets`、目录搜索与 `?json/?edit/?view/?simple`）；浏览器访问根 `/`（`Accept: text/html`）直接 200 返回内置 Web，访问目录统一 302 到 `/#/?path=/目录`，非浏览器请求目录 404。服务端自有端点统一收在保留根 `/.cld/` 下（`web`/`api`/`share`/`health`/预留 `ext`）；顶层 `.cld` 禁止用户创建（含大小写与 Windows 尾点/空格变体），启动自检发现共享根已有 `.cld` 拒绝启动，列举与根 zip 过滤该名；旧 `__*__` 前缀已删除（不再保留、旧路径 404），详见 `../docs/http-url-plan.md`。旧配置文件中的 `render-*`/`assets`/`allow-search` 及 `[set]` 下的 `sort`/`order`/`upload-concurrency`/`edit-max-size` 仍可加载但不再生效。
