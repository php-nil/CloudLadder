# WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案） — 结论、现状与总体架构

> 所属主文档：[WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案）](../webdav-extension-protocol-design.md)；本文档覆盖 §0–§2。
> 返回主文档导航：[`../webdav-extension-protocol-design.md`](../webdav-extension-protocol-design.md)
> 历史快照（2026-12-19 起草）：文中 `api.rs` / `store.rs` / rclone 挂载等为当时实现，现行模块与客户端以 `AGENTS.md` 与代码为准。

---

## 0. 结论摘要

1. **双层协议**：
   - **标准面**：用户文件空间上的 RFC 4918 WebDAV，负责"任何标准客户端都能接入"——Windows 原生 WebClient、Office、第三方 WebDAV 客户端/扫描仪、macOS 等零安装接入，也是 ShareClient 自身文件操作的基础。当前实现是"半合规"（详见 §1.2），必须先补齐，否则任何扩展都建立在沙地上。
   - **扩展面**：只对 ShareClient / 自带 Web 控制台开放，三种载体：
     - 扩展 DAV 属性（命名空间 `urn:cld:dav:ext:1`，随 PROPFIND 一次返回，避免 N+1）；
     - `REPORT` 扩展（增量变更、批量 stat、搜索、批处理——只读、天然幂等）；
     - JSON 控制面 `/.cld/ext/v1/`（设备凭据、事件流 SSE、分块上传会话、版本/回收站/共享链接、租约等动作型接口）。
2. **能力协商**：`OPTIONS` 返回 `DAV` + `X-Cld-Ext: 1`；控制面 `GET /.cld/ext/v1/capabilities` 返回特性开关与限制；所有扩展严格"忽略即降级"，老客户端/第三方客户端照常工作。
3. **先修标准面，再长扩展**：P0 服务端合规（PROPFIND 解析、真锁 + `If` 头、PROPPATCH、COPY 目录、头部声明、保留前缀保护）；P1 扩展基础（稳定 node-id、`S:*` 属性、`S:changes`/事件流、设备凭据、配额）；P2 **自研 WinFsp 文件系统挂载**（直接消费标准面 + 扩展面，同时落地版本/回收站/共享/分块上传）；P3 离线占位、Shell 集成、租约等增强。
4. **Windows 客户端路线**：挂载不走 rclone，由 ShareClient 内嵌**自研 WinFsp 文件系统**实现（直接实现 WinFsp 回调，协议直连服务端标准面与 `/.cld/ext/v1/`）。当前 `clients/windows-winfsp/src/mount.rs` 调 `rclone.exe mount` 只是 MVP 脚手架，**目标中移除 rclone 依赖**（安装包不再打包 `rclone.exe`）。Windows 原生 WebClient 仅作为"零安装兼容模式"，其 50MB/HTTPS 限制属客户端侧，协议无法绕过，只能文档化 + 提供一键修复脚本。
5. **安全基线**（现状已有隐患，纳入 P0）：数据目录（DB/版本/回收站）不得位于共享根内或必须屏蔽；保留前缀禁止用户创建同名文件；扩展控制面复用同一套账号/路径权限并支持按设备吊销的"设备密码"。

---

## 1. 现状分析

### 1.1 架构与关键代码位置

```
┌──────────────────────────── Windows 端 ────────────────────────────┐
│ Explorer / Office ──(原生 WebClient，兼容模式)──┐                   │
│ ShareClient（目标）：自研 WinFsp FS ──标准 WebDAV + /.cld/ext/v1──┐   │
│ ShareClient（现状 MVP）：rclone.exe 挂载（待移除）──WebDAV──────┤   │
│ 浏览器 ── 本地代理 127.0.0.1:8678 ──注入 Basic─────────────┤   │
└────────────────────────────────────────────┼───────┼────────────┼──┘
                                             ▼       ▼            ▼
                    server/src/server.rs  handle(): 路由 → 鉴权 → 方法分发
                      ├─ /.cld/web/*  api::handle_web      内置 Budding 前端
                      ├─ /.cld/api/*  api::handle_api      Web 管理 JSON API
                      ├─ /           GET/HEAD 文件、目录索引/zip
                      └─ WebDAV: PUT PATCH DELETE OPTIONS PROPFIND
                                 PROPPATCH MKCOL COPY MOVE LOCK UNLOCK
                    auth.rs  AuthHandle(ArcSwap<AccessControl>) + access_for_user
                    store.rs SQLite: users/perms/sessions/logs/meta
```

| 模块 | 现状要点 |
| --- | --- |
| `server/src/server.rs` `handle()`（约 150–760 行） | 方法分发；`is_microsoft_webdav`（UA `microsoft-webdav-miniredir/`）时强制 `Connection: close` |
| `handle_propfind_dir/_file`（约 1506/1571 行） | 不读取请求体，固定返回 4 个属性；`Depth: infinity` 返回 403 `propfind-finite-depth` |
| `handle_lock`（约 1696 行） | **伪锁**：随机 token，不存储、不校验、不参与任何写操作判定；文件不存在直接 404 |
| `handle_proppatch`（约 1720 行） | 恒返回 207 + 403，不解析 body |
| `handle_copy`（约 1589 行） | 仅支持单文件，目录返回 `IsADirectory`；始终 204 |
| `set_webdav_headers`（约 2775 行） | `Allow` 缺 `MKCOL/PROPPATCH/LOCK/UNLOCK`；`DAV: 1, 2, 3`（class 2 锁并未真实实现） |
| `extract_dest` / `resolve_path` / `resolve_fs_path` | 目标头解析、路径规范化、Windows 短名/ADS/大小写精确匹配防护（这些是做得好的部分，扩展须复用） |
| `server/src/store.rs` | 表：`users / perms / sessions / logs / meta`，无任何文件级元数据 |
| `server/src/api.rs` | `/.cld/api/login|me|files/*|admin/*` JSON；会话 Cookie `cld_sid` / Bearer |
| `clients/windows-winfsp/src/mount.rs` | **现状 MVP（目标移除）**：调 `rclone.exe mount share: X: --vfs-cache-mode writes --network-mode --dir-cache-time 15s`（`vendor = other`）；rclone 是外部进程，非项目目标组件 |
| `clients/windows-winfsp/src/proxy.rs` | 本地反代全部请求并强制注入 Basic；**当前仅支持 `http://`**（保存配置时拒绝 https） |

### 1.2 差距清单（Gap）

| # | 差距 | 位置 | 影响 |
| --- | --- | --- | --- |
| G1 | PROPFIND 忽略请求体：不支持 `propname`、`<D:prop>` 选属性，总返回固定 4 项 | `handle_propfind_*` | Windows/Office 需要的 `lockdiscovery`/`supportedlock`/`creationdate`/`getcontenttype` 缺失；扩展属性无从下发；请求特定属性时返回多余属性 |
| G2 | LOCK/UNLOCK 是伪实现，`If` 头完全未解析与校验 | `handle_lock`、各写方法 | Office 打开/保存、多人冲突保护、共享盘写入全部不可靠；但对外宣称 `DAV: 2` |
| G3 | PROPPATCH 恒 403 | `handle_proppatch` | 不能存自定义属性（标签、颜色、Win32 属性、时间戳等），Windows 客户端部分写入流程会探测它 |
| G4 | `Allow` 与方法实现不一致；缺 `MS-Author-Via: DAV` | `set_webdav_headers` | 客户端能力探测不准确 |
| G5 | COPY 不支持集合；201/204 不区分；MOVE 目录仅靠 rename | `handle_copy/handle_move` | Windows 复制粘贴文件夹失败 |
| G6 | PUT 直接写目标文件，无临时文件+原子替换；未处理保留 mtime 的写入方式 | `handle_upload` | 并发写/断流留下半成品；客户端编辑保存后修改时间被服务端当前时间覆盖 |
| G7 | 无稳定文件 ID、内容哈希、变更日志、版本、回收站、配额、共享链接 | 全库 | 增量同步、离线缓存、版本恢复、配额展示均无法实现 |
| G8 | 无锁持久化、无 `If` 条件 → 服务端重启丢锁；无 423/412 语义 | 全库 | 协同编辑场景不可用 |
| G9 | 保留命名空间 `/.cld/{web,api,ext}` 与用户文件同处一个根，未防护时用户可创建/改写同名条目 | `routes.rs` + `FileService` 保留名校验、启动自检 | 已收口：顶层 `.cld`（含大小写与 Windows 尾点/空格变体）在写入出口拒绝、启动发现存量即拒绝启动、列举/根 zip 过滤；子目录 `/docs/.cld` 不受限 |
| G10 | 数据库路径示例 `D:\share\data.db` 位于共享根内，未见屏蔽 | `args.rs`/README | 客户端可直接下载 SQLite（含密码哈希）——须在 P0 核实并封堵 |
| G11 | 客户端仅 http；凭据是用户真实密码（DPAPI 存） | `clients/windows-winfsp/src/proxy.rs`、`config.rs` | 明文 Basic 走 LAN；无法按设备吊销；https 不可用 |
| G12 | 客户端挂载依赖外部 `rclone.exe`（通用 WebDAV 后端），拿不到扩展能力 | `clients/windows-winfsp/src/mount.rs` | 扩展功能无法落地；无内建元数据/内容缓存、增量刷新、锁映射、占位文件；多一个外部进程与打包依赖 —— 目标由自研 WinFsp FS 替代并移除 rclone |

### 1.3 设计目标与非目标

**目标（按优先级）**
- T1 标准 WebDAV 真正可用：Windows 原生 Explorer 映射盘、Office 直接打开编辑保存、第三方 WebDAV 客户端可用；ShareClient 自研 WinFsp 挂载稳定。
- T2 文件级元数据一次取回（权限、ID、版本数、哈希、配额），供客户端本地缓存/UI 决策。
- T3 增量同步：服务端变更序列 + 拉取/长轮询，替代整目录 PROPFIND 轮询。
- T4 数据保护：版本、回收站、原子写入、并发冲突（412/423）。
- T5 富功能控制面：共享链接、配额、断点续传、租约、设备凭据。
- T6 为自研 WinFsp 客户端预留清晰契约与降级路径。

**非目标（本期不做，明确边界）**
- 不做 Office 多人实时光标协同（需 WOPI/Online 服务，WebDAV 只能做到"写时锁定 + 冲突报错"）。
- 不实现完整 RFC 3744 ACL / RFC 3253 DeltaV（成本高、Windows 客户端不消费；权限仍由现有 `perms` 模型 + 扩展属性暴露）。
- 不实现 WebClient 的 NTLM/Kerberos SSO。
- 不改变现有 `/.cld/api` 对 Web 前端的行为（只做增量）。

---

## 2. 总体架构

### 2.1 分层

```
                    ┌───────────────────────── 标准面（所有客户端）─────────────────────────┐
  URL 空间 = 用户文件树  │ OPTIONS  PROPFIND  PROPPATCH  MKCOL  GET/HEAD  PUT  DELETE         │
                    │ COPY  MOVE  LOCK  UNLOCK  (+ REPORT 扩展，标准客户端可忽略)            │
                    └──────────────────────────────────────────────────────────────────────┘
                    ┌───────────────────────── 扩展面（ShareClient / 自带 UI）──────────────┐
  同一 URL 空间       │ 扩展属性 S:*（随 PROPFIND 返回）   REPORT S:changes / S:stat / S:search │
                    │ REPORT S:batch（可选）                                                │
  保留前缀 /.cld/ext/ │ JSON 控制面 v1：设备凭据、事件流 SSE、上传会话、版本、回收站、共享、    │
                    │ 锁管理、配额、租约、capabilities                                     │
                    └──────────────────────────────────────────────────────────────────────┘
                    ┌───────────────────────── 内部服务层（server/src）──────────────────────┐
                    │ MutationService（统一写路径：FS 操作 + 索引 + 变更 + 版本/回收站钩子） │
                    │ Index（nodes/props 索引，外部磁盘变化由 watcher 对账）                  │
                    │ LockManager  ChangeLog  Quota  DeviceAuth  Storage(data_dir)          │
                    └──────────────────────────────────────────────────────────────────────┘
```

### 2.2 扩展载体选型（为什么是"混合"）

| 方案 | 优点 | 缺点 | 结论 |
| --- | --- | --- | --- |
| A. 纯标准 WebDAV（只加 dead props + 标准 REPORT） | 所有客户端可参与 | 无法表达动作（回滚版本、建共享链接、创建上传会话）、事件流、设备管理；属性无法随列表高效下发自定义语义 | 只用它做"元数据面" |
| B. 纯旁路 JSON API（不扩充 WebDAV） | 实现最简单 | 列目录拿元数据要 PROPFIND + 二次请求（N+1 或二次往返）；与 WebDAV 锁/条件语义割裂，难保证一致性 | 仅用于控制面 |
| **C. 混合（推荐）** | 元数据随 PROPFIND 一次下发；查询类用 REPORT（幂等、走同一连接/鉴权）；动作类走 JSON 控制面；标准客户端完全无感 | 需两条契约及一致性设计 | **采用** |

**载体边界原则**：作用于"单个资源、符合 HTTP 语义"的放标准面/DAV 层；"不针对单一资源、有副作用或流程状态"的放控制面。

### 2.3 命名空间与保留前缀

- 控制面前缀：`/.cld/ext/v1/...`（与 `/.cld/web`、`/.cld/api` 并列，但独立鉴权域：设备凭据 + scope，不复用浏览器 Cookie 也行）。
- 保留根：`/.cld/`，二级命名空间 `web`、`api`、`ext`、`share`、`health`（以及用户自定义 `path_prefix` 时同理）。
- P0 必须：
  1. PUT/MKCOL/COPY/MOVE 到保留名返回 `403 Forbidden`（带说明），并在根目录 PROPFIND 列表中**不返回**这些内部前缀；
  2. 若 `--db` 路径落在共享根内，启动拒绝或自动加入拒绝访问集合（建议直接拒绝并提示改用 `--data-dir`）；
  3. 推荐数据目录默认 `<share-server 同级>/share-data/`，与共享根物理分离；版本/回收站必须与共享根同卷时可用 `<share-root>/.share-data/` 并强制隐藏 + 拒绝访问（见 §4.8）。
- 备选：控制面单独监听端口（隔离彻底，但 NAT/防火墙/证书管理多一处），列为配置项不默认。

### 2.4 能力协商与版本演进

```http
OPTIONS / HTTP/1.1
→ 200 OK
DAV: 1, 2, 3
MS-Author-Via: DAV
X-Cld-Ext: 1                     # 扩展协议主版本；不识别该头的客户端忽略
X-Cld-Ext-Features: changes,stat,uploads,leases,versions,trash,shares,events
Allow: OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, MKCOL, COPY, MOVE, LOCK, UNLOCK, REPORT, PATCH
```

```json
GET /.cld/ext/v1/capabilities
{
  "protocol": 1,
  "server": {"name": "share-server", "version": "0.2.0"},
  "features": ["changes", "stat", "uploads", "leases", "versions", "trash", "shares", "events", "search", "props"],
  "limits": {"max_upload_bytes": 0, "chunk_size": 8388608, "lock_timeout_max": 3600,
             "xml_body_max": 1048576, "change_page_max": 1000},
  "namespaces": {"ext": "urn:cld:dav:ext:1"},
  "auth": {"device_credentials": true, "bearer": true, "basic": true}
}
```

规则：
- 扩展版本只在**不兼容**时升主版本号（`/v2`、`X-Cld-Ext: 2`）；新增属性/字段/可选 REPORT 类型属于兼容演进。
- 服务端对未知 `S:*` 属性在 PROPFIND 中按 404 propstat 处理；未知 REPORT 类型返回 `403` + `<D:error><D:supported-report/></D:error>`。
- 客户端一律"先探测、后使用、失败降级到标准路径"。
- 老服务端（当前版本）不返回 `X-Cld-Ext` → 新客户端只走标准 WebDAV + 控制台；老客户端对新增内容无感。

---

