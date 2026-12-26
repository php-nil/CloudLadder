# 架构审查 · §8 第五轮（2026-12-25，RBAC / 数据层 / Budding 1.9.16 之后）

> 日期：2026-12-25｜状态：小问题已落地，待决策项遗留低优先级｜范围：`server/`（含 `api/`、`m2_api/`、`store/`、`file_service/`、`smb/` 接口面）、`clients/`、`gateways/`、`tests/`、`scripts/`、`docs/`。
> 原则：只处理不改外部行为或仅修正一致性的结构性问题；需取舍的列为待决策。

## 8. 第五轮架构审查（2026-12-25）

### 8.1 总体结论

- 模块边界与业务域基本一致：`api/` 与 `m2_api/`（HTTP 入口）、`api_common`（API 共用辅助）、`file_service`（唯一落盘语义）、`fs_path`（路径规则与身份解析）、`auth` / `auth_digest` / `session`（鉴权与会话）、`store`（数据层）、`share`（公开分享路由）、`web`（内置前端静态资源）、`smb`（内嵌网关）职责清晰。
- 依赖方向整体单向：入口 → `file_service`/`store` → 数据层与 `utils`；`store` / `file_service` 不依赖 `args`；`api` 与 `m2_api` 经 `api_common` 解耦，无循环依赖。
- 未发现新的过度设计或阻塞性架构缺陷；本轮问题集中在**路径/协议辅助重复、局部反向依赖、错误映射不一致、schema 定义分散与文档体量**，均已按默认方式处理。
- 低优先级遗留：WinFsp `fs.rs` 与 `server.rs::handle` 的行数偏大、`Server` 直接持有 `Args` 作为全局配置载体、客户端间零共享 crate（均有明确理由，列为 §8.2 待决策或 §8.3 维持现状）。

### 8.2 本轮已实施（不改外部行为，个别为一致性修正）

1. **路径分量校验统一**：`fs_path.rs` 新增 `is_valid_request_segment`（空段 / `.` / `..` / `/` / `\` / NUL / NTFS 流 / Windows 非法分量）；`server.rs::resolve_path`、`api_common::norm_rel`、`share.rs` 分享子路径三处共用，删除各自内联判断。
2. **保留前缀归位**：`TEMP_FILE_PREFIX` 与 `is_temp_file_name` 从 `file_service.rs` 下沉到 `fs_path.rs`，`api_common` / `api/files` / `share` / `server` / `listing` / `smb/conn` 不再仅为命名规则引用 `file_service`；`file_service` 与对象库、SMB 网关统一从路径域引用。
3. **API 路径归一化对齐**：`api_common::norm_rel` 对重复斜杠按 WebDAV / CLI 规则折叠（`/a//b` → `a/b`），保留名与非法分量拒绝规则不变，消除 API 与客户端行为差异。
4. **查询串 / Cookie 解析单一实现**：`http_utils::{query_params, cookie_value}` 收敛 `server.rs`、`api_common`（`/api` 与全部 M2 调用方）、`share.rs`、`session.rs` 的解析逻辑，统一按 `application/x-www-form-urlencoded` 解码（`+` 解码为空格，标准语义）。
5. **分享状态单一事实源**：`share.rs` 新增 `ShareState` 与 `share_state`，公开分享路由 `check_share_state` 与 `/api/shares` 管理列表共用，删除 `m2_api/shares.rs` 中重复的 `share_active` 与状态文案判定。
6. **容量解析单一实现**：`utils::parse_size_bytes`（中文错误提示）供 `/api/quotas` 与 `utils::parse_size`（配置/CLI）共用；删除 `m2_api/quotas.rs` 的复制实现。
7. **展示格式化去重**：删除 `file_service::fmt_bytes`，配额超限提示改用 `utils::fmt_size`，文案格式保持一致。
8. **依赖方向修正**：`auth_digest::www_authenticate` 改为接收 `use_hashed_password: bool`，不再依赖 `args::Args`（`args → auth` 保持单向；`DEFAULT_DIGEST_AUTH_TIMEOUT` 仅测试引用）。
9. **API 一致性与复用**：`api/mod.rs` 合并 `/me` 与登录响应的身份快照为 `identity_json`（登录响应仍不含 `role_mode`）；`api/files.rs` 删除 / 重命名 / 上传 `begin_write` 的错误统一经 `map_file_error`（保留名 400、配额 507、`StoreError` 按变体映射），不再一律 500。
10. **Schema 单一事实源**：基线 DDL（`users/perms/sessions/logs/meta` 与连接 PRAGMA）从 `store/conn.rs` 移入 `store/schema.rs::BASELINE_SCHEMA`；`conn.rs` 只负责连接、PRAGMA 与迁移调度。
11. **文档治理**：`docs/architecture-review.md` 原文件 28.9KB 触及 30KB 红线，按 `AGENTS.md` §5.2 拆为索引 + `docs/architecture-review/01–04-*.md`，原 §1–§7 编号与文内引用保持有效，本轮新增 §8。
12. **回归测试**：新增 `utils::tests::test_parse_size_units`、`api_common::tests::test_norm_rel_folds_slashes_and_rejects_illegal_segments`、`http_utils::tests::test_query_params_and_cookie_value`。

验证：`cargo check --all-targets --offline` 零告警；`cargo test --offline --bin cld-server` 117 passed；集成测试 `rbac_api`、`data_layer_api` 2/2 passed。未触碰 `clients/`、`gateways/`。

### 8.3 待决策（均低优先级，不阻塞当前功能）

| # | 问题 | 方案 A | 方案 B | 建议 |
| --- | --- | --- | --- | --- |
| Q1 | `clients/windows-winfsp/src/fs.rs`（约 850 行）混合 WinFsp 回调适配、WebDAV 操作与本地路径/时间辅助 | 拆为 `fs/` 子模块（回调适配 / 核心操作 / 缓存协调）；优：边界清晰、可单测核心；缺：Windows-only 代码回归成本较高，需重跑挂载冒烟 | 维持现状，待 M3 流式/块级缓存改造时一并拆分；优：当前零风险；缺：单文件继续偏大 | B（本轮维持；下次客户端功能迭代再拆） |
| Q2 | `server.rs::handle`（约 430 行）仍混合鉴权解析、single-file 模式、保留命名空间分发与 WebDAV 方法分发 | 拆出 `resolve_auth_context()` 与 `dispatch_content()` 两阶段；优：可读性与测试性提升；缺：鉴权分支多、改动风险中等，上轮已拆出 `dav/listing/archive`，边际收益递减 | 维持现状，后续触碰鉴权逻辑时再拆；优：零风险；缺：`handle` 仍偏长 | B（暂维持，避免为拆而拆） |
| Q3 | `clients/cli` 与 `clients/windows-winfsp` 各自实现协议辅助、大小格式化、路径规范化 | 新增 `clients/common` 共享 crate；优：减少重复；缺：破坏「一客户端一目录、自包含构建/许可」边界，且两端协议面（JSON API/Bearer vs WebDAV/Basic）重叠有限 | 维持独立实现；优：保持客户端可插拔与许可隔离，边界即公开 HTTP 契约；缺：少量工具函数重复 | B（维持独立） |
| Q4 | Web 宿主层 `assets/web/app.js`（约 760 行）内含分块上传状态机与自定义动作；`normDir` 在 `app.js` 与 `rbac.js` 各有一份 | A：拆 `upload.js` 并把公共辅助挂到 `CldRbac.helpers` 共享；优：`app.js` 减负、复用明确；缺：需重跑 Budding 1.9.16 页面回归 | B：维持现状，仅在宿主脚本继续增长或上游提供原生分片上传时再拆 | B（本轮维持，避免影响已验收前端） |
| Q5 | 内嵌 SMB `smb/conn.rs`（约 1140 行） | 沿用 §7.2 Q5 决策：维持现状，补齐安全/并发时再拆 | — | 维持 §7.2-Q5-B |

> 后续注记（2026-12-25）：Q1 已随 M3 块级缓存改造实施——`fs.rs` 拆为 `clients/windows-winfsp/src/fs/{mod,convert,block,handle,core,winfsp}.rs`，并落地 1 MiB 块级 Range 懒加载、块级 LRU 缓存、本地 spool 脏块与 `/.cld/api/uploads` 分块上传；补充客户端单测与 23 项挂载冒烟（目录挂载），详见 `docs/changes/2026-12-25.md`。Q2–Q5 维持原决策。
>
> 后续注记（2026-12-26）：Q2 已按方案 A 实施——`server.rs::handle` 拆为鉴权前路由 + `resolve_auth_context`（身份与权限判定，返回 `AuthResolution` 不写响应）+ `dispatch_content`（认证控制方法、single-file 模式与 WebDAV 方法分发），新增 `RoutedRequest` / `AuthContext` 承载两阶段共享状态；外部行为不变，详见 `docs/changes/2026-12-26.md`。Q3–Q5 维持原决策。


### 8.4 其余记录（低优先级，维持现状）

- `Server` 直接持有 `Args` 供各模块读取 `serve_path/auth/path_prefix` 等配置：拆成多个配置视图会增加参数传递与构造复杂度，当前单一配置来源可接受。
- `web.rs::ASSETS` 手工登记内嵌资源（约 20 项）：构建期扫描生成属过度设计，新增资源登记一行即可。
- `share.rs::plain` 与 API JSON 错误格式差异：沿用 §6.2-S2 结论，需先定义对外错误格式契约再收敛。
- `share.rs::resolve_share_path` 与 `api_common::resolve_api_fs_path` 解析步骤相似但边界语义不同（分享根独立于 `external_symlinks`），不强行合并。
- `clients/cli` 内部的 `parse_size` / 路径规范化与 `clients/windows-winfsp` 不共享，属于跨 crate 边界内可接受重复（见 §8.3-Q3）。
