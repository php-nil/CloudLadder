# SMB 体验缺口矩阵（SMB2 ↔ cld-server 公开 HTTP 契约）

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；文中 FS 名 ShareFS / 卷标 SHARE 对应现在的 CldFS / 通云梯，share-server 已统一为 cld-server。
>
> 日期：2026-12-19。配套文档：`docs/smb-oracle-shim.md`（验证工具 smb-oracle）、`docs/webdav-extension-protocol-design.md`（扩展契约草稿，暂缓）、`docs/multi-client-mvp-plan.md`（功能优先路线）。
>
> 用途：回答“**为了做到与 SMB 近似的体验，SMB 的每个语义在现有服务端 HTTP 契约上缺什么**”。每条缺口都有稳定 ID；`gateways/smb`（SMB 网关，原 smb-oracle）在翻译不了的地方会写同名 `gap` 记录（`gaps.jsonl`），回放语料 `tests/corpus/cases.py` 断言其中的关键条目。
>
> 现状（2026-12-20）：M2 功能（回收站/版本/共享/分块上传/配额/设备/变更日志）与 RBAC 已实现；`gateways/smb` 已冻结为测试 oracle，本表继续作为缺口证据与内嵌网关（`server/src/smb/`）的对照基线（见 `docs/smb-oracle-shim.md` §0、§9）。

## 0. 读表说明

- **SMB2 侧**：Windows 资源管理器 / Office 实际会发出的命令、create context、InfoType/Class。
- **现有 HTTP 契约**：服务端目前**已经公开**的能力——标准 WebDAV（GET/HEAD/PUT/DELETE/MKCOL/COPY/MOVE/PROPFIND/OPTIONS/LOCK(伪)/UNLOCK(伪)/PATCH `X-Update-Range`）+ `/.cld/api` JSON + `/.cld/ext/v1` 仅设计未实现。smb-oracle 只用这些公开接口，不读服务端磁盘、不引用 `server/` 内部。
- **oracle 当前处理**：能完整翻译的直接翻译；不能完整翻译的**降级**（仍尽量让 Windows 流程跑通）或**拒绝**（返回真实语义的错误码），并记录 gap 证据，不假装支持。
- **归属**：`M2-#n` = `docs/multi-client-mvp-plan.md` §3 M2 表第 n 项；`ext-*` = `docs/webdav-extension-protocol-design.md` 中对应的扩展面（暂缓，仅作对照）。

## 1. 缺口总表

### 1.1 打开表、共享模式与一致性

| Gap ID | SMB2 侧触发点 | 现有 HTTP 契约 | smb-oracle 当前处理（降级/证据） | 对 Windows/Office 的影响 | 归属 |
| --- | --- | --- | --- | --- | --- |
| **G-OPEN-SHARE** | `CREATE` 的 `DesiredAccess`/`ShareAccess` 冲突；同路径已有 `delete-pending` 句柄；`FILE_DELETE_ON_CLOSE` | 无打开表、无共享模式概念；HTTP 请求彼此独立，PUT/DELETE 立即可见（无 delete-pending 延迟） | 在 oracle 进程内维护 `OpenRegistry` 仲裁：共享模式冲突 → `STATUS_SHARING_VIOLATION`；delete-pending 期间其他打开 → `STATUS_DELETE_PENDING`；最后一个句柄关闭才真正 `DELETE`（`FILE_DELETE_ON_CLOSE` 在 close 时删除）。**服务端/其他 HTTP 客户端不感知** | 同一文件被 Office+资源管理器、或两台机器同时打开时，跨客户端冲突无法被服务端仲裁；服务端在 delete-pending 期间仍可能被 HTTP 客户端读/写 | `ext-locks/opens`（扩展面打开表）；M2-#1/#6 提供版本与变更后可进一步做协调 |
| **G-SHARE-MODE** | `CREATE` 的 `ShareAccess` 组合（读/写/删除共享） | 同上，HTTP 层没有“共享模式”字段可传达 | 与 G-OPEN-SHARE 同一实现（事件统一记为 `G-OPEN-SHARE`）；本 ID 用于描述“共享模式语义本身不存在于契约”，不单独打点 | 无法实现 Windows 语义的“写入者独占/读者共享”协商 | 同上 |
| **G-LEASE** | `CREATE` 的 `RequestedOplockLevel`、create context `RqLs`（lease）、`OPLOCK_BREAK` 通知 | 仅 `ETag`/`Last-Modified`；无租约、无推送通道 | 忽略 oplock/lease 请求，`SMB2Create_Response.OplockLevel=0`（不授予）；记 `G-LEASE` | 客户端不能做本地缓存/延迟写回；服务端也无法在他人改写时主动 break；Explorer 退化为每次直连读写 | `ext-*` 租约（`/.cld/ext/v1` SSE + lease 属性） |
| **G-DURABLE** | create context `DHnQ`/`DH2Q`/`DHnC`（持久/弹性句柄） | 无会话句柄状态（HTTP 每请求独立） | 忽略 context，记 `G-DURABLE`；断线重连后句柄不保留 | 网络闪断时 Office 的“恢复保存”无法复用原句柄，只能重开文件 | `ext-*` 打开表/会话 |
| **G-LOCK-LOCAL** | `LOCK`（字节范围共享/独占锁、unlock） | 无服务端锁；`LOCK`/`UNLOCK` 方法为空实现（返回不透明 token，不阻塞任何请求） | 在 oracle 进程内做真实字节范围仲裁（重叠独占/共享冲突 → `STATUS_LOCK_NOT_GRANTED`；解锁不匹配 → `STATUS_RANGE_NOT_LOCKED`），记 `G-LOCK-LOCAL`。**锁只在 oracle 进程内有效** | Office/WPS 依赖字节范围锁表达“正在编辑”；跨客户端、或经 HTTP 直连的写入不遵守该锁；最后写入者覆盖 | `ext-locks/opens`；M2-#1 版本可兜底找回旧内容 |
| **G-RENAME-HANDLE** | `SET_INFO(FILE_RENAME_INFORMATION)`，且同文件存在其他打开句柄 | `MOVE` 仅按源路径到目标路径执行，无 FileId 概念 | 先 `MOVE`（`Overwrite` 映射 `ReplaceIfExists`）；oracle 把同路径其他记录跟随到新路径（仅限 oracle 进程内）。记录 `G-RENAME-HANDLE` | 其他客户端持有的旧路径句柄可能指向已不存在的路径；跨进程/跨机不保证跟随 | `ext-*` 打开表（句柄随 FileId 迁移） |

### 1.2 数据传输（大文件、局部写）

| Gap ID | SMB2 侧触发点 | 现有 HTTP 契约 | smb-oracle 当前处理（降级/证据） | 对 Windows/Office 的影响 | 归属 |
| --- | --- | --- | --- | --- | --- |
| **G-PARTIAL-WRITE** | `WRITE` 在任意偏移写小段；`FLUSH`；`CLOSE` 刷盘 | 只有整文件 `PUT`，以及 `PATCH` + `X-Update-Range`（append 或 `bytes=start-end` 写入，仅写 offset 起，不支持截断/事务/条件写） | 写打开时把服务端文件整体 `GET` 到本地 spool；`WRITE` 只改 spool；`FLUSH`/`CLOSE` 时**整文件 PUT 回去**；记 `G-PARTIAL-WRITE`。截断（`END_OF_FILE_INFO`）同样在 spool 完成后随整文件 PUT 生效 | 保存大文件时整文件重传（无差分）；服务端没有“部分提交”，中途失败会丢本次全部修改；无并发写合并/租约保护，最后关闭者覆盖 | M2-#3 分块/断点上传、M2-#1 历史版本；`ext-chunked`、`ext-versions` |

### 1.3 元数据、属性与安全

| Gap ID | SMB2 侧触发点 | 现有 HTTP 契约 | smb-oracle 当前处理（降级/证据） | 对 Windows/Office 的影响 | 归属 |
| --- | --- | --- | --- | --- | --- |
| **G-SET-TIMES** | `SET_INFO(FILE_BASIC_INFORMATION)` 的 Creation/LastAccess/LastWrite/ChangeTime | PROPFIND 只给 `getlastmodified`（mtime）；`PROPPATCH` 恒 403（不能改 `Win32*Time`） | 接受调用（non-strict 返回成功）但不持久化，记 `G-SET-TIMES`；`strict` 模式返回 `STATUS_NOT_SUPPORTED` | “保留时间戳的复制/移动”失效；创建/访问时间被占位成 mtime；增量同步难以依赖时间戳 | `ext-props`（扩展属性面，`urn:cld:dav:ext:1`） |
| **G-SET-ATTR** | `CREATE`/`SET_INFO(FILE_BASIC_INFO)` 的 DOS 属性：只读/隐藏/系统/存档 | 服务端不存 DOS 属性；查询只能按“目录 / 普通文件+存档”合成 | 接受但不持久化；记 `G-SET-ATTR`（`CREATE` 与 `SET_INFO` 都会触发）。`strict` 返回 `NOT_SUPPORTED`；读回为 `ATTR_NORMAL|ATTR_ARCHIVE` | 设置“只读/隐藏”后刷新即丢失；Word 的 `~$` 锁文件不隐藏（但文件本体可正常创建/删除） | `ext-props`（或 M2 元数据字段随文件记录） |
| **G-ACL** | `QUERY_INFO`/`SET_INFO` + `SMB2_0_INFO_SECURITY`（安全描述符/ACL）；`ACCESS_*` 信息类 | 服务端有自己的账号/权限模型（`/.cld/api` 用户、Basic 认证、路径权限/只读共享），不暴露为 Windows ACL/SID | 查询与设置安全信息一律 `STATUS_ACCESS_DENIED`，记 `G-ACL`；不做 SID 映射 | 资源管理器的“安全”页签、继承权限、以 ACL 表达的拒绝访问不可用；权限仍由服务端账号/开关在 HTTP 层裁决 | 不计划做 Windows ACL；客户端以服务端权限为准 |
| **G-FS-ATTR** | `QUERY_INFO(FILESYSTEM_ATTRIBUTE_INFO)` | 无对应 HTTP 字段 | 合成占位（`FILE_CASE_PRESERVED_NAMES|FILE_UNICODE_ON_DISK`，名长 255，FS 名 `ShareFS`），记 `G-FS-ATTR` | 大小写敏感/只读卷等标志不反映真实服务端行为（服务端在 Windows 上大小写不敏感解析） | `ext-props` 或 M2 服务端能力声明 |
| **G-SET-{level}** | 其他未识别的 `SET_INFO` 类（如 `FILE_PIPE_*`、`FILE_LINK_*`、`FILE_SUPPORTS_*` 等）；oracle 未实现的在 `QUERY_INFO` 也返回 `NOT_SUPPORTED`/`INVALID_INFO_CLASS` | 无 | 记 `G-SET-0x{level}`；返回 `STATUS_NOT_SUPPORTED`（`query` 侧 compression/object_id/alternate_name 直接 `NOT_SUPPORTED`；`LINK_INFO` 未实现） | 硬链接、压缩、重解析点等 NTFS 特性不可用（多数家用/办公场景不依赖） | 按需，暂不规划 |
| **G-CTX-{name}** | `CREATE` 携带的未知 create context（`MxAc`、`QFid`、`AlSi` 等） | 无对应概念 | 忽略并记 `G-CTX-{name}`（`degraded=false`，仅信息性）；`RqLs`/`DHnQ` 等另有专门 ID | 客户端请求的附加语义（如最大访问、查询 FileId）被忽略，不影响主流程 | 按需 |

### 1.4 目录、通知与容量

| Gap ID | SMB2 侧触发点 | 现有 HTTP 契约 | smb-oracle 当前处理（降级/证据） | 对 Windows/Office 的影响 | 归属 |
| --- | --- | --- | --- | --- | --- |
| **G-DIR-PATTERN** | `QUERY_DIRECTORY` 带 `FileName` 通配模式（`*.txt`、`~$*`），`RETURN_SINGLE_ENTRY`，分页 | `PROPFIND Depth: 1` 一次返回目录全部子项；无谓词、无分页 | 首次 `QUERY_DIRECTORY` 全量 `PROPFIND` 后在 oracle 本地按通配过滤/排序/分页；模式非 `*` 时记 `G-DIR-PATTERN`（Explorer 查 `~$` 锁文件、按类型筛选都会触发） | 大目录每次枚举都全量拉取再过滤；通配/分页在客户端侧完成，无服务端加速 | M2-#6 变更日志配套目录接口；`ext-*` REPORT 分页 |
| **G-CHANGE-NOTIFY** | `CHANGE_NOTIFY`（异步目录/文件变更通知；Explorer 自动刷新、Office 检测外部修改） | 无变更推送/游标接口（`/.cld/api` 有操作日志但不具备游标语义） | 直接返回 `STATUS_NOT_SUPPORTED`，记 `G-CHANGE-NOTIFY` | Explorer 不自动刷新（手动 F5）；Office 感知不到他人修改，仍可能覆盖保存 | M2-#6 变更日志/增量接口 + SSE；`ext-changes` |
| **G-QUOTA** | `QUERY_INFO(FILESYSTEM_SIZE_INFO / FULL_SIZE_INFO)`；`SMB2_0_INFO_QUOTA`（`QUERY`/`SET`） | 无容量/配额接口 | 容量信息返回 **1 TiB 占位**（总量=可用）；配额查询/设置返回 `STATUS_NOT_SUPPORTED`；记 `G-QUOTA` | 资源管理器“磁盘属性”显示的是占位容量；无法按用户/目录限制容量、无法预警 | M2-#4 配额 |
| **G-ADS** | 路径/重命名带 `name:stream`（`Zone.Identifier`、`~$` 附加流等） | 路径中冒号为非法/普通字符，无备用数据流 | 打开/创建/重命名一律 `STATUS_OBJECT_NAME_NOT_FOUND`，记 `G-ADS` | 从浏览器下载的文件“解除锁定”流无法保存（不影响正文读写）；依赖 ADS 的备份/杀软元数据不可用 | 不计划支持（可考虑显式拒绝并给出可读提示） |

### 1.5 无需 gap 的映射（已可完整翻译）

以下 SMB2 语义在现有公开 HTTP 契约上**无损**，oracle 不记 gap，回放语料直接断言：

| SMB2 语义 | HTTP 翻译 |
| --- | --- |
| `NEGOTIATE` / `SESSION_SETUP`(NTLMv2) / `TREE_CONNECT` / `TREE_DISCONNECT` / `LOGOFF` / `ECHO` | 沿用 impacket 骨架；登录凭据由 oracle 校验（默认 `admin/admin123`），上游 WebDAV 用 Basic |
| `CREATE`（目录/文件打开、`FILE_CREATE`/`OPEN`/`OPEN_IF`/`OVERWRITE`/`OVERWRITE_IF`/`SUPERSEDE`） | `PROPFIND Depth: 0` 判存在/类型；新建文件 `PUT` 空；目录 `MKCOL`；覆盖/截断 `PUT` 空后写 spool |
| `CLOSE`（含 delete-pending 与 `FILE_DELETE_ON_CLOSE`） | 脏则整文件 `PUT`；待删则 `DELETE`（目录非空先查子项 → `STATUS_DIRECTORY_NOT_EMPTY`） |
| `READ` | 读打开：spool 读；只读/无写打开：`GET Range` |
| `WRITE` / `FLUSH` | 写 spool / 整文件 `PUT`（降级点见 G-PARTIAL-WRITE） |
| `QUERY_DIRECTORY`（`FileDirectoryInformation` 0x1、`Full` 0x2、`Both` 0x3、`Names` 0xC、`IdFull` 0x26、`IdBoth` 0x25） | `PROPFIND Depth: 1` 解析条目，按 SMB2 结构编码 |
| `QUERY_INFO(FILE)`：`BASIC` 0x4、`STANDARD` 0x5、`INTERNAL` 0x6、`EA` 0x7、`ACCESS` 0x8、`NAME` 0x9、`ALL` 0x12、`NETWORK_OPEN` 0x22、`ATTRIBUTE_TAG` 0x23、`POSITION` 0xE、`MODE` 0x10、`ALIGNMENT` 0x11、`STREAM` 0x16 | 由 `stat`（大小/mtime/类型/名称）合成；时间统一取 mtime、属性为目录或 `NORMAL|ARCHIVE`、无 EA/流 |
| `QUERY_INFO(FILESYSTEM)`：`VOLUME` 0x1、`SIZE` 0x3、`DEVICE` 0x4、`ATTRIBUTE` 0x5、`FULL_SIZE` 0x7、`SECTOR_SIZE` 0xB | 卷标 `SHARE` / FS 名 `ShareFS` / 设备为磁盘 / 扇区 512；容量占位（见 G-QUOTA）、属性占位（见 G-FS-ATTR） |
| `SET_INFO(FILE)`：`DISPOSITION` 0xD、`END_OF_FILE` 0x14、`RENAME` 0xA（`ReplaceIfExists` → `Overwrite`）、`ALLOCATION` 0x13、`POSITION` 0xE、`MODE` 0x10、`ACCESS` 0x8、`ALIGNMENT` 0x11 | 分别映射 delete-pending、spool 截断、`MOVE`、忽略（客户端自维护的建议值/模式位） |
| `LOCK` / `UNLOCK` | oracle 进程内锁表仲裁（见 G-LOCK-LOCAL） |
| 目录创建/删除、文件删除、移动/改名 | `MKCOL` / `PROPFIND Depth:1` 判空后 `DELETE` / `DELETE` / `MOVE Overwrite` |

### 1.6 未 hook 或明确不做的 SMB2 命令（范围裁剪）

- `IOCTL`、`OPLOCK_BREAK`、`CHANGE_NOTIFY`（已 hook 返回不支持）、`CANCEL`、`EOF`/`ECHO`（沿用 impacket）、`SESSION_SETUP` 重新认证/Kerberos、`SMB1`、命名管道/`IPC$` 业务请求。
- 不做：`SMB3` 加密/签名强制（impacket 骨架仅保留其默认行为）、多通道、持久句柄、SMB Direct、压缩、影子复制（VSS）——这些超出“验证 Windows 常规文件体验一致性”的目标。

## 2. 缺口与扩展项/路线对照

| Gap ID | 若要做进服务端，最小功能 | 对应 M2 / 扩展草稿 |
| --- | --- | --- |
| G-OPEN-SHARE / G-SHARE-MODE / G-DURABLE / G-RENAME-HANDLE | 服务端打开表（session/open/FileId）+ 共享模式仲裁 + delete-pending 延迟删除 | 扩展草稿 `/.cld/ext/v1` 打开表、租约；M2-#1 回收站（删除先入回收站，天然缓解误覆盖） |
| G-LEASE | 租约表 + 变更时 break 通知（SSE/长轮询） | `ext-leases`、M2-#6 变更日志/事件流 |
| G-PARTIAL-WRITE | 分块/断点上传、可指定偏移的写入或事务性合并、版本快照 | M2-#3、M2-#1；扩展草稿 `ext-chunked`、`ext-versions` |
| G-LOCK-LOCAL | 服务端字节范围锁（跨客户端仲裁，可选由 HTTP 客户端显式声明） | `ext-locks` |
| G-SET-TIMES / G-SET-ATTR / G-FS-ATTR | 文件元数据字段（时间戳、DOS 属性）+ 可写 PROPPATCH 或 JSON 属性接口 | `ext-props`（`urn:cld:dav:ext:1`）；M2 元数据随文件记录 |
| G-CHANGE-NOTIFY / G-DIR-PATTERN | 变更游标接口 + 服务端通配/分页列举 | M2-#6；`ext-changes`、REPORT 分页 |
| G-QUOTA | 按用户/目录容量上限与用量统计 | M2-#4 |
| G-ACL | 不做 Windows ACL；以服务端账号/权限模型为准 | —（`ext-*` 不映射 SID） |
| G-ADS / G-SET-{level} / G-CTX-{name} | 暂不规划（保持拒绝/忽略并在日志中可见） | — |

## 3. 证据如何产生

```bash
# 1) 启动测试用 cld-server（示例，端口 5011；详见 docs/install-deploy.md）
dist/cld-server.exe <共享目录> -b 127.0.0.1 -p 5011 --db <db> \
  --admin-password admin123

# 2) 回放语料（会启动进程内 SMB 网关翻译层，12 条 Windows 场景用例）
#    在仓库根目录：
gateways/smb/.venv/Scripts/python.exe tests/corpus/run_corpus.py --upstream http://127.0.0.1:5011 \
  --gap-log gaps.jsonl --report report.json

# 3) 直接看 gap 证据（每条 = gap id / 触发操作 / 路径 / 说明）
cat gaps.jsonl
```

回放语料目前覆盖并断言触发的缺口：`G-PARTIAL-WRITE`、`G-SET-ATTR`、`G-RENAME-HANDLE`、`G-OPEN-SHARE`、`G-DIR-PATTERN`、`G-LOCK-LOCAL`、`G-ADS`；其余条目（`G-LEASE`、`G-DURABLE`、`G-ACL`、`G-QUOTA`、`G-CHANGE-NOTIFY`、`G-FS-ATTR` 等）已实现打点/返回语义，可由带 lease context 的客户端、`QUERY_INFO(SECURITY/QUOTA/FILESYSTEM)`、`CHANGE_NOTIFY` 等请求触发（见 `gateways/smb/README.md` 的“手动触发”一节与 `docs/smb-oracle-shim.md` §5.6）。
