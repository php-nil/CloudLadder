# 重新分析：一个服务端、多类客户端、功能优先的 MVP 路线

> 日期：2026-12-18。修正此前偏差：不再把“扩充 WebDAV 协议”当主线，也不再把某一个客户端（WinFsp / 通云梯客户端）当成整体架构的中心。服务端只有一个；客户端可以有多个，基于不同依赖各自实现。
>
> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；本文中 ShareClient / share-server 对应现在的 cld（cld.exe）/ cld-server。

## 0. 修正后的三条认知

1. **服务端是本体，协议是服务端的对外契约。** 所有功能与接口（标准 WebDAV + `/.cld/api` + 未来的扩展接口）只在 `server/` 实现一次；服务端自带的 Web 管理端（`/.cld/web/`）就是第一个客户端，新功能先在服务端 + Web 端跑通、可用。
2. **客户端是多种可替换的外壳。** Windows WinFsp 盘符客户端、纯 Web 前端、CLI 同步工具、桌面壳、移动端，甚至第三方 WebDAV 客户端，都是并列的消费者；各自独立技术栈、依赖、构建与许可。没有任何一个客户端能代表“项目架构”，它们的差异只影响各自的体验上限。
3. **先功能、后协议。** 协议设计不再作为开发前置条件：服务端先用最直接的 HTTP 接口把功能做出来，接口跑稳、有多个客户端真的要用时，再整理成协议文档/固化为兼容契约。`docs/webdav-extension-protocol-design.md` 已标注为“服务端契约草稿（暂缓）”。

此前偏差：① 把协议合规（P0）和扩展面排成了主线，方案/调研都围绕协议展开；② 反复在“哪个 WinFsp 绑定 / 客户端许可”上做整体决策，但这些其实只是某一个客户端目录内的实现细节；③ 目录用 `client/` + `installer/` + `vendor/` 写死了“只有一个 Rust 客户端”。

## 1. 职责边界

```
                    ┌─────────────────── server/（唯一，功能与协议的唯一实现方）───────────────────┐
                    │  文件/目录  │ 账号/权限 │ 回收站/版本 │ 共享链接 │ 上传会话 │ 配额 │ 变更日志/事件 │
                    │  /.cld/web（自带 Web 客户端）  /.cld/api（JSON）  WebDAV 标准面  后续扩展接口          │
                    └───────▲────────────────────▲───────────────────▲───────────────────▲────────────┘
                            │ HTTP               │                   │                   │
                 clients/windows-winfsp     clients/web（可选）   第三方 WebDAV 客户端   客户端 N（任意语言）
                 WinFsp 盘符 + 托盘/控制台    独立 PWA/SPA         Explorer 映射 / Office    CLI 同步 / 移动端…
```

- **服务端一次实现，所有端受益**：权限校验、版本、回收站、分享、配额、断点续传等语义只在服务端；客户端永远不做业务裁决。
- **客户端按需消费**：Windows 客户端优先用标准 WebDAV 完成文件本体操作；扩展功能（版本/回收站/分享等）通过服务端 HTTP 接口按需接入，不要求所有客户端都实现同一套。
- **客户端可以只用标准 WebDAV 就跑起来**：这是“能用”的下限，也是第三方客户端零安装接入的基础。

## 2. 目录层级（已按此调整）

```
dufs/
├─ server/                             # 唯一服务端（dufs 内核 + SQLite + /.cld/api + /.cld/web + 后续功能）
├─ clients/                            # 多客户端；每个子目录自包含、可独立构建发布
│  ├─ README.md                        # 客户端约定（新增方式、边界）
│  └─ windows-winfsp/                  # Windows 盘符客户端（cld.exe）
│     ├─ src/                          # 代理/控制台/配置/挂载（M1 起为自有 WinFsp FS）
│     ├─ installer/                    # 该客户端自己的安装器 crate
│     ├─ vendor/                       # 该客户端专用第三方二进制（WinFsp MSI 等）
│     ├─ Cargo.toml / Cargo.lock
│     └─ target/
├─ gateways/                           # 可选协议网关（部署在服务端侧；见 gateways/README.md）
│  └─ smb/                             # SMB 网关（原 tools/smb-oracle）：SMB2 → 公开 HTTP，客户端零安装
├─ tests/corpus/                       # SMB 回放语料 cases.py + 执行器 run_corpus.py
├─ docs/                               # 方案与契约文档（服务端拥有）
├─ scripts/                            # 构建与资源脚本（build.sh、prepare_payload.py、make_icon.py）
├─ dist/                               # 构建产物
└─ AGENTS.md
```

- 迁移已完成：`client/` → `clients/windows-winfsp/`；`installer/` → `clients/windows-winfsp/installer/`；`vendor/`（WinFsp MSI、rclone 过渡包）→ `clients/windows-winfsp/vendor/`；`scripts/build.sh` 与 `scripts/prepare_payload.py` 已同步路径。
- 2026-12-19 调整：`tools/smb-oracle/` 迁为 `gateways/smb/`（可选协议网关，与 `clients/` 并列的接入形态）；回放执行器移到 `tests/corpus/run_corpus.py`，`h2_check.py` 移到 `tests/`，`tools/` 移除。
- 以后新增客户端（如 `clients/web/`、`clients/cli/`）直接建并列目录即可，不改服务端、不改其它客户端。
- 客户端之间不共享 Rust crate：跨端契约是 HTTP 接口 + 文档 + 各自端到端测试，避免把多语言/多依赖的客户端重新绑成一棵树。

## 3. 功能优先的 MVP 路线

### M0 已有基线（先确认可用）

- 服务端启动、Web 登录/文件/用户/日志页面可用；标准 WebDAV 客户端（Windows 映射网络驱动器、Office、curl 等）可读写。
- Windows 客户端目前用 rclone 挂载（临时脚手架），本地免登录代理与控制台可用。

### M1 Windows 客户端去 rclone，基本盘符可用（已完成，2026-12-19）

> 完成情况：自有 WinFsp 文件系统（`clients/windows-winfsp/src/fs/` + `webdav.rs`，2026-12-25 由原 `fs.rs` 拆分）已接入配置/控制台/代理与安装器；安装包只内嵌客户端与 WinFsp MSI（移除 rclone，升级时清理旧遗留）；服务端修复 Windows 大小写路径解析（此前不同大小写访问会被 403 拒绝）并增加「数据库/日志/配置不得位于共享目录内」的启动保护。已在真实 Windows（WinFsp 2.2.26323）上通过 `tests/smoke-client.ps1` 冒烟（2026-12-19 为 21 项，2026-12-25 起为 23 项，含 10 MiB 分块上传与已有大文件局部改写）、客户端重启恢复、服务端重启恢复与安装程序验证；详细安装部署与验收记录见 `docs/install-deploy.md`。GUI（资源管理器 / Office）人工冒烟与干净虚拟机安装仍待交付前按清单确认。

只依赖服务端现有标准 WebDAV，**不涉及任何扩展协议**：

- 在 `clients/windows-winfsp/` 内实现自有 WinFsp 文件系统：列目录、读、写、建目录、改名/移动、删除、卷信息（配额可先返回占位值）。
- 保留现有本地免登录代理与控制台；挂载管理改为启动自有 FS；安装包移除 `rclone.exe`，只保留 WinFsp MSI，升级时清理旧 rclone 遗留。
- 验收：资源管理器里浏览/复制/粘贴/拖拽/重命名/删除正常；Office 打开→修改→保存不丢文件；重启后自动恢复盘符；干净 Win10/11 虚拟机安装通过。

### M2 服务端新功能（每项独立交付，Web 端先用起来）

> 地基已完成（2026-12-19，详见 `docs/m2-foundation.md`）：`data-dir` 数据目录（默认数据库同级 `cld-data`，与共享目录互不包含的启动自检）；SQLite schema v3（v2 建好 `versions` / `recycle` / `shares` / `upload_sessions` / `upload_chunks` / `quotas` / `devices` / `changes` 表，v3 增 `file_owners` 归属/用量索引）；`[retention]` 保留策略；共享文件服务层（`file_service.rs`）统一两个入口的原子写入、删除、移动、建目录、版本/回收站/配额/变更。
>
> **#1–#6 功能已全部实现（2026-12-19，服务端 + Web 页面）**，接口与行为见 `docs/m2-features.md`；随后落地后台角色与目录权限 RBAC（2026-12-20，schema v4，见 `docs/admin-role-permission-design.md` §11）。客户端（Windows 客户端 / SMB 网关）接入仍按 M3。

默认优先级（按“用户可感知价值 ÷ 实现成本”排，可随时调整）：

| 顺序 | 功能 | 服务端交付 | 立刻可用处 |
| --- | --- | --- | --- |
| 1 | **回收站 + 历史版本** | 删除改为移入回收站；每次写入留版本；保留策略与数据目录隔离（不能放共享根内） | Web 端恢复/回滚；Windows 客户端后续在托盘/控制台接入 |
| 2 | **共享链接** | 生成只读/可写、可过期、可带提取码的链接；公开路由与权限校验 | Web 端/任何浏览器直接分享，无需客户端 |
| 3 | **大文件分块上传 + 断点续传** | 上传会话（创建/分片/查询/完成/取消），合并为原子写入 | Web 上传器先受益；Windows 客户端已接入 >8 MiB 文件分块上传（2026-12-25），跨重启断点续传入口待补 |
| 4 | **配额** | 按用户/目录的容量上限，写入/上传前校验 | Web 端显示用量；超限报错 |
| 5 | **设备凭据与会话管理** | 客户端用设备凭据替代保存真实密码，可按设备吊销；查看/踢掉登录会话 | 安全管理页面；Windows 客户端改用设备凭据 |
| 6 | **变更日志 / 增量刷新接口** | 服务端记录变更游标，提供 `changes(since)` 查询与可选事件流 | 为 Windows 客户端缓存刷新与外部客户端同步做准备 |

规则：每项功能**服务端 + Web 页面先跑通**并写清接口，即算交付；客户端接入排在后面，不阻塞服务端迭代。接口稳定后再把 `docs/webdav-extension-protocol-design.md` 里的对应设计回填成正式契约（优先 JSON API，确有必要才扩 WebDAV 属性/REPORT）。

### M3 客户端增强（按需，不阻塞）

- `windows-winfsp`：已完成目录挂载点（默认 `C:\CloudLadder`）与 PROPFIND/GET 短 TTL 缓存（`src/cache.rs`，2026-12-19，M3 起步）；2026-12-25 完成块级缓存/流式改造：1 MiB 块级 Range 懒加载 + 块级 LRU 缓存、本地 spool 脏块、关闭时 ≤8 MiB `PUT` / >8 MiB `/.cld/api/uploads` 分块上传，并将 `fs.rs` 拆为 `src/fs/` 子模块（详见 `docs/changes/2026-12-25.md`）；待办为接入 M2 功能界面（托盘/控制台入口：历史版本、回收站、分享、配额）、增量刷新替代轮询、跨重启续传（保存写回仍整文件，未修改块经 Range 回读）。
- 其它客户端（`clients/web/` 独立部署、桌面壳等）只在有真实需求时新增目录。
- **`clients/cli/` 已新增（2026-12-19，MVP）**：跨平台命令行客户端 `cld-cli`（Rust 独立 crate，Windows/macOS/Linux），只消费公开 WebDAV + `/.cld/api`：设备令牌登录、文件操作、分块上传与续传、历史版本/回收站/共享链接/用量/设备/变更日志命令，以及基于 `changes` 游标的 `sync pull` 单向增量拉取同步。补齐自动化/同步场景并作为 M2 接口的第二个真实消费者；说明见 `clients/cli/README.md`，端到端冒烟 `tests/smoke-cli.ps1`（78 项）。

### 可选接入形态：SMB 网关（`gateways/smb/` + 内嵌 `server/src/smb/`，2026-12-19）

不改变上面的路线；既是“SMB 近似体验”的验证尺子，也是**客户端零安装**的可选部署形态（系统自带 SMB 直接访问，无需装通云梯客户端）：

- `gateways/smb/`（原 `tools/smb-oracle/`）：基于 impacket 的 SMB2 → 公开 HTTP 契约翻译层，翻不动的语义记成带稳定 ID 的缺口证据；**独立于 `server/`，只走公开 HTTP，不依赖服务端内部；业务语义仍只在服务端裁决**。已冻结为测试 oracle（只服务语料回放与兼容验证，见 `gateways/README.md`）。设计见 `docs/smb-oracle-shim.md`。
- `docs/smb-gap-matrix.md`：SMB2 命令 / InfoType / Class ↔ 现有 HTTP 契约 ↔ 降级处理 ↔ gap ID ↔ 对应 M2 功能或扩展项的完整缺口矩阵（G-LEASE、G-DURABLE、G-OPEN-SHARE、G-PARTIAL-WRITE、G-LOCK-LOCAL、G-ACL、G-QUOTA、G-CHANGE-NOTIFY、G-DIR-PATTERN、G-ADS 等）。
- `tests/corpus/` + `tests/corpus/run_corpus.py`：12 条 Windows 常见操作（Office 打开保存、`~$` 锁文件、重命名冲突、拖拽复制、delete-pending、属性/截断、2MiB 分块写、两客户端共享模式、目录通配枚举、字节范围锁、目录增删、ADS）回放与断言。
- 同轮修复：`server/src/server.rs` 仅在 HTTP/1.1 下为 `Microsoft-WebDAV-MiniRedir` 注入 `Connection: close`（HTTP/2 下该头非法）；HTTP/2 冒烟脚本在 `tests/h2_check.py`。
- 结果用途：M2 的功能优先级与协议固化直接按矩阵逐项关闭缺口；同一语料可对真实 Windows/Samba 共享做差分回放。
- 内嵌网关（2026-12-19 已落地）：`server/src/smb/`（Rust 原生 SMB2 功能验证级子集），config `[smb]` 默认关闭；SMB 登录账号即服务端用户、密码与 Web 登录密码一致（同明文生成 NT hash），文件语义统一经 `FileService`（版本/回收站/配额/变更日志自动生效）；Python 网关随之冻结为测试 oracle。仍待补齐的产品化事项（传输安全、并发语义、端口约束等）见 `docs/smb-oracle-shim.md` §9。

## 4. 对前序结论的修订

| 前序结论 | 修订后 |
| --- | --- |
| 协议扩充按 P0→P3 分阶段推进，P0 合规是前置 | 协议工作暂缓；功能优先，接口跑稳后再固化。仅保留与协议无关的服务端安全项（数据库/数据目录不得位于共享根、保留前缀禁止创建）作为服务端日常修复 |
| 选 WinFsp 绑定、客户端许可、vendor 策略是全项目选型 | 仅属于 `clients/windows-winfsp/`（见 `docs/winfsp-oss-research.md` §9）；服务端与其它客户端不受影响；按最快跑通原则在该目录内决策即可 |
| 客户端挂载去 rclone 并实现 WinFsp FS | 不变，但归入 M1（Windows 客户端第一个可用里程碑），不再与协议绑定 |
| 客户端之间共享协议栈/缓存代码 | 不共享代码；共享的是服务端 HTTP 接口与文档；每个客户端按自己的依赖与节奏实现 |

## 5. M1 马上开工的顺序

1. 目录与构建脚本已调整（本轮完成）。
2. `clients/windows-winfsp/` 内做最小 WinFsp POC：先挂载内存盘验证驱动/工具链，再实现 WebDAV ↔ WinFsp 的基本回调（`getattr` / `readdir` / `open` / `read` / `write` / `flush` / `rename` / `delete` / `getvolinfo`），只对接现有标准 WebDAV。
3. 接入现有配置/控制台/代理与安装器：切换挂载实现，安装包去掉 `rclone.exe`。
4. 按 M1 验收清单在真实 Windows 上跑 Explorer/Office 冒烟，通过后进入 M2 功能循环。
