# M2 服务端新功能（#1–#6 已实现）

> 日期：2026-12-19。范围：仅服务端 + 内置 Web 页面；客户端（Windows 客户端 / SMB 网关）未改。
> 地基与数据目录/保留策略见 `docs/m2-foundation.md`；本文件记录已落地的接口与行为，便于验证与后续契约固化。
> 后续注记（2026-12-20）：schema 已升至 **v4**（新增 RBAC 表 `roles` / `role_perms` / `user_roles`、Web 新增「角色与权限」页并重做「用户管理」页），见 `docs/admin-role-permission-design.md` §11；v5 版本对象库、v6 治理索引；服务端测试现为 **120 单元 + 2 集成**（`server/tests/rbac_api.rs`、`server/tests/data_layer_api.rs`）。

## 1. 存储与数据目录

- SQLite `PRAGMA user_version = 3`（2026-12-20 起为 v4 新增角色表，见 `docs/admin-role-permission-design.md` §11；v5 新增 `objects` / `blob_refs` 版本内容对象库，`docs/nas-expansion-feasibility.md` §6；v6 新增 `logs(username, id DESC)` / `logs(method, id DESC)` / `changes(ts)` 治理索引，§4.4）：在 v2 的 `versions` / `recycle` / `shares` / `upload_sessions` / `upload_chunks` / `quotas` / `devices` / `changes` 之上新增 **`file_owners`**（`path` PK、`owner`、`size`、`updated_at`）作为用量/归属索引；启动时 `FileService::index_existing_files()` 扫描共享目录补齐存量文件（owner 留空），并清理已不存在记录。
- `<data-dir>/` 下实际使用的子目录（2026-12-20 起 schema v5 对象库，见 `docs/nas-expansion-feasibility.md` §6）：
  - `objects/`：历史版本内容对象库（CAS，`objects/<sha 前 2 位>/<sha256>`，相同内容只存一份；`versions.blob_id` 新行存 sha256；引用计数 `objects`/`blob_refs`；零引用宽限 24 小时后清理）；
  - `versions/`：旧格式历史版本 blob（`v_<uuid>`；启动维护时迁移入 `objects/`，迁移后仅作兼容残留）；
  - `recycle/`：回收站载荷（删除改为移入此处，目录整体移动；暂未并入对象库）；
  - `uploads/`：分块上传会话临时分片（`<session>/<idx>.part`）。
- `[retention]` 策略：版本/回收站四项在写入/删除时即时裁剪；`log-retain-days` / `change-retain-days`（默认 90，0 = 永久）为 2026-12-20 新增。服务启动执行 `startup_maintenance()`（迁移 + 对账 + 一轮清理），此后每小时执行 `periodic_maintenance()`（两者共用 `maintenance_pass_locked`）：清理过期版本、回收站、上传会话、登录会话、访问日志与变更日志（推进 `meta.changes_purged_seq` 水位），并清扫零引用对象。
- 变更日志裁剪后，旧游标请求 `GET /.cld/api/changes?cursor=` 返回 `{"items":[],"next_cursor":<水位>,"expired":true}`；`cld-cli sync pull` 检测到后自动改走全量重扫（`--json` 输出 `cursor_expired:true`），`cld-cli changes` 给出提示。
- 数据层（2026-12-20，schema v6，两批改造，详见 `docs/nas-expansion-feasibility.md` §4.4）：`Store` = 单写连接 + 只读连接池（WAL 下读不阻塞写）；`file_usage_under` 改用 `path` 主键范围扫描（`[dir+"/", dir+"0")`）；`list_logs` 动态条件命中 `idx_logs_user_id`/`idx_logs_method_id`，总数缓存 15s 并支持 `before_id` 键集分页；所有连接 `busy_timeout=5s`。异步调用方经 `Store::blocking`（`spawn_blocking`）访问 DB；会话/设备令牌/密码校验结果短 TTL 缓存（30s/5s，相关写操作整体失效），WebDAV Basic sha512-crypt 校验缓存 60s；访问日志改为有界队列（4096）异步攒批（100ms/最多 256 条）单事务写入；`[storage]` 可配置 `synchronous`（默认 `full`）/`cache-size-kib`（默认 4096）/`temp-store`（默认 `memory`）；管理员指标 `GET /.cld/api/admin/metrics`、压测脚本 `tests/bench-http.py`。
- `data-dir` 隔离自检不变：数据目录与共享目录不得互相包含，启动时拒绝。

## 2. HTTP 接口（均位于 `/.cld/api`，走统一登录态）

### 2.1 回收站与历史版本（#1）

| 方法与路径 | 说明 |
| --- | --- |
| `GET /recycle` | 回收站列表（按用户目录权限/删除者过滤），字段含 `orig_path/kind/size_text/deleted_by/deleted_text/expires_text/can_restore/can_purge` |
| `POST /recycle/{id}/restore` | body `{overwrite?}`；目标已存在且未 `overwrite` 返回 `409`；目录恢复重建归属 |
| `DELETE /recycle/{id}` | 彻底删除该条载荷与记录 |
| `DELETE /recycle` | 清空当前用户有权清理的回收站条目（管理员清空全部） |
| `GET /files/versions?path=/a/b` | 某文件历史版本列表（`version/size_text/created_by/created_text/sha256_short/note`） |
| `POST /files/versions/restore` | `{path, version}`；先把当前内容快照为新版本再写回目标版本 |

- 所有写入（WebDAV PUT、`POST /.cld/api/files/upload`、分块合并、版本恢复、COPY）统一经 `FileService` 的 `StagedWrite`：同目录 `.cld-tmp-<uuid>` → 配额校验 → 旧目标快照 → 原子 rename → 归属与变更记录。
- 删除（WebDAV DELETE、`DELETE /.cld/api/files?path=`、共享链接 DELETE）移入回收站并写 `recycle` 行；裁剪失败会回滚移入。

### 2.2 共享链接（#2）

| 方法与路径 | 说明 |
| --- | --- |
| `GET /shares` | 管理员看全部，普通用户看自己创建的 |
| `POST /shares` | `{path, perm?: "ro"\|"rw", password?, expires_in_days?, max_downloads?}`；需对目标有对应读/写权限且目标存在 |
| `DELETE /shares/{token}` | 撤销分享；创建者或管理员 |

公开路由：`/.cld/share/<token>[/<subpath>]`
- `GET/HEAD`：文件下载（Range/条件请求走原有发送逻辑；HEAD 不消耗下载次数），目录返回内置 HTML 目录页。
- `PUT` / `MKCOL` / `DELETE`：仅 `rw` 共享，写入同样经 `FileService`（版本/回收站/配额/变更），`ro` 返回 `403`。
- 提取码：`X-Share-Password` 头优先，`?pwd=` 仅作浏览器表单首次提交；验证成功后下发短期 `HttpOnly` Cookie `cld_share_<token 前 8 位>`（`Path=/.cld/share/<token>`、`SameSite=Lax`、`Max-Age=3600`，值为 `Sha256(password_hash|token)` 派生，不存明文），目录页不再传播 `pwd`；缺失/错误时 GET/HEAD 返回带表单的 `401` HTML，其它方法 `401` 纯文本；访问日志对 `pwd`/`token` 查询值脱敏。
- 状态：token 不存在或已撤销 `404`；过期或下载次数用尽 `410`；子路径越出共享根/共享目录根均拒绝。

### 2.3 分块上传（#3）

| 方法与路径 | 说明 |
| --- | --- |
| `POST /uploads` | `{path, total_size, chunk_size?}`，chunk 默认 8 MiB，范围 64 KiB–64 MiB，返回会话（含 `chunk_count/uploaded`） |
| `GET /uploads` | 当前用户未完成会话列表（含已上传分片下标，用于续传） |
| `GET /uploads/<id>` | 会话详情 |
| `PUT /uploads/<id>/chunks/<idx>` | 请求体为原始分片字节；校验长度与（最后一片的）总大小，写临时文件后改名保存并记录 sha256 |
| `POST /uploads/<id>/complete` | 校验全部分片存在且长度正确，按顺序合并后经 `StagedWrite` 一次原子写入目标（含版本/配额/变更）；重复完成 `409` |
| `DELETE /uploads/<id>` | 取消会话并删除分片 |

- 会话默认 7 天过期，由启动维护清理。
- **PATCH 断点续传（WebDAV `X-Update-Range`，dufs 上游语义）自 2026-12-19 起宣布为兼容保留（deprecated）**：它原位直写目标文件、绕过 `FileService`，**没有**历史版本快照/配额校验/变更日志，与上表分块上传语义不一致。新客户端一律走 `/.cld/api/uploads` 分块续传（`cld-cli` 已是；`cld.exe` 对 >8 MiB 文件已走分块上传，≤8 MiB 走原子 `PUT`）；PATCH 仅服务 dufs 生态工具，未来如有依赖再评估把原位写收敛进 `FileService`。

### 2.4 配额（#4）

| 方法与路径 | 说明 |
| --- | --- |
| `GET /admin/quotas` | 管理员：全部配额 + 已用/上限/百分比 + 已跟踪文件总量 |
| `POST /admin/quotas` | 管理员：`{scope?: "path"\|"user", target, limit 或 limit_bytes}`；用户配额要求用户存在；同目标重复保存即更新 |
| `DELETE /admin/quotas/{id}` | 管理员删除 |
| `GET /me/usage` | 当前用户：适用配额（自己的用户配额 / 有权限的目录配额 / 管理员看全部）、已拥有字节数与总跟踪量 |

- 写路径统一在 `StagedWrite::finish` 按「替换后的该目录/用户总占用」校验，超出返回 `HTTP 507`（WebDAV、JSON 文件接口、共享写入、分块完成一致）；被拒绝时原文件保持不变。
- 配额统计基于 `file_owners`：目录配额按路径前缀求和，用户配额按 owner 求和。

### 2.5 设备凭据与会话（#5）

| 方法与路径 | 说明 |
| --- | --- |
| `GET /me/devices` | 当前用户设备令牌列表（不含明文 token） |
| `POST /me/devices` | `{name?}` 生成 `cld_` 令牌；明文只在本次响应返回，库中仅存 SHA-256 |
| `DELETE /me/devices/{id}` | 吊销设备 |
| `GET /me/sessions` | 当前用户网页登录会话列表（标记 `current`） |
| `DELETE /me/sessions` | 注销除当前会话外的所有网页会话 |

- 设备令牌用法：
  - `Authorization: Bearer cld_...`（等价登录会话，可用于 `/.cld/api`、WebDAV）；
  - HTTP Basic 密码位：用户名仍为登录名，密码填 `cld_...`（WebDAV 客户端 / Windows 盘符客户端用）。
- 鉴权优先级修正：显式 `Authorization` 优先于 Cookie；显式 Bearer/Basic 校验失败时不再回退 Cookie（避免吊销后的令牌借浏览器会话通过）。WebDAV 在常规 `AccessControl::guard` 之外补充设备令牌解析。
- 登录会话默认 7 天；启动维护清理过期会话。

### 2.6 变更日志（#6）

| 方法与路径 | 说明 |
| --- | --- |
| `GET /changes?cursor=<n>&limit=<n>` | 返回 `cursor` 之后的变更（按用户权限过滤），响应 `{items, next_cursor}`（下次轮询传 `next_cursor`）；`limit` 默认 100、上限 500 |

- 记录的动作 `kind`：`put`、`delete`、`mkdir`、`move`（detail 含 `from`/`to`）、`restore`、`share`、`unshare`。
- 页面展示 `/.cld/api/changes?cursor=0&limit=200`。

- 补充（2026-12-19）：`POST /.cld/api/files/mkdir` 改为走 `FileService::create_dir`（保留存在即 409），确保通过 JSON API 建目录同样写入 `mkdir` 变更记录，供 `clients/cli` 的 `sync pull` 增量同步消费；端到端验证见 `tests/smoke-cli.ps1`。

## 3. Web 页面

- 新增 JSON 页面（Budding）：`pages/recycle.json`（回收站）、`pages/shares.json`（共享链接）、`pages/devices.json`（设备与安全）、`pages/quotas.json`（容量配额，仅管理员）、`pages/changes.json`（变更日志，仅管理员）。
- 历史版本与分块上传页（2026-12-22 起）已改为 Budding 声明式页面：`/.cld/web/pages/versions.json`（路由 `#/versions?path=...`，列表/恢复版本）与 `/.cld/web/pages/upload.json`（路由 `#/upload`，新建上传/进度/未完成会话续传与取消）；旧的独立静态页 `versions.html`、`upload.html` 已删除。
- `app.js` 路由：普通用户新增 `/shares`、`/recycle`、`/devices`；管理员额外 `/quotas`、`/changes`（以及 RBAC 的 `/roles`、`/users`，见 `docs/admin-role-permission-design.md` §11）；`/versions`、`/upload` 为隐藏路由（`hidden: true`，不进侧栏）。新增 helper `absUrl`；自定义动作：`createDevice`（设备令牌弹窗内生成一次性令牌，已改为 Budding dialog + 作用域动作，不再用 `window.prompt/alert`）、`upStart`/`upAbort`/`upResume`（分块上传/续传）。

## 4. 验证

- `cargo test --release --manifest-path server/Cargo.toml`：79 项全过（2026-12-19 时的数量；当前为 120 单元 + 2 集成 `rbac_api` / `data_layer_api`）。
- 真实 HTTP 端到端冒烟（独立数据目录，release `dist/cld-server.exe`）：登录、版本与回滚、回收站删除/恢复/冲突 409/彻底删除、共享只读/读写/提取码/次数/撤销/路径穿越、分块上传（断点、缺片、错长、空文件、配额 507）、配额（目录/用户、保留原文件）、设备令牌（Bearer/Basic/吊销）、会话互踢、变更日志与增量游标/权限过滤、数据目录布局，全部通过。
- 未做：浏览器自动化点击（本机无 Chrome/Edge）；前端页面通过静态审查（字段与接口逐项核对、Budding 表达式/动作语义核对）。
