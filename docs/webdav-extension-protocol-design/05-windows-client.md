# WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案） — Windows 客户端适配与关键流程

> 所属主文档：[WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案）](../webdav-extension-protocol-design.md)；本文档覆盖 §6–§7。
> 返回主文档导航：[`../webdav-extension-protocol-design.md`](../webdav-extension-protocol-design.md)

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
├─ 本地控制台/反代 127.0.0.1:8678   proxy.rs（浏览器免登录）+ /local API
├─ 认证与配置                       设备密码（DPAPI）；access_token 刷新；capabilities 缓存
├─ 协议客户端                       HTTP/1.1 keep-alive 连接池；标准 WebDAV + REPORT + /.cld/ext/v1；TLS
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

- 保留 `127.0.0.1:8678` 免登录反代（改为注入设备密码 Basic）与控制台：首次配置（服务地址/账号/密码 → 注册设备 → DPAPI 存设备密码）、运行状态（挂载点、缓存用量、待同步队列、在线/离线）、重新挂载/卸载、吊销本机设备、历史版本/回收站/共享入口（调 `/.cld/ext/v1`；托盘菜单直达，Shell 右键扩展 P3 可选）。
- 代理对 `/.cld/ext/v1/events` 等流式响应禁用超时与缓冲、逐块透传；后续与 FS 共用同一 `hyper` 连接池。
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
ShareClient 启动: POST /.cld/ext/v1/auth/refresh → access_token
                 GET  /.cld/ext/v1/capabilities   → features/cursor 约定
                 REPORT /  S:changes since=<last> wait=25（或 SSE /events）
   收到 created/modified/moved/deleted + S:stat 批量校验 → 更新本地缓存/闲置刷新 Explorer 视图
   断线/服务端 reset → S:changes since=0 全量重建
```

### 7.3 删除与恢复

```
DELETE /docs/report.docx ──▶ MutationService: 移动至 trash/<id>/ + 写 trash 行 + changes(deleted) + 审计
控制面 GET /.cld/ext/v1/trash → 列表
POST /.cld/ext/v1/trash/{id}/restore ──▶ 移回原路径（冲突自动改名）+ changes(restored)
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

