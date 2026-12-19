# HTTP 服务 URL 路径清单与统一规划 — 总览、现状清单与问题

> 所属主文档：[HTTP 服务 URL 路径清单与统一规划](../http-url-plan.md)；本文档覆盖 §1–§3。
> 返回主文档导航：[`../http-url-plan.md`](../http-url-plan.md)

---

## 1. 命名空间总览（目标形态）

**设计原则**：`/` 是用户文件空间（WebDAV 根，路径完全归用户）；服务端自有端点全部收拢到**唯一保留根 `/.cld/`** 下，二级固定为 `web / api / share / ext / health`。不再使用 `__xxx__` 这类"魔法前缀"。

| 命名空间 | 归属 | 鉴权域 | 实现 | 状态 |
| --- | --- | --- | --- | --- |
| `/` + `/{path}` | 用户文件空间（标准 WebDAV + 浏览器下载） | Basic/Digest、会话、设备令牌、`?token` | `server.rs` + `dav.rs` | 已实现 |
| `/.cld/web/*` | 内置 Web 静态资源（`app.js`、`budding.*`、`pages/*.json`、`favicon.ico`、`versions.html`、`upload.html`） | 公开 | `web.rs` | **迁移目标** |
| `/.cld/api/*` | Web / 脚本用 JSON API | Cookie `cld_sid` 或 `Authorization: Bearer` | `api.rs` + `m2_api.rs` | **迁移目标** |
| `/.cld/share/{token}[/{subpath}]` | 公开分享访问面（只读下载 / 读写） | 分享 token + 可选提取码 | `share.rs` | **迁移目标** |
| `/.cld/health` | 健康检查 | 无需鉴权（在鉴权之前处理） | `server.rs` | **迁移目标** |
| `/.cld/ext/v1/*` | 面向客户端/第三方的扩展控制面 | 设备凭据 + scope（设计） | — | 仅设计，未编码 |
| `/local/*` | **客户端本机代理**（不是服务端，独立 origin） | 本机回环 | `clients/windows-winfsp/src/proxy.rs` | **迁移目标** |

```
http://host:port[/path-prefix]
├─ /                                  浏览器（Accept: text/html）→ 直接返回内置 Web
├─ /.cld/web/…                         内置 Web 静态资源（/.cld/web/ → 302 /）
├─ /.cld/api/…                         JSON API（/.cld/api/me、/.cld/api/files?path=/a …）
├─ /.cld/share/<token>/…               公开分享
├─ /.cld/health                        健康检查（GET/HEAD，免鉴权）
├─ /.cld/ext/v1/…                      预留（未实现）
└─ /<path>                            用户文件（WebDAV / 下载 / ?zip / ?hash）
```

客户端本地代理（`127.0.0.1:8678`）：`/local/` 控制台 + `/local/api/*`，其余路径反向代理到服务端并注入 Basic。

所有保留路径都**相对于可选的 `--path-prefix`**（`resolve_path` 先剥离前缀再匹配，`server.rs:768-808`）。

---

## 2. 现状清单（当前实现，旧 `__` 前缀）

### 2.1 当前保留命名空间

| 前缀 | 归属 | 鉴权 | 入口 |
| --- | --- | --- | --- |
| `/__web__/*` | 内置 Web 前端 | 公开 | `web.rs` |
| `/__api__/*` | JSON API | 会话 / 设备令牌 | `api.rs` + `m2_api.rs` |
| `/__share__/{token}` | 公开分享 | 分享 token + 提取码 | `share.rs` |
| `/__dufs__/health` | 健康检查 | 免鉴权 | `server.rs:44,647-666` |
| `/__ext__/v1/*` | 扩展控制面（仅设计） | 设备凭据 + scope | 未编码 |
| `/__client__/*` | 客户端本机代理 | 本机回环 | `proxy.rs` |

### 2.2 `/__web__/*`（`web.rs:34-52`）

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET/HEAD | `/__web__`、`/__web__/`、`/__web__/index.html` | Web 入口（三者等价，不互相重定向） |
| GET/HEAD | `/__web__/app.js` | 前端引导、路由、helper（`no-cache`） |
| GET/HEAD | `/__web__/budding.js`、`budding.css`、`budding-icons.css`、`budding-icons.woff2` | Budding 运行时与图标（`max-age=86400`，无指纹） |
| GET/HEAD | `/__web__/pages/login.json`、`files.json`、`admin-overview.json`、`admin-users.json`、`admin-logs.json`、`recycle.json`、`shares.json`、`devices.json`、`quotas.json`、`changes.json` | Budding 页面 schema |
| GET/HEAD | `/__web__/versions.html`（别名 `/__web__/versions`） | 历史版本独立页，`?path=/a/b` |
| GET/HEAD | `/__web__/upload.html`（别名 `/__web__/upload`） | 大文件分块上传页 |
| 其它 | `/__web__/*` | 404 纯文本 |

### 2.3 `/__api__/*`（`api.rs:286-638`、`m2_api.rs:29-87`）

统一响应信封 `{code,msg,data}`；除 `login`/`logout` 外均需登录。`login`/`logout` 之后的兜底交给 `m2_api::dispatch`。

**认证与当前用户**

| 方法 | 路径 | 参数 | 说明 |
| --- | --- | --- | --- |
| POST | `/__api__/login` | body `{username,password}` | 无需登录；成功写 `Set-Cookie: dufs_sid`；安装器/客户端配置也调用 |
| POST | `/__api__/logout` | — | 删除会话并清 Cookie |
| GET | `/__api__/me` | — | 当前用户、`is_admin`、权限 |
| GET | `/__api__/me/usage` | — | 总用量、本人归属用量、适用配额 |

**文件**

| 方法 | 路径 | 参数 | 说明 |
| --- | --- | --- | --- |
| GET | `/__api__/files` | query `path`（默认 `/`） | 列目录；返回项含 `url`（`url_for_rel`，**不带 path_prefix**） |
| POST | `/__api__/files/mkdir` | body `path`，或 `name`+`parent`；另兼容 query `parent` | 建目录（两套参数并存） |
| POST | `/__api__/files/upload` | query `path`（目标目录）+ `multipart/form-data` | 整文件上传（经 `FileService` 原子写） |
| POST | `/__api__/files/rename` | body `{from,to}` | 重命名/移动 |
| POST | `/__api__/files/delete` | body `{path}` | 删除（移入回收站） |
| GET | `/__api__/files/versions` | query `path` | 历史版本列表 |
| POST | `/__api__/files/versions/restore` | body `{path,version}` | 恢复历史版本（先快照当前） |

**回收站**

| 方法 | 路径 | 参数 | 说明 |
| --- | --- | --- | --- |
| GET | `/__api__/recycle` | — | 列表（按权限/删除者过滤） |
| POST | `/__api__/recycle/restore` | body `{id,overwrite?}` | 恢复到原路径；冲突 `409` |
| POST | `/__api__/recycle/purge` | body `{id}` | 彻底删除单条 |
| POST | `/__api__/recycle/empty` | — | 清空（仅管理员） |

**共享链接**

| 方法 | 路径 | 参数 | 说明 |
| --- | --- | --- | --- |
| GET | `/__api__/shares` | — | 管理员看全部，普通用户看自己 |
| POST | `/__api__/shares` | body `{path,perm?,password?,expires_in_days?,max_downloads?}` | 创建；返回 `url: /__share__/<token>`（**不带 path_prefix**） |
| POST | `/__api__/shares/revoke` | body `{token}` | 撤销 |

**分块上传**

| 方法 | 路径 | 参数 | 说明 |
| --- | --- | --- | --- |
| GET | `/__api__/uploads` | — | 当前用户未完成会话 |
| POST | `/__api__/uploads` | body `{path,total_size,chunk_size?}` | 创建会话（chunk 默认 8 MiB） |
| GET | `/__api__/uploads/{id}` | — | 会话详情（含已传分片下标） |
| PUT | `/__api__/uploads/{id}/chunks/{idx}` | 原始字节 body | 上传分片 |
| POST | `/__api__/uploads/{id}/complete` | — | 合并并原子写入目标；重复完成 `409` |
| DELETE | `/__api__/uploads/{id}` | — | 取消会话并清分片 |

**设备凭据 / 会话**

| 方法 | 路径 | 参数 | 说明 |
| --- | --- | --- | --- |
| GET | `/__api__/me/devices` | — | 设备列表 |
| POST | `/__api__/me/devices` | body `{name?}` | 创建设备，返回一次性 `token` |
| POST | `/__api__/me/devices/revoke` | body `{id}` | 吊销设备 |
| GET | `/__api__/me/sessions` | — | 会话列表（只给 `current` 标记，不返回 token） |
| POST | `/__api__/me/sessions/revoke-others` | — | 撤销除当前外的全部会话 |

**变更日志**

| 方法 | 路径 | 参数 | 说明 |
| --- | --- | --- | --- |
| GET | `/__api__/changes` | query `since`、`limit`（默认 100，1–500） | 返回 `{items,cursor,since,latest_seq}` |

**管理（均要求 `is_admin`）**

| 方法 | 路径 | 参数 | 说明 |
| --- | --- | --- | --- |
| GET | `/__api__/admin/stats` | — | 概览统计 |
| GET | `/__api__/admin/users` | — | 用户列表 |
| POST | `/__api__/admin/users` | body `{username,password,role_mode\|is_admin,perms_text\|perms}` | 创建用户 |
| PUT | `/__api__/admin/users` | body `username` + 更新字段 | 按用户名更新（旧入口） |
| PUT | `/__api__/admin/users/{id}` | body 更新字段 | 按 id 更新 |
| DELETE | `/__api__/admin/users/{id}` | — | 删除用户 |
| GET | `/__api__/admin/logs` | query `page`、`perPage`/`per_page`、`limit`、`offset`、`username`、`method` | 操作日志；五套分页参数混用 |
| GET | `/__api__/admin/quotas` | — | 配额列表 |
| POST | `/__api__/admin/quotas` | body `{scope:"path"\|"user",target,limit\|limit_bytes}` | 新建/更新配额（按 scope+target upsert） |
| DELETE | `/__api__/admin/quotas/{id}` | — | 删除配额 |

### 2.4 `/__share__/{token}[/{subpath}]`（`share.rs:29-271`）

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET/HEAD | `/__share__/{token}`、`/__share__/{token}/{subpath}` | 文件直接下载（Range/条件请求；HEAD 不计数）；目录返回内置极简 HTML 目录页；目录页链接会**继续携带 `?pwd=`** |
| PUT | 同上（`rw` 且带 subpath） | 上传/覆盖，经 `FileService` |
| MKCOL | 同上（`rw` 且带 subpath） | 建目录 |
| DELETE | 同上（`rw` 且非共享根） | 删除（入回收站） |
| 其它 | — | 405 |

- 提取码：query `pwd` 或请求头 `X-Share-Password`；缺失/错误时 GET/HEAD 返回 `401` HTML 表单，其余方法 `401` 纯文本。
- 状态：token 不存在/已撤销 `404`；过期/次数用尽 `410`。
- token 约束：≤128 字符，`[A-Za-z0-9_-]`。

### 2.5 用户文件空间（`/{path}`，`server.rs:231-634`、`dav.rs`）

| 方法 | 路径/条件 | 说明 |
| --- | --- | --- |
| GET/HEAD | `/`（无 query 且 `Accept` 含 `text/html`） | `302 → /__web__/` |
| GET/HEAD | 目录 | `?zip` 打包下载（需 `allow_archive`）；`Accept` 含 `text/html` → `302 /__web__/#/?path=/{dir}`；否则 `404`（dufs 原生目录页已删除） |
| GET/HEAD | 文件 | 默认下载（Range/ETag/条件请求）；`?hash` 取哈希（需 `allow_hash`）；`?token=` 令牌鉴权 |
| GET | 任意路径 `?tokengen` | 生成访问令牌（纯文本；`?token=` 会话不允许再签发） |
| OPTIONS | 任意路径 | DAV 头 |
| PUT | 文件 | 上传/覆盖（原子写，版本/配额/变更） |
| PATCH | 已存在文件 | 续传，偏移由 `X-Update-Range` 指定 |
| DELETE | 存在路径 | 删除（入回收站） |
| MKCOL | 不存在路径 | 建目录 |
| COPY / MOVE | 存在路径 | `Destination` 头指定目标；COPY 仅文件 |
| PROPFIND | 目录/文件 | `Depth: 0/1`；`infinity` 拒绝 |
| PROPPATCH | 文件 | 当前 `403`（半合规占位） |
| LOCK / UNLOCK | 文件 / 不存在路径 | 伪锁（不持久化） |
| CHECKAUTH | 任意路径 | 查询当前登录身份；`?login` 强制校验 |
| LOGOUT | 任意路径 | 清除会话 |
| 其它 | — | 405 |

### 2.6 客户端本地代理 `/__client__/*`（仅登记，`proxy.rs:51-83`）

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/__client__`、`/__client__/` | 本机控制台 HTML |
| GET | `/__client__/favicon.ico` | 204 |
| GET | `/__client__/api/status` | 挂载/配置状态 |
| POST | `/__client__/api/config` | 保存服务端地址/账号/盘符 |
| POST | `/__client__/api/remount` | 重新挂载 |
| POST | `/__client__/api/unmount` | 卸载盘符 |
| 其它 | `/__client__/*` | 404 JSON |
| 任意 | 其余路径 | 反向代理到服务端并注入 Basic（浏览器免登录） |

### 2.7 查询参数与请求头汇总

| 名称 | 位置 | 语义 | 出现处 |
| --- | --- | --- | --- |
| `path` | query / body | 文件虚拟路径 | `files`、`files/upload`、`files/versions`、`files/delete`、`shares`、`uploads`、`versions.html` |
| `parent`、`name` | body（+ query `parent`） | 建目录的替代写法 | `files/mkdir` |
| `from`、`to` | body | 重命名源/目标 | `files/rename` |
| `since`、`limit` | query | 游标与条数 | `changes` |
| `page`、`perPage`/`per_page`、`limit`、`offset`、`username`、`method` | query | 日志分页与过滤 | `admin/logs` |
| `token` | query | 访问令牌（WebDAV/下载） | 用户文件空间 |
| `tokengen`、`login`、`zip`、`hash` | query（**仅空值生效**，`has_query_flag`） | dufs 遗留开关 | 用户文件空间 |
| `pwd` | query（分享） | 提取码 | `/__share__` |
| `Authorization` | header | Basic / Digest / Bearer（会话或设备令牌） | 全局 |
| `Cookie: dufs_sid` | header | Web 会话（`Path=/; HttpOnly; SameSite=Lax`） | `/__api__`、WebDAV |
| `X-Update-Range` | header | PATCH 续传偏移 | WebDAV |
| `Destination`、`Overwrite`、`Depth`、`If-*`、`Range` | header | 标准 WebDAV/HTTP | WebDAV |
| `X-Share-Password` | header | 提取码（`pwd` 的替代） | `/__share__` |
| `X-Share-Ext`、`urn:share:dav:ext:1` | header/XML | 扩展协议（设计） | 未实现 |

---

## 3. 现状问题清单

按影响排序；每条都能在代码里定位。

| # | 问题 | 证据 | 影响 |
| --- | --- | --- | --- |
| U1 | **保留命名空间命名混乱**：`__dufs__` 是上游旧品牌，`__api__`/`__web__`/`__share__`/`__ext__` 四个双下划线前缀并列，客户端又有 `__client__`；Cookie 仍是 `dufs_sid` | `server.rs:44`、`session.rs:11`、`proxy.rs:1` | 对外观感割裂（"魔法前缀"），新前缀靠口口相传 |
| U2 | **保留前缀可被用户创建**：路由在文件系统之前拦截，但 `POST /__api__/files/mkdir`、WebDAV `MKCOL`/`PUT` 之外的 API 写入不校验保留名，能在共享根建出 `__api__`、`__web__` 等目录，之后 HTTP 永远访问不到（"黑洞"）；设计文档 G9 已记 | `api.rs:511-555`、`fs_path.rs`、`docs/webdav-extension-protocol-design.md:74` | 数据不可见、未来加前缀冲突面扩大 |
| U3 | **REST 与 RPC 混用**：资源型 `PUT/DELETE /admin/users/{id}`、`DELETE /admin/quotas/{id}`、`DELETE /uploads/{id}` 与动作型 `POST /recycle/restore {id}`、`POST /shares/revoke {token}`、`POST /me/devices/revoke {id}`、`POST /recycle/purge {id}` 并存；标识符一会儿在路径、一会儿在 body | `api.rs:472-501`、`m2_api.rs:41-83` | 前端/脚本难以形成稳定预期，重复实现校验 |
| U4 | **同一资源双入口**：用户更新既有 `PUT /admin/users`（body 带 `username`）又有 `PUT /admin/users/{id}`；建目录 `files/mkdir` 同时支持 body `path`、body `name`+`parent`、query `parent` | `api.rs:457-501,511-555` | 行为分叉、测试面翻倍 |
| U5 | **`path` 位置不统一**：GET 放 query（`files`、`files/versions`），写操作放 body（`files/delete`、`shares`、`uploads`），上传又放 query（`files/upload?path=`） | `api.rs:502-631`、`m2_api.rs:292-360,430-477,546-584` | 需要逐接口记忆；`POST files/delete` 可用 `DELETE /files?path=` 更自然 |
| U6 | **分页参数五套并存**：`admin/logs` 同时认 `page`、`perPage`、`per_page`、`limit`、`offset`，响应 `{total,items,limit,offset}`；`changes` 用 `since`+`limit` 返回 `cursor`；列表接口响应字段不统一（有的多 `total_tracked_*`） | `api.rs:378-418`、`m2_api.rs:1059-1114` | 客户端各自适配；易出现 `limit` 与 `per_page` 互相覆盖 |
| U7 | **`path_prefix` 下生成的 URL 漏前缀**：根跳转 `/__web__/`、目录跳转 `/__web__/#/?path=`、`url_for_rel`（文件 `url`）、`share_json.url`、分享页 `action`/目录链接都硬编码根路径 | `server.rs:241,446-449`、`api.rs:121-129`、`m2_api.rs:402`、`share.rs:83,407-435` | 反代到子路径部署时，前端/分享链接全部 404 |
| U8 | **`/__dufs__/health` 旧名 + 位置特殊**：在鉴权前返回，受 `path_prefix` 影响，且没有登记进任何清单/常量表 | `server.rs:44,647-666` | 改名/迁移无依据；外部探活依赖隐式约定 |
| U9 | **`/favicon.ico` 是"半个保留路径"**：只用于日志跳过，服务端并不提供图标；请求落到用户文件空间，根目录若恰好有 `favicon.ico` 会被当用户文件返回 | `server.rs:156`、`web.rs:34-58` | 行为不可预期；日志规则与路由不一致 |
| U10 | **`__web__` 规范 URL 不唯一**：`/__web__` 与 `/__web__/` 都返回 index 且不重定向；`versions`/`versions.html`、`upload`/`upload.html` 双入口；页面路由用 fragment（`/__web__/#/?path=`）而独立页用 query（`?path=`） | `web.rs:35,51-52`、`server.rs:214-221,444-449` | 缓存/相对路径/埋点口径不一致 |
| U11 | **开关参数只认空值**：`?zip`、`?hash`、`?tokengen`、`?login` 走 `has_query_flag`（`?zip=1` 不生效）；`?hash` 与下载同路径靠 flag 区分表示 | `server.rs:845-850` | 调用方易踩坑；不能和普通 query 组合习惯一致 |
| U12 | **分块上传路由靠字符串前缀拼装**：`trim_end_matches('/')` 接受任意尾斜杠；`uploads/{id}` 用 `!contains('/')`、`{id}/complete` 用 `ends_with("/complete")`、分片用 `split('/').len()==3` 各自判断，且顺序敏感 | `m2_api.rs:38,55-66,590-599` | 新增子资源（如 `PATCH` 元数据）容易误匹配；错误路径可能 500/404 不一致 |
| U13 | **`?pwd` 提取码会进日志与后续链接**：分享密码通过 query 传递并被写进目录页所有链接，服务端访问日志记录完整路径（含 query） | `share.rs:60-101,407-435`、`server.rs:155-177` | 提取码泄漏到日志/浏览器历史/Referer；与 `X-Share-Password` 头重复 |
| U14 | **公开分享与用户命名空间并列且不可版本化**：`/__share__/{token}` 直接暴露能力 token；`/__ext__/v1` 才是规划中的版本化对外面，但 M2 的回收站/版本/共享/上传/设备接口目前只在 `/__api__` 下，没有 `/__ext__/v1` 映射 | `share.rs`、`m2_api.rs`、`docs/webdav-extension-protocol-design.md:346` | 客户端若要接入 M2 能力，需要么依赖不稳定的 `/__api__`，要么等待 ext 落地 |
| U15 | **日志/鉴权规则硬编码前缀**：`skip_log` 判断 `starts_with("/__web__")`、`/__api__`、`/favicon.ico`，并单独特判 `/__api__/logout`；新增命名空间必须记得同步 | `server.rs:155-168` | 漏改会把静态资源/敏感接口写进操作日志或漏记 |
| U16 | **静态资源无指纹**：`app.js`/页面 schema 用 `no-cache`，`budding.*` 用固定 `max-age=86400` 无内容哈希；发版后旧缓存与新 schema 可能错配 | `web.rs:34-52` | 升级后前端报错需强刷 |

---

