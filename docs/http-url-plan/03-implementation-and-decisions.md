# HTTP 服务 URL 路径清单与统一规划 — 实施清单与拍板决策

> 所属主文档：[HTTP 服务 URL 路径清单与统一规划](../http-url-plan.md)；本文档覆盖 §5–§6。
> 返回主文档导航：[`../http-url-plan.md`](../http-url-plan.md)

---

## 5. 实施清单（本轮一次切换，无过渡）

### 5.1 服务端

| # | 文件 | 改动 |
| --- | --- | --- |
| S1 | `server/src/routes.rs`（新增） | 常量（`ROOT=".cld"`、`SEG_*`、`CLIENT_ROOT="local"`）、`is_reserved_root`、`split_reserved`、`public_url(prefix, path)`、`is_hidden_root_entry`；单测覆盖 `.cld`/`.CLD`/`.cld.`/`.cld ` 判定 |
| S2 | `server/src/server.rs` | 删除全部 `__*__` 分发与特判；`HEALTH_CHECK_PATH = "/.cld/health"`；`handle()` 按 `routes.rs` 分派 `/.cld/{web,api,share,health,ext}` 与用户文件；`/` 直接 200 index、`/.cld`、`/.cld/`、`/.cld/web/` → 302 `/`；`/favicon.ico` → 302 `/.cld/web/favicon.ico`；根/目录跳转、日志跳过规则走常量；`path_prefix` 剥离后再匹配，生成 URL 全带前缀 |
| S3 | `server/src/web.rs` | 资源前缀改 `/.cld/web/*`；`index.html` 注入 `window.__CLD_BASE__`（= `path_prefix + "/.cld"`）；提供 `favicon.ico`（内嵌 `assets/brand/app.ico`）；删除 `versions`/`upload` 无扩展名双入口（只留 `.html`）；未知资源 404 |
| S4 | `server/src/api.rs`、`m2_api.rs` | dispatch 改接收**相对子路径**（不再拼前缀字面量）；`m2_api` 按段匹配重写（去 `contains`/`ends_with`/`split.len()` 拼装）；落地 §4.3 全部归一：`POST /recycle/{id}/restore`、`DELETE /recycle/{id}`、`DELETE /recycle`、`DELETE /shares/{token}`、`DELETE /me/devices/{id}`、`DELETE /me/sessions`、`DELETE /files?path=`、`POST /files/move`、统一 `PUT /admin/users/{id}`、`admin/logs` 仅 `page`+`pageSize`、`changes` 仅 `cursor`+`limit` 返回 `{items,next_cursor}`、`files/mkdir` 只认 `{path}` 或 `{parent,name}`；`url_for_rel`、`share_json.url` 走 `public_url` |
| S5 | `server/src/share.rs` | 前缀改 `/.cld/share`；分享页 `action`/目录链接走 `public_url`；提取码：`X-Share-Password` 优先，`?pwd` 仅表单首次提交，验证后下发短期 `HttpOnly` Cookie（`cld_share_<token8>`、`Path=/.cld/share/<token>`、`SameSite=Lax`），目录页不再传播 `pwd`；日志对 `pwd`/`token` 脱敏 |
| S6 | `server/src/session.rs` | `SESSION_COOKIE = "cld_sid"`（不双读）；注释里的旧前缀同步 |
| S7 | `server/src/fs_path.rs`、`file_service.rs`、`main.rs` | 顶层 `.cld` 写入拒绝（先 URI 解码 + Windows 尾点/空格规范化，覆盖 `.CLD`/`.cld.`/`.cld `），挂在 `FileService` 统一出口（mkdir/rename/move/upload/分块合并/分享 PUT·MKCOL/版本恢复）；启动自检：共享根存在 `.cld`（文件或目录）→ 拒绝启动并提示改名；列举（PROPFIND Depth:1、API 列表、根 zip）过滤顶层 `.cld` |
| S8 | `server/src/dav.rs` | 用户文件路径不变（WebDAV 仍根 `/`）；确认 `Destination` 目标同样经过 `FileService` 保留名校验；`PROPFIND`/`?zip` 走过滤 |
| S9 | `server/assets/web/**` | `index.html`、`app.js`、10 个 `pages/*.json`、`upload.html`、`versions.html` 全部改 `/.cld/web/*`、`/.cld/api/*` 与 §4.3 新路径/参数；`absUrl` 读注入 base；`openPage` 跳 `/.cld/web/versions.html`；`pages/changes.json` 改 `cursor`；`pages/admin-logs.json` 改 `page`/`pageSize`；`pages/files.json` 删除/移动/上传/版本按新接口 |

### 5.2 客户端与安装器

| # | 文件 | 改动 |
| --- | --- | --- |
| C1 | `clients/windows-winfsp/src/proxy.rs` | `/__client__` → `/local`（控制台、favicon、API、重定向、错误页链接）；登录改 `/.cld/api/login`；其余路径仍反代服务端 |
| C2 | `clients/windows-winfsp/src/console.html`、`main.rs` | fetch 与控制台 URL 改 `/local/...` |
| C3 | `clients/windows-winfsp/installer/*` | 核对无旧前缀引用（快捷方式 `--setup` 不变） |

### 5.3 脚本、测试与文档

| # | 范围 | 改动 |
| --- | --- | --- |
| T1 | `tests/ui/*.mjs`（4 个）、`tests/smoke-client.ps1`、`tests/h2_check.py` | 全部改新前缀/新路径/新参数；`ui-tests` 登录后 Cookie 名按 `cld_sid` |
| T2 | `tests/corpus/`、`gateways/smb/` | 只走公开 WebDAV，确认无旧前缀引用（预期不改） |
| T3 | `README.md`、`server/README.md`、`clients/README.md`、`docs/*.md` | 同步新前缀、Cookie 名、API 归一；`docs/webdav-extension-protocol-design.md` 的 `__ext__` → `/.cld/ext/v1` |
| T4 | 构建产物 | 重建 `dist/cld-server.exe`、`cld.exe`、`CloudLadder-Setup.exe`（同版本号，不提交） |

### 5.4 验收

1. `cargo test --release` 全过；新增用例：`routes.rs` 表驱动、保留名变体（`.cld`/`.CLD`/`.cld.`/`.cld `）、子目录 `/docs/.cld` 放行、启动冲突拒绝、旧前缀 404、API 归一后的路径/参数校验。
2. 真实 HTTP 全链路冒烟（新前缀）：登录（`Set-Cookie: cld_sid`）、`GET /me`、`GET /files`、上传、mkdir、move、`DELETE /files?path=`、版本列表/恢复、回收站列表/`POST /recycle/{id}/restore`/`DELETE /recycle/{id}`/`DELETE /recycle`、`POST /shares`、分享访问（`/.cld/share/{token}`、提取码 Cookie、日志脱敏）、`DELETE /shares/{token}`、分块上传 8 MiB 全流程、`POST /me/devices`、`DELETE /me/devices/{id}`、`DELETE /me/sessions`、配额、`GET /changes?cursor=`、`GET /admin/logs?page=&pageSize=`、`/.cld/health`、`/favicon.ico` 302、`/` 200 Web、分享页、`path_prefix=/files` 全套带前缀。
3. 客户端：`tests/smoke-client.ps1` 21 项通过；`/local/` 控制台可打开，`/__client__/` 404；盘符挂载读写正常（WebDAV 根不变）。
4. 安装器：`tests/test-installer.ps1` 31 项通过。
5. UI：`tests/ui` 通过（脚本已改新路径）。
6. 旧路径 404：`/__api__/me`、`/__web__/`、`/__share/<token>`、`/__dufs__/health`、`/__ext__/v1/`、`/__client__/`（服务端与本机代理）。

### 5.5 本轮不做

- `/.cld/ext/v1/*` 只预留路由与 404/501 占位，不实现业务。
- 静态资源指纹（`?v=`）后续单列。
- WebDAV 合规补齐（`PROPPATCH`、`LOCK` 等）不在本轮。
- 旧前缀别名、`Deprecation` 头、`legacy_prefixes` 开关：不做（§4.4）。

---

## 6. 已拍板决策（2026-12-19）

| # | 决策点 | 结论 |
| --- | --- | --- |
| D0 | 保留根 | **`/.cld/`**（用户拍板）；`/__cld__/` 不再考虑 |
| D1 | Web 入口 | 规范化为 `/`：`/` 直接 200 返回 index；`/.cld/web/` 302 `/`；静态资源 `/.cld/web/*` |
| D2 | `/.cld/api` 版本段 | 不加；对外版本化走 `/.cld/ext/v1` |
| D3 | 动作型接口 | 全部按 §4.3 REST 化；例外：`login`/`logout`、`/files/{mkdir,upload,move,versions/restore}` |
| D4 | 保留名与冲突 | 顶层 `.cld`（含大小写与 Windows 规范化变体）拒绝创建；启动发现存量 `.cld` 拒绝启动并提示改名；列表/zip 过滤顶层 `.cld`；存量旧 `__*__` 目录恢复为普通目录 |
| D5 | 提取码 | `X-Share-Password` 优先；`?pwd` 仅浏览器表单首次提交；验证后短期 Cookie；日志脱敏 |
| D6 | 旧前缀过渡 | **不留过渡**：无别名、无 `Deprecation` 头、无 `legacy_prefixes`；旧路径直接 404；服务端/客户端/安装器同版本发布 |
