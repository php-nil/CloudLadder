# HTTP 服务 URL 路径清单与统一规划 — 统一规划方案

> 所属主文档：[HTTP 服务 URL 路径清单与统一规划](../http-url-plan.md)；本文档覆盖 §4。
> 返回主文档导航：[`../http-url-plan.md`](../http-url-plan.md)

---

## 4. 统一规划方案

### 4.1 命名空间：单一保留根 `/.cld/`（R1–R3）

**前提约束（撞名）**：`/` 下的顶层名默认归用户文件空间，任何单段保留根都可能与用户自己创建的目录/文件同名；`__xxx__` 方案的本质就是用“几乎没人会建的命名”换极低的撞名率。改名必须同时回答“撞名概率有多低”和“真撞上怎么办”，不能只靠约定。

- **R1 唯一保留根**：顶层段 `.cld` 保留给服务端（路由只匹配小写 `.cld`），其余顶层名全部属于用户文件空间。二级命名空间固定、互不重叠：
  - `/.cld/web/*` — 内置 Web 静态资源与独立页（`/.cld/web/` → `302 /`）
  - `/.cld/api/*` — JSON API（子路径沿用现有 `/__api__` 下的资源结构，如 `/.cld/api/me`、`/.cld/api/files/versions?path=/a`）
  - `/.cld/share/{token}[/{subpath}]` — 公开分享
  - `/.cld/health` — 健康检查（GET/HEAD，免鉴权，`{"status":"OK"}`）
  - `/.cld/ext/v1/*` — 预留扩展控制面（`v1` 为版本段）
  - `/local/*` — 仅客户端本机代理（独立 origin，不在服务端保留）
- **R2 选型对比**（撞名概率是首要指标）：

  | 方案 | 示例 | 顶层撞名概率 | 优点 | 缺点 | 结论 |
  | --- | --- | --- | --- | --- | --- |
  | **`/.cld/`** | `/.cld/api/me`、`/.cld/share/t`、`/.cld/health` | **极低**：用户几乎不会刻意建以 `.` 开头的 `.cld` 目录；与 `.git`、`.ssh`、`.well-known` 同属隐藏目录惯例 | 可读、自解释；与产品短名一致（`cld-server.exe`、`cld.exe`、`%LOCALAPPDATA%\cld`、`CLD_*`）；点前缀不抢眼；只占一个顶层名 | 需禁止创建并在列表隐藏；分享链接带点 | **推荐** |
  | `/__cld__/` | `/__cld__/api/me` | **近乎为零**（原 `__` 方案的全部动机） | 撞名最稳 | 双下划线“魔法前缀”观感差（已否） | 备选：要绝对稳妥就回退，只改 `ROOT` 常量 |
  | `/cld/` | `/cld/api/me` | **高**：产品自身就叫 cld，用户/项目里很容易本来就有 `cld` 目录，撞名即启动失败 | 可读、品牌一致 | 把正常用户目录变成启动错误 | 不推荐（v2 原推荐，因撞名撤回） |
  | `/-/` | `/-/api/me`、`/-/health` | 低 | 冲突少；GitLab 先例 | 符号不自解释，观感偏“技巧” | 备选 |
  | `/_cld/` | `/_cld/api/me` | 低 | 可读 | 单下划线观感仍偏技巧 | 不推荐 |
  | 独立域名/端口 | `api.example.com` / `:5001` | **零** | 彻底隔离 | 部署、TLS、CORS、安装复杂度高，不适合单 exe 局域网产品 | 不采用 |

- **R3 保留名保护、撞名处理与规范形式**：
  - **写入拒绝**：创建/改名/移动/复制/上传/分块合并的目标路径，在 `fs_path` / `FileService` 统一出口拒绝**顶层** `.cld`（大小写不敏感；先 URI 解码并做 Windows 尾点/空格规范化，`.cld`、`.CLD`、`.cld.`、`.cld ` 均拒）；子目录同名放行（`/docs/.cld` 合法）。
  - **启动自检**：共享根下已存在 `.cld`（大小写不敏感，文件或目录）→ **拒绝启动并提示改名**（报出实际路径与建议名），不静默隐藏用户数据；不存在才继续。
  - **列举隐藏**：PROPFIND Depth:1、`/.cld/api/files` 列表、`?zip` 根打包一律过滤顶层 `.cld`（正常磁盘上不存在，属防御：运行期被外部写入也不可见）。
  - **旧前缀**：实施后 `/__api__`、`/__web__`、`/__share__`、`/__dufs__`、`/__client__`、`/__ext__` 不再是保留名，旧 URL 直接 404（无别名、无 `Deprecation` 头）；共享根里历史上被建出的同名目录自动恢复为普通用户目录（无需告警或迁移）。旧 `__*__` 规则不再扩展。
  - 规范形式：无尾斜杠（`/.cld/health`、`/.cld/api/me`），多余尾斜杠 `308` 去斜杠；`/.cld` → `302 /`；`/.cld/web/` → `302 /`。
  - `/favicon.ico`：根路径 `302 → /.cld/web/favicon.ico`（内嵌 `assets/brand/app.ico`），不再落入用户空间，移除 `skip_log` 特判。
  - Web 入口规范化为 `/`：`GET /`（无 query、`Accept` 含 `text/html`）直接 `200` 返回 index，不再 302；目录 `GET /{dir}` 仍 `302 /#/?path=/{dir}`。前端所有资源/接口用绝对路径 `/.cld/web/...`、`/.cld/api/...`。

### 4.2 `/.cld/api` 风格规范（R4–R10）

以下路径均相对 API 根 `/.cld/api`（旧 `/__api__` 同构）。

- **R4 定位**：`/.cld/api` 是**内置 Web 前端与运维脚本的内部 API**，**不加版本段**；对外/客户端/第三方契约统一走未来的 `/.cld/ext/v1`（版本化、设备凭据、scope）。两者共用同一业务层（`FileService`/`Store`）。
- **R5 资源层级**：`/admin/*`（管理域）、`/me/*`（当前用户域）、`/files/*`（文件域）、顶层集合 `recycle`、`shares`、`uploads`、`changes`；集合用复数名词。
- **R6 标识符进路径，动作用动词**：
  - 生命周期动作一律 HTTP 方法：查询 `GET`、创建 `POST /集合`、整体替换/更新 `PUT/PATCH /集合/{id}`、删除/撤销/清空 `DELETE /集合/{id}` 或 `DELETE /集合`。
  - 不能归约为 CRUD 的动作：`POST /集合/{id}/<verb>` 或 `POST /集合/<verb>`，动词全小写、连字符分隔、**只出现在最后一段**；不再用 `POST /集合/<verb>` + body 传标识符。
  - 例外（保留为命令式，不 REST 化）：`POST /login`、`POST /logout`（认证动作，客户端安装器已依赖）；`POST /files/mkdir`、`POST /files/upload`、`POST /files/move`（原 rename）、`POST /files/versions/restore`（文件命令，路径语义特殊，统一在 `/files` 下）。
- **R7 `path` 约定**：读操作/目标目录放 query（`?path=/a/b`），写操作内容放 JSON body 的 `path`；值一律 `/` 开头的虚拟绝对路径，服务端 `norm_rel` 归一；`files/mkdir` 只保留 body `{path}` 或 `{parent,name}` 二选一，不再读 query `parent`。
- **R8 分页**：cursor 型统一 `limit` + `cursor`（`changes` 请求参数由 `since` 改 `cursor`），响应 `{items,next_cursor}`；页码型仅 `admin/logs` 使用 `page` + `pageSize`（默认 20，最大 200），响应 `{items,total,page,pageSize}`；**移除** `perPage`/`per_page`/`offset`/`limit` 四套别名与 `since` 旧名（直接切换，不留兼容读取）。
- **R9 响应**：成功 `{code:0,msg:"ok",data}`；列表 `data:{items,total}`（cursor 型另加 `next_cursor`）；错误 `{code:<HTTP 状态>,msg,data:null}` + 对应 HTTP 状态（与现状一致，写入规范）。
- **R10 开关参数**：统一 `name=1|true` 与空值等价（`?zip`、`?zip=1`、`?zip=true` 同义），由 `has_query_flag` 升级为 `query_flag`；`?hash` 文档化为"文件表示变体"，不再新增仅空值有效的 flag。

### 4.3 目标路由表（API 子路径，相对 `/.cld/api`）

| 现状 | 目标 | 切换方式 |
| --- | --- | --- |
| `POST /recycle/restore {id,overwrite?}` | `POST /recycle/{id}/restore`（body `{overwrite?}`） | 直接切换，旧路径删除 |
| `POST /recycle/purge {id}` | `DELETE /recycle/{id}` | 直接切换，旧路径删除 |
| `POST /recycle/empty` | `DELETE /recycle`（语义：清空当前用户有权清理的条目；管理员清空全部） | 直接切换，旧路径删除 |
| `POST /shares/revoke {token}` | `DELETE /shares/{token}` | 直接切换，旧路径删除 |
| `POST /me/devices/revoke {id}` | `DELETE /me/devices/{id}` | 直接切换，旧路径删除 |
| `POST /me/sessions/revoke-others` | `DELETE /me/sessions`（撤销除当前外的全部会话） | 直接切换，旧路径删除 |
| `POST /files/delete {path}` | `DELETE /files?path=/a/b` | 直接切换，旧路径删除 |
| `POST /files/rename {from,to}` | `POST /files/move {from,to}` | 直接切换，`rename` 删除 |
| `PUT /admin/users`（body 带 `username`） | 统一 `PUT /admin/users/{id}` | 直接切换，旧入口删除 |
| `GET /admin/logs`（五套分页） | `GET /admin/logs?page=&pageSize=&username=&method=` | 直接切换，旧参数不再读取；响应只含 `{items,total,page,pageSize}` |
| `GET /changes?since=&limit=` | `GET /changes?cursor=&limit=` | 直接切换；响应 `{items,next_cursor}`（`since`、`cursor` 旧字段删除） |
| `POST /files/mkdir`（三套参数） | 只保留 `{path}` 或 `{parent,name}` 二选一 | 直接切换，不读 query `parent` |
| 其余（`login`、`logout`、`me`、`files`、`files/upload`、`files/versions*`、`uploads*`、`shares` 集合、`me/usage`、`admin/stats`、`admin/users` 集合、`admin/quotas*`） | 不变 | — |

`/.cld/share/{token}[/{subpath}]` 保持能力 token 进路径；新增约定：**提取码优先 `X-Share-Password` 头**，`?pwd=` 仅作为浏览器表单首次提交兼容；验证成功后下发短期 `HttpOnly` Cookie（`cld_share_<token 前 8 位>`，`Path=/.cld/share/<token>`，`SameSite=Lax`），目录页导航不再在 URL 中传播 `pwd`；访问日志对 `pwd`/`token` 查询值脱敏。

### 4.4 版本化与切换策略（R11）

- **一次性切换，不留过渡**：不提供旧 `/__*__` 前缀别名，不设 `legacy_prefixes` 开关，不发 `Deprecation` 头；实施后旧路径按普通用户路径解析（通常 404）。旧版已签发的分享链接、旧版客户端与安装器需同步升级到同版本。
- **版本段**：`/.cld/api` 为内部 API，不加版本段；对外/客户端/第三方契约统一走 `/.cld/ext/v1`（版本化、设备凭据、scope），M2 能力（回收站、版本、共享、分块、配额、变更、设备）在该前缀下按 `docs/webdav-extension-protocol-design.md` §4.3 增量暴露（本轮只预留路由，不实现）。
- **发布**：`cld-server`、`cld.exe`、`CloudLadder-Setup.exe` 同版本号发布；升级说明列出破坏性变更（URL 前缀、Cookie 名、API 路径归一）。

### 4.5 集中登记与工程约束

1. **新增 `server/src/routes.rs`（单一事实源）**：
   - 常量：`ROOT = ".cld"`、`SEG_WEB = "web"`、`SEG_API = "api"`、`SEG_SHARE = "share"`、`SEG_EXT = "ext"`、`SEG_HEALTH = "health"`；客户端本地 `CLIENT_ROOT = "local"`；`is_reserved_root(seg)`（`eq_ignore_ascii_case(".cld")`）；`split_reserved(path) -> Option<(ns, rest)>`；`public_url(prefix, path)`（统一拼 `path_prefix`）；`is_hidden_root_entry(name)`（列举/zip 过滤顶层 `.cld`）。
   - 消费方：`server.rs` 前缀分发/日志过滤/根与目录跳转、`api.rs`/`m2_api.rs` 子路由、`web.rs` 入口、`share.rs` 生成链接、`m2_api.rs` 的 `share_json.url`、`api.rs::url_for_rel`。**禁止再新增字面量 `"/__xxx__"` 或 `"/.cld/..."`**，一律走常量。
   - 旧 `__*__` 前缀常量/分支/特判全部删除（`HEALTH_CHECK_PATH` 同步改 `/.cld/health`）。
2. **`path_prefix` 统一**：所有对外生成的 URL（重定向、文件 `url`、分享 `url`、分享页链接、Web 内绝对路径）必须经 `public_url` 带前缀；Web 前端从 `index.html` 注入的 `window.__CLD_BASE__`（= `path_prefix` + `/.cld`）读取，不硬编码 `/.cld/web`。
3. **路由匹配收紧**：`m2_api` 改为按段匹配（`segments: Vec<&str>`），拒绝多余尾斜杠或显式 308 归一；新增子资源不改已有分支顺序语义；`uploads/{id}/chunks/{idx}` 不再用 `contains`/`ends_with`/`split.len()` 拼装。
4. **静态资源指纹（本轮不做，后续单列）**：`web.rs` 的 `include_bytes!` 资源带内容哈希 `?v=<hash8>`，避免升级错配；本轮只保证 URL 规范唯一（`/.cld/web/versions.html`、`/.cld/web/upload.html`，删除无扩展名双入口）。
5. **顺带统一**：Cookie `dufs_sid` → `cld_sid`（直接改名，不双读）；扩展协议 `X-Share-Ext` / `urn:share:dav:ext:1` → `X-Cld-Ext` / `urn:cld:dav:ext:1`（设计稿未实现，改名零成本）。
6. **回归护栏**：
   - 路由表驱动测试：`routes.rs` 列出全部 `(namespace, method, pattern)`，测试逐条断言"已注册/未注册"；`tests/ui/*.mjs` 同步改新前缀。
   - 保留名测试：顶层 `.cld`/`.CLD`/`.cld.`/`.cld ` 在 WebDAV MKCOL/PUT、API mkdir/rename/upload/分块合并、分享 PUT/MKCOL 全部被拒（400/403），子目录 `/docs/.cld` 放行；启动时共享根存在 `.cld` 拒绝启动；PROPFIND/列表/根 zip 不出现 `.cld`。
   - `path_prefix=/files` 下冒烟：根跳转、目录跳转、文件 `url`、分享 `url` 均带 `/files` 前缀。
   - 健康检查：`/.cld/health` 200 且未登录可达；旧 `/__dufs__/health` 返回 404。
   - 旧路径 404：`/__api__/me`、`/__web__/`、`/__share__/<token>`、`/__ext__/v1/` 全部 404；`/__client__/` 在客户端本机代理上也返回 404（已改 `/local/`）。

### 4.6 迁移映射（旧 → 新，直接替换）

| 旧 | 新 | 备注 |
| --- | --- | --- |
| `/__api__/*` | `/.cld/api/*` | 子路径与 4.3 归一同步实施；页面 schema、`upload.html`、`versions.html`、`app.js` 同步 |
| `/__web__/*` | `/.cld/web/*` | 入口统一为 `/`（直接 200）；`/.cld/web/` → 302 `/`；旧路径 404 |
| `/__share__/{token}[/…]` | `/.cld/share/{token}[/…]` | 旧分享链接失效，需重新生成；新链接一律新前缀 |
| `/__dufs__/health` | `/.cld/health` | 旧路径 404，探活脚本同步改 |
| `/__ext__/v1/*` | `/.cld/ext/v1/*` | 同步设计稿（尚未实现，无兼容负担） |
| `/__client__/*` | `/local/*` | 客户端本机代理；`proxy.rs` 内登录接口改 `/.cld/api/login`，`console.html`/`main.rs` 控制台 URL 同步 |
| `/favicon.ico`（半保留） | `/.cld/web/favicon.ico`，根 302 | 内嵌 `assets/brand/app.ico` |
| Cookie `dufs_sid` | `cld_sid` | 直接改名，不双读 |

---

