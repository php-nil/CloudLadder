# WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案） — 路线图、待确认决策、风险与附录

> 所属主文档：[WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案）](../webdav-extension-protocol-design.md)；本文档覆盖 §8–§10、附录。
> 返回主文档导航：[`../webdav-extension-protocol-design.md`](../webdav-extension-protocol-design.md)

---

## 8. 路线图与验收

| 阶段 | 交付 | 验收标准 |
| --- | --- | --- |
| **P0 服务端合规基线**（优先） | PROPFIND 解析/完整属性、真 LOCK/UNLOCK + `If`、PROPPATCH dead props、COPY 目录/状态码、OPTIONS/Allow/MS-Author-Via、原子 PUT + 保留 mtime、保留前缀与 data_dir 防护；客户端 rustls + 设备凭据注册（`/auth/device`） | litmus（basic/props/copymove/locks）通过；Windows 原生 WebClient 映射盘 + Word 打开/保存/重命名/删除/复制文件夹通过；并发写/断电场景无半成品；设备密码可注册/可吊销 |
| **P1 扩展基础** | `S:*` 属性、`S:stat`、`S:changes` 长轮询 + SSE `/events`、`nodes/props/changes/locks/devices` 表与迁移、配额（属性 + 507）、Web 端设备/配额页 | ShareClient 用设备密码完成 WebDAV + 扩展调用；吊销后立即失效；配额超限返回 507 且 PROPFIND 可见；万级条目增量拉取 p95 < 300ms；外部磁盘改动 ≤1s 进变更流；事件按权限过滤验证 |
| **P2 自研 WinFsp 挂载（替换 rclone）** | `clients/windows-winfsp/src/fs/` WinFsp FS 核心读写（直连标准 WebDAV + 扩展）、元数据/内容缓存、增量刷新、锁/共享模式与错误码映射、写回重试/冲突提示、大文件分块续传；服务端版本/回收站/共享/上传会话；移除 rclone 打包与升级迁移 | 安装包不含 `rclone.exe`；Explorer 中 >50MB/>4GB 文件读写、断网重连、离线读缓存、冲突/占用提示、崩溃恢复通过；删除可在控制台/托盘恢复；版本可回滚；他人改动 ≤1s 反映到 Explorer |
| **P3 体验增强** | 占位文件/脱机可用、租约写委托、Shell 右键扩展（版本/回收站/分享入口）、`S:search`/标签、`S:batch` | 按需拉取与离线场景通过；大目录浏览/搜索延迟达标；内存/句柄/缓存上限稳定 |

**测试矩阵**：litmus（RFC 合规回归）；集成测试（Rust 测试/脚本起真实服务端，覆盖锁、If、COPY、PROPPATCH、REPORT、上传会话、权限过滤）；客户端矩阵 Windows 10/11 × ShareClient（WinFsp 自研挂载）/ Explorer 原生 WebClient / Office / curl；故障注入（杀进程/断网/磁盘满/锁过期）；性能基线（PROPFIND Depth 1 1000 项、S:changes 1 万变更、并发上传）。

**回归风险**：现有 `scripts/ui_test*.mjs` 覆盖的 Web 流程、`/.cld/api` 行为不得变化；修改 `server.rs` `handle()` 前缀/方法分发需完整跑一遍现有测试。

---

## 9. 待确认决策

| # | 决策点 | 建议 |
| --- | --- | --- |
| D1 | "更复杂的功能"优先级：版本/回收站、增量同步、共享链接、断点续传、权限可视化、标签/搜索，哪些进 P1/P2？ | 按 §8 顺序；若某功能更急可调换但 P0 不跳过 |
| D2 | 自研 WinFsp FS 的推进节奏（rclone 已确定移除，不再是选项）：P2 一次性交付读写核心，还是更早启动独立原型？ | 建议先做 1–2 天 WinFsp 最小原型（挂载 + 列目录 + 读写单文件）验证 WinFsp 回调/驱动/杀软兼容，再按 P2 全量实现；版本/回收站/分享入口 P2 先放控制台/托盘，P3 再做占位与 Shell 集成 |
| D3 | 服务端部署平台：仅 Windows（NTFS）还是也需 Linux？ | 影响 watcher、大小写策略、外部重命名对账、文件锁；本方案按跨平台设计，Windows 优先 |
| D4 | 控制面是否必须走同端口 `/.cld/ext/v1`（还是独立端口/域名） | 同端口 + 前缀，安全边界靠鉴权与保留前缀防护 |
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

<D:propfind xmlns:D="DAV:" xmlns:S="urn:cld:dav:ext:1">
  <D:prop><D:getetag/><S:node-id/><S:permissions/><S:version-count/><S:lock-state/></D:prop>
</D:propfind>
```

```xml
<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:S="urn:cld:dav:ext:1">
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
POST /.cld/ext/v1/auth/device HTTP/1.1
Content-Type: application/json

{"username":"alice","password":"<主密码>","device_name":"DESKTOP-ABC\\alice","scopes":["webdav","ext"]}
```

```json
{"code":0,"msg":"ok","data":{"device_id":"dev_7f3c...","device_secret":"ds_...","access_token":"at_...","expires_in":3600}}
```

```http
GET /.cld/ext/v1/events?since=1042 HTTP/1.1
Authorization: Bearer at_...
Accept: text/event-stream

event: change
id: 1043
data: {"seq":1043,"op":"created","node":"01J...","path":"/docs/a.docx","etag":"\"...\"","size":2048,"mtime":1734600000,"dir":false}

event: lock
data: {"token":"opaquelocktoken:...","path":"/docs/a.docx","user":"bob","expires_at":1734600600}
```
