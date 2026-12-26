# 架构审查 · §6 第三轮（M2 功能 / URL 统一 / 内嵌 SMB / CLI）

> 日期：2026-12-19（历史快照，原文迁移自 `docs/architecture-review.md`）｜状态：R1–R4 已落地，R5 维持现状｜范围：前两轮之后新增的 `file_service.rs`、`m2_api.rs`、`share.rs`、`data_layout.rs`、`server/src/smb/`、`clients/cli/`、`fs_path.rs`、路由统一。
> 小问题本轮已修复，需取舍的见 §6.2（R1–R4 已按用户决策全部落地，见 §6.4）。

## 6. 第三轮架构审查（2026-12-19，覆盖 M2 功能 / URL 统一 / 内嵌 SMB / CLI）

> 范围：前两轮之后新增的代码——`file_service.rs`、`m2_api.rs`、`share.rs`、`data_layout.rs`、`server/src/smb/`、`clients/cli/`、`fs_path.rs`、路由统一。小问题本轮已修复，需取舍的见 §6.2（R1–R4 已按用户决策全部落地，见 §6.4）。

### 6.1 本轮已实施（不改外部行为）

1. **请求路径分量校验统一入口**：`server.rs::resolve_path` 原先内联 `contains_ntfs_stream_syntax` + `is_valid_new_component` 两次判断，改为直接调用 `fs_path::is_valid_request_component`（并保留反斜杠拒绝），与 API 侧同一规则、删去重复 import。
2. **顺手修复**：`smb/ntlm.rs` 单测中一处 `unused_mut` 告警（`let mut id` 未再变更）。
3. **确认非问题（记录备查）**：`tests/corpus/gaps.jsonl` 被 `.gitignore` 的 `*.jsonl` 忽略是**有意为之**（回放产物路径，README 已注明）；`proxy.rs` 保留 `/__client__` 分支是旧前缀显式 404 的兼容处理。

### 6.2 小问题记录（本轮未改，建议随后处理）

| # | 问题 | 建议 |
| --- | --- | --- |
| ~~S1~~ | `share.rs::path_within` 与 `fs_path` 越界判断重叠 | **已实施（§6.4-2）**：统一为 `fs_path::is_within_root` |
| S2 | `server.rs` / `api.rs` / `share.rs` 各有一套错误响应辅助（`json_error` / `fail` / `plain`），格式各异（JSON vs 文本） | 现状可接受；若收敛需先定义对外错误格式契约 |
| ~~S3~~ | `api.rs` 既是 dispatch 又是 `m2_api.rs` 的 helper 来源，两模块互相引用 | **已实施（§6.4-1）**：抽出 `api_common.rs` |
| ~~S4~~ | dufs 遗留 allow_* 操作开关为 always-true 死代码 | **已实施（§6.4-3）**：开关与 CLI 旗标移除，旧 config 键解析-忽略 |
| ~~S5~~ | PATCH 断点续传绕过 FileService | **已实施（§6.4-5）**：宣布为兼容保留并写入代码注释与 `docs/m2-features.md` |

### 6.3 待决策

| # | 问题 | 方案 A | 方案 B | 建议 |
| --- | --- | --- | --- | --- |
| ~~R1~~ | `auth.rs` 混权限树、HTTP 认证方案、路径身份解析三职责 | **已决策：方案 A，已实施（§6.4-4）** | — | — |
| ~~R2~~ | 双 SMB 网关共存 | **已决策：Python 网关冻结为测试 oracle，已实施（§6.4-6）** | — | — |
| ~~R3~~ | PATCH 与分块上传双轨 | **已决策：PATCH 标记兼容保留（deprecated），已实施（§6.4-5）** | — | — |
| ~~R4~~ | `api.rs` ↔ `m2_api.rs` helper 循环依赖 | **已决策：方案 A，已实施（§6.4-1）** | — | — |
| R5 | WinFsp 客户端同时持有 hyper（本地代理）与 reqwest（WebDAV 客户端）两套 HTTP 栈 | 统一到 hyper client | 维持 reqwest | **已决策：维持现状**；reqwest 体积代价小，待 M3 大改时再评估 |

### 6.4 决策落地（2026-12-19，R1–R4 全部实施）

1. **R4/S3**：新增 `api_common.rs`（186 行），`send_json/ok/fail/bad/internal/query_params/read_json_body/norm_rel/resolve_api_fs_path/url_for_rel/can/map_file_error/fmt_time/fmt_size` 集中于此；`api.rs` 只保留 dispatch 与用户管理辅助（805→637 行），`m2_api.rs`、`share.rs` 改引 `api_common`，互引消除。
2. **S1**：`fs_path.rs` 新增统一包含判断 `is_within_root`（root 与候选均 canonicalize + 最近已存在祖先回溯）；`is_root_contained`/`guard_root_contained` 委托它，`share.rs::path_within` 删除并改调（分享根边界保持独立于 `external_symlinks`，语义不变）。
3. **S4**：移除 dufs 遗留操作开关 `allow_all/allow_upload/allow_delete/allow_archive/allow_hash`（Args 字段、CLI `-A/--allow-*` 旗标、`handle()`/`dav.rs` 死分支、`error.rs` 四个失去构造点的错误码变体）；旧 config 键与 `DUFS_ALLOW_*` 环境变量按 legacy 模式解析-忽略；`tests/corpus/run_corpus.py` 与 SMB 文档示例命令同步清理。
4. **R1**：`auth.rs`（2325→1336 行）纯搬家拆分——路径身份解析（`resolve_target_rel/is_symlink_entry/resolve_missing_rel/path_identity/fs_folds_case/could_alias` 等）归 `fs_path.rs`（113→445 行），HTTP 认证方案原语（Basic/Digest 校验、nonce、`TokengenSecret`、`www_authenticate`/`get_auth_user`/`AuthResult`）归新模块 `auth_digest.rs`（719 行）；相关单测随迁，行为零变更。
5. **R3/S5**：`dav.rs` PATCH 分支加兼容保留注释；`docs/m2-features.md` §2.3 标注 PATCH 为 deprecated、语义差异（无快照/配额/变更日志）与新客户端指引。
6. **R2**：`gateways/README.md`、`gateways/smb/README.md`、`docs/smb-oracle-shim.md` §0 写入冻结决策——Python 网关只服务语料回放，不加功能、不修产品级 bug；内嵌网关稳定后评估删除。

验证：`cargo check --all-targets` 零告警；`cargo test` 95/95；debug 服务端 HTTP 冒烟（health、登录、mkdir、WebDAV PUT/GET/PROPFIND/MKCOL/MOVE/COPY/DELETE/PATCH/`?hash`/`?zip`、文件列表、recycle/versions/changes、保留名拒绝、未登录 401、根页 200）通过，变更日志与内容一致性核对无异常，无 `.cld-tmp-` 泄漏。

### 6.5 已知行为（本轮确认非回归，记录备查）

- **Cookie 会话下 WebDAV MOVE/COPY 返回 403**：`extract_dest` 对 Destination 的独立 guard 只识别 `Authorization` 头（`server.rs`，历史行为），Cookie/Bearer 会话不参与该分支；Web UI 与客户端不受影响（走 API 或 Basic）。如需支持，属功能增强而非缺陷修复。
- `tests/corpus/gaps.jsonl`、`report.json` 被 `.gitignore` 忽略是有意设计（回放产物，README 已注明）。
