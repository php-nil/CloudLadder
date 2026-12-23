# 通云梯（CloudLadder）仓库总览与开发约定

> 本文档为仓库全局通用规范（L1 根文档）。执行任务前**必须**优先读取并严格遵循以下约定。
> 子项目入口（L3）：`server/README.md`、`clients/README.md`、`gateways/README.md`、`gateways/smb/README.md`、`tests/README.md`、`tests/corpus/README.md`、`tests/ui/README.md`。

## 一、项目概述

- **项目名称**：**通云梯**（英文 **CloudLadder**，程序内部统一短名 **`cld`**）。产物：`cld-server.exe`（服务端）、`cld.exe`（Windows 客户端）、`CloudLadder-Setup.exe`（安装器/卸载器）。历史称 ShareClient / share-server / smb-oracle 仅保留在旧文档中并带命名注记：ShareClient → `cld`（`cld.exe`），share-server → `cld-server`，smb-oracle → `gateways/smb`。
- **核心定位**：基于 [dufs](https://github.com/sigoden/dufs) v0.47 fork 的 Windows 团队文件共享方案。
  - **服务端只有一个**（`server/`，所有业务功能与协议的唯一定义/实现方）：标准 WebDAV + `/.cld/api` JSON API + 内置 Budding Web（`/.cld/web`）+ SQLite 账号/权限/会话/日志 + M2 能力（回收站、历史版本、公开分享链接 `/.cld/share/<token>`、分块上传、配额、设备凭据/会话、变更日志）。
  - **客户端可以有多个**（`clients/<name>/`）：当前有 `clients/windows-winfsp/`（本地免登录网页代理 + 自有 WinFsp 文件系统盘符挂载，不依赖 rclone）与 `clients/cli/`（跨平台命令行 `cld-cli`：文件/版本/回收站/分享/分块续传/增量拉取同步，仅走公开 WebDAV + `/.cld/api`）。
  - **可选零安装接入（两路 SMB）**：
    - **服务端内嵌 SMB 网关**（`server/src/smb/`，Rust 自研 SMB2 功能验证级子集）：config `[smb]` 开关**默认关闭**；NTLMv2 独立账号（`[[smb.accounts]]`，`map-to` 映射服务端用户）；文件语义统一经 `FileService` 裁决。
    - **独立 Python 网关** `gateways/smb/`（impacket：SMB2 → 服务端公开 HTTP，功能验证级）：适合旁路主机部署；与内嵌网关互为替代，不重复建设产品化能力。
- **技术栈**：
  - 服务端：Rust（MSVC 工具链；tokio + hyper + rusqlite 内嵌 SQLite + arc-swap 热更新鉴权）；内嵌 SMB2 子集（`src/smb/`：协议/NTLMv2/目录信息自研，md4 + md5 crate）；前端为内嵌静态资源的 Budding Web（原生 JS/HTML/JSON 页面定义）。
  - 客户端与安装器：Rust（`winfsp_wrs` 绑定 + 系统 WinFsp 官方 MSI；安装器同一 exe 兼任卸载程序，`rc.exe` 嵌入图标）。
  - 网关与脚本：Python 3（SMB 网关 impacket 0.13.1；HTTP/2 冒烟；构建/资源脚本）、Bash、PowerShell 7+、Node 22+（CDP UI 测试，无 npm 依赖）。
- **当前路线**：**先功能后协议**，见 `docs/multi-client-mvp-plan.md`。M1（自有 WinFsp 文件系统客户端 + 标准 WebDAV 挂载）与 M2（服务端 6 项功能 + Web 页面）已落地；下一步是 Windows 客户端接入 M2 能力（M3）。`docs/webdav-extension-protocol-design.md` 为暂缓的协议草稿，不是当前施工依据。

## 二、仓库结构

| 路径 | 类型 | 说明 |
| --- | --- | --- |
| `server/` | 子项目（唯一服务端） | dufs fork：`src/{server,routes,dav,listing,archive,share,web,session,auth,fs_path,data_layout,...}.rs`、`src/api/`（入口+users/roles/files/admin）、`src/m2_api/`（入口+按域 7 个模块）、`src/store/`（连接/缓存/指标+按域存储）、`src/file_service/`（主体+objects/maintenance）、`src/args/`、`src/smb/`、`assets/web/` 内置 Web、`config.toml.example`；构建产物 `cld-server.exe` |
| `clients/` | 多客户端根目录 | 一个子目录 = 一个可独立依赖/构建/发布的客户端；边界与新增约定见 `clients/README.md` |
| `clients/windows-winfsp/` | 子项目（Windows 客户端） | `cld.exe`：本地代理/控制台（`/local/*`）+ 自有 WinFsp 文件系统；`installer/` 为 `CloudLadder-Setup.exe`，`vendor/` 放官方 WinFsp MSI |
| `clients/cli/` | 子项目（跨平台命令行客户端） | `cld-cli`：Rust 独立 crate，设备令牌鉴权、分块续传 `put`、`sync pull` 基于 `changes` 游标增量拉取；见 `clients/cli/README.md` |
| `gateways/` | 可选协议网关 | 部署在服务端侧、客户端零安装接入；只消费公开 HTTP 契约；见 `gateways/README.md` |
| `gateways/smb/` | 子项目（SMB 网关） | Python + impacket：SMB2 → 公开 WebDAV；功能验证级，不随主构建、不进安装包 |
| `assets/brand/` | 品牌资源 | 通云梯 Logo：`logo.svg` / `logo-lockup.svg` / `app.ico` / PNG 预览 |
| `docs/` | 全局文档（L2） | 路线、架构、协议、功能、安装部署与变更记录；超限主文档拆为同名目录（原文件为导航索引） |
| `scripts/` | 构建与资源脚本 | `build.sh` 一键构建、`prepare_payload.py` 安装包负载、`make_icon.py` 图标生成（**不放测试脚本**） |
| `tests/` | 测试目录 | 所有测试脚本与测试产物：`corpus/`（SMB 回放）、`ui/`（Web CDP 冒烟）、`h2_check.py`、`smoke-client.ps1`、`ci-mount-smoke.ps1`、`test-installer.ps1`、`smoke-cli.ps1`、`smoke-smb.py`、`bench-http.py`；见 `tests/README.md` |
| `dist/` | 构建输出（gitignore） | `cld-server.exe`、`cld.exe`、`CloudLadder-Setup.exe`、`config.toml.example`、`payload/`；**不要提交** |
| `tmpshare/` | 本地临时目录（gitignore） | 本地调试/测试临时文件与共享根示例；不属于交付物 |
| `.workbuddy/` | 工作区记忆（gitignore） | 项目本地日志与长期记忆，不属于产品代码 |

> **维护规则**：新增、删除或重命名顶层目录时，**必须**同步更新上表。

## 三、常用命令

> 在验证修改、运行测试或构建前，优先使用以下标准命令（均从仓库根目录执行；Windows 可用 Git Bash）：

- **构建全部产物**：`bash scripts/build.sh`（依次构建服务端 → Windows 客户端 → CLI 客户端 → 安装包负载 → 安装程序，产物在 `dist/`）
- **服务端构建 / 单元测试**：`cd server && cargo build --release`、`cd server && cargo test --release`
- **启动服务端**：`./dist/cld-server.exe D:/Share -b 127.0.0.1 -p 5000 --admin-password admin123`；或把 `config.toml` 放在 exe 同目录直接运行（模板见 `dist/config.toml.example`）
- **客户端 / 安装器单独构建**：`cd clients/windows-winfsp && cargo build --release`；`cd clients/windows-winfsp/installer && cargo build --release`
- **CLI 客户端构建 / 单元测试**：`cd clients/cli && cargo build --release`、`cd clients/cli && cargo test`
- **CLI 端到端冒烟**（需先构建 `dist/cld-server.exe` 与 `dist/cld-cli.exe`）：`pwsh -NoProfile -File tests/smoke-cli.ps1`
- **安装器隔离验证**（需先构建 `dist/CloudLadder-Setup.exe`）：`pwsh -NoProfile -File tests/test-installer.ps1`
- **客户端挂载盘冒烟**（需已挂载盘符）：`pwsh -NoProfile -File tests/smoke-client.ps1 -DriveLetter S`
- **客户端挂载端到端编排**（自启服务端与客户端、自动配置挂载；CI 与本地共用）：`pwsh -NoProfile -File tests/ci-mount-smoke.ps1`（无浏览器加 `-SkipUiProxy`）
- **HTTP/2 冒烟**：`gateways/smb/.venv/Scripts/python.exe tests/h2_check.py http://127.0.0.1:5011 admin admin123`
- **Web UI 冒烟**（需先启动服务端 + Chrome/Edge，Node 22+）：`node tests/ui/ui_test.mjs`、`node tests/ui/ui_test_flows.mjs`
- **SMB 回放语料**（需先启动测试服务端并建好 `gateways/smb/.venv`）：`gateways/smb/.venv/Scripts/python.exe tests/corpus/run_corpus.py --upstream http://127.0.0.1:5011`
- **内嵌 SMB 网关冒烟**（需先构建 `dist/cld-server.exe` 并以 `[smb] enabled=true` 配置启动）：`gateways/smb/.venv/Scripts/python.exe tests/smoke-smb.py --host 127.0.0.1 --port <smb端口> --user <账号> --password <密码> --share <共享名>`
- **HTTP 压测基准**（需先启动服务端）：`python tests/bench-http.py --base http://127.0.0.1:5055 --user admin --password admin123 --concurrency 8 --duration 3`（`--json` 输出指标增量）
- **重新生成 Logo 位图**（需 Chromium）：`python scripts/make_icon.py`

## 四、开发与交付约定

### 4.1 架构优先与变更原则

- **全局视野，拒绝临时凑合**：在修复 Bug 或实现小功能时，**严禁**为了图快而绕过既有架构、强行硬编码或破坏模块分层。
- **边界防御**：修改前必须先理清上下游依赖关系。如需引入跨模块调用、新的公共方法或改变既有数据流向，**必须**遵循既定架构设计，不得私自打破模块隔离。
- **重构与修复并重**：若发现现有架构存在明显技术债务导致 Bug 频发，应优先在合理范围内对其进行内聚性修复，或将其标记并列入“待决策问题”中。

### 4.2 工作流与决策机制

- **同步更新（强约束）**：任何代码或核心逻辑变更，**必须**在同一次任务中同步更新对应的**测试用例**与**相关文档**，禁止只改代码不改测试/文档。
- **延迟汇总决策**：
  - **常规/低风险问题**（如变量命名、局部实现细节、常规边界处理）：按行业最佳实践或默认约定**直接处理**，并在最终汇报中简述处理方式。
  - **高风险/阻塞性决策**（如架构变动、破坏性 API 修改、跨模块依赖调整、需求歧义）：**暂缓执行该分支**，优先完成无阻塞部分；在任务结束时，集中列出「待决策问题」。
- **待决策问题**：若存在待决策，需要分析、提供方案，给出优劣对比和建议。

### 4.3 测试规范

- **目录隔离**：所有测试脚本统一存放于根目录 `tests/`（`test-installer.ps1`、`smoke-client.ps1`、`ci-mount-smoke.ps1`、`smoke-cli.ps1`、`smoke-smb.py`、`h2_check.py`、`bench-http.py`、`corpus/`、`ui/`）；新增脚本须在 `tests/README.md` 登记。`scripts/` 只放构建与资源脚本。
- **零污染原则**：严禁在业务源码目录中生成测试日志、临时文件或中间产物；测试产物统一写入 `tmpshare/`（gitignore）或系统临时目录，任务结束前清理。
- **回归必补**：新增功能、核心逻辑变更或 Bug 修复，**必须**补充对应的单元测试或回归测试用例，且确保全部测试通过后再交付。

### 4.4 项目硬性约定

- **归属边界**：服务端只有一个且是功能/协议的唯一实现方；客户端放 `clients/<name>/`（自包含、互不依赖，能用标准 WebDAV 就不碰私有接口）；网关放 `gateways/<name>/` 且只走公开 HTTP 契约，业务语义（权限/回收站/版本/配额等）只在 `server/` 裁决。**例外**：服务端可内嵌协议网关（当前仅 SMB，`server/src/smb/`），须 config 开关默认关闭、独立鉴权账号，且文件变更必须经 `FileService`，不得绕过。
- **URL 单一事实源**：服务端路由与对外 URL 拼装统一走 `server/src/routes.rs`（`public_url` 统一带 `path_prefix`），禁止再在业务代码散落 `/.cld/...` 字面量；现行 URL 规则见 `docs/http-url-plan.md`（旧 `__*__` 前缀与 `dufs_sid` 已移除、无兼容别名）。
- **路径解析单一入口**：WebDAV 与 `/.cld/api/files/*` 共用 `server/src/fs_path.rs`（精确目录项、Windows 大小写回退、拒绝 8.3 短名/NTFS 流/非法名、符号链接越界防护），禁止再新增字面拼接路径。
- **文件变更单一出口**：写入/删除/移动/建目录/版本快照/回收站/配额/归属/变更日志统一经 `server/src/file_service/`（入口 `file_service.rs`，`objects.rs` 为 CAS 对象库、`maintenance.rs` 为启动/周期维护；`StagedWrite` 原子落盘，临时文件前缀 `.cld-tmp-` 保留），WebDAV 与 API 不得各自实现。
- **鉴权构建（RBAC，schema v4）**：角色/角色权限/成员/用户角色/个人附加权限的变更统一走 `Store`（`roles`/`role_perms`/`user_roles`；有效权限唯一计算入口 `Store::effective_perms`：多角色并集、同路径 `rw > ro`、来源 `role:<id>`/`direct`），写后必须 `refresh_auth(server)`；`Store::auth_accounts()` → `AccessControl::from_accounts` 热更新（`users.is_admin` 同步 admin 角色成员，至少保留一名管理员；每位用户至少一个角色；删除角色时零角色成员转「普通成员」）。会话解析在 `server/src/session.rs`（显式 `Authorization` 优先 Cookie，显式 Bearer/Basic 失败不回退 Cookie；设备令牌可作 WebDAV Basic 密码）。管理后台 Web UI 基于内嵌 **Budding 1.9.8** 声明式 Schema（`server/assets/web/pages/*.json`，含角色/用户/历史版本/大文件上传等页）：角色页与用户页不再手写 DOM，`rbac.js` 仅提供纯计算 `helpers` 与一个 `rbacManualAdd` 自定义动作（经 `app.js` 注入 `embed.helpers/actions`），不得绕过 `/.cld/api/admin/*` 另写权限计算；`rbac.css` 仅保留少量 `.cld-*` 钩子类。Budding 暂不支持的能力（分块上传、表达式数组方法等）与适配方式见 `docs/changes/2026-12-22.md`。
- **存储连接模型与数据层约定（2026-12-20，schema v6）**：`Store` = 单写连接 `writer()` + 只读连接池 `reader()`（只读连接 `SQLITE_OPEN_READ_ONLY`，打开失败退回写连接；所有连接 `busy_timeout=5s`）。Store 源码按域拆分在 `server/src/store/` 目录（mod.rs 连接/缓存/指标 + schema/users/roles/sessions/logs/versions/objects/recycle/shares/uploads/quotas/devices/changes.rs，测试 tests.rs；域文件经 `use super::*` 复用类型，跨域辅助函数用 `pub(super)`）。新增 `Store` 方法必须明确用 `writer()`（写/事务）或 `reader()`（纯读），跨表写放同一事务，新域方法放对应域文件。**异步调用方的 Store 操作须经 `Store::blocking(|s| ...)`（`spawn_blocking`）**，禁止在 async 路由直接同步调用 Store；同步写方法保留仅给 `blocking` 闭包/测试用。鉴权缓存（`Store::AuthCache`：会话/设备/密码；`auth_digest.rs` 的 Basic 校验缓存）必须在所有鉴权相关写操作后调用 `invalidate_auth_cache()`（新增用户/角色/成员/用户角色/会话/设备写方法须同步加）；访问日志只经 `AccessLogQueue` 入队，不得在请求路径同步 `add_log`；日志总数缓存 `LogCountCache` 在批量插入/裁剪时同步维护。`[storage]`（`synchronous`/`cache-size-kib`/`temp-store`）定义在 `store/settings.rs`（`args` 再导出）并解析后应用到写连接与只读连接；`[retention]` 定义在 `file_service.rs`。Store 业务错误以 `StoreError`（NotFound/Conflict/Invalid/Internal）作为根因类型返回，HTTP 层经 `api_common::map_file_error` 按变体映射状态码，不得新增中文文案子串匹配。周期维护由 `FileService::periodic_maintenance`（每小时，与启动维护共用 `maintenance_pass_locked`）承担；`logs`/`changes` 裁剪受 `[retention]` 的 `log-retain-days`/`change-retain-days` 控制，裁剪 `changes` 必须同事务推进 `meta.changes_purged_seq`，`changes` API 用 `expired` 告知旧游标（CLI 自动全量重扫）。可观测：`GET /.cld/api/admin/metrics`、`tests/bench-http.py`；新增指标计数须同步文档与测试。
- **数据安全**：数据库 / 日志 / 配置文件 / `data-dir` 不得位于共享目录内（启动自检拒绝）；顶层 `.cld` 保留名禁止用户创建（含大小写与 Windows 尾点/空格变体），子目录下的 `.cld` 放行；HTTP 访问日志对 query 中 `pwd`/`token` 脱敏。
- **命名与品牌**：用户可见名称用「通云梯 / CloudLadder」，程序短名 `cld`（卷标 `通云梯`、FS 名 `CldFS`、配置目录 `%LOCALAPPDATA%\cld`、安装目录 `Program Files\CloudLadder`）。Logo 源文件在 `assets/brand/*.svg`，`scripts/make_icon.py` 生成 `app.ico`/PNG，客户端与安装器 `build.rs` 用 `rc.exe` 嵌入（缺失仅 warning）。
- **历史兼容**：dufs 原生页面已移除，不得恢复；旧 `config.toml` 已移除键仍可解析但忽略；历史文档保留旧称/旧 URL 时须加命名或 URL 注记，不要直接改写历史记录。

## 五、三级文档体系与管理规范

### 5.1 层级定义

| 层级 | 路径 | 职责范围 |
| --- | --- | --- |
| **L1 根文档** | `AGENTS.md` | 仓库全局规则、工作流约束与通用规范。 |
| **L2 专项文档** | `docs/<topic>.md` | 跨模块设计、架构说明、全局规范与变更记录；超限时拆为 `docs/<topic>/`，原文件保留为导航索引。 |
| **L3 子项目文档** | `<subproject>/README.md`（或局部 `AGENTS.md`） | 特定子项目/模块的局部约定与专属说明（如存在，优先遵循局部覆盖规则）。 |

### 5.2 编写与拆分硬性限制

- **命名规范**：所有文档文件与目录统一使用**小写字母 + 中划线**（如 `docs/architecture-review.md`）。
- **精简原则**：保持内容高密度、易读，发现过期或冗余信息时**主动清理**；文首注明日期/状态/适用范围，历史快照保留并明确标注。
- **体积红线（触发即拆分）**：单份 Markdown 文档**不得超过 30KB** 且**总行数不得超过 500 行**，变更记录例外。
- **拆分方式**：当文档触及红线时，建立同名目录存放子文档，原文件降级为目录索引（含子文档导航表）；子文档保留原章节编号以便 `§n` 引用继续有效。
  - *已拆分示例*：`docs/install-deploy.md` → `docs/install-deploy/`；`docs/http-url-plan.md` → `docs/http-url-plan/`；`docs/webdav-extension-protocol-design.md` → `docs/webdav-extension-protocol-design/`；`docs/winfsp-oss-research.md` → `docs/winfsp-oss-research/`。

## 六、文档索引

| 分类 | 文档名称 | 相对路径 | 说明 |
| --- | --- | --- | --- |
| 总览 | 项目总览 | `README.md` | 产品组成、快速开始、Web/API 摘要、实现要点与已知限制 |
| 路线与规划 | 多客户端 MVP 路线 | `docs/multi-client-mvp-plan.md` | 当前主线：单服务端 + 多客户端 + 功能优先（M1/M2/M3） |
| 路线与规划 | HTTP URL 统一规划 | `docs/http-url-plan.md`（子文档 `docs/http-url-plan/`） | 索引 + 3 篇子文档：§1–§3 总览与现状、§4 统一方案、§5–§6 实施与决策（已落地） |
| 架构与设计 | 架构审查报告 | `docs/architecture-review.md` | 2026-12-19 架构审查问题清单与处理决策（含第二轮审查） |
| 架构与设计 | M2 地基设计 | `docs/m2-foundation.md` | 数据目录、schema v2→v3、保留策略、共享文件服务层 |
| 架构与设计 | M2 功能汇总 | `docs/m2-features.md` | M2 #1–#6 已实现接口与行为汇总 |
| 架构与设计 | 角色与目录权限（RBAC） | `docs/admin-role-permission-design.md` | 后台角色/多角色并集/个人附加权限与可视化目录授权设计（已实施，含原型 `docs/prototypes/`） |
| 架构与设计 | 类 NAS 扩展可行性评估 | `docs/nas-expansion-feasibility.md` | 类 NAS 扩展可行性、数据层抗压/是否分库判断与全文索引选型；Web 继续 Budding、版本存储 CAS 对象库已落地（schema v5）、数据层两批抗压改造已落地（schema v6，§4.4） |
| 架构与设计 | WebDAV 协议扩充草案 | `docs/webdav-extension-protocol-design.md`（子文档 `docs/webdav-extension-protocol-design/`） | 索引 + 6 篇子文档；**已暂缓**的契约草稿，仅作扩展面参考 |
| 客户端 | WinFsp 开源调研 | `docs/winfsp-oss-research.md`（子文档 `docs/winfsp-oss-research/`） | 索引 + 3 篇子文档；选型结论（§9）仅适用于 `clients/windows-winfsp/` |
| 客户端 | 客户端边界与约定 | `clients/README.md` | 多客户端边界、目录自包含、新增客户端流程 |
| 客户端 | 命令行客户端说明 | `clients/cli/README.md` | `cld-cli` 跨平台命令、设备令牌、分块续传与 `sync pull` 语义 |
| 网关（SMB） | SMB 网关设计 | `docs/smb-oracle-shim.md` | SMB2 → 公开 HTTP 网关设计、运行与产品化门槛；含服务端内嵌 SMB（`server/src/smb/`）与 Python 网关的双路说明 |
| 网关（SMB） | SMB 缺口矩阵 | `docs/smb-gap-matrix.md` | SMB2 ↔ 现有 HTTP 契约缺口矩阵与 gap ID |
| 网关（SMB） | 网关说明 | `gateways/README.md`、`gateways/smb/README.md` | 网关定位与边界、运行方式、语料表与已知限制 |
| 安装运维 | 安装与部署指南 | `docs/install-deploy.md`（子文档 `docs/install-deploy/`） | 索引 + 4 篇子文档：服务端部署、客户端与权限、验收排查、构建与路径 |
| 服务端 | 服务端说明 | `server/README.md` | dufs fork 能力、端点、保留名与路径约束 |
| 测试 | 测试说明 | `tests/README.md`、`tests/corpus/README.md`、`tests/ui/README.md` | 测试地图、运行命令、SMB 语料与 UI 冒烟约定 |
| 变更记录 | 变更日志目录 | `docs/changes/` | 每日详细变更记录（`YYYY-MM-DD.md`） |

> **维护规则**：新增全局专项文档时，**必须**同步登记至上表；拆分/合并/重命名文档时同步更新索引与引用。

## 七、变更记录规范

- 完成实质性代码修改、重构或配置变更后，**必须**将详细变更写入 `docs/changes/YYYY-MM-DD.md`（若当天文件已存在，则按时间倒序或分条追加，勿覆盖历史内容）。
- 不受体积红线约束。
