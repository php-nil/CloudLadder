# 架构审查 · §7 第四轮（M2 定稿 / RBAC / 数据层拆分之后）

> 日期：2026-12-23（历史快照，原文迁移自 `docs/architecture-review.md`）｜状态：Q1–Q5 已按建议落地或决策维持｜范围：`server/`（不含 Web 前端静态资源与 SMB 协议细节）、`clients/`（`windows-winfsp`、`cli`）、`gateways/`、`tests/`、`scripts/`。
> 本轮只处理不改变外部行为的结构性问题，需取舍的列为待决策。下文 `api.rs` / `m2_api.rs` 为拆分前文件名，分割结果见 §7.4。

## 7. 第四轮架构审查（2026-12-23，M2 定稿 / RBAC / 数据层拆分之后）

> 范围：`server/`（不含 Web 前端静态资源与 SMB 协议细节）、`clients/`（`windows-winfsp`、`cli`）、`gateways/`、`tests/`、`scripts/`。本轮只处理不改变外部行为的结构性问题，需取舍的列为待决策。下文 `api.rs` / `m2_api.rs` 为拆分前文件名，分割结果见 §7.4。

### 7.1 本轮已实施（不改外部行为）

1. **配置类型下沉，消除低层→配置层的反向依赖**：`StorageSettings` / `SynchronousMode` / `TempStoreMode` 从 `args` 移到 `store/settings.rs`，`store` 不再引用 `args`；`RetentionSettings` 移到 `file_service.rs`，`file_service` 不再引用 `args`；`parse_size` / `deserialize_size` 移入 `utils` 共用；`data_layout::effective_data_dir` 改为显式参数 `(data_dir, db_path)`，不再依赖 `Args`；`args` 保留配置类型再导出，CLI/TOML 行为不变。
2. **JSON 响应写入单一出口**：`http_utils::{BoxResponse, json_reply, json_error}` 统一 `code/msg/data` 包裹、Content-Type 与 `no-store`；`api_common::{send_json, fail}` 与 `server.rs` 原 `json_error` 改为委托，`server::Response` 改为类型别名，删除重复实现。
3. **展示格式化归位**：`fmt_time` / `fmt_size` 从 `api_common` 移到 `utils`，`share.rs` 不再依赖 API 模块的格式化辅助。
4. **JSON 请求体解析去重**：`parse_json` 移入 `api_common`（去掉 `Default` 约束），`api.rs` 删除 `parse_user_body` 与 `mkdir`/`move` 两处手写解析。
5. **Basic 凭据解析去重**：`session.rs` 抽出 `basic_credentials`，`basic_user` 与 `device_basic_user` 共用。
6. **WebDAV 操作者显式传参**：`dav.rs` 的 `handle_upload / handle_delete / handle_mkcol / handle_copy / handle_move` 由 `server.rs` 显式传入 `actor`，删除 `Server::actor()`；task-local `REQ_USER` 仅保留给访问日志记录用户名。
7. **死代码清理**：删除未使用的 `FileService::data_dir()` / `retention()`；`Store::{open, schema_version, set_user_roles, update_user, add_log, get_object}` 与三个 `*_cached` 同步解析方法改为 `#[cfg(test)]`；`m2_api::upload_chunk_put` 去掉未使用的 `req` 参数。
8. **集成测试夹具复用**：新增 `server/tests/common/mod.rs`（`TestServer::start(label, prepare)`、`client()`、`cookie_from()`），`rbac_api.rs` 与 `data_layer_api.rs` 删除约 150 行重复代码；`data_layout` 测试补 `objects` 子目录断言并去掉 `Args` 依赖。
9. **格式瑕疵**：修正 `main.rs`、`server.rs`、`api.rs` 三处换行粘连。

验证：`cargo check --all-targets --offline` 零告警；`cargo test --offline --bin cld-server` 114 passed；集成测试 `rbac_api` / `data_layer_api` 2/2 passed。未触碰 `clients/`，客户端无需回归。

### 7.2 待决策（2026-12-23 已按建议全部落地，见 §7.4）

| # | 问题 | 方案 A | 方案 B | 建议 |
| --- | --- | --- | --- | --- |
| Q1 | `api.rs`（约 1050 行）混合登录/用户/角色/目录树/文件 API；`m2_api.rs`（约 1200 行）平铺 7 个 M2 域 | 按域纯搬家拆为 `api/{mod,users,roles,files}.rs` 与 `m2_api/{mod,recycle,versions,shares,uploads,quotas,devices,changes}.rs`；优：边界清晰、冲突面小；缺：一次大 diff，需完整 API 回归 | 保持现状，超 ~1500 行再拆；优：零风险；缺：边界继续模糊 | A（待当前未提交改动落地后再做） |
| Q2 | `file_service.rs`（约 1100 行）同时承载文件变更、版本、回收站、CAS 对象库、配额、归属索引与周期维护 | 拆 `file_service/` 子模块：`objects.rs`（对象库/迁移/清扫）+ `maintenance.rs`（保留裁剪与维护），`FileService` 仍为唯一入口；优：CAS/维护可独立演进与测试；缺：搬家+可见性调整 | 保持单文件按节分区；优：无改动；缺：对象库耦合在变更路径 | A（纯搬家为主，中等收益） |
| Q3 | `api.rs::store_err` 用中文文案子串（`不存在`/`已存在`）判 404/409/400，状态码与文案耦合 | 引入 `StoreError` 枚举（NotFound/Conflict/Invalid/Internal），API 按变体映射；优：契约稳定、文案可改；缺：改所有 Store 写方法签名，回归面大 | 保留 `anyhow` + 文案约定，集中常量/构造；优：改动小；缺：仍是字符串契约 | A（作为独立重构任务） |
| Q4 | 请求用户名经 task-local `REQ_USER` 传递：`server.rs` 与 `api.rs` 两处写入，仅 `call()` 日志读取 | `handle()` 返回 `(Response, Option<user>)` 或 `AuthContext`，删除 task-local，调用方显式记日志；优：无隐式状态、测试友好；缺：`handle()` 约 20 处 early-return 需改造 | 保留 task-local，收敛为单一 `set_request_user()` 入口并文档化；优：零风险；缺：隐式依赖仍在 | A（配合访问日志重构一起做） |
| Q5 | 内嵌 SMB `smb/conn.rs`（约 1140 行）混合会话/树/打开表/读写/目录信息 | 拆 `conn/` 子模块；优：产品化后易维护；缺：当前为功能验证级，无签名/加密，拆分收益低 | 维持现状，补齐安全/并发时再拆 | B |

### 7.3 其余记录（低优先级，2026-12-23 已处理）

- `store/mod.rs` 已拆出 `conn.rs`（打开/迁移、写连接、只读连接池）与 `log_queue.rs`（`AccessLogQueue`/`LogCountCache`），余 481 行（类型 + 鉴权缓存 + 指标/阻塞调度 + hash）。
- `clients/windows-winfsp` 新增 `vpath.rs` 统一 `parent_of`/`basename_of`，`fs.rs`/`cache.rs`/`webdav.rs` 改引共享实现。
- `web.rs` 改为静态资源表 `ASSETS`（新增页面/资源只登记一行），`handle_web` 查表分发。
- `routes::CLIENT_ROOT` 保留为跨端登记常量（服务端不用），与 `docs/http-url-plan` 记录一致。

### 7.4 建议落地（2026-12-23）

按 §7.2 建议逐项完成：Q1 拆为 `api/`（`mod/users/roles/files/admin`，最大 324 行）与 `m2_api/`（`mod` + 7 域，最大 340 行）；Q2 拆出 `file_service/{objects,maintenance}.rs`（入口 `file_service.rs` 保留写入/版本/回收站/配额）；Q3 新增 `store/error.rs::StoreError`，用户/角色写方法与 `restore_version` 改为分类错误，`api_common::map_file_error` 统一按变体映射（同时收敛 `RestoreConflict`），删除 `store_err` 子串匹配；Q4 删除 task-local `REQ_USER` 与 `Server::actor()`，`handle()`/`handle_api()` 显式返回 `(Response, Option<用户名>)`；Q5 采纳 B 维持现状。回归：`cargo check --all-targets` 零告警，单元 114 passed，集成 2/2 passed。低优先级记录（§7.3）未改。
