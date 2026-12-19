# WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案） — 扩展层设计

> 所属主文档：[WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案）](../webdav-extension-protocol-design.md)；本文档覆盖 §4。
> 返回主文档导航：[`../webdav-extension-protocol-design.md`](../webdav-extension-protocol-design.md)

---

## 4. 扩展层设计

### 4.1 扩展属性（命名空间 `urn:cld:dav:ext:1`，XML 前缀 `S:`）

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
<D:report xmlns:D="DAV:" xmlns:S="urn:cld:dav:ext:1">
  <S:changes since="1042" limit="500" wait="25"/>
</D:report>
```

```xml
<?xml version="1.0" encoding="utf-8"?>
<S:changes xmlns:S="urn:cld:dav:ext:1" cursor="1543" more="true" reset="false">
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
<D:report xmlns:D="DAV:" xmlns:S="urn:cld:dav:ext:1">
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

### 4.3 JSON 控制面 `/.cld/ext/v1/`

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
| 内部文件被下载 | data_dir 拒绝映射；禁止创建保留根 `/.cld`（含 `web`/`api`/`share`/`ext`/`health` 命名空间）；DB 不得在共享根（启动校验）；`.share-data` 隐藏 + 拒绝 |
| 路径穿越/别名 | 沿用 `resolve_path`、`resolve_fs_path`、`extract_dest` 的精确匹配与 Windows 非法名/ADS 防护；扩展接口统一走同一解析函数，不允许绕过 |
| XML 攻击 | 限制 body（PROPFIND/PROPPATCH/REPORT ≤ 1MB，属性 ≤ 64KB/项）；禁用 DTD/外部实体（xml-rs 不解析外部实体，需加测试确认 Billion Laughs 限制）；命名空间严格校验 |
| 越权变更泄露 | `S:changes`/`S:events` 按请求用户读权限逐项过滤；`S:stat` 越权路径返回 403 不泄露存在性；共享链接 token 高熵、可设密码/过期/次数 |
| 暴力破解 | 登录/设备注册/共享链接校验限速（按 IP+账号）；锁定策略沿用现状并建议补 |
| 审计 | 扩展方法/控制面写操作统一写 `logs`（新增 `device`/`detail` 可选列或 meta）；强制解锁、版本恢复、清空回收站、共享创建/吊销均记录 |
| 版本/回收站膨胀 | 配额 + 保留策略 + 后台清理；管理员全局上限 |

---

