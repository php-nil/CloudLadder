# 通云梯（CloudLadder）仓库总览与开发约定

> 本文档为仓库全局通用规范（L1 根文档）：只保留稳定的全局规则与边界，不写易变的实现细节与变更记录。执行任务前**必须**优先阅读并严格遵循。
> 子项目入口（L3）：`server/README.md`、`clients/README.md`、`gateways/README.md`、`gateways/smb/README.md`、`tests/README.md`、`tests/corpus/README.md`、`tests/ui/README.md`。

## 一、项目概述

- **项目**：**通云梯**（CloudLadder，程序短名 `cld`），基于 [dufs](https://github.com/sigoden/dufs) v0.47 fork 的 Windows 团队文件共享方案。产物：`cld-server.exe`（服务端）、`cld.exe`（Windows 客户端）、`cld-cli.exe`（命令行客户端）、`CloudLadder-Setup.exe`（安装器/卸载器）。
- **Budding 上游**：`http://10.10.10.8:4173/AGENTS.md`（站内入口与版本以站点为准）。
- **服务端唯一**（`server/`，功能与协议的唯一实现方，Rust）：标准 WebDAV + `/.cld/api` + 内置 Budding Web（`/.cld/web`）+ SQLite 账号/权限/会话/日志，以及回收站、历史版本、分享链接、分块上传、配额、设备、变更日志。
- **客户端多个**（`clients/<name>/`）：`clients/windows-winfsp/`（本地代理 + WinFsp 盘符挂载）、`clients/cli/`（跨平台命令行）。
- **可选 SMB 接入**：服务端内嵌网关 `server/src/smb/`（`[smb]` 默认关闭，SMB 登录账号即服务端用户、密码与 Web 登录密码一致）与已冻结为测试 oracle 的 Python 网关 `gateways/smb/`；文件语义统一经 `FileService`。
- **路线**：**先功能后协议**，见 `docs/multi-client-mvp-plan.md`；`docs/webdav-extension-protocol-design.md` 已暂缓，不是施工依据。

## 二、仓库结构

| 路径 | 类型 | 说明 |
| --- | --- | --- |
| `server/` | 子项目（唯一服务端） | dufs fork：`src/` 服务端实现、`tests/` 集成测试、`assets/web/` 内置 Web、`config.toml.example`；产物 `cld-server.exe` |
| `clients/` | 多客户端根目录 | 一个子目录 = 一个可独立依赖/构建/发布的客户端；边界与新增约定见 `clients/README.md` |
| `clients/windows-winfsp/` | 子项目（Windows 客户端） | `cld.exe`：本地代理/控制台（`/local/*`）+ 自有 WinFsp 文件系统；`installer/` 为 `CloudLadder-Setup.exe`，`vendor/` 放官方 WinFsp MSI |
| `clients/cli/` | 子项目（跨平台命令行客户端） | `cld-cli`：独立 crate，只消费公开 WebDAV + `/.cld/api`；见 `clients/cli/README.md` |
| `gateways/` | 可选协议网关 | 部署在服务端侧、客户端零安装接入；只消费公开 HTTP 契约；见 `gateways/README.md` |
| `gateways/smb/` | 子项目（SMB 网关） | Python + impacket：SMB2 → 公开 WebDAV；已冻结为测试 oracle，不随主构建、不进安装包 |
| `assets/brand/` | 品牌资源 | 通云梯 Logo 源文件（SVG）与位图 |
| `docs/` | 全局文档（L2） | 路线、架构、协议、功能、安装部署与变更记录；超限主文档拆为同名目录（原文件为导航索引） |
| `scripts/` | 构建与资源脚本 | `build.sh`、`prepare_payload.py`、`make_icon.py`（**不放测试脚本**） |
| `tests/` | 测试目录 | 所有测试脚本与测试产物；见 `tests/README.md` |
| `.github/` | CI 配置 | GitHub Actions 工作流（`workflows/`） |
| `dist/` | 构建输出（gitignore） | 构建产物；**不要提交** |
| `tmpshare/` | 本地临时目录（gitignore） | 本地调试/测试临时文件与共享根示例；不属于交付物 |

> **维护规则**：新增、删除或重命名顶层目录时，**必须**同步更新上表。

## 三、常用命令

> 在验证修改、运行测试或构建前，优先使用以下标准命令（均从仓库根目录执行；Windows 可用 Git Bash）：

- **构建全部产物**：`bash scripts/build.sh`（服务端 → Windows 客户端 → CLI 客户端 → 安装包负载 → 安装程序，产物在 `dist/`）
- **服务端构建 / 单元测试**：`cd server && cargo build --release`、`cd server && cargo test --release`（含 `server/tests/` 集成测试）
- **启动服务端**：`./dist/cld-server.exe D:/Share -b 127.0.0.1 -p 5000 --admin-password admin123`；或把 `config.toml` 放在 exe 同目录直接运行（模板见 `dist/config.toml.example`）
- **客户端 / 安装器 / CLI 构建**：`cd clients/windows-winfsp && cargo build --release`；`cd clients/windows-winfsp/installer && cargo build --release`；`cd clients/cli && cargo build --release`、`cd clients/cli && cargo test`
- **测试与冒烟脚本**：`tests/README.md` 列出全部脚本、依赖与命令（安装器隔离、客户端挂载、CLI 端到端、Web UI、HTTP/2、SMB 冒烟与语料回放、HTTP 压测）；常用入口如 `pwsh -NoProfile -File tests/ci-mount-smoke.ps1`、`pwsh -NoProfile -File tests/smoke-cli.ps1`、`node tests/ui/ui_test.mjs`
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

- **目录隔离**：所有测试脚本统一存放于根目录 `tests/`；新增脚本须在 `tests/README.md` 登记。`scripts/` 只放构建与资源脚本。
- **零污染原则**：严禁在业务源码目录中生成测试日志、临时文件或中间产物；测试产物统一写入 `tmpshare/`（gitignore）或系统临时目录，任务结束前清理。
- **回归必补**：新增功能、核心逻辑变更或 Bug 修复，**必须**补充对应的单元测试或回归测试用例，且确保全部测试通过后再交付。

### 4.4 项目硬性约定

- **归属边界**：服务端（`server/`）是功能与协议的唯一实现方；客户端放 `clients/<name>/`、网关放 `gateways/<name>/`，只消费公开 HTTP 契约，业务语义只在服务端裁决。服务端内嵌网关（当前仅 SMB）须 config 默认关闭、独立鉴权账号，文件变更仍经 `FileService`。
- **服务端单一入口**：路由与对外 URL 统一走 `server/src/routes.rs`（禁止散落 `/.cld/...` 字面量）；文件路径解析统一走 `server/src/fs_path.rs`；所有文件变更统一经 `server/src/file_service/`（临时文件前缀 `.cld-tmp-` 保留）。WebDAV 与 API 不得各自实现。
- **鉴权与权限**：权限变更统一走 `Store`，有效权限只由 `Store::effective_perms` 计算，写后必须 `refresh_auth(server)` 热更新；会话解析统一在 `server/src/session.rs`。后台 Web UI 不得绕过 `/.cld/api/admin/*` 另算权限。详见 `docs/admin-role-permission-design.md`。
- **存储与数据层**：`Store` 为单写连接 + 只读连接池，新增方法须明确 `writer()` 或 `reader()`、跨表写放同一事务；异步调用方必须经 `Store::blocking`，禁止在 async 路由同步调用 Store；鉴权相关写后必须调用 `invalidate_auth_cache()`，访问日志只经异步队列入队。业务错误以 `StoreError` 返回并统一经 `api_common::map_file_error` 映射状态码。保留策略与周期维护见 `docs/nas-expansion-feasibility.md` §4.4。
- **数据安全**：数据库 / 日志 / 配置 / `data-dir` 不得位于共享目录内；顶层 `.cld` 保留名禁止创建；访问日志对 query 中 `pwd`/`token` 脱敏。
- **命名与历史**：用户可见名称用「通云梯 / CloudLadder」，程序短名 `cld`；dufs 原生页面已移除不得恢复，旧 `config.toml` 键可解析但忽略，历史文档保留旧称/旧 URL 时加注记而不改写。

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
- **根文档克制**：`AGENTS.md` 只保留稳定的全局规则与边界；实现细节写进代码注释、子项目 README 或 `docs/`，变更过程写进 `docs/changes/`，不要把易变细节回写根文档。
- **体积红线（触发即拆分）**：单份 Markdown 文档**不得超过 30KB** 且**总行数不得超过 500 行**，变更记录例外。
- **拆分方式**：当文档触及红线时，建立同名目录存放子文档，原文件降级为目录索引（含子文档导航表）；子文档保留原章节编号以便 `§n` 引用继续有效。

## 六、文档索引

| 分类 | 文档名称 | 相对路径 | 说明 |
| --- | --- | --- | --- |
| 路线与规划 | 多客户端 MVP 路线 | `docs/multi-client-mvp-plan.md` | 单服务端 + 多客户端 + 功能优先主线 |
| 架构与设计 | 角色与目录权限（RBAC） | `docs/admin-role-permission-design.md` | 索引（子文档 `docs/admin-role-permission-design/`） |
| 架构与设计 | 类 NAS 扩展可行性评估 | `docs/nas-expansion-feasibility.md` | 扩展可行性、数据层与版本存储改造记录 |
| 架构与设计 | 架构审查报告 | `docs/architecture-review.md` | 索引（子文档 `docs/architecture-review/`，§1–§8 五轮审查与决策记录） |
| 客户端 | 客户端说明 | `clients/README.md`、`clients/cli/README.md` | 多客户端边界、新增约定与 `cld-cli` 命令/同步语义 |
| 网关（SMB） | SMB 网关设计 | `docs/smb-oracle-shim.md` | SMB2 → 公开 HTTP 网关设计与内嵌 SMB 说明 |
| 网关（SMB） | 网关说明 | `gateways/README.md`、`gateways/smb/README.md` | 网关定位、运行方式与已知限制 |
| 安装运维 | 安装与部署指南 | `docs/install-deploy.md` | 索引（子文档 `docs/install-deploy/`） |
| 服务端 | 服务端说明 | `server/README.md` | dufs fork 能力、端点、保留名与路径约束 |
| 测试 | 测试说明 | `tests/README.md`（含 `corpus/`、`ui/`） | 测试地图、运行命令与冒烟约定 |
| 变更记录 | 变更日志目录 | `docs/changes/` | 每日详细变更记录（`YYYY-MM-DD.md`） |

> **维护规则**：新增全局专项文档时，**必须**同步登记至上表；拆分/合并/重命名文档时同步更新索引与引用。

## 七、变更记录规范

- 完成实质性代码修改、重构或配置变更后，**必须**将详细变更写入 `docs/changes/YYYY-MM-DD.md`（若当天文件已存在，则按时间倒序或分条追加，勿覆盖历史内容）。
- 不受体积红线约束。
