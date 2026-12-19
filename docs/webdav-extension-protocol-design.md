# WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案）

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；下文 ShareClient / ShareClient.exe / share-server / share-server.exe 分别对应现在的 cld（cld.exe）/ cld-server，历史部分保留原称以便对照当时代码。
>
> 状态：**已降级为服务端契约草稿（暂缓）**——按《multi-client-mvp-plan》改为功能优先：先实现服务端功能并让客户端跑起来，接口稳定后再回填/冻结本协议。下文保留作为服务端扩展面的设计参考。
> 范围：`server/`（协议与功能的唯一实现方）；`clients/windows-winfsp/` 只是其中一种客户端实现。
> 目标：在不破坏标准 WebDAV 互操作性的前提下，为 ShareClient 与复杂功能建立一层可演进的协议扩展，并明确 Windows 客户端（自研 WinFsp 挂载为主，Explorer / Office / 原生 WebClient 兼容）的落地路径。

---

## 0. 结论摘要

1. **双层协议**：
   - **标准面**：用户文件空间上的 RFC 4918 WebDAV，负责"任何标准客户端都能接入"——Windows 原生 WebClient、Office、第三方 WebDAV 客户端/扫描仪、macOS 等零安装接入，也是 ShareClient 自身文件操作的基础。当前实现是"半合规"（详见 §1.2），必须先补齐，否则任何扩展都建立在沙地上。
   - **扩展面**：只对 ShareClient / 自带 Web 控制台开放，三种载体：
     - 扩展 DAV 属性（命名空间 `urn:share:dav:ext:1`，随 PROPFIND 一次返回，避免 N+1）；
     - `REPORT` 扩展（增量变更、批量 stat、搜索、批处理——只读、天然幂等）；
     - JSON 控制面 `/__ext__/v1/`（设备凭据、事件流 SSE、分块上传会话、版本/回收站/共享链接、租约等动作型接口）。
2. **能力协商**：`OPTIONS` 返回 `DAV` + `X-Share-Ext: 1`；控制面 `GET /__ext__/v1/capabilities` 返回特性开关与限制；所有扩展严格"忽略即降级"，老客户端/第三方客户端照常工作。
3. **先修标准面，再长扩展**：P0 服务端合规（PROPFIND 解析、真锁 + `If` 头、PROPPATCH、COPY 目录、头部声明、保留前缀保护）；P1 扩展基础（稳定 node-id、`S:*` 属性、`S:changes`/事件流、设备凭据、配额）；P2 **自研 WinFsp 文件系统挂载**（直接消费标准面 + 扩展面，同时落地版本/回收站/共享/分块上传）；P3 离线占位、Shell 集成、租约等增强。
4. **Windows 客户端路线**：挂载不走 rclone，由 ShareClient 内嵌**自研 WinFsp 文件系统**实现（直接实现 WinFsp 回调，协议直连服务端标准面与 `/__ext__/v1/`）。当前 `clients/windows-winfsp/src/mount.rs` 调 `rclone.exe mount` 只是 MVP 脚手架，**目标中移除 rclone 依赖**（安装包不再打包 `rclone.exe`）。Windows 原生 WebClient 仅作为"零安装兼容模式"，其 50MB/HTTPS 限制属客户端侧，协议无法绕过，只能文档化 + 提供一键修复脚本。
5. **安全基线**（现状已有隐患，纳入 P0）：数据目录（DB/版本/回收站）不得位于共享根内或必须屏蔽；保留前缀禁止用户创建同名文件；扩展控制面复用同一套账号/路径权限并支持按设备吊销的"设备密码"。

---

## 1. 现状分析

### 1.1 架构与关键代码位置

```
┌──────────────────────────── Windows 端 ────────────────────────────┐
│ Explorer / Office ──(原生 WebClient，兼容模式)──┐                   │
│ ShareClient（目标）：自研 WinFsp FS ──标准 WebDAV + /__ext__/v1──┐   │
│ ShareClient（现状 MVP）：rclone.exe 挂载（待移除）──WebDAV──────┤   │
│ 浏览器 ── 本地代理 127.0.0.1:8678 ──注入 Basic─────────────┤   │
└────────────────────────────────────────────┼───────┼────────────┼──┘
                                             ▼       ▼            ▼
                    server/src/server.rs  handle(): 路由 → 鉴权 → 方法分发
                      ├─ /__web__/*  api::handle_web      内置 Budding 前端
                      ├─ /__api__/*  api::handle_api      Web 管理 JSON API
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
| `server/src/api.rs` | `/__api__/login|me|files/*|admin/*` JSON；会话 Cookie `dufs_sid` / Bearer |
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
| G9 | 保留前缀 `__web__`、`__api__` 未禁止用户创建/改名同名条目（会被路由拦截） | `handle()` 前缀拦截 | 用户文件被"黑洞"；新增 `__ext__` 会扩大问题 |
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
- 不改变现有 `/__api__` 对 Web 前端的行为（只做增量）。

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
  保留前缀 /__ext__/ │ JSON 控制面 v1：设备凭据、事件流 SSE、上传会话、版本、回收站、共享、    │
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

- 控制面前缀：`/__ext__/v1/...`（与 `/__web__`、`/__api__` 并列，但独立鉴权域：设备凭据 + scope，不复用浏览器 Cookie 也行）。
- 保留根名：`__web__`、`__api__`、`__ext__`（以及用户自定义 `path_prefix` 时同理）。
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
X-Share-Ext: 1                     # 扩展协议主版本；不识别该头的客户端忽略
X-Share-Ext-Features: changes,stat,uploads,leases,versions,trash,shares,events
Allow: OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, MKCOL, COPY, MOVE, LOCK, UNLOCK, REPORT, PATCH
```

```json
GET /__ext__/v1/capabilities
{
  "protocol": 1,
  "server": {"name": "share-server", "version": "0.2.0"},
  "features": ["changes", "stat", "uploads", "leases", "versions", "trash", "shares", "events", "search", "props"],
  "limits": {"max_upload_bytes": 0, "chunk_size": 8388608, "lock_timeout_max": 3600,
             "xml_body_max": 1048576, "change_page_max": 1000},
  "namespaces": {"ext": "urn:share:dav:ext:1"},
  "auth": {"device_credentials": true, "bearer": true, "basic": true}
}
```

规则：
- 扩展版本只在**不兼容**时升主版本号（`/v2`、`X-Share-Ext: 2`）；新增属性/字段/可选 REPORT 类型属于兼容演进。
- 服务端对未知 `S:*` 属性在 PROPFIND 中按 404 propstat 处理；未知 REPORT 类型返回 `403` + `<D:error><D:supported-report/></D:error>`。
- 客户端一律"先探测、后使用、失败降级到标准路径"。
- 老服务端（当前版本）不返回 `X-Share-Ext` → 新客户端只走标准 WebDAV + 控制台；老客户端对新增内容无感。

---

## 3. 标准面完善（P0/P1）

### 3.1 方法与头合规清单

| 项 | 现状 | 目标 |
| --- | --- | --- |
| `OPTIONS` | `DAV: 1, 2, 3`，`Allow` 不全 | 见 §2.4；`DAV` 只在锁真实实现后声明 2（P0 同步完成则保留） |
| `PROPFIND` | 固定 4 属性、不读 body | 解析 `propname`/`allprop`/`<prop>`；`allprop` 含 RFC 4918 定义的全部 live 属性（含 `lockdiscovery`、`supportedlock`）；未知属性 404 propstat；支持 `Depth: 0/1`，`infinity` 保持 403 `propfind-finite-depth`（合规）；支持 `Accept-Encoding: gzip`（可选） |
| `PROPPATCH` | 403 | 读写 dead properties；按属性返回 200/403/424 propstat（见 §3.4） |
| `MKCOL` | 已实现 | 带非空 body 返回 415（非 extended MKCOL）；父目录不存在 409 |
| `COPY` | 仅文件、总 204 | 文件+目录递归；`Depth: 0/infinity`；`Overwrite: T/F`；新 201 / 覆盖 204 |
| `MOVE` | rename，基本可用 | 同 COPY 语义；跨卷回退为复制+删除；覆盖目录需为空或按 Overwrite 处理；重命名需同步数据库路径 |
| `LOCK/UNLOCK` | 伪实现 | 真实锁管理器（§3.3） |
| `If` 头 | 未实现 | 完整解析 tag/no-tag、Not、状态 token、ETag；所有写方法 + PROPFIND/PROPPATCH 前置判断（§3.3） |
| `PUT` | 直写目标 | 临时文件写入（同目录 `.share-tmp.<rand>`）→ fsync → 原子 rename 替换；支持 `If-None-Match: *`（仅创建）；支持 `Content-Range` 单段（已有 `PATCH`+`X-Update-Range` 保留为扩展）；处理 `X-OC-Mtime`（Unix 秒）/ `X-OC-CTime` 写入 mtime/ctime，响应与 PROPFIND 返回对应值 |
| `DELETE` | 已实现 | 递归删除；与锁/回收站集成；`Depth` 忽略（按 RFC 对集合即递归） |
| `GET/HEAD` | 已实现 Range/条件 | 保留；`Accept-Ranges`、多 Range、条件头已具备 |
| `REPORT` | 返回 405 | 实现 `S:*` 报告；不支持的 report 按 RFC 返回 403 `supported-report` |
| 响应状态码 | 部分不精确 | 补 `201/204/207/409/412/423/424/507` 等 |

### 3.2 PROPFIND 属性模型

```xml
<D:propfind xmlns:D="DAV:" xmlns:S="urn:share:dav:ext:1">
  <D:prop>
    <D:getetag/><D:getlastmodified/><D:getcontentlength/><D:resourcetype/>
    <D:lockdiscovery/><D:supportedlock/>
    <S:node-id/><S:permissions/><S:version-count/>
  </D:prop>
</D:propfind>
```

- **Live 属性**（服务端实时计算）：`displayname`、`resourcetype`、`getcontentlength`（集合不返回）、`getcontenttype`、`getetag`、`getlastmodified`、`creationdate`、`supportedlock`、`lockdiscovery`、`quota-used-bytes`、`quota-available-bytes`（仅集合/根）、`current-user-privilege-set` 精简版（可选）；加上 §4.1 的 `S:*` 扩展属性。
- **Dead 属性**：`PROPPATCH` 写入的自定义属性，原样存取，命名空间+本地名+XML 文本值，随资源移动/重命名保留、删除时清理。
- 返回策略：`<D:prop>` 精确按请求返回 + 404 propstat 列出未知属性；`allprop` 返回 RFC 4918 定义属性 + 所有 dead 属性（按 RFC 4918 §9.1；扩展属性仅在显式请求时返回，避免拖慢 Explorer）；`propname` 只返回名字。
- 编码：`href` 必须 percent-encode（UTF-8），目录以 `/` 结尾；XML 文本转义；`getlastmodified` RFC 1123 格式、`creationdate` ISO 8601 UTC；ETag 带引号且强一致。
- 性能：Depth 1 大目录（≥1000 项）要先 readdir 一次再批量组装；`S:hash` 等昂贵属性仅显式请求才计算并缓存。

### 3.3 锁子系统（RFC 4918 class 2）

**数据**：`locks(token PK, path/node_id, scope[exclusive|shared], type[write], depth[0|infinity], owner_xml, username, created_at, expires_at)`，SQLite 持久化 + 进程内缓存；重启恢复、过期惰性清理 + 定时清理。

**行为**
- `LOCK` 新建：解析 `Timeout`（默认 600s，上限 `lock_timeout_max`），`Depth: 0|infinity`（集合默认 infinity，文件忽略），`<D:owner>` 原样保留；成功 `200 OK`，`Lock-Token: <opaquelocktoken:UUID>`，body 为 `<D:prop><D:lockdiscovery>…`；冲突返回 `423 Locked` + `<D:error><D:no-conflicting-lock>…`。
- `LOCK` 刷新：无 body、带 `If: (<token>)`，更新过期时间，返回新的 lockdiscovery。
- `UNLOCK`：校验 `Lock-Token` 与锁归属/权限；token 不匹配 `409 Conflict`；不存在 `404`；锁属于他人 `403`。
- **lock-null 资源**（Office 新建文件常用）：对未映射 URL 的 `LOCK` 创建空文件 + 锁，返回 `201 Created`（或按 RFC 返回 200；以 litmus 结果为准），随后 `PUT` 完成内容。
- 共享锁 vs 独占锁：多个 shared 锁可共存；exclusive 与任何冲突；子路径继承父集合的 infinity 锁（集合锁覆盖后代）。
- 写方法（PUT/DELETE/MOVE 源与目标/COPY 目标/MKCOL/PROPPATCH 目标）统一前置校验：
  1. 解析 `If` 头（tagged / no-tag 列表，支持 `Not`、`(<token>)`、`([etag])`），任一条件不满足 → `412 Precondition Failed`；
  2. 目标（或其 infinity 祖先进锁）存在他人锁且请求未提交该 token → `423 Locked` + `<D:error><D:lock-token-submitted><D:href>…`；
  3. 无锁资源但 `If` 中携带过期/不存在 token → 忽略 token 部分按 RFC 处理（litmus 用例校验）。
- PROPFIND 的 `lockdiscovery` 返回当前用户可见锁（含他人锁的 owner/scope/timeout），`supportedlock` 返回 exclusive/shared write + 0/infinity 两种 lockentry。
- 权限：只有对路径有写权限的用户可加锁；管理员可在控制面 `GET /__ext__/v1/locks`、`DELETE /__ext__/v1/locks/{token}` 强制解锁（记审计日志）。
- 与 Windows 客户端的约定：ShareClient 的 WinFsp FS 把 Explorer/Office 的 share mode 映射为服务端锁；对不发起 LOCK 的普通 PUT 客户端，写操作仍按"资源是否存在他人锁、请求是否提交了对应 token"判定（无锁资源可写），保持标准语义。

### 3.4 PROPPATCH 与 dead properties

- 解析 `<D:propertyupdate>` 中按顺序的 `<D:set>` / `<D:remove>`；每个属性独立结果；RFC 4918 规定同一请求中前面的属性成功、后面失败则整组回滚（返回 `424 Failed Dependency`）——用 SQLite 事务实现，或对单属性常见场景走快速路径并保证测试通过。
- 受保护 live 属性（如 `getetag`、`resourcetype`、`S:*` 计算属性）→ `403` propstat；未知命名空间允许存为 dead prop（供扩展/第三方用），字号限制（名字 ≤ 256B，值 ≤ 64KB，单资源属性数上限 64）。
- 存储：`props(node_id, ns, name, value_xml, updated_at)`；随 MOVE 保留（按 node_id 走）、DELETE 时清理（回收站保留期间暂存）。
- Windows 兼容附加属性：`Win32CreationTime`、`Win32LastModifiedTime`、`Win32LastAccessTime`、`Win32FileAttributes`（`urn:schemas-microsoft-com:` 命名空间，IIS 风格）。实现其中"可写的时间/只读属性"两个即可让 Explorer 的"属性"修改生效；其余返回 403 即可（不报错）。

### 3.5 条件请求与并发

- ETag：`etag_from_metadata` 目前基于 mtime 纳秒 + size（Unix 还含 inode）——在 Windows 上需保证重命名不改 ETag（mtime/size 不变即稳定）；对外加引号；弱 ETag 不使用。
- PUT 成功响应必须带回新 `ETag`；`DELETE/MOVE/PROPPATCH` 无实体。
- PUT 使用 `If-Match`/`If-None-Match` 实现乐观并发；`If-None-Match: *` 创建独占（Windows 防止覆盖）。
- 原子写：同目录临时文件 → 写入 → `flush`+`sync_all` → `rename` 覆盖；失败清理临时文件；临时文件名进入内部保留模式，不出现在列表/PROPFIND 中。
- 目录项变更（PUT 新建/DELETE/MOVE/MKCOL）必须走 `MutationService`，在同一临界区内完成 FS 操作 + 索引/变更写入，避免并发竞态（单进程内按路径父目录分片加锁，或全局元数据异步 RwLock——先者性能更好）。

### 3.6 COPY / MOVE 集合语义

- COPY：`Depth: 0` 仅复制集合本身（建空目录）；`infinity`（默认）递归；目标父目录不存在 `409`；目标已存在且 `Overwrite: F` → `412`；`Overwrite: T` 时先删目标（走回收站/版本钩子）；结果 201（新建）或 204（覆盖）。权限：源读 + 目标父目录写 + 覆盖时目标删除权；受限子路径的目录复制如何处理沿用现有 `has_restricted_descendant` 拒绝策略并在文档说明。
- MOVE：同卷 rename 优先；跨卷回退 copy+delete；移动目录时索引子树路径批量重写（node_id 不变，保证客户端缓存与版本不丢）；目标在源内部（`/a` → `/a/b`）必须拒绝 `403`。

### 3.7 Windows 兼容细节清单

| 事项 | 说明 / 处理 |
| --- | --- |
| `MS-Author-Via: DAV` | 加在所有响应（尤其 OPTIONS）。Windows WebClient / Office 探测用 |
| `Connection: close`（mini-redirector） | 保留；UA 匹配同时覆盖 `microsoft-webdav-miniredir` 与 `Microsoft-WebDAV-MiniRedir`（大小写不敏感） |
| 50MB 限制 | WebClient 默认 `FileSizeLimitInBytes=50000000`（注册表 `HKLM\SYSTEM\CurrentControlSet\Services\WebClient\Parameters`）；协议无法绕过。在客户端提供"启用大文件/基本认证"一键脚本或文档步骤 |
| Basic over HTTP | WebClient 默认 `BasicAuthLevel=1`（仅 HTTPS）→ 提供脚本设 2，或服务端/客户端上 TLS（推荐） |
| 尾斜杠 | 集合 href 带 `/`；对不带 `/` 的集合 GET/PUT 不做 301 重定向（WebClient 不跟随非 GET 重定向）——保持现状并加测试 |
| 非法/保留文件名 | `\ / : * ? " < > |`、结尾点/空格、`CON/PRN/AUX/NUL/COM1..9/LPT1..9`、大小写仅差冲突：在 Windows 服务端由 `is_valid_new_component` 拦截；Linux 服务端也建议对"将面向 Windows 客户端的共享"默认拒绝（可配置），避免同步到客户端后无法落地 |
| 长路径 | 服务端无 260 限制；ShareClient 用 `\\?\` 前缀处理；原生 WebClient 受系统路径长度限制 |
| 编码 | 文件名 UTF-8 percent-encode；`#`、`%`、`+` 正确转义；响应 XML 声明 UTF-8 |
| 时间戳 | `Last-Modified`/`getlastmodified` 秒精度；写入时保留客户端 mtime（`X-OC-Mtime` 与 `Win32LastModifiedTime` 双通道） |
| Office 保存流程 | 写临时文件 → LOCK/If → 覆盖/重命名 → UNLOCK；依赖真锁 + `If` + 原子替换 + MOVE 语义 |
| 目录列举缓存 | ShareClient 用 `S:changes` 增量刷新，不再轮询目录（现 MVP 借 rclone 的 `--dir-cache-time 15s` 只是临时现象，随 rclone 一并移除） |
| Windows 凭证管理 | 原生映射时用户输入"设备密码"而非主密码（见 §4.3） |

### 3.8 配额

- 配置：全局默认配额 + 按用户覆盖（`quota(username PK, limit_bytes)`；0/NULL 不限）；用量 = 用户可写路径下去重后的文件字节数（按 node 聚合，硬链接/多路径仅计一次）。
- 暴露：PROPFIND `quota-available-bytes` / `quota-used-bytes`（根及带 `S:quota-*` 的集合）；控制面 `GET /__ext__/v1/quota`。
- 执行：PUT/PATCH/COPY/MOVE(跨卷)/上传会话提交/版本创建前预检，超出返回 `507 Insufficient Storage`（WebDAV 语义）或扩展错误码 `E_QUOTA`；目录大小统计异步缓存（变更时增量维护），避免每次 PROPFIND 全盘扫。
- 版本/回收站占用默认计入用户配额可配置（建议计入版本、回收站过期前计入一半或独立配额，评审确认）。

---

## 4. 扩展层设计

### 4.1 扩展属性（命名空间 `urn:share:dav:ext:1`，XML 前缀 `S:`）

只读 live 属性，**仅在显式请求时返回**（不进 `allprop`）：

| 属性 | 适用 | 值 | 说明/成本 |
| --- | --- | --- | --- |
| `S:node-id` | 全部 | 不透明字符串（UUID/ULID） | 稳定跨重命名/移动；同步与缓存主键 |
| `S:permissions` | 全部 | 如 `read write delete`（空格分隔；`share` 可选） | 复用 `access_for_user` 语义（含只读子树），客户端据此设只读/禁用菜单 |
| `S:owner` | 全部 | 用户名 | 资源创建者（外部落地文件为空/系统） |
| `S:lock-state` | 文件 | `none` / `mine` / `other` | 免去客户端解析 lockdiscovery |
| `S:version-count` | 文件 | 整数 | 含当前版本的版本数（无版本为 1 或不返回） |
| `S:shared` | 全部 | `true/false` | 是否存在有效共享链接 |
| `S:hash` | 文件 | `sha256:<hex>` 或 `xxh3:<hex>` | **昂贵**：按 size+mtime 缓存；首次计算后落 `nodes.hash` |
| `S:win32-attrs` | 全部 | `hidden readonly system archive` 子集 | 隐藏=名称以 `.` 开头或属性表标记；只读来自 `nodes`/`props` |
| `S:quota-used` / `S:quota-available` | 集合 | 整数（字节） | 与 RFC 4331 属性同源 |
| `S:sync-cursor` | 集合/根 | 整数 | 该集合当前最新变更游标（配合 §4.2） |
| `S:trash-origin` | 仅回收站视图 | 原路径 | 控制面回收站列表使用 |

- 另提供**批量取属性**以避免客户端逐个文件请求：见 `S:stat`（§4.2）。
- 写入型元数据（标签、颜色、描述、置顶等）一律走 `PROPPATCH` dead properties（如 `S:tags`、`S:color`、`S:description`），不新增方法；服务端可在变更日志中把它们记为 `meta` 事件。

### 4.2 REPORT 扩展（同一 URL 空间，走 WebDAV 鉴权与连接）

通用约定：`REPORT <资源路径>`，`Depth` 与 `body` 由报告类型定义；响应 `200 OK` + `application/xml; charset=utf-8`（或 `207 Multi-Status` 当结果为资源集合时）；错误用 `DAV:error`；需要 `Content-Type: application/xml; charset=utf-8` 请求体；文档化每种报告对权限的要求。

**(1) `S:changes` —— 增量变更流（核心）**

```xml
<D:report xmlns:D="DAV:" xmlns:S="urn:share:dav:ext:1">
  <S:changes since="1042" limit="500" wait="25"/>
</D:report>
```

```xml
<?xml version="1.0" encoding="utf-8"?>
<S:changes xmlns:S="urn:share:dav:ext:1" cursor="1543" more="true" reset="false">
  <S:change seq="1043" op="created"   node="01J..." path="/docs/a.docx" etag="&quot;...&quot;" size="2048" mtime="1734600000" dir="false"/>
  <S:change seq="1044" op="modified"  node="01J..." path="/docs/a.docx" etag="&quot;...&quot;" size="2100" mtime="1734600120" dir="false"/>
  <S:change seq="1045" op="moved"     node="01J..." path="/archive/a.docx" old-path="/docs/a.docx" dir="false"/>
  <S:change seq="1046" op="deleted"   node="01J..." path="/docs/b.txt" dir="false"/>
  <S:change seq="1047" op="meta"      node="01J..." path="/docs/c.txt"/>
</S:changes>
```

- 游标 `seq` 全服单调递增（SQLite `AUTOINCREMENT`）；`since` 省略 = 只返回当前 `cursor` 不返回条目（探针）；`since=0` = 全量快照语义（返回所有现存节点的 `created` 列表，客户端重建缓存）。
- `reset="true"`：客户端游标早于服务端保留窗口（`changes` 表清理/重建），要求客户端丢弃缓存全量重拉。
- 长轮询：`wait=N` 秒内无新变更挂起（最多 25–30s），有则立即返回；避免轮询空转。`more="true"` 表示还有，客户端继续以新 cursor 拉取。
- **权限过滤**：按请求用户对每个变更路径的读权限过滤（无权路径**不出现**，防止路径/名称泄漏）；游标仍返回全局 cursor（跳过无权项不产生空洞问题，下次从这里继续）。
- 订阅范围：`REPORT /docs` 可只返回该子树变更（可选参数 `subtree="true"`）；客户端简化可总对根请求。
- 实现：变更写入在 `MutationService` 提交路径内同步追加（同一请求事务性对外可见——先写 DB 再释放路径锁）；外部磁盘改动由 watcher/对账器以 `op=modified/created/deleted` 追加（去抖 300–500ms）。

**(2) `S:stat` —— 批量元数据（替代逐个 PROPFIND）**

```xml
<D:report xmlns:D="DAV:" xmlns:S="urn:share:dav:ext:1">
  <S:stat>
    <S:path>/docs/a.docx</S:path>
    <S:path>/docs/b.txt</S:path>
  </S:stat>
</D:report>
```

响应每条 `<S:item path="..." status="200|404|403" node="..." etag="..." size="..." mtime="..." dir="false" perms="read write delete" hash="..."/>`；一次最多 1000 条。用途：客户端重连/恢复后批量校验缓存；不存在的返回 404 状态而不整体失败。

**(3) `S:search`（可选，P2 后期）**：按子树 + 名称（通配/包含）+ 类型（文件/目录/图片/文档/压缩包）+ 大小/时间范围 + 标签（dead prop）过滤，分页返回 `<S:item>`；不建全文索引，仅名称与元数据；全文检索列为远期。

**(4) `S:batch`（可选，P2 后期）**：一次提交多条 `MOVE/COPY/DELETE/PROPPATCH`（不含 PUT/GET）并返回逐条状态；用于客户端批量整理/回收站清空/拖拽移动，减少 RTT。风险是部分失败语义，放最后并严格逐条独立。

**(5) `S:watchers`/租约续期**：不使用 REPORT；见控制面 §4.3 租约。

### 4.3 JSON 控制面 `/__ext__/v1/`

鉴权：`Authorization: Bearer <device_token>`（Clients）或会话 Cookie（自带 Web 调试）；全部接口做 `access_for_user` 路径权限校验，管理员接口另校验 `is_admin`。统一响应信封沿用现有习惯 `{code:0,msg:"ok",data}`（错误 `{code:<http>,msg,data:null}`）。`GET` 类接口幂等且可缓存头 `no-store`。

| 方法与路径 | 作用 | 关键语义 |
| --- | --- | --- |
| `GET /capabilities` | 能力/限制（§2.4） | 客户端启动时调用并缓存 |
| `POST /auth/device` | 用用户名+主密码（或已有会话）登录并注册设备 → `{device_id, device_secret, access_token, expires_in}` | 客户端首次配置时调用一次；`device_secret` 同时可用作 WebDAV Basic 的密码（"设备密码"），DPAPI 保存 |
| `POST /auth/refresh` | 设备密钥换新 access token | access token 短期（如 1h），设备密钥长期可吊销 |
| `POST /auth/logout` | 吊销当前设备 | 管理端用户页显示设备列表、最近使用时间、一键吊销 |
| `GET /events?since=<cursor>&wait=25` | SSE 事件流（`text/event-stream`）或 `Accept: application/json` 时长轮询 | 事件类型：`change`、`lock`、`quota`、`share`、`revoked`；断线自动带游标续订 |
| `POST /uploads` | 创建分块上传 `{path,size,sha256?,chunk_size?}` → `{upload_id, chunk_size, expires_at}` | 需目标路径写权限与配额；路径冲突策略 `overwrite` 参数；`size` 未知时可传 0 表示流式不可续传 |
| `PUT /uploads/{id}?offset=N` | 上传分块（`Content-Type: application/octet-stream`，长度=chunk_size 除最后一片），幂等（同 offset 重传覆盖） | 允许并发分片（`PATCH`? 用 `PUT` 按 offset 更简单）；服务端校验区间不越界 |
| `POST /uploads/{id}/complete` | 提交：校验 `sha256`、配额、原子 rename 到目标、触发版本/变更 | 幂等：重复 complete 返回同结果；目标已被他人改动时返回 409 冲突（除非 `force`） |
| `DELETE /uploads/{id}` | 取消并清理 | 过期由后台清理（默认 24h） |
| `GET /versions?path=` / `GET /versions/{node_id}` | 版本列表 | 返回 `{id,no,size,mtime,created_by,created_at,comment}` |
| `POST /versions/{id}/restore` | 恢复历史版本（生成新版本还是回滚，默认"复制为当前"并保留历史） | 需写权限；写变更日志 |
| `GET /trash` | 回收站列表（按权限过滤） | 分页；包含 `orig_path,deleted_by,deleted_at,size,kind,expires_at` |
| `POST /trash/{id}/restore` | 恢复到原路径（冲突自动改名 `name (1)`） | 目标父目录不存在时重建或报错（可参数） |
| `DELETE /trash/{id}` | 彻底删除（管理员或本人按配置） | 审计日志 |
| `GET/POST/DELETE /shares` | 共享链接列表/创建/吊销（`{path, perm:"ro"|"rw", password?, expires_at?, max_downloads?}`）→ 返回 `{url, token}` | 链接走 Web 前端公开页 `/s/{token}`（后续）；本协议只需创建 token 与状态 |
| `GET /locks` / `DELETE /locks/{token}` | 锁列表 / 管理员强制解锁（普通用户仅自己的锁） | 释放后通知订阅事件 |
| `GET/PUT /quota` | 查看自己的用量/配额；管理员设置用户配额 | 单位字节 |
| `POST /leases` / `PUT /leases/{id}` / `DELETE /leases/{id}` | 客户端租约：目录变更订阅/离线缓存声明/写委托 | 见 §4.4；租约到期服务端失效，客户端降级为轮询 |
| `GET /search?q=&path=&type=&limit=&offset=` | 简单搜索（与 REPORT `S:search` 同源，给 Web/托盘 UI 用） | 非协议必需，P2 后期 |
| `GET /audit?path=&page=` | 某路径的操作历史（来自 `logs` + `changes`） | 管理员可看全部 |

**SSE/长轮询为何不用 WebSocket**：控制面与 WebDAV 共用 HTTP/1.1，SSE 实现/穿透/调试最简单；单向推送已满足"缓存失效 + 通知"需求（客户端操作仍是普通请求）。

### 4.4 租约（Lease）与客户端缓存一致性

- 目的：让自研客户端能安全缓存元数据/内容并降低请求量，同时保留服务端仲裁权。
- 原语：`lease = {id, user, paths(子树或文件列表), mode: "read-cache" | "write-delegation", ttl, state}`。
  - `read-cache`：客户端可缓存目录列表与 ETag；服务端在他人改动租约覆盖路径时向租约持有者推 `invalidate` 事件并可在响应中标记租约降级；**读缓存本身不需要租约**，租约只是让客户端知道"需要更主动刷新"。
  - `write-delegation`：同时间仅一个客户端可对某文件/目录持有写委托；持有者写时免逐次 `If-Match` 竞争（仍校验 ETag）；冲突时服务端拒绝其他写者 `423`/`409` 并通知持有者；写回失败/断线租约到期自动释放。
- 简化落地（P2 先做）：租约 = 服务端记录 + 事件推送 + 客户端定期续期（TTL 30–120s）；**不改变标准 WebDAV 行为**（第三方客户端看不到租约，写委托冲突时以普通锁/条件头语义拒绝）。
- 与 LOCK 的关系：租约是性能/缓存优化，不替代互斥锁；对 Office 等第三方仍依赖 §3.3 LOCK。

### 4.5 版本与回收站

- **版本**：写操作（PUT 覆盖已有文件、PATCH、上传会话提交、恢复版本）前，把旧内容移动到 `<data_dir>/versions/<node_id>/<ver_no>`（同卷 rename 零拷贝）；保留策略按用户/全局配置：保留最近 N 个 + 最长 M 天（默认 N=10, M=30d）；创建版本写 `versions` 表 + `changes(op=modified)`。
- **回收站**：DELETE 不再直接删，而是移动/复制到 `<data_dir>/trash/<trash_id>/` 并写 `trash` 表；恢复 = 移动回原路径（冲突改名）；过期清理（默认 30 天，管理员可配）；目录删除整树入回收站，恢复保持子树结构（node_id 保留）。
- **与权限/配额耦合**：回收站/版本列表按原路径权限过滤（只读用户看不到？至少不能恢复）；占用计入配额（可配置）；管理员在 Web 端"回收站"页查看（属于 UI 后续）。
- 数据布局（推荐，data_dir 不在共享根内；若必须同根则用 `.share-data/` 并强制隐藏+拒绝访问）：

```
<data_dir>/
  share-server.db
  versions/<node_id>/<ver_no>
  trash/<trash_id>/...
  uploads/<upload_id>/{meta.json, chunk_0, chunk_1, ...}
```

### 4.6 索引、变更日志与外部改动对账

- **节点索引 `nodes`**：以路径为唯一键（简化与现有 path-based 权限一致），`MOVE` 时在事务内批量重写子树路径、`node_id` 不变；`DELETE` 标软删（回收站）；PUT 新建生成新 `node_id`。外部直写共享目录的文件由 **watcher**（Windows `ReadDirectoryChangesW` / `notify` crate；Linux inotify）发现后 `upsert`（新 node 或更新 etag/size/mtime）并追加 `changes`。
- **对账**：watcher 只做提示，防抖后以 `stat` 确认；定期（默认 30s 或手动 API）轻量扫描纠正遗漏；DB 路径与磁盘不符时以磁盘为准修复索引（记录 warning）。**服务端是元数据权威，但文件系统内容以磁盘为准**。
- **单写入口**：所有写操作统一经 `MutationService`（`put_file / delete / move / copy / mkcol / restore_version / trash_restore`），内部顺序：路径锁 → 权限校验 → FS 操作（临时文件+rename）→ DB 事务（nodes + changes + versions/trash）→ 释放锁 → 广播事件。FS 成功但 DB 失败时记录修复任务（下次对账修正）。
- **变更保留窗口**：`changes` 表默认保留 7 天或 100 万条，超窗清理后客户端游标失效 → 触发 `reset` 全量重拉。

### 4.7 断点续传上传会话

- 适用：ShareClient 写大文件（阈值默认 8MB 或网络不稳定）；第三方标准 WebDAV 客户端（Explorer、Office 等）仍走普通 PUT（服务端继续支持）。
- 流程：`POST /uploads` 预占（校验父目录写权限、配额、返回 chunk_size）→ 并发 `PUT /uploads/{id}?offset=`（每片幂等，服务端记录已收区间位图）→ `POST complete`（校验总大小与 sha256、原子替换目标、写版本与变更）→ 失败可 `GET /uploads/{id}` 查询已收区间续传。
- 边界：目标路径完成时若 404 父目录被删 → 409/410；会话与用户绑定，禁止跨用户提交；临时目录配额隔离；过期清理任务。
- 与 `PATCH` + `X-Update-Range`（dufs 原有）关系：保留给简单顺序追加（dufs 自带能力/第三方工具兼容）；会话协议用于 ShareClient。

### 4.8 安全设计

| 威胁 | 措施 |
| --- | --- |
| 凭据泄漏/无法吊销 | 设备密码（按设备独立、可吊销、只存哈希、可限定 scope 与路径）；access token 短期；管理员可见设备列表 |
| 明文传输 | 客户端补 rustls（`reqwest` TLS 特性 + `tokio-rustls`）；支持自签证书指纹固定（首次连接展示指纹由用户确认，存配置）；服务端 TLS 证书配置与管理入口 |
| 内部文件被下载 | data_dir 拒绝映射；禁止创建保留前缀 `/__web__ /__api__ /__ext__`；DB 不得在共享根（启动校验）；`.share-data` 隐藏 + 拒绝 |
| 路径穿越/别名 | 沿用 `resolve_path`、`resolve_fs_path`、`extract_dest` 的精确匹配与 Windows 非法名/ADS 防护；扩展接口统一走同一解析函数，不允许绕过 |
| XML 攻击 | 限制 body（PROPFIND/PROPPATCH/REPORT ≤ 1MB，属性 ≤ 64KB/项）；禁用 DTD/外部实体（xml-rs 不解析外部实体，需加测试确认 Billion Laughs 限制）；命名空间严格校验 |
| 越权变更泄露 | `S:changes`/`S:events` 按请求用户读权限逐项过滤；`S:stat` 越权路径返回 403 不泄露存在性；共享链接 token 高熵、可设密码/过期/次数 |
| 暴力破解 | 登录/设备注册/共享链接校验限速（按 IP+账号）；锁定策略沿用现状并建议补 |
| 审计 | 扩展方法/控制面写操作统一写 `logs`（新增 `device`/`detail` 可选列或 meta）；强制解锁、版本恢复、清空回收站、共享创建/吊销均记录 |
| 版本/回收站膨胀 | 配额 + 保留策略 + 后台清理；管理员全局上限 |

---

## 5. 数据模型（SQLite 增量）

```sql
CREATE TABLE IF NOT EXISTS schema_meta (version INTEGER NOT NULL);  -- 迁移版本，启动时检查
-- 或沿用现有 meta 表 key='schema_version'

CREATE TABLE IF NOT EXISTS nodes (
  id         TEXT PRIMARY KEY,            -- 稳定 node_id（UUID/ULID）
  path       TEXT NOT NULL UNIQUE,        -- 相对共享根规范化路径（无首尾 /）
  is_dir     INTEGER NOT NULL,
  size       INTEGER NOT NULL DEFAULT 0,
  mtime      INTEGER NOT NULL,            -- 毫秒
  etag       TEXT,
  hash       TEXT,                        -- 懒计算缓存 "sha256:..."
  owner      TEXT,                        -- 创建者用户名/空
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  deleted_at INTEGER                      -- 软删（回收站期间）
);
CREATE INDEX IF NOT EXISTS idx_nodes_path ON nodes(path);

CREATE TABLE IF NOT EXISTS props (
  node_id    TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
  ns         TEXT NOT NULL,
  name       TEXT NOT NULL,
  value      TEXT NOT NULL,               -- XML 文本片段
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (node_id, ns, name)
);

CREATE TABLE IF NOT EXISTS locks (
  token      TEXT PRIMARY KEY,            -- opaquelocktoken 内 UUID 部分
  node_id    TEXT,
  path       TEXT NOT NULL,
  scope      TEXT NOT NULL CHECK(scope IN ('exclusive','shared')),
  depth      TEXT NOT NULL DEFAULT '0' CHECK(depth IN ('0','infinity')),
  owner_xml  TEXT,
  username   TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_locks_path ON locks(path);

CREATE TABLE IF NOT EXISTS changes (
  seq        INTEGER PRIMARY KEY AUTOINCREMENT,
  node_id    TEXT NOT NULL,
  op         TEXT NOT NULL,               -- created|modified|moved|deleted|restored|meta
  path       TEXT NOT NULL,
  old_path   TEXT,
  dir        INTEGER NOT NULL DEFAULT 0,
  etag       TEXT,
  ts         INTEGER NOT NULL,
  username   TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS versions (
  id         TEXT PRIMARY KEY,
  node_id    TEXT NOT NULL,
  no         INTEGER NOT NULL,
  storage    TEXT NOT NULL,               -- 相对 data_dir 的存储路径
  size       INTEGER NOT NULL,
  hash       TEXT,
  mtime      INTEGER NOT NULL,
  created_by TEXT,
  created_at INTEGER NOT NULL,
  comment    TEXT,
  UNIQUE(node_id, no)
);

CREATE TABLE IF NOT EXISTS trash (
  id         TEXT PRIMARY KEY,
  node_id    TEXT,
  orig_path  TEXT NOT NULL,
  kind       TEXT NOT NULL,               -- file|dir
  storage    TEXT NOT NULL,
  size       INTEGER NOT NULL DEFAULT 0,
  deleted_by TEXT,
  deleted_at INTEGER NOT NULL,
  expires_at INTEGER
);

CREATE TABLE IF NOT EXISTS devices (
  id          TEXT PRIMARY KEY,
  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name        TEXT NOT NULL,              -- 设备名（主机名/用户起名）
  secret_hash TEXT NOT NULL,              -- 设备密码哈希（与用户密码同算法）
  scopes      TEXT NOT NULL DEFAULT 'webdav,ext',
  created_at  INTEGER NOT NULL,
  last_used_at INTEGER,
  revoked_at  INTEGER
);

CREATE TABLE IF NOT EXISTS uploads (
  id          TEXT PRIMARY KEY,
  username    TEXT NOT NULL,
  dest_path   TEXT NOT NULL,
  total_size  INTEGER NOT NULL,
  chunk_size  INTEGER NOT NULL,
  sha256      TEXT,
  received    TEXT NOT NULL DEFAULT '[]', -- 已接收区间 JSON [[start,end],...]
  status      TEXT NOT NULL DEFAULT 'open', -- open|completed|aborted|expired
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS shares (
  id           TEXT PRIMARY KEY,
  token        TEXT NOT NULL UNIQUE,
  node_id      TEXT NOT NULL,
  path         TEXT NOT NULL,
  perm         TEXT NOT NULL CHECK(perm IN ('ro','rw')),
  password_hash TEXT,
  max_downloads INTEGER,
  download_count INTEGER NOT NULL DEFAULT 0,
  expires_at   INTEGER,
  created_by   TEXT NOT NULL,
  created_at   INTEGER NOT NULL,
  revoked_at   INTEGER
);

CREATE TABLE IF NOT EXISTS quotas (
  username   TEXT PRIMARY KEY,
  limit_bytes INTEGER NOT NULL DEFAULT 0  -- 0=不限
);

CREATE TABLE IF NOT EXISTS leases (
  id         TEXT PRIMARY KEY,
  username   TEXT NOT NULL,
  device_id  TEXT,
  scope_path TEXT NOT NULL,
  mode       TEXT NOT NULL,               -- read-cache|write-delegation
  expires_at INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
```

迁移：启动时读 `meta.schema_version`，按增量脚本执行；旧库（当前 5 张表）从 v0 → v1 无破坏性变更；索引缺失可由磁盘扫描重建（node_id 变化仅影响客户端缓存，客户端以游标 reset 处理）。

---

## 6. Windows 客户端适配方案（基于 WinFsp 的自研文件系统，不依赖 rclone）

> 术语：**WinFsp** 是第三方开源框架（Windows 版的 FUSE：提供内核驱动 + 用户态接口，安装包里的 `winfsp-2.2.26323.msi`），不是本项目开发的；**"自研"指我们自己在 WinFsp 之上用 Rust 实现文件系统回调与协议客户端**（相当于自己写一个"类 rclone mount"的盘符提供者，内嵌进 ShareClient），不写内核驱动。
>
> 开源选型（Rust 绑定、可借鉴的实现、WebDAV 客户端 crate、许可约束、POC 步骤）见 `docs/winfsp-oss-research.md`。

### 6.0 定位与 rclone 的处置

- **客户端目标形态**：`ShareClient.exe` 内嵌 WinFsp 文件系统（WinFsp 内核驱动 + 用户态 FS 回调），协议直连服务端"标准 WebDAV + 扩展面"；不引入 `rclone.exe`，不需要 `rclone.conf`/`rclone obscure` 等中间层。
- **现状定性**：`clients/windows-winfsp/src/mount.rs` 调 rclone 只是 MVP 阶段验证"盘符挂载可行"的脚手架，不是项目架构的一部分，目标中移除。
- **迁移清理**：安装包不再打包 `rclone.exe`；`config` 去掉 `rclone_pass`；`mount.rs` 替换为 `clients/windows-winfsp/src/fs/`（WinFsp 文件系统）+ `clients/windows-winfsp/src/api/`（协议客户端）+ `clients/windows-winfsp/src/cache/`（元数据/内容缓存）。**WinFsp MSI 保留**——自研 FS 运行在 WinFsp 之上。升级时清理遗留的 `rclone.conf`/`rclone.pid`/`rclone-mount.log` 与仍在运行的旧 rclone 进程。
- 服务端标准面仍必须完整：它既支撑原生 WebClient/Office/第三方零安装接入，也是自研 FS 自身文件 I/O 的基础。

### 6.1 客户端进程架构

```
ShareClient.exe（单进程，托盘 + 可选开机自启）
├─ 本地控制台/反代 127.0.0.1:8678   proxy.rs（浏览器免登录）+ /__client__ API
├─ 认证与配置                       设备密码（DPAPI）；access_token 刷新；capabilities 缓存
├─ 协议客户端                       HTTP/1.1 keep-alive 连接池；标准 WebDAV + REPORT + /__ext__/v1；TLS
├─ 元数据缓存                       本地 SQLite：node_id/path/etag/size/mtime/perms + 同步游标
├─ 内容缓存/写回                     Range 分块缓存（LRU 上限可配）；写缓存 + 回放日志
├─ 事件订阅                         SSE /events（或 REPORT S:changes 长轮询）→ 失效通知 → WinFsp Notify
├─ 锁/租约客户端                    LOCK/UNLOCK 映射；写委托租约（P3）；断线重试
└─ WinFsp 文件系统                  Getattr/Open/ReadDirectory/Create/Read/Write/Flush/Rename/Delete/Setattr/VolumeInfo
```

### 6.2 文件系统回调 → 协议映射

| WinFsp 回调 / 行为 | 协议调用 | 缓存与说明 |
| --- | --- | --- |
| `Getattr` / `Open` | 命中本地元数据缓存直接返回；未命中 `REPORT S:stat`（批量）或 `PROPFIND Depth:0`（带 `S:*`） | 以路径查 node_id；ETag 变化即失效 |
| `ReadDirectory` | 冷启动 `PROPFIND Depth:1`（带 `S:node-id`、`S:permissions`）；之后由 `S:changes` 增量更新本地目录索引 | 不轮询目录；游标 `reset` 时全量重拉 |
| `Create` / `Write` / `Flush` | 小文件/流式：`PUT`（新建带 `If-None-Match: *`，覆盖带 `If-Match`），服务端原子替换；大文件（阈值默认 8MB）：`POST /uploads` 分块会话；mtime 用 `PROPPATCH Win32LastModifiedTime` 或上传参数保留 | 先写本地缓存 → Close/Flush/定时触发上传；失败入重试队列 |
| `Rename` | `MOVE`（`Overwrite` 按 Windows 语义） | 服务端 node_id 不变，仅更新本地路径索引 |
| `SetFileAttributes` / 设置时间 | `PROPPATCH`（`Win32FileAttributes`、`Win32LastModifiedTime` 等） | 只读/删除权由 `S:permissions` 决定，越权直接拒绝 |
| `Delete` | `DELETE`（服务端入回收站）；可选"彻底删除"开关（加扩展头，P2 定） | 回收站恢复走控制面 |
| 共享模式 / 打开冲突 | 本地 share-mode 表 + 跨客户端 `LOCK`/`UNLOCK`（exclusive 写、shared 读） | 映射 `FILE_SHARE_*`；崩溃靠 TTL 或管理员解锁兜底 |
| `Read` | `GET` + `Range`（默认 4MB 块） | 校验 ETag；内容 LRU 缓存 |
| `GetVolumeInfo` | `S:quota-used` / `S:quota-available`（根） | Explorer 驱动器容量条 |
| `ChangeNotify`（Explorer 刷新） | 事件流驱动 → WinFsp `Notify` | 他人改动 ≤1s 出现在资源管理器 |
| 安全描述符/ACL、稀疏文件、EA、ADS、符号链接 | 不支持（`STATUS_NOT_SUPPORTED`）或只读展示 | 不做语义伪装 |
| 脱机可用（P3） | 已缓存内容离线可读；占位文件打开时按需拉取 | 离线写默认仅入队列，见 §6.3 |

### 6.3 缓存与一致性

- **元数据缓存**：SQLite（`cache.db`），记录 `node_id/path/etag/size/mtime/is_dir/perms/本地内容状态`；应用 `S:changes` 事件（按 seq 持久化游标）；`reset=true` 或长期离线后用 `S:stat` 批量校验 + `PROPFIND Depth:1` 全量对账。
- **内容缓存**：`%LOCALAPPDATA%\ShareClient\cache\objects\<node_id>\<etag>\<chunk>`，LRU（默认上限 10GB，可配）；读放大按 Range 块；写缓存落本机临时文件，Flush/Close 后上传。
- **写回与冲突**：只有服务端确认（200/201/204 + 新 ETag）才更新本地并清脏标记；`412`（版本已变）→ 提示"已被他人修改"，可选覆盖/另存副本/放弃；`423`（被锁）→ `STATUS_SHARING_VIOLATION` 或提示占用者；进程崩溃后按回放日志恢复未完成上传。
- **离线**：已缓存内容可离线读；未缓存文件返回 `STATUS_OFFLINE`/明确错误；离线写只进待同步队列、恢复网络后按序回放并逐项提示冲突（若 P3 不做离线写则直接拒写并提示）。

### 6.4 锁、命名与错误码映射

- **锁**：同机多进程用本地 share-mode 拦截；跨客户端用服务端 `LOCK`（写独占/读共享）；写委托租约（P3）减少锁协商往返；客户端每 1/3 TTL 续期，异常退出由 TTL 清理。
- **命名空间**：`\`↔`/`；UTF-8 ↔ UTF-16；非法名（`CON`/`NUL`/尾点尾空格/`\ / : * ? " < > |`）创建时返回 `STATUS_OBJECT_NAME_INVALID`；大小写规则以服务端为准（Windows 语义不敏感，若服务端大小写敏感则大小写改名走"临时名 + MOVE"两步），本地索引按 Windows 不敏感语义加速查找。
- **错误码映射**：

| 服务端 | WinFsp / NTSTATUS | 客户端行为 |
| --- | --- | --- |
| 401（token 过期） | `STATUS_LOGON_FAILURE` | 先 refresh，失败再提示重新登录 |
| 403 | `STATUS_ACCESS_DENIED` | 不重试（只读/无权限路径） |
| 404 / 409（父目录不存在） | `STATUS_OBJECT_NAME_NOT_FOUND` / `STATUS_OBJECT_PATH_NOT_FOUND` | 清理本地索引项 |
| 409（目标已存在 / 目录非空） | `STATUS_OBJECT_NAME_COLLISION` / `STATUS_DIRECTORY_NOT_EMPTY` | 按 Windows 语义返回 |
| 412 | `STATUS_FILE_IS_A_CONFLICT` | 刷新元数据并提示冲突 |
| 423 | `STATUS_SHARING_VIOLATION` | 提示被占用/锁定 |
| 507 | `STATUS_DISK_FULL` | 提示配额不足 |
| 5xx / 网络错误 | `STATUS_IO_DEVICE_ERROR` / `STATUS_NETWORK_UNREACHABLE` | 退避重试 → 判定离线 → 恢复后同步 |

### 6.5 本地代理 / 控制台演进（client/src/proxy.rs、console.html）

- 保留 `127.0.0.1:8678` 免登录反代（改为注入设备密码 Basic）与控制台：首次配置（服务地址/账号/密码 → 注册设备 → DPAPI 存设备密码）、运行状态（挂载点、缓存用量、待同步队列、在线/离线）、重新挂载/卸载、吊销本机设备、历史版本/回收站/共享入口（调 `/__ext__/v1`；托盘菜单直达，Shell 右键扩展 P3 可选）。
- 代理对 `/__ext__/v1/events` 等流式响应禁用超时与缓冲、逐块透传；后续与 FS 共用同一 `hyper` 连接池。
- TLS：统一 `rustls`；`normalize_server` 放行 `https://`；自签证书用 SHA-256 指纹固定（首次连接用户确认、指纹变化拒绝连接），避免全局关闭校验。
- 安装器：继续静默安装内嵌 WinFsp MSI；不再部署 rclone；挂载生命周期随 `ShareClient.exe`，移除 `rclone.pid` 清理逻辑（进程退出即卸载卷）。

### 6.6 原生 WebClient 兼容边界（文档化，非主路径）

- 文件 >50MB 会失败（需客户端侧注册表 `FileSizeLimitInBytes`）。
- HTTP 下 Basic 默认被拒（需注册表 `BasicAuthLevel=2` 或 HTTPS）。
- 不支持自定义属性/扩展（`S:*`、REPORT、控制面无感忽略）。
- 路径长度、并发与性能受限，Office 大文件保存偶发超时；只作临时/零安装访问方式，主推安装 ShareClient。
- 服务端仍须保证该路径可用（§3 合规项），它是"零安装/第三方互操作"的兜底。

### 6.7 移除 rclone 的迁移清单

| 位置 | 改动 |
| --- | --- |
| `clients/windows-winfsp/installer/`、`scripts/prepare_payload.py`、`scripts/build.sh` | 去 rclone.exe 打包与校验；保留 WinFsp MSI |
| `clients/windows-winfsp/src/mount.rs` | 删除 rclone 启动/守护/pid 逻辑，替换为 `fs/`（WinFsp host）+ `api/`（协议客户端）+ `cache/` |
| `clients/windows-winfsp/src/config.rs`、`proxy.rs` | 移除 `rclone_pass`、`find_rclone`、`rclone.conf` 写入；代理改用设备密码；放行 https |
| 升级兼容 | 清理 `%LOCALAPPDATA%\ShareClient\{rclone.conf,rclone.pid,rclone-mount.log}`，结束残留 rclone 进程，盘符以新 FS 重新挂载 |
| `README.md`、`console.html` | 去掉 rclone 说明；卸载步骤改为内置卸载 |

---

## 7. 关键流程

### 7.1 Office 打开、保存、关闭（标准面）

```
Word ──PROPFIND Depth:0 (prop: getetag,lockdiscovery,supportedlock,...)──▶ 200 属性
Word ──LOCK /doc/a.docx (exclusive, write, Timeout)──────────────────▶ 200 Lock-Token + lockdiscovery
Word ──GET /doc/a.docx (If: (<token>))───────────────────────────────▶ 200 内容 + ETag
Word 编辑（写本地临时文件后）
Word ──PUT /doc/a.docx (If: (<token>), If-Match: "etag")─────────────▶ 201/204 + 新 ETag（原子替换，旧版入 versions）
Word ──UNLOCK /doc/a.docx (Lock-Token: <token>)──────────────────────▶ 204
（同时另一客户端 PUT 无 token → 423 Locked；token 但 ETag 过期 → 412）
```

### 7.2 客户端增量同步（扩展面）

```
ShareClient 启动: POST /__ext__/v1/auth/refresh → access_token
                 GET  /__ext__/v1/capabilities   → features/cursor 约定
                 REPORT /  S:changes since=<last> wait=25（或 SSE /events）
   收到 created/modified/moved/deleted + S:stat 批量校验 → 更新本地缓存/闲置刷新 Explorer 视图
   断线/服务端 reset → S:changes since=0 全量重建
```

### 7.3 删除与恢复

```
DELETE /docs/report.docx ──▶ MutationService: 移动至 trash/<id>/ + 写 trash 行 + changes(deleted) + 审计
控制面 GET /__ext__/v1/trash → 列表
POST /__ext__/v1/trash/{id}/restore ──▶ 移回原路径（冲突自动改名）+ changes(restored)
过期清理任务 ──▶ 删除存储 + 删表行
```

### 7.4 分块上传

```
POST /uploads {path,size,sha256} ──▶ {upload_id, chunk_size}
并发 PUT /uploads/{id}?offset=k*chunk ──▶ 204（幂等；记录区间）
POST /uploads/{id}/complete ──▶ 校验大小+sha256 → 原子替换目标 → 版本/变更 → {node_id, etag}
任一步失败 → GET /uploads/{id} 查询已收区间，补传或 DELETE 取消
```

---

## 8. 路线图与验收

| 阶段 | 交付 | 验收标准 |
| --- | --- | --- |
| **P0 服务端合规基线**（优先） | PROPFIND 解析/完整属性、真 LOCK/UNLOCK + `If`、PROPPATCH dead props、COPY 目录/状态码、OPTIONS/Allow/MS-Author-Via、原子 PUT + 保留 mtime、保留前缀与 data_dir 防护；客户端 rustls + 设备凭据注册（`/auth/device`） | litmus（basic/props/copymove/locks）通过；Windows 原生 WebClient 映射盘 + Word 打开/保存/重命名/删除/复制文件夹通过；并发写/断电场景无半成品；设备密码可注册/可吊销 |
| **P1 扩展基础** | `S:*` 属性、`S:stat`、`S:changes` 长轮询 + SSE `/events`、`nodes/props/changes/locks/devices` 表与迁移、配额（属性 + 507）、Web 端设备/配额页 | ShareClient 用设备密码完成 WebDAV + 扩展调用；吊销后立即失效；配额超限返回 507 且 PROPFIND 可见；万级条目增量拉取 p95 < 300ms；外部磁盘改动 ≤1s 进变更流；事件按权限过滤验证 |
| **P2 自研 WinFsp 挂载（替换 rclone）** | `clients/windows-winfsp/src/fs/` WinFsp FS 核心读写（直连标准 WebDAV + 扩展）、元数据/内容缓存、增量刷新、锁/共享模式与错误码映射、写回重试/冲突提示、大文件分块续传；服务端版本/回收站/共享/上传会话；移除 rclone 打包与升级迁移 | 安装包不含 `rclone.exe`；Explorer 中 >50MB/>4GB 文件读写、断网重连、离线读缓存、冲突/占用提示、崩溃恢复通过；删除可在控制台/托盘恢复；版本可回滚；他人改动 ≤1s 反映到 Explorer |
| **P3 体验增强** | 占位文件/脱机可用、租约写委托、Shell 右键扩展（版本/回收站/分享入口）、`S:search`/标签、`S:batch` | 按需拉取与离线场景通过；大目录浏览/搜索延迟达标；内存/句柄/缓存上限稳定 |

**测试矩阵**：litmus（RFC 合规回归）；集成测试（Rust 测试/脚本起真实服务端，覆盖锁、If、COPY、PROPPATCH、REPORT、上传会话、权限过滤）；客户端矩阵 Windows 10/11 × ShareClient（WinFsp 自研挂载）/ Explorer 原生 WebClient / Office / curl；故障注入（杀进程/断网/磁盘满/锁过期）；性能基线（PROPFIND Depth 1 1000 项、S:changes 1 万变更、并发上传）。

**回归风险**：现有 `scripts/ui_test*.mjs` 覆盖的 Web 流程、`/__api__` 行为不得变化；修改 `server.rs` `handle()` 前缀/方法分发需完整跑一遍现有测试。

---

## 9. 待确认决策

| # | 决策点 | 建议 |
| --- | --- | --- |
| D1 | "更复杂的功能"优先级：版本/回收站、增量同步、共享链接、断点续传、权限可视化、标签/搜索，哪些进 P1/P2？ | 按 §8 顺序；若某功能更急可调换但 P0 不跳过 |
| D2 | 自研 WinFsp FS 的推进节奏（rclone 已确定移除，不再是选项）：P2 一次性交付读写核心，还是更早启动独立原型？ | 建议先做 1–2 天 WinFsp 最小原型（挂载 + 列目录 + 读写单文件）验证 WinFsp 回调/驱动/杀软兼容，再按 P2 全量实现；版本/回收站/分享入口 P2 先放控制台/托盘，P3 再做占位与 Shell 集成 |
| D3 | 服务端部署平台：仅 Windows（NTFS）还是也需 Linux？ | 影响 watcher、大小写策略、外部重命名对账、文件锁；本方案按跨平台设计，Windows 优先 |
| D4 | 控制面是否必须走同端口 `/__ext__/v1`（还是独立端口/域名） | 同端口 + 前缀，安全边界靠鉴权与保留前缀防护 |
| D5 | 配额是否计入版本与回收站；各用户配额默认值 | 计入、可配置；默认不限（0） |
| D6 | 原生 WebClient 是否需要正式支持（含一键注册表脚本/文档） | 作为兼容模式提供脚本与文档，不作为主路径 |
| D7 | 是否允许第三方通过 dead properties 存任意命名空间属性（第三方客户端互操作） | 允许但限额；`S:` 命名空间保留给服务端（客户端写入 `S:*` 返回 403） |

---

## 10. 风险

- **锁与并发正确性**：`If` 头解析、共享锁/继承、lock-null 是 WebDAV 最容易出错的区域，需以 litmus 与专项测试兜底；估计占 P0 工作量的大头。
- **自研 WinFsp FS 的工程风险**：文件系统回调（并发、分页、错误码、取消/超时）、元数据与内容缓存一致性、崩溃恢复、杀软/Explorer/Office 兼容是最大不确定性；先用最小原型验证 WinFsp 回调框架与打包链路，再逐步加缓存/锁/分块写，避免一次性大改后难定位问题。
- **索引一致性**：外部直写共享目录、杀进程、回滚操作都可能让 `nodes` 与磁盘漂移；靠"单写入口 + watcher 对账 + 定期校验"三道防线，并允许索引整体重建。
- **数据目录安全**：版本/回收站是明文副本，data_dir 权限、备份与共享根隔离必须在 P1 前完成，避免"删了还能被有读权限的人从 data_dir 直接读"。
- **性能**：`S:hash`、配额统计、大目录 PROPFIND 是热点，坚持懒计算 + 缓存 + 按需返回；自研 FS 的元数据缓存命中率决定体验。
- **兼容回归**：`server.rs` 改动集中在 `handle()` 与 WebDAV 方法分发，必须保留现有 Web API/前端行为与 Windows mini-redirector 特判。

---

## 附：示例交互

**PROPFIND 带扩展属性（请求 / 响应片段）**

```http
PROPFIND /docs/a.docx HTTP/1.1
Depth: 0
Content-Type: application/xml; charset=utf-8

<D:propfind xmlns:D="DAV:" xmlns:S="urn:share:dav:ext:1">
  <D:prop><D:getetag/><S:node-id/><S:permissions/><S:version-count/><S:lock-state/></D:prop>
</D:propfind>
```

```xml
<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:S="urn:share:dav:ext:1">
  <D:response>
    <D:href>/docs/a.docx</D:href>
    <D:propstat>
      <D:prop>
        <D:getetag>"3f9a1c7e2b4d8"</D:getetag>
        <S:node-id>01JD8Y6Q2K7V3M0R9T5W4X2B1C</S:node-id>
        <S:permissions>read write delete</S:permissions>
        <S:version-count>4</S:version-count>
        <S:lock-state>mine</S:lock-state>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
    <D:propstat>
      <D:prop><S:unknown-prop/></D:prop>
      <D:status>HTTP/1.1 404 Not Found</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>
```

**设备登录与事件流（控制面）**

```http
POST /__ext__/v1/auth/device HTTP/1.1
Content-Type: application/json

{"username":"alice","password":"<主密码>","device_name":"DESKTOP-ABC\\alice","scopes":["webdav","ext"]}
```

```json
{"code":0,"msg":"ok","data":{"device_id":"dev_7f3c...","device_secret":"ds_...","access_token":"at_...","expires_in":3600}}
```

```http
GET /__ext__/v1/events?since=1042 HTTP/1.1
Authorization: Bearer at_...
Accept: text/event-stream

event: change
id: 1043
data: {"seq":1043,"op":"created","node":"01J...","path":"/docs/a.docx","etag":"\"...\"","size":2048,"mtime":1734600000,"dir":false}

event: lock
data: {"token":"opaquelocktoken:...","path":"/docs/a.docx","user":"bob","expires_at":1734600600}
```
