# 类 NAS 扩展可行性评估与数据层专题

> 日期：2026-12-20。状态：评估 / 决策记录；**版本存储对象库（§6，schema v5）与数据层两批改造（§4.4，schema v6）已拍板并实施，其余为评估未实施**。
> 范围：基于当前 `server/` 架构评估向「类 NAS 系统（不关注硬件维护）」扩展的可行性；重点回答数据层抗压、是否分库、全文索引选型。
> 已拍板：Web 体验继续 Budding；版本存储采用 `data-dir` 内对象库 CAS + 引用计数（§6）；数据层暂不分库（§4.5）。
> 与 `docs/multi-client-mvp-plan.md`（单服务端 + 多客户端 + 先功能后协议）一致，不改变 `AGENTS.md` §4.4 的边界约束。

## 1. 结论摘要

- **可行**：当前「服务端唯一裁决 + `FileService` 单出口 + SQLite 元数据 + 文件系统存内容 + 多接入形态」就是 NAS 文件内核的雏形；回收站/版本/配额/分享/分块/变更游标/RBAC 已落地，新增文件能力多为在既有层加表、钩子、API 与页面。
- **数据层短期够用，不需要分库**：家庭/小团队（数十用户、十万级文件）量级下瓶颈不在 SQLite 引擎，而在当前实现形态（单连接 `Mutex` 串行所有读写、DB 调用占用 tokio worker、若干全表扫描查询、日志/变更表只增不减）。先做连接池读写分离 + 查询/索引/表治理（§4.4）即可放大一个量级；拆多个 SQLite 的「分库」收益低且破坏全局语义，**不采用**；真到上限应迁 PostgreSQL（§4.5）。
- **全文索引首选 SQLite FTS5（同库派生表）**：中文用 trigram 或应用层预分词，先做小样评测再定；不引入外部搜索服务；Tantivy 仅作规模/内容全文阶段的候选（§5）。
- **Web 继续 Budding**：相册、媒体等富交互以 Budding 渲染器/组件方式增强，不新建独立 SPA 客户端（§7）。

## 2. 可行的依据：现有内核可直接复用

| 现有能力 | 当前位置 | 对类 NAS 扩展的含义 |
| --- | --- | --- |
| 写入/删除/移动/建目录唯一出口 | `server/src/file_service/`（入口 `file_service.rs`，`StagedWrite`、`FileService` 全局写锁；对象库与维护另见 `objects.rs` / `maintenance.rs`） | 任何入口（WebDAV、JSON API、分享链接、分块合并、版本恢复、内嵌 SMB）自动共享版本、回收站、配额、归属、变更日志；新功能挂这里即全协议生效 |
| 变更游标 | `changes` 表 + `GET /.cld/api/changes`；`cld-cli sync pull` 已在消费 | 同步、索引、后台任务的事件来源 |
| 权限 | RBAC（schema v4，`effective_perms` 唯一入口，`ArcSwap` 权限树热更新） | 检索/缩略图/统计结果的服务端过滤直接复用，不另做一套 |
| 多接入 | WebDAV、内嵌 SMB（默认关）、内置 Web、WinFsp 盘符、CLI | 多端零重复实现，新协议/新入口可作为客户端或网关叠加 |
| 已有文件功能 | 回收站、历史版本（全量快照）、配额（目录/用户）、分享链接（只读/读写/密码/过期/次数）、分块续传、设备令牌/会话、访问日志 | 「多版本等常用功能」是补强而非从零做 |

## 3. 能力差距分档

### 3.1 平滑扩展（现状架构内：加表 + 服务方法 + API + 页面）

- 全文搜索（文件名/路径/标签/备注，v2 可选文本内容）。
- 缩略图与媒体元数据（后台任务生成，存派生缓存目录，可重建）。
- 常驻后台任务器：现仅有启动时 `startup_maintenance` 与写入/删除时即时裁剪；统一承载索引、缩略图、日志/变更清理、过期会话/上传/分享清理。
- 审计流水：区分管理操作（角色/用户/配额/分享/权限变更），当前仅 `log::info!` 与访问日志。
- 标签/收藏/最近打开/投递箱（免登录上传）。
- 文件只读/锁定属性（WebDAV LOCK 已有；统一收口到 `FileService`）。

### 3.2 内核升级（触及现有假设，需立项决策）

- 版本存储模型（§6，已拍板并实施对象库 CAS；剩余优化见 §6.2 差异）。
- 数据层并发形态（§4.4）。
- 大文件客户端：WinFsp 客户端已改为 1 MiB 块级 Range 懒加载 + 本地 spool 脏块、close 时 ≤8 MiB `PUT` / >8 MiB 分块上传（2026-12-25，原 D5 的整文件内存占用已缓解；保存写回仍整文件，未修改块经 Range 回读，块级增量上传待与版本对象协同）。
- 双向同步：现只有 `sync pull` 单向；需上传回写、冲突策略、离线队列。
- 内嵌 SMB 产品化：现为功能验证级子集（缺口见 `docs/smb-gap-matrix.md`：LEASE/DURABLE/OPEN-SHARE/LOCK/CHANGE-NOTIFY 等）。

### 3.3 边界之外（不进 `server/` 内核）

应用中心/容器、RAID/存储池/SMART（硬件维护不关注）；外网穿透/DDNS/中继（部署层或 `gateways/`）；在线协同编辑（另一套 OT/CRDT 与权限模型）。

## 4. 数据层压力评估（重点）

### 4.1 改造前基线（代码事实，2026-12-20；第一批改造结果见 §4.4 末尾）

- **单连接串行**：`Store { conn: Arc<Mutex<Connection>> }`（拆分前的 `store.rs`）。打开时仅 `PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON`；未设 `busy_timeout`、`synchronous`、`cache_size`。全部 `Store` 方法同步执行，调用点直接位于 async 路由（占用 tokio worker 线程）；未见以 `spawn_blocking` 包裹 DB 调用。
- **每请求鉴权查库**：Cookie/Bearer → `get_session`（SELECT `sessions`）；设备令牌 → 查 `devices`；Basic → `verify_password`（查 `users` 后释放锁，再算 sha512-crypt）。权限树本身在内存（`ArcSwap`），不查库。
- **访问日志落库**：`server.rs::call` 在响应后同步 `store.add_log` 插 `logs`。已跳过 `/web` 静态资源、API 非写请求、根路径 GET；其余文件下载/上传/WebDAV/PROPFIND/分享访问都会写一行。
- **写路径全局串行**：`FileService.lock` 为全局 `tokio::sync::Mutex<()>`。`StagedWrite::finish` 在锁内依次执行：配额校验（`list_quotas` + `file_owner_usage` / `file_usage_under`）→ 旧内容快照（`snapshot_existing_locked`：`fs::copy` 整文件 + `sha256_file_async`）→ `insert_version` → `prune_versions` → rename → `set_owner_locked` → `add_change`。多个 `Store` 调用各自短暂加锁，**不在同一 DB 事务内**。
- **事务边界**：仅用户/角色/版本插入等少数方法用 `unchecked_transaction`；`StagedWrite` 的多步 DB 写入不是单一事务（靠 `FileService` 全局锁串行；进程崩溃时可能部分落库）。
- **已有高成本查询**：
  - `file_usage_under`：`substr(path, 1, length(?1) + 1) = ?1 || '/'`，表达式无法走 `file_owners` 主键索引 → 全表 SUM；且每次写入在配额判断中对**每个目录配额**各执行一次。
  - `list_logs`：每次 `COUNT(*)`（带过滤条件扫表）+ `ORDER BY id DESC LIMIT/OFFSET`；`idx_logs_ts` 对按 `username`/`method` 过滤帮助有限。
  - `logs`、`changes` 只增不减，无裁剪。
- **增长点**：`logs`（每请求一行）、`changes`（每次写操作一行）、`versions`（每次覆盖一行 + blob 文件）、`file_owners`（每文件一行）；`sessions`/`devices` 规模小。

### 4.2 主要风险（按优先级）

1. **锁 + runtime 线程占用**：一个慢查询（日志 `COUNT(*)`、全表 `SUM`、大表扫描）持 `Mutex` 期间，所有请求的鉴权 `get_session` 也要排队，并占用 tokio worker 线程 → 并发越高越可能整体停顿。这是当前最现实的抗压瓶颈，比 SQLite 引擎吞吐更靠前。
2. **写放大与全局写锁**：每次覆盖写 = 旧文件整份 copy + sha256 + 多个 DB 语句，全在全局锁内；大文件或高频小文件写入会串行化所有写入。
3. **fsync 节拍**：WAL 默认 `synchronous=FULL`，每次提交 fsync；Windows 上单事务常见毫秒级 → 写吞吐受单连接与提交节拍限制。
4. **无界增长表**：`logs`/`changes` 不清理 → 查询变慢、库文件膨胀、备份/checkpoint/VACUUM 变贵。
5. **备份与恢复缺失**：SQLite 在线备份、blob（`versions/`、`recycle/`）与共享目录一致性无工具。

> 以上为代码静态分析；量级估算非实测，实施前用 `tests/` 压测脚本实测（建议场景：并发 GET 下载、并发小文件 PUT、PROPFIND 列目录、并发 `changes` 轮询、日志页翻页、搜索）。

### 4.3 量级判断（估算，需压测确认）

| 场景 | 当前形态预期 | 建议动作 |
| --- | --- | --- |
| 家庭/小团队（≤20 人、十人级并发、万级文件） | 完全够用；写入耗时为磁盘 IO 主导，DB 不构成瓶颈 | 不需要分库/换库；按 §4.4 做 1–3 即可 |
| 团队（50–200 人，批量小文件同步 + 并发列表） | `logs` 写入与 `get_session` 竞争明显；慢查询持锁风险上升 | 先完成 §4.4 的 1–3，再压测定容量 |
| 百人以上持续高写、百万文件、或多实例/HA | SQLite 单写者模型成为上限 | 迁 PostgreSQL（§4.5） |

### 4.4 抗压改造顺序（均在现有架构内）

1. **DB 访问不阻塞 runtime + 读写分离**：`Store` 拆为 1 个写连接 + N 个读连接（WAL 下读不阻塞写、写不阻塞读），每连接设 `busy_timeout`；DB 调用经 `spawn_blocking` 或专用 DB 线程/有界队列；保持 `Store` 对外方法签名，调用点改动最小（连接池可用 `r2d2_sqlite` 或自建「单写 + 读池」）。
2. **查询与索引**：`file_usage_under` 改可走主键的范围查询（`path >= dir||'/' AND path < dir||'0'`），或维护目录用量汇总表；`logs` 加复合索引并改 keyset 分页、去掉每页 `COUNT(*)`（或缓存近似总数）；禁止锁内全表扫描。
3. **表治理**：`logs` 与 `changes` 设保留窗口（配置项，后台任务器清理/归档）；`changes` 裁剪须保留最低游标窗口，超窗客户端返回「游标过期，需全量重扫」；评估 `wal_autocheckpoint`、`PRAGMA optimize`、`auto_vacuum=incremental`/按需 `VACUUM`。
4. **热路径降频**：会话解析加短 TTL 内存缓存（吊销/改密/删用户时失效，`Store` 写方法统一清）；Basic 每请求 sha512-crypt 成本高——客户端优先 Bearer/设备令牌，服务端可缓存校验结果（按密码哈希版本失效）；访问日志改为有界异步队列批量插入（崩溃最多丢最近若干条日志）。
5. **PRAGMA 调优**：评估 `synchronous=NORMAL` 的取舍（WAL 下断电可能丢最近事务但不损坏库，默认保持 FULL 或做成配置项）；`cache_size`、`temp_store=MEMORY` 小调；持久性/内存取舍在文档写明。
6. **可观测与压测**：DB 耗时/锁等待指标（或最小基准脚本），先量化再扩容。

**第一批落地（2026-12-20，schema v6，已实施）**

- 已做 ①：`Store` = 单写连接（`writer()`）+ 只读连接池（`reader()`，上限 8 空闲，`SQLITE_OPEN_READ_ONLY` 打开失败退回写连接）；所有连接 `busy_timeout=5s`。读请求不再与写互斥；只读连接拒绝写入，误用会立刻报错。
- 已做 ②：`file_usage_under` 改 `path` 主键范围扫描（`path = dir OR (path >= dir+"/" AND path < dir+"0")`，单测用 `EXPLAIN QUERY PLAN` 断言命中索引且非全表扫）；`list_logs` 动态拼接过滤条件命中 v6 新索引 `idx_logs_user_id(username, id DESC)` / `idx_logs_method_id(method, id DESC)`，不再用 `?1='' OR col=?1`。
- 已做 ③：`[retention]` 新增 `log-retain-days` / `change-retain-days`（默认 90，0 = 永久）；`FileService` 拆出 `maintenance_pass_locked`，`startup_maintenance` 与常驻 `periodic_maintenance`（`main.rs` 每小时定时任务，`MissedTickBehavior::Delay`）共用；`changes` 同名裁剪在同事务推进 `meta.changes_purged_seq`，`latest_change_seq` 取 `MAX(seq)` 与水位较大值（裁剪后水位不回退）；`GET /.cld/api/changes` 对 `cursor < changes_purged_seq` 返回 `expired:true` 与水位，`cld-cli sync pull` 自动改走全量重扫（JSON 增加 `cursor_expired`），`cld-cli changes` 输出提示。
- 未做（后续）：DB 调用仍未 `spawn_blocking`/专用 DB 线程（保持同步调用，读路径已不与写互斥）；`list_logs` 每页 `COUNT(*)` 未去掉（过滤分支已走索引）；访问日志未改有界异步批量插入；会话/Basic 校验未加短 TTL 缓存；`synchronous`/`cache_size` 未调；无耗时/锁等待指标与压测脚本。（以上均已由第二批处理，见下。）
- 验证：服务端 108 单元 + 1 集成全过（新增读写分离、范围查询执行计划、日志过滤/裁剪、变更水位幂等、周期维护裁剪等单测）；`smoke-cli.ps1` 78 项、`test-installer.ps1` 31 项通过；手工端到端（隔离服务端 + CLI）验证日志/变更裁剪、`changes` 返回 `expired:true`、`sync pull` 两次连续过期均自动全量重扫且恢复增量。

**第二批落地（2026-12-20，schema 仍为 v6，已实施）**

- **DB 调用脱离 runtime**：新增 `Store::blocking(|s| ...)`（`tokio::task::spawn_blocking`，持有 `Store` clone、闭包 `Send + 'static`，panic 透传；累计 `blocking_calls`/`blocking_micros`）。所有 `/.cld/api/*`（文件、管理、M2）、公开分享、会话/Basic/设备令牌鉴权、`FileService::record_change`、`StagedWrite::finish` 的配额校验、SMB 覆盖写变更记录均经 `blocking`；`session.rs` 的 `current_user`/`session_user_from_headers`/`basic_user`/`device_basic_user` 与 `auth::refresh_auth` 改为 async。**残留**：`FileService` 历史快照/版本/回收站/归属等写锁内 `Store` 调用仍为同步执行（写路径本身由全局写锁串行且单次耗时短，未逐项搬入 blocking，列为后续优化）。
- **日志分页去 `COUNT(*)` + 键集分页**：`LogCountCache` 按 `(username, method)` 缓存总数 15s（上限 64），批量插入时对已缓存键增量修正，裁剪/删除时清空；页码模式改用缓存总数。新增键集模式 `GET /.cld/api/admin/logs?before_id=<id>`（`before_id` 存在即为键集模式：空值 = 第一页，数字 = `id < before_id`，`ORDER BY id DESC LIMIT pageSize+1`，返回 `{items,total,pageSize,next_before_id,has_more}`）；不传 `before_id` 保持旧 `page` 响应，Web 日志页不变。
- **访问日志有界异步批量**：`AccessLogQueue`（`std::sync::mpsc::sync_channel(4096)` + 专用线程 `cld-access-log`）；请求路径只 `try_send`，队满则丢弃并计 `dropped`；写线程 `recv_timeout(100ms)` 攒批（单批最多 256 条）在一个事务内 prepared insert，成功后更新 `LogCountCache`；通道关闭（进程退出）时刷完剩余条目。**取舍**：崩溃最多丢队列内/最近一个未落库批次；日志入库最多约 100ms 延迟（测试轮询等待），队列容量与批大小见指标。
- **鉴权短 TTL 缓存**：`Store::AuthCache` 缓存会话解析、设备令牌解析与密码校验结果（正结果 TTL 30s、负结果 5s、上限 1024，满则整体清空）；所有鉴权相关写操作（用户/角色/成员/用户角色/会话/设备令牌的创建、修改、删除、吊销）提交后调用 `invalidate_auth_cache()` 整体失效。WebDAV Basic 的 sha512-crypt 校验结果按 `(用户名, 密码 sha256, 存储密码哈希)` 缓存 60s（上限 1024；改密后存储哈希变化自然失配）。设备令牌 `last_seen_at` 写库节流为最多每 60s 一次。**取舍**：缓存只在本进程显式失效；单实例下注销/改密/删用户立即生效，多实例共享同一数据库时其他实例最多滞后 TTL，当前部署模型为单实例。
- **PRAGMA 调优可配置**：新增 `[storage]`：`synchronous = "full"`（默认；`normal` 在 WAL 下更快但断电可能丢最近事务，不损坏库）、`cache-size-kib = 4096`（每连接，0 = SQLite 默认；只读连接池每个连接各占一份）、`temp-store = "memory"`（默认；`file` 省内存）。写连接打开与只读连接每次新建时应用；未知键拒绝启动。周期维护末尾执行 `PRAGMA optimize`；默认值保持持久性优先（`full`），不改变现有数据安全语义。
- **指标与压测**：新增管理员接口 `GET /.cld/api/admin/metrics`，返回 `{db, basic_hash_cache, access_log, pragma}`：DB 阻塞调用次数/耗时、写锁获取次数/等待总耗时/最大等待、只读连接借出/等待/新建数、会话/设备/密码缓存命中与未命中；Basic 哈希缓存命中；日志队列容量/批上限/刷写间隔/入队/丢弃/批数/写入行数；当前 PRAGMA 设置。新增 `tests/bench-http.py`（仅标准库）：并发压测 `get`/`put`/`propfind`/`changes`/`logs`，输出请求数/错误/rps/p50/p95/p99 与服务端指标增量（前后快照差值），自动创建并清理压测临时目录，支持 `--json`。
- **验证**：服务端 `cargo test --release` **114 单元 + 2 集成**（新增 `server/tests/data_layer_api.rs`：异步日志落库、页码与键集分页无重叠无遗漏、过滤键集、`admin/metrics` 增量与默认 PRAGMA、登录→`/me`→注销后同 Cookie 立即 401 与缓存命中）全过；隔离服务端实测 `tests/bench-http.py`（4 并发×1.5s 五场景，零错误，指标增量正常）；`bash scripts/build.sh`、`tests/smoke-cli.ps1`、`tests/test-installer.ps1` 全过。

### 4.5 是否分库

- **不分库（不拆多个 SQLite 文件）**。理由：全局语义天然跨目录/跨用户——配额、变更游标、审计、回收站、版本、用户/角色都在一个库；拆库需要跨库聚合、无跨库事务、游标拼接，复杂度远超收益；SQLite 单写本质不变，分库只是把写分散到多个文件（仅「多租户/多共享根隔离」这类场景有意义，当前单共享根 + 单管理员模型用不上）。
- **到上限时迁 PostgreSQL，而不是分 SQLite**：`Store` 已集中封装（存储层唯一入口），迁移面可控，但需处理：async 驱动（`tokio-postgres`/`sqlx`）、SQL 方言与占位符、`StagedWrite` 元数据部分事务化、配置切换与迁移工具。触发信号：持续写锁等待/延迟上升、需要多实例/HA、单库元数据 > 数十 GB 或百万级表影响维护。届时先出设计文档再动手。

## 5. 全文索引方案

### 5.1 边界

- v1 检索范围：文件名、路径、标签、备注、分享名（元数据）；文本内容全文为 v2 可选（编码检测已有 `content_inspector` 依赖，需大小/类型限制）。
- 权限过滤在服务端结果集上进行（复用 `effective_perms`/权限树），索引层不存权限。
- 索引是派生数据：以 SQLite + 文件系统为事实源，可全量重建；增量更新挂 `FileService`（put/delete/move/rename/restore/mkdir）与后台巡检。

### 5.2 候选对比

| 方案 | 中文效果 | 部署/运维 | 一致性 | 适用 |
| --- | --- | --- | --- | --- |
| **SQLite FTS5 + trigram** | 3 字符子串索引，中文友好（≥3 字；1–2 字回退前缀/LIKE）；无需词典 | 同库同文件，零新增服务；索引约为文本 2–4 倍 | 与主库同事务（最好） | **首选 v1**；实现前用单测/`PRAGMA compile_options` 确认 bundled rusqlite 启用 FTS5 且 SQLite ≥3.34 |
| **FTS5 + 应用层预分词（jieba-rs 等，写 unicode61）** | 索引更小、1–2 字词可搜、分词准 | 增加词典依赖与体积；写入侧需保证分词一致性 | 同库；需重建时重分词 | v1 与 trigram 做小样对比，胜出则替换 |
| **Tantivy（Rust 原生）** | BM25/高亮/模糊，中文可用分词器 | 独立索引文件，需管理重建/崩溃恢复/内存 | 双写一致性需自行保证（可重建兜底） | **v2 候选**：百万文件/内容全文时引入 |
| 外部搜索服务（Meilisearch/ES 等） | 强 | 违背单 exe、零外部服务部署定位 | 外部同步 | **不采用**；若未来部署层需要，作为外部消费者接 API，不进内核 |

### 5.3 建议

- v1：FTS5 影子表（如 `search_fts`），`FileService` 钩子增量 + 后台全量重建（失败兜底）；搜索接口 `GET /.cld/api/search?q=&...` 返回路径与高亮片段，走现有权限过滤。
- 索引写入放在写操作提交后的异步/低优先级路径，避免拖慢写入关键路径；检索结果再按权限过滤（或先按用户可读目录范围收窄）。

## 6. 已拍板并实施：版本存储对象库（CAS + 引用计数，schema v5）

> 2026-12-20 拍板：采用方案 B（`data-dir` 内对象库 CAS + 引用计数）并已在服务端落地。此前候选对比保留备查：

| 选项 | 做法 | 收益 | 成本/风险 |
| --- | --- | --- | --- |
| A 保持全量快照 | 每次覆盖前 `fs::copy` 整文件到 `versions/`，靠 `[retention]` 限份数/天数 | 实现最简、恢复/下载直接 | 空间放大 = 每次修改一份完整副本；反复改大文件成本高 |
| B 内容寻址（CAS）+ 引用计数（**已采用**） | 按 sha256 存 blob；同内容多版本、重复文件只存一份；引用计数 GC；存量迁移 | 改动中等、收益直接；回滚到相同内容自然去重 | 改 `FileService` 落盘与 GC；需迁移与对账 |
| C 块级/增量（CDC 分块引用） | 按块存储，只存差异块；恢复时重组 | 大文件反复改空间最省；与客户端块级上传可协同 | 改版本读取/恢复/GC/校验，复杂度最高；留待触发条件（§6.3） |

### 6.1 方案要点（已拍板）

**核心原则：只改 `data-dir` 内部，不改共享目录形状。**

- 共享目录里文件仍是普通文件（路径即真相，外部工具、挂载、备份直接可用），**不**把主文件改成「指针 + 对象库」。
- `data-dir/objects/<sha 前 2 位>/<sha256>` 存内容对象；当前历史版本使用对象库，回收站载荷仍走 `recycle/` 目录（见 §6.2 差异）。
- 元数据引用：`blob_refs(kind, ref_id, sha256)`（`PRIMARY KEY(kind, ref_id)`；当前 `kind='version'`、`ref_id=versions.id`）+ `objects(sha256, size, refcount, created_at, unlinked_at)`；`versions.blob_id` 新行直接存 sha256；引用与 `refcount` 在同一事务内维护。
- 对象落盘：快照时先算旧文件 sha256；对象已存在则**零拷贝**只登记引用，不存在则复制到对象目录临时文件后原子改名（临时前缀 `.cld-tmp-` 保留）。

### 6.2 实施结果（2026-12-20，已落地）

- **schema v5（`SCHEMA_VERSION = 5`）**：`migrate` 事务内建 `objects` / `blob_refs` 表与索引；`insert_version` 新格式（`blob_id` 为 64 位 sha256）同事务加引用；`prune_versions` 同事务释放引用（计数归零写 `unlinked_at`）；`relabel_versions` 不受影响（引用按版本行 id）。
- **`FileService`**：
  - `snapshot_existing_locked`：旧文件算 sha256 → `store_object_copy`（对象已存在跳过）→ `insert_version`（记录 sha）→ 按保留策略裁剪；插入失败仅在该对象无引用时回收对象行与文件。
  - `restore_version`：按 `blob_id` 解析路径（64 位 sha → `objects/`，旧 `v_*` → `versions/`）；恢复仍用 copy，不用硬链接（活文件原地修改会污染对象）。
  - 启动维护顺序：`migrate_legacy_versions_locked`（旧 `versions/v_*` 复制入对象库 → `adopt_version_object` 改引用 → 删旧 blob；幂等、可中断续跑）→ `reconcile_blob_refs`（以 `versions` 表重建 `blob_refs`/`refcount`、补对象行、维护 `unlinked_at`）→ 版本裁剪 → 回收站/上传/会话清理 → `sweep_objects_locked`（删除超过 24 小时宽限期的零引用对象行与文件；清理无 DB 记录的孤儿对象文件与残留临时文件）。
- **测试**：`store::tests::version_objects_refcount_reconcile_and_adopt`；`file_service::tests::{identical_contents_share_one_object, legacy_version_blobs_migrate_to_objects, reconcile_and_sweep_repair_orphans, version_retention_limits_count}`；服务端测试 103 单元 + 1 集成。

**与 §6.1 早期评估的差异（如实记录）**：

- **写锁内哈希/rename 出锁未做**：快照仍在 `FileService` 全局写锁内执行「读旧文件算 sha + 必要时复制入对象库」；相比改造前（`fs::copy` + sha 两次读）降为「sha 一次读 + 缺对象时 copy」，去重命中省掉写盘。把哈希/落位移出锁外（同卷 rename 旧文件）列为后续优化，与 §4.4 数据层改造一起评估。
- **`file_owners` 的 sha 缓存未做**：每次快照仍重算一次 sha；列为后续优化（需要 `size + mtime` 校验，防外部直接改共享目录导致缓存过期）。
- **回收站未并入对象库**：回收站保持现有 `recycle/` 目录载荷与「整目录移动 / 恢复 rename」语义，避免改动删除/恢复主路径；文件型回收站载荷并入对象库（与版本去重）留作后续。
- **无 `meta.storage_model` 标记**：以 `versions.blob_id` 是否 64 位 sha 区分新旧格式，新旧并存可读；迁移在启动维护中自动完成。
- **无自动回退**：需要回退时先备份 `db` 与 `data-dir`；迁移完成后旧 `versions/v_*` 文件已删除。

**收益与不解决**

- 收益：相同内容（回滚到旧版、复制出的同内容文件、多版本重复内容）物理只存一份；去重命中零拷贝；版本内容集中进 `objects/` 便于备份与统计。
- **不解决**：每次修改产生的新内容仍各存一份（视频/镜像类大文件反复小改，空间照涨）→ 见 §6.3。压缩（zstd）与加密不放进本期（加密会破坏去重）。

### 6.3 块级（C）何时再上

出现以下信号再立项，不在本期做：`data-dir` 中 `objects/`（含版本对象）占比成为主要空间消耗，且集中在少数大文件的多版本、版本间字节差异小。设计上预留：`objects` 增加 `kind` 字段（整对象 / chunked manifest），届时块按 CDC 切分也存 CAS，`blob_refs`/恢复/GC 逻辑保持；对外 API 与行为不变。

## 7. 已拍板

- **Web 体验继续用 Budding**（不新建独立 SPA/PWA 客户端）。相册、媒体播放等富交互以 Budding 渲染器/组件增强（参考 `server/assets/web/rbac.js` 的 `cld:rbac` 注入模式，经 `embed.renderers` 注册）；若未来评估 Budding 无法承载，再另立 `clients/web/`，服务端不受影响。
- **数据层**：现阶段不分库；检索首选同库 FTS5（trigram vs 预分词实现前小样定）；日志/变更设保留窗口（`log-retain-days`/`change-retain-days`，默认 90 天），裁剪变更以 `changes_purged_seq` 水位 + `expired` 标记要求旧游标客户端全量重扫。数据层两批抗压改造已落地（§4.4：读写连接分离、索引与表治理、`spawn_blocking`、日志异步批量、鉴权缓存、`[storage]` PRAGMA 配置、指标与压测脚本）。
- **版本存储**：采用 §6「`data-dir` 内对象库（CAS）+ 引用计数」，schema v5 已实施（历史版本；回收站暂保持 `recycle/` 载荷，块级 CDC 留待 §6.3 触发条件）。

## 8. 建议路线（现有路线上的后续增量）

1. 数据层：两批均已落地（§4.4：读写连接分离、索引查询、日志/变更保留与每小时周期维护、游标过期；`spawn_blocking`、日志总数缓存/键集分页、访问日志异步批量、鉴权缓存、`[storage]` PRAGMA 配置、指标与压测脚本，schema 仍为 v6）。后续按 `tests/bench-http.py` 与 `/.cld/api/admin/metrics` 实测决定是否继续（如写锁内快照/哈希出锁、FileService 写锁内 Store 调用搬入 blocking、按需迁 PostgreSQL）。
2. 平滑功能第一批：搜索（FTS5）、常驻后台任务器、缩略图/媒体元数据、审计流水、标签/收藏。
3. 版本存储对象库已落地（§6.2）；后续：写锁外哈希/rename、`file_owners` sha 缓存、回收站并入对象库按需评估；大文件客户端块级缓存/分块上传已落地（2026-12-25，写回仍整文件，块级增量上传与版本对象协同留待 §6.3 触发条件）。
4. 每项交付照现有约束：同步测试、`docs/changes/YYYY-MM-DD.md`、相关文档；不破坏「服务端唯一、FileService 单出口、先功能后协议」。
