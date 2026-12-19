# WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案） — 标准面完善（P0/P1）

> 所属主文档：[WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案）](../webdav-extension-protocol-design.md)；本文档覆盖 §3。
> 返回主文档导航：[`../webdav-extension-protocol-design.md`](../webdav-extension-protocol-design.md)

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
<D:propfind xmlns:D="DAV:" xmlns:S="urn:cld:dav:ext:1">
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
- 权限：只有对路径有写权限的用户可加锁；管理员可在控制面 `GET /.cld/ext/v1/locks`、`DELETE /.cld/ext/v1/locks/{token}` 强制解锁（记审计日志）。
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
- 暴露：PROPFIND `quota-available-bytes` / `quota-used-bytes`（根及带 `S:quota-*` 的集合）；控制面 `GET /.cld/ext/v1/quota`。
- 执行：PUT/PATCH/COPY/MOVE(跨卷)/上传会话提交/版本创建前预检，超出返回 `507 Insufficient Storage`（WebDAV 语义）或扩展错误码 `E_QUOTA`；目录大小统计异步缓存（变更时增量维护），避免每次 PROPFIND 全盘扫。
- 版本/回收站占用默认计入用户配额可配置（建议计入版本、回收站过期前计入一半或独立配额，评审确认）。

---

