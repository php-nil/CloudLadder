# M2 地基设计（数据目录 · 表结构 · 共享文件服务层 · 保留策略）

> 日期：2026-12-19。范围：只做地基，不实现具体 M2 功能；用户可感知行为保持不变（除整文件写入改为原子落盘外）。
> **进展更新（2026-12-19）**：M2-#1 回收站+版本 → #2 共享链接 → #3 分块上传 → #4 配额 → #5 设备凭据 → #6 变更日志已全部实现，schema 升级到 **v3**（新增 `file_owners` 归属/用量索引；`SCHEMA_VERSION = 3`）。接口与行为汇总见 `docs/m2-features.md`。
>
> **后续（2026-12-20）**：schema 升至 **v4** —— 新增 RBAC 表 `roles` / `role_perms` / `user_roles`（存量用户按 `is_admin` 归入内置 admin/member 角色），见 `docs/admin-role-permission-design.md` §11。
>
> **再后续（2026-12-20）**：schema 升至 **v6**（v5 版本对象库 `objects` / `blob_refs` 见 `docs/nas-expansion-feasibility.md` §6；v6 新增 `logs(username, id DESC)` / `logs(method, id DESC)` / `changes(ts)` 治理索引）；`Store` 改为「单写连接 + 只读连接池」，`[retention]` 新增 `log-retain-days` / `change-retain-days`，新增每小时周期维护与变更游标过期语义，见 `docs/nas-expansion-feasibility.md` §4.4；`SCHEMA_VERSION` 现为 6（`server/src/store/schema.rs`）。

## 1. 数据目录（`data-dir`）

- 配置：顶层 `data-dir`（`config.toml` / YAML）或 `--data-dir`（CLI，环境变量 `DUFS_DATA_DIR`）。显式值优先于默认值。
- 默认值：数据库文件同级目录的 `cld-data`（`cld-server.db` → `cld-data/`；配置在 `config.toml` 时即配置目录）。
- `config.toml` 中相对路径按配置文件所在目录解析（与 `db` / `log-file` 一致）。
- 启动时自动创建：`<data-dir>/`、`versions/`、`recycle/`、`uploads/`（当前为空壳目录）。
  - 后续注记（2026-12-20，schema v5）：另建 `objects/` 历史版本内容对象库；历史版本内容改存 `objects/<sha 前 2 位>/<sha256>`（CAS 去重 + 引用计数），旧 `versions/v_*` 启动时迁移，见 `docs/nas-expansion-feasibility.md` §6。
- 隔离自检（`data_layout::check_data_dir_isolated`，与既有 db/log/config 检查一起在启动早期执行）：
  - 数据目录在共享目录内 → 拒绝启动（否则回收站/版本可被 Web/WebDAV 下载）；
  - 共享目录在数据目录内 → 拒绝启动；
  - 路径比较用「规范化最近的已存在祖先」（`canonical_lenient`），目标尚未创建也能判断。
- 单文件共享模式（`serve-path` 指向文件）保持既有行为，不做共享目录包含检查。

代码：`server/src/data_layout.rs`、`server/src/main.rs`（`reject_data_files_inside_share`）、`server/src/args/{mod,cli,parse,config}.rs`。

## 2. 配置：保留策略（`[retention]`）

| 键（kebab-case） | 默认值 | 含义 |
| --- | --- | --- |
| `version-max-per-file` | `20` | 每个文件保留的历史版本数；`0` = 不保留版本 |
| `version-retain-days` | `30` | 历史版本保留天数；`0` = 永久保留 |
| `trash-retain-days` | `30` | 回收站保留天数；`0` = 永久保留 |
| `trash-max-bytes` | `5g` | 回收站容量上限（支持 `4m` / `1g` 或字节数）；`0` = 不限制 |
| `log-retain-days` | `90` | 访问日志保留天数（2026-12-20 新增）；`0` = 永久保留 |
| `change-retain-days` | `90` | 变更日志保留天数（2026-12-20 新增）；`0` = 永久保留；裁剪后旧游标客户端自动全量重扫 |

- 未知子键会被 `deny_unknown_fields` 拒绝；顶层键 `data-dir` / `retention` 已加入 TOML 键白名单（`args/config.rs`）。
- 版本/回收站四项由写入路径即时裁剪与启动维护清理；`log-retain-days` / `change-retain-days` 由启动维护与每小时 `periodic_maintenance()` 消费（变更裁剪同事务推进 `meta.changes_purged_seq`）。

## 3. 数据库 schema v2 → v3（`server/src/store/`，迁移在 `schema.rs`）

- 版本管理：`PRAGMA user_version`，当前 `SCHEMA_VERSION = 6`（后续 2026-12-20 已升至：v4 角色表，v5 `objects`/`blob_refs` 对象库，v6 日志/变更治理索引与游标水位）。`Store::open()` 先 `CREATE IF NOT EXISTS` 基线表，再 `migrate()`：`< 2` 建 M2 表、`< 3` 建 `file_owners`（`path` PK、`owner`、`size`、`updated_at` 及 owner 索引），均在事务内并更新 `user_version`；`> SCHEMA_VERSION` 直接报错拒绝启动。迁移幂等，老库数据不动。
- M2 功能表（一次建好，各功能逐步接入）：

| 表 | 用途 | 关键字段 |
| --- | --- | --- |
| `versions` | 文件历史版本 | `path`（虚拟路径）、`version`（同路径递增，唯一）、`blob_id`（内容存储标识）、`size`、`mtime`、`sha256`、`created_by`、`created_at`、`note` |
| `recycle` | 回收站条目 | `id`（uuid）、`orig_path`、`kind`（file/dir）、`size`、`blob_id`、`deleted_by`、`deleted_at`、`expires_at`、`restored_at`、`meta`(JSON) |
| `shares` | 共享链接 | `token`、`path`、`perm`（ro/rw）、`password_hash`、`expires_at`、`max_downloads`、`downloads`、`created_by`、`created_at`、`revoked_at` |
| `upload_sessions` / `upload_chunks` | 大文件分块续传 | 会话：`id`、`path`、`username`、`total_size`、`chunk_size`、`received_bytes`、`state`(open/completed/aborted)、时间戳；分片：`(session_id, idx)`、`offset`、`size`、`sha256`、`received_at` |
| `quotas` | 容量配额 | `scope`（user/path）、`target`、`limit_bytes`、`updated_at`，`(scope,target)` 唯一 |
| `devices` | 设备凭据 | `id`、`user_id`（FK users，级联删）、`name`、`token_hash`（唯一）、`created_at`、`last_seen_at`、`revoked_at` |
| `changes` | 变更日志/游标 | `seq`（自增游标）、`ts`、`path`、`kind`（put/delete/mkdir/move/restore/share/unshare…）、`username`、`detail` |
| `file_owners`（v3） | 文件归属/用量索引 | `path`(PK)、`owner`、`size`、`updated_at`；启动扫描补齐存量文件、清理已不存在记录 |

- 约定：`path` 一律存以 `/` 开头的虚拟路径；时间戳为 Unix 秒；删除用户级联清理 `perms` / `sessions` / `devices`（`PRAGMA foreign_keys = ON`）。
- 测试：全新库建表与版本号、老库（仅 users 表、`user_version=0`）升级保留数据且幂等、未来版本号拒绝打开。

## 4. 共享文件服务层（`server/src/file_service.rs`）

- 定位：入口（`server.rs` / `api/files.rs` / `auth.rs`）继续负责路径解析与权限校验；`FileService` 统一落盘语义，两个入口共用，后续回收站/版本/配额/变更日志在此接入，避免双入口分叉（承接 `docs/architecture-review.md` D2 的下一步）。
- `Server` 持有 `files: FileService`（`Server::init` 用 `store` + 生效的 `data-dir` + `[retention]` 构建）。
- 已接入的调用点：

| 操作 | 方法 | WebDAV 调用点 | JSON API 调用点 |
| --- | --- | --- | --- |
| 整文件写入（原子） | `begin_write()` → `StagedWrite::{write_all, copy_from, finish, abort}` | `dav.rs::handle_upload`（`upload_offset = None`，即 PUT） | `api/files.rs::upload_route`（`POST files/upload`，multipart 每个文件） |
| 删除 | `remove_entry(path, is_dir)` | `dav.rs::handle_delete` | `api/files.rs::delete_route`（`DELETE files?path=`） |
| 移动/改名 | `rename_entry(from, to)` | `dav.rs::handle_move` | `api/files.rs::move_route`（`POST files/move`） |
| 建目录 | `create_dir(path)` | `dav.rs::handle_mkcol` | `api/files.rs::mkdir_route`（`POST files/mkdir`，2026-12-19 起走 `FileService::create_dir`，存在即 409 并写 `mkdir` 变更日志） |

- 原子写入细节：临时文件建在目标同目录（保证同卷改名），名为 `.cld-tmp-<uuid>`；`finish()` 刷新关闭句柄后 `rename` 覆盖目标（失败则清理临时文件、原目标不变）；`abort()` 显式清理，`Drop` 兜底清理。`PATCH` 断点续传（seek/append）仍直接写目标文件，保持续传语义。
- 保留前缀 `.cld-tmp-`：`server.rs::resolve_path` 与 `api_common::norm_rel` 拒绝包含该前缀的路径；`listing.rs`（WebDAV 列目录）与 `api/files.rs`（`read_visible_entries`）过滤该前缀条目。
- 辨识：`is_temp_file_name()` 是唯一判定函数。

## 5. 与既有行为的关系

- 路由、鉴权、状态码、权限语义不变；`cargo test --release` 70 项全过（基线 54 + 新增 16：args 4、data_layout 6、store 3、file_service 3）。
- 行为差异仅两点：整文件写入失败不再留下半截目标文件（也不删除原文件）；目录列举看不到 `.cld-tmp-*` 临时文件。
- 旧配置兼容：不写 `data-dir` / `[retention]` 时全部走默认值，旧 `config.toml` 无需改动。

## 6. 下一步：M2-#1 回收站 + 历史版本接入点

1. `Store` 增加 `versions` / `recycle` 的读写方法（表已建好）。
2. `FileService`：`handle_upload` 覆盖写前把旧文件快照存入 `data-dir/versions/` 并写 `versions` 行（按 `version-max-per-file` / `version-retain-days` 清理）；`remove_entry` 改为移入 `data-dir/recycle/` 并写 `recycle` 行（按 `trash-retain-days` / `trash-max-bytes` 清理）。
3. 新增 `/.cld/api` 接口与 Web 页面：回收站列表/恢复/彻底删除、文件历史版本列表/回滚。
4. 版本/回收站相关操作写入 `changes` 表（供 #6 变更日志使用）。
