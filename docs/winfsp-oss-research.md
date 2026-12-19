# WinFsp / WebDAV 客户端开源方案调研（供客户端自研 FS 选型）

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；下文 ShareClient / share-server 对应现在的 cld（cld.exe）/ cld-server，历史部分保留原称。
>
> 调研日期：2026-12-18。目的：客户端（现 cld.exe，文中称 ShareClient）要用**自研的 WinFsp 文件系统**替换 rclone（直连标准 WebDAV + 我方扩展协议），先摸清社区里能复用、能借鉴、能改造的现成资产与许可边界。
> 结论集中在 §0 / §7；详细证据见各节链接。

---

## 0. 结论摘要（TL;DR）

1. **没有一个开源项目能直接"拿来即用"**：开源 WebDAV 挂载器（rclone、KS2.Drive、RustWebDavClient、GugleFS）都只实现标准 WebDAV，没有任何一家认识我们的 `S:*` 属性、`REPORT S:changes`、`/__ext__/v1`。协议层（对接我们扩展）必须自研。
2. **但文件系统这一层有成熟积木**，推荐组合：
   - **运行时框架**：WinFsp（已有 `clients/windows-winfsp/vendor/winfsp-2.2.26323.msi`，继续用）。
   - **Rust 绑定**：首选 **`winfsp_wrs` 0.4.1（MIT，Scille）**——许可友好、被 GugleFS 实际使用；**客户端开源后仍不建议用 `winfsp` crate**（SnowflakePowered/winfsp-rs：0.13.3 起从 GPL-3.0 改为 LGPL-3.0-only，Rust 静态链接的 LGPL 合规负担 + 许可变更史）；也不建议一开始手写 FFI（保留 `winfsp_wrs_sys` raw 绑定兜底缺的 API）。最终选型与加固方案见 §9。
   - **最贴近的参考实现**：**GugleFS**（Rust + `winfsp_wrs` + WebDAV/FTP/SFTP，缓存/写回/冲突/大小写/错误映射的工程细节非常完整）＋ **RustWebDavClient**（Rust + WinFsp 的轻量挂载与进程守护/DLL 延迟加载）＋ **KS2.Drive**（C# 的 WebDAV-on-WinFsp 先例）＋ **rclone VFS**（缓存模式语义参考）。
   - **WebDAV 协议客户端**：可直接依赖 **`reqwest_dav` 0.4**（MIT/Apache-2.0，支持 Basic/Digest、流式上传下载、`If-Match`、`LOCK/UNLOCK`、`PROPPATCH`、自定义 body 的 `REPORT`）——正好覆盖我们标准面 + `S:changes/S:stat`。
   - **占位文件/离线（P3）**：若要"OneDrive 式"按需文件与 Explorer 云状态图标，走 Windows **Cloud Files API（cfapi）**，Rust 侧有 `cloud-filter`（MIT，活跃但标注实验性）与 `wincs`（MIT，早期实现）；这是**独立赛道**，不能替代 WinFsp 盘符。
3. **许可红线（必须先决策）**：
   - WinFsp 运行时是 **GPLv3 + FLOSS 例外**：开源（符合 FSF/OSI 定义且不与专有软件混发）可免费链接并随包分发未修改的 MSI；**闭源分发必须购买 WinFsp 商业授权**（官网 tiers：个人 $3000/3 年 起，最高 $24000/3 年）。
   - `winfsp` crate 的发证许可**变过**：0.13.2 及之前是 GPL-3.0，0.13.3（2026-12-14）改为 **LGPL-3.0-only**。即便是 LGPL，Rust 默认静态链接，分发二进制时要提供可重链接材料（目标文件/共享库方案），否则有合规瑕疵；开源项目虽可用，但不如 MIT 干净。`winfsp_wrs` 是 **MIT**，无此问题。
   - **GugleFS 许可有矛盾**：仓库 `LICENSE` 是 **LGPL-3.0-or-later**，但 `Cargo.toml` 写 `license = "MIT"`——在向作者澄清前，**只做设计参考，不直接拷代码**。
4. **落地建议**：先做 1–2 天 spike（`winfsp_wrs` memfs 示例挂载 → 最小 WebDAV FS：列目录/读/写/改名/删除 → `winfsp-tests` 抽测），验证 WinFsp 2.2 MSI 兼容与回调线程/tokio 协作方式，再按设计方案 §6 的模块铺开；ShareClient 按 §9 定为 **MIT OR Apache-2.0 开源**。

---

## 1. 调研范围与问题拆解

我们要做的事拆成四层，逐层找现成资产：

| 层 | 要解决的问题 | 找什么 |
| --- | --- | --- |
| L1 内核接入 | 让资源管理器看到盘符（`X:`），文件操作进到我们的用户态代码 | WinFsp 运行时、Rust 绑定、备选框架（Dokan）、另一条路 cfapi/ProjFS |
| L2 文件系统实现 | 回调语义：属性、目录分页、读写缓存、改名/删除、卷信息、变更通知、错误码 | 开源 Rust/其他语言 FS 实例（GugleFS、RustWebDavClient、KS2.Drive、rustyAPFS、WinFsp 官方示例、rclone/JuiceFS 经验） |
| L3 协议客户端 | 标准 WebDAV 方法 + 我们的 `S:*` / `REPORT` / `/__ext__/v1` | `reqwest_dav`、自定义 HTTP/XML 层 |
| L4 增强能力 | 增量刷新、离线占位、版本/回收站/共享入口、租约 | cfapi 生态（cloud-filter/wincs/bucket-mount/Nextcloud）、Shell 扩展、自研 |

---

## 2. 候选清单总览

| 名称 | 语言 | 许可 | 定位 / 能给我们的东西 | 采用建议 |
| --- | --- | --- | --- | --- |
| **WinFsp**（winfsp/winfsp） | C/C++ | GPLv3 + FLOSS 例外 / 商业授权 | Windows 用户态 FS 运行时（内核驱动 + DLL）、FUSE 兼容层、`memfs/ntptfs/passthrough` 示例、`winfsp-tests` 测试套件 | **必用**（已在 vendor）；测试用 winfsp-tests |
| **winfsp_wrs**（Scille/winfsp_wrs） | Rust | **MIT** | WinFsp 的 Rust 封装（`winfsp_wrs` + `winfsp_wrs_sys` + `winfsp_wrs_build`，v0.4.1），含 memfs 示例 | **首选绑定** |
| **winfsp-rs**（SnowflakePowered/winfsp-rs，crate `winfsp`） | Rust | **LGPL-3.0-only**（0.13.3 起；0.13.2 及之前 GPL-3.0） | 高层 `FileSystemContext` trait、安全封装、示例（ntptfs 移植）、`notify` 等特性；v0.13.3+winfsp-2.1（2026-12-14） | **不选**：许可有变更史，Rust 静态链接 LGPL 合规繁琐 |
| winfsp-rs 的若干 fork（biplab5464、TimeEngineer、Unpublished、antimatter-studios） | Rust | GPL-3.0 | 同源分支/维护副本 | 不单独采用，注意 crate 来源 |
| **unifuse**（veged/omniFUSE） | Rust | MIT | 跨平台异步 FUSE 抽象（Linux/macOS rfuse3 + Windows winfsp-rs），v0.2.0，较新 | 观察，不首选（依赖链和成熟度需核实） |
| **Dokan / dokan-rust** | C / Rust | MIT（dokan-rust） | 另一套 Windows 用户态 FS 框架（FUSE 风格） | 不首选：功能面比 WinFsp 低，无占位/云状态能力 |
| **GugleFS**（Gu-ZT/GugleFS） | Rust + Tauri | LICENSE=LGPL-3.0-or-later（Cargo.toml=MIT，冲突） | **最接近的完整参考**：Rust + `winfsp_wrs 0.4.1`，FTP/SFTP/WebDAV 挂载，缓存/预读/写回/冲突/大小写/错误映射/测试体系 | **重点研读设计**，代码复用需先澄清许可 |
| **RustWebDavClient**（andywang1011） | Rust | MIT（但 `winfsp` feature 拉 GPL-3.0 crate） | 单 exe WebDAV 客户端 + WinFsp 挂载；DLL 延迟加载、内嵌 DLL 释放、独立挂载进程 + 守护、DPAPI、自启 | 借鉴进程模型/打包；避免其 GPL 依赖 |
| **KS2.Drive**（KS2-FR） | C#/.NET | 见仓库 | 最早的 WebDAV→WinFsp 挂载示例之一（自带精简 RFC 4918 客户端） | 历史先例，参考协议覆盖范围 |
| **rclone**（VFS + cgofuse） | Go | MIT | Windows 经 cgofuse/WinFsp 挂载；VFS 缓存模式、目录缓存、写回语义是事实标准 | 语义参考（现 MVP 正在用） |
| **JuiceFS on Windows**（文档 + 工程博客） | Go | Apache-2.0（客户端）/ 商业 | WinFsp 上跑分布式 FS 的一线经验：权限模型、挂载类型、后台 SYSTEM 挂载 | 经验参考 |
| **rustyAPFSForWindows** | Rust | GPL-3.0 | 完整的 Rust + WinFsp 读写文件系统（APFS） | 架构/测试参考（GPL，不拷代码） |
| **cloud-filter**（ho-229） | Rust | MIT | Windows Cloud Filter API(cfapi) 封装：sync root、占位、按需水合/脱水、pin、回调、示例 Cloud Mirror | P3 占位文件候选（实验性） |
| **wincs**（ok-nick） | Rust | MIT | cfapi 的原始 Rust 封装（cloud-filter 的上游） | 同上，较久未更新 |
| **bucket-mount**（ralscha） | Rust | 见仓库 | 基于 cfapi 的 S3 按需挂载客户端（免管理员、离线 pin） | cfapi 落地案例参考 |
| **Nextcloud desktop（cfapi VFS）** | C++/Qt | AGPL | 生产级 cfapi 同步引擎（含大量踩坑 issue） | 语义与坑位参考 |
| **reqwest_dav**（niuhuan） | Rust | MIT/Apache-2.0 | async WebDAV 客户端：Basic/Digest/匿名、流式 PUT/GET、If-Match、LOCK/刷新/UNLOCK、PROPPATCH、自定义 XML 的 REPORT；v0.4.0（2026-11） | **建议直接依赖**做标准面 + REPORT 基座 |

---

## 3. L1：运行时与 Rust 绑定评估

### 3.1 WinFsp 运行时

- 已定：安装器静默安装内嵌 MSI，ShareClient 进程通过 `winfsp-x64.dll` 使用。
- 官方自带的 `tst/memfs`、`tst/passthrough`、`tst/ntptfs`（C/C++/C#）与 `winfsp-tests` 是回调语义与回归测试的权威参照——**POC 阶段就应该跑 `winfsp-tests`**（GugleFS、winfsp-rs 都以它作为验收）。
- 关注点：网络盘挂载标志（rclone 的 `--network-mode` 对应 WinFsp `FSP_MOUNT_NETWORK_DRIVE` 类选项）、目录挂载点、单用户进程挂载 vs 作为 SYSTEM 服务挂载（JuiceFS 文档指出后台/全局可见需要 SYSTEM+管理员；我们当前 MVP 是当前用户会话挂载，够用）。

### 3.2 Rust 绑定对比

| 维度 | `winfsp_wrs`（Scille） | `winfsp`（SnowflakePowered/winfsp-rs） |
| --- | --- | --- |
| 许可 | **MIT** ✅（最新 0.4.1） | **0.13.3 起 LGPL-3.0-only**（此前 GPL-3.0）；静态链接合规负担 + 许可变更史 ⚠️ |
| 版本/活跃度 | 0.4.1（2026-01-05）；总下载 7.6 万 / 近期 2.7 万；GitHub 3 star、实质单维护者 | 0.13.3+winfsp-2.1（2026-12-14）；总下载 14.1 万；74 star、更新活跃 |
| 代码规模/依赖面 | 约 2.2k 行 + 预生成绑定；MIT 允许直接 vendor / fork | 更大，含安全 trait 层、notify 等特性 |
| API 风格 | 偏底层：直接映射 WinFsp C 回调结构，`unsafe` 处理在绑定层；贴近官方示例 | 高层 trait `FileSystemContext`（可理解性更好），封装更完整 |
| 工程化 | 提供 memfs 示例；GugleFS 生产使用（其 `guglefs-mount/src/winfsp.rs` 可直接对照） | 有 ntptfs 移植示例与 winfsp-tests 通过记录；RustWebDavClient 使用 |
| 绑定生成 | `winfsp_wrs_sys` 提交了预生成 `gen.rs`，正常构建不需要 Clang/bindgen（仅 WinFsp 头文件变化时才重新生成） | 类似，自带导入库/delayload 支持 |
| 风险 | 社区很小、文档少、单点维护；个别 API（目录变更通知 `FspFileSystemNotify`、卷信息细节）需自己在 `sys` 上补 FFI | LGPL 静态链接合规；FFI 安全性声明"best effort"；许可两次变更说明法务方向不稳定 |
| 适用 | **推荐**：MIT 可 vendor，单点维护风险可用"源码入库 + 自研薄封装"消化 | 仅适合愿意整体 GPL 且能接受 LGPL 静态链接义务的项目；本项目不选 |

> 另有 `winfsp-sys`（raw），但 `winfsp_wrs_sys` 已覆盖，不单独引入。

**建议**（长期方案见 §9）：`winfsp_wrs` 0.4.1 源码 vendor 入库并锁版本；在 `clients/windows-winfsp/src/fs/` 内做薄封装（自有 trait `FsBackend`），把 WinFsp 类型隔离在一处。将来若上游停滞或需换绑，改动只落在这一个适配模块；必要时基于 `winfsp_wrs_sys` 或自生成绑定接管。

### 3.3 备选框架（不选的原因）

- **Dokan**：更接近 FUSE 风格、社区 Rust 绑定 `dokan-rust`（MIT），但内核驱动能力/稳定性/文档弱于 WinFsp，且拿不到 cfapi 的云文件状态；与 rclone/WinFsp 的既有经验不连续。
- **Cloud Files API（cfapi）**：见 §5.2，定位是"同步根 + 占位文件"，不是盘符文件系统；留作 P3。
- **ProjFS**：面向高速本地数据源的投影（如 VFS for Git），不适合高延迟远端存储，不考虑。

---

## 4. L2：可借鉴的客户端实现

### 4.1 GugleFS（最贴近，重点研读）

- 结构：`crates/guglefs-core`（配置/状态/协议无关 VFS trait）、`guglefs-remote`（FTP/SFTP/WebDAV 适配，reqwest + quick-xml）、`guglefs-mount`（`winfsp.rs` + `fuse.rs`，Windows 依赖 `winfsp_wrs = "0.4.1"`）、`src-tauri`（UI）。工作区 `Cargo.toml` 标 `license = "MIT"`、版本 0.16.6，但 `LICENSE` 文件是 **LGPL-3.0-or-later** —— 复用代码前必须澄清。
- 值得学的点（README 写得很细）：
  1. **平台无关 VFS trait + 平台适配器**：同一套文件系统逻辑在 Windows（WinFsp）和 Unix（FUSE）上跑，回调层只做翻译——我们虽只做 Windows，也可以这样隔离，便于用内存远端做单元测试（其 CI 用 in-memory remote 驱动回调层，无需真实挂载）。
  2. **有界短缓存**：元数据与已完成目录列表 30s、负缓存 3s、最多 4096 项；1 MiB 顺序预读；根目录不预取（防止占用串行连接）。
  3. **目录分页 + 稳定顺序 + 负查找**：按页返回并保持同一句柄内顺序稳定；未完全枚举前对未知名字回退远端查询；完全枚举后才用名字索引否定；Explorer 的 `desktop.ini` 等探测直接由当前目录视图回答。
  4. **写回策略**：写穿（不提前返回成功）；同名覆盖用临时文件 + 校验 + 重命名（有 `WRITE_STRATEGY.md` 与崩溃日志设计）；`If-Match` 强 ETag、无强 ETag 回退 `If-Unmodified-Since`，失败映射为"忙/冲突"而不是静默覆盖；**明确不做 `LOCK/UNLOCK`**（正是我们扩展协议的差异点）。
  5. **Windows 语义细节**：大小写不敏感查找但保留远端原始拼写（精确大小写优先、歧义拒绝）；拒绝 Windows 保留设备名/非法字符/尾点尾空格/超长；无法表示的远端名字不显示；卷信息缓存+异步刷新；目录/隐藏/归档属性投影。
  6. **许可提醒**：LGPL 文本下直接拷 Rust 代码到闭源项目有合规风险；在明确之前按"看设计、不抄代码"处理。
- 结论：把它当"工程规格说明书"来读，对照我们设计方案 §6.2 的映射表补齐细节（尤其缓存边界、负查找、分页、卷信息、错误映射）。

### 4.2 RustWebDavClient（轻量 WebDAV + WinFsp，单体 exe）

- 许可：默认 MIT，但 `winfsp` feature 依赖 `winfsp = "0.13.2"`（GPL-3.0）+ WinFsp，README 明确"启用后二进制整体受 GPL-3.0 约束，闭源/商业分发前评估"。
- 可借鉴的工程点：
  - `winfsp-x64.dll` **延迟加载**（不挂载不加载）；首次挂载时从内嵌资源释放 DLL 到 exe 目录（或引导安装 MSI）；
  - **进程模型**：GUI 进程 / 每挂载点独立进程 / 常驻守护（`--autostart` 等待网络就绪、崩溃重挂），资源占用小（挂载进程工作集约 17MB、守护私有约 3MB）——可作为我们"不把挂载拖进控制台进程"的另一种选择（我们当前设计是单进程托管 FS，需要权衡）。
  - DPAPI 保存凭据、配置同目录便携化、多服务配置、日志分日。
- 结论：**不采用其代码/依赖**（GPL 绑定 + 目标不同），借鉴 DLL 延迟加载、守护进程与自启模型。

### 4.3 KS2.Drive（C#，WebDAV-on-WinFsp 先例）

- 基于 WinFsp，自写精简 RFC 4918 客户端（`src/WebDav`），映射 WebDAV 为盘符，托盘启停。年代较早、仅 Alfresco 场景验证。
- 价值：证明"自写 WebDAV 客户端 + WinFsp"路线可行；对照其协议覆盖范围（哪些方法/属性当时没做导致的问题）避免踩坑。

### 4.4 rclone（现 MVP 的挂载引擎，语义参考）

- `rclone mount --vfs-cache-mode off|minimal|writes|full` 的缓存语义、目录缓存 TTL、写回与冲突处理是同类实现里最成熟的语义参照；其 WebDAV 后端 quirks（如 vendor 差异、mtime 保留需 `X-OC-Mtime` 等）提示我们服务端要补的兼容点（已在设计方案 §3.7）。
- 结论：代码不采用（Go / cgofuse / 只认标准 WebDAV），作为语义对照与回归基线。

### 4.5 JuiceFS on Windows（经验参考）

- 工程博客给出的真实差异清单：POSIX 权限 vs Windows ACL/DACL、UID/GID↔SID 映射、`--mount-as-local`（本地设备）vs 网络盘、后台模式由 SYSTEM 挂载的可见性/管理员要求、调试参数。
- 对应到我们：VFS 不需要完整 POSIX 权限模型，只需把 `S:permissions` 投影成只读/拒绝；挂载用网络盘模式（与 rclone `--network-mode` 对齐）；不默认做 SYSTEM 服务。

### 4.6 rustyAPFSForWindows（GPL-3.0，Rust+WinFsp 完整 FS）

- 用 Rust + WinFsp 做了真实读写文件系统（APFS），README 展示测试与功能清单。适合作为"WinFsp 回调复杂场景（mmap、截断、重命名、时间戳）"的对照，但 GPL 不拷代码。

### 4.7 WinFsp 官方示例与测试

- `memfs`（最小实现，适合验证绑定与回调骨架）、`passthrough`、`ntptfs`（更完整的 NTFS 语义）。
- `winfsp-tests`：POC 与 CI 的阶段验收工具（GugleFS、winfsp-rs 的移植都以它为准）。

---

## 5. L3/L4：协议客户端与增强能力

### 5.1 WebDAV 客户端：`reqwest_dav` v0.4.0

- 许可 MIT/Apache-2.0；基于 reqwest 0.12（可选 rustls），支持：Anonymous/Basic/Digest；流式 PUT（文件句柄体）/流式 GET；`If-Match` 条件；`LOCK`/刷新/`UNLOCK`；`PROPPATCH`；**`REPORT`（调用方提供 XML body）**；常见 `Depth`。
- 对我们：标准 WebDAV 方法 + 自定义 `REPORT`（`S:changes`/`S:stat`）可直接用；`/__ext__/v1` 用同一个 `reqwest::Client` 或手写薄客户端；`S:*` 属性只需在 PROPFIND body 里拼 XML 并解析响应（`quick-xml`/`roxmltree`）。
- 注意点：其路径编码/`href` 归一化规则（README 明示 `list` 返回服务端 href、`href_to_path` 处理），以及 `ClientBuilder::set_agent` 自定义连接池/超时/证书（自签证书指纹固定需要自己建 reqwest client）。也可以不依赖它、在现有 hyper/reqwest 上写一个约几百行的协议层；但 `reqwest_dav` 能省掉条件头/流式体/LOCK 的细节，建议先尝试，必要时 fork 改造（MIT/Apache 允许）。

### 5.2 Cloud Files API（cfapi）路线——仅 P3 占位/离线时评估

| 组件 | 说明 | 风险 |
| --- | --- | --- |
| `cloud-filter`（MIT，活跃） | 安全封装 cfapi：sync root 注册、占位创建、水合/脱水、pin 状态、同步/异步回调、Cloud Mirror 示例 | README 自述"实验性、API 仍在变" |
| `wincs`（MIT） | 上游封装（cloud-filter 的 fork 来源），较早未更新 | 维护性 |
| `bucket-mount`（Rust） | cfapi 实战：S3 按需文件、离线 pin、无需管理员 | 参考实现 |
| Nextcloud desktop（C++/AGPL） | 生产级 cfapi VFS；issue 里大量 Explorer/只读 ACL/占位创建坑位 | 参考避坑 |
| Windows cfapi 已知缺陷 | 社区报告：批量 `CfCreatePlaceholders` 可能导致元数据损坏（建议逐条创建）；Explorer 删除占位目录可能残留空目录 | 影响 P3 设计 |

定位差异（来自微软文档与 cloud-filter FAQ）：
- **WinFsp** = 真正"用户态文件系统"，可做盘符/目录挂载，任意应用按文件 API 访问，自己的读写逻辑与缓存全可控。
- **cfapi** = NTFS 同步根目录上的"云文件"占位，零管理员、Explorer 原生云状态/进度/离线 pin/导航栏入口，但**不是盘符**、依赖本地 NTFS 根、含大量 OS 行为（不适合 v1 主路径；P3 可叠加，作为"按需文件"模式）。

### 5.3 其它可复用点

- 服务端 XML 已在用 `xml-rs`；客户端若用 `reqwest_dav` 之外自解析，可用 `quick-xml`（GugleFS 用）或 `roxmltree`（RustWebDavClient 用）。
- 本地缓存用 SQLite（`rusqlite`，服务端已用），客户端可沿用；内容缓存参考 GugleFS 的有界 LRU 与 rclone 的块缓存思路。
- 设备凭据存储：DPAPI（现有 `windows-sys` 已实现，RustWebDavClient 同样 DPAPI，可参考其 `connections.json` 字段格式/token 处理方式，但注意它把密文与配置放一起）。

---

## 6. 许可与合规清单（复用前必读）

| 组件 | 许可 | 对我们的约束 |
| --- | --- | --- |
| WinFsp 运行时（MSI / `winfsp-x64.dll`） | GPLv3 + FLOSS 例外；另有商业授权 | 开源分发（整体为 FLOSS 且不与专有软件混发、附归属声明）可走例外；**闭源分发需买商业授权**（官网 Tier0 个人 $3000/3 年 ~ Tier3 $24000/3 年）。需确认产品发布形态 |
| `winfsp_wrs`（+sys/build） | MIT | 可自由使用、修改、分发（保留版权声明） |
| `winfsp` crate（SnowflakePowered/winfsp-rs） | LGPL-3.0-only（0.13.3，2026-12；此前 GPL-3.0） | 静态链接进 Rust 二进制仍需提供可重链接材料；许可有变更史，不选 |
| `reqwest_dav` | MIT OR Apache-2.0 | 宽松，可依赖/可 fork |
| `cloud-filter` / `wincs` / `bucket-mount` | MIT（以各仓库为准） | 宽松 |
| GugleFS | **LICENSE 文件 = LGPL-3.0-or-later；Cargo.toml = MIT（不一致）** | 在作者澄清前：仅研究设计，不复制代码；如需复用须先确认并遵守 LGPL |
| RustWebDavClient | MIT；启用 winfsp feature 后依赖 GPL-3.0 | 参考其非 GPL 部分代码可行；不要引入其 `winfsp` 依赖 |
| rustyAPFSForWindows | GPL-3.0 | 仅参考 |
| Dokan / dokan-rust | 驱动 LGPL / Rust 封装 MIT（以仓库为准） | 未选型，不作依赖 |
| Nextcloud desktop | AGPL-3.0 | 仅参考行为 |

> 注：以上许可以调研时页面为准，正式引入依赖前让仓库 `LICENSE` 原文过一遍；WinFsp 商业授权价格以官网 <https://winfsp.dev/com> 为准。

---

## 7. 建议的复用 / 改造落点

| ShareClient 模块（对应设计方案 §6） | 直接复用 | 借鉴（不改代码/自写） | 自研（无现成可抄） |
| --- | --- | --- | --- |
| `fs/winfsp.rs`（WinFsp host、回调注册、挂载/卸载） | `winfsp_wrs 0.4.1`；WinFsp 运行时 | `memfs` 示例；GugleFS `winfsp.rs` 的回调翻译/边界处理；RustWebDavClient 的 DLL 延迟加载与首次安装引导 | 挂载参数、网络盘标志、与 tokio 的桥接（回调线程同步、超时/取消） |
| `fs/vfs.rs`（平台无关文件系统逻辑） | — | GugleFS 的 `core/mount/remote` 分层与"内存 remote 驱动回调层测试"方法 | 全部自研（我们的语义不同：权限只读、回收站、版本、冲突提示） |
| `api/dav.rs`（标准 WebDAV 客户端） | `reqwest_dav 0.4`（+ 自定义 reqwest client） | 自签证书指纹固定、连接池参数 | `S:*` 属性拼装/解析、`REPORT S:changes/stat` 的 XML |
| `api/ext.rs`（`/__ext__/v1`） | reqwest | 无 | 设备凭据、SSE、上传会话、版本/回收站/共享/租约 |
| `cache/`（元数据 + 内容缓存、写回） | `rusqlite` | GugleFS 有界缓存/负缓存/目录分页/1MiB 预读；rclone VFS cache-mode 语义；GugleFS 写穿+临时替换+冲突策略 | 用 `S:changes` 游标做增量失效；离线队列/回放日志 |
| `error`（HTTP→NTSTATUS） | — | GugleFS/RustWebDavClient 的映射表；`winfsp-tests` 校验 | 结合我们错误码（`E_*`、412/423/507）细化 |
| 变更通知（Explorer 实时刷新） | WinFsp 通知 API（若 `winfsp_wrs` 未封装则在 `sys` 上补 FFI；`winfsp` crate 有 `notify` feature 可对照） | GugleFS/OneDrive 类客户端的通知→目录缓存失效策略 | 事件流（SSE/`S:changes`）→ 本地索引 → `FspFileSystemNotify` |
| P3 占位/离线 | `cloud-filter`（P3 评估） | bucket-mount、Nextcloud 踩坑记录、微软 cfapi 文档 | 与 WinFsp 模式的取舍、双模式共存 |
| 测试 | `winfsp-tests` | GugleFS 的 in-memory remote 回调层测试 | 我们的协议/权限/锁/版本/回收站用例 |

**POC 计划（建议 1–2 天内做）**

1. `winfsp_wrs` 的 memfs 示例跑通挂载/卸载（用 vendor 里的 WinFsp 2.2 环境验证），确认构建链不需要本机 Clang/bindgen；记录只读/读写挂载、网络盘标志、目录挂载点表现。
2. 写最小 WebDAV FS：`getattr` / `readdir`（含分页与负缓存）/ `open` / `read` / `write` / `flush` / `rename` / `delete` / `getvolinfo`（quota 可先返回假值），后端用 `reqwest_dav` 打当前 `share-server`（并补测 `PROPFIND Depth:1` 性能与 `Range` 读）。
3. 跑 `winfsp-tests` 的相关子集（先跳过未实现特性），记录失败项作为实现清单；验证资源管理器交互（复制文件夹、大文件、改名、只读）。
4. 对照 GugleFS 源码核对：目录分页、大小写、 Explorer 探测（`desktop.ini`）、错误码、崩溃恢复。
5. 产出：绑定最终选型 + 许可结论（开源/闭源）+ `clients/windows-winfsp/src/fs/` 模块骨架与首批评测数据。

---

## 8. 待确认 / 风险

- **许可前提**（已定，见 §9）：ShareClient 开源，许可 **MIT OR Apache-2.0**（与 server/dufs 主许可一致）→ 走 WinFsp FLOSS 例外，不买商业授权；分发物保持全 FLOSS、附 WinFsp 归属声明。`winfsp_wrs`(MIT) + vendor，`winfsp` crate 不引入。
- **GugleFS 许可矛盾**：若想直接复用其部分实现，先向其作者确认（LICENSE 为 LGPL-3.0-or-later / Cargo.toml 为 MIT）。
- **`winfsp_wrs` 覆盖度**：目录变更通知、卷信息细节、异常/取消语义是否封装齐全未知，需在 POC 时验证并准备 sys 级补充 FFI。
- **回调线程与 tokio**：WinFsp 回调是同步线程（有线程池），tokio 是异步运行时；方案必须明确桥接方式（优先每回调 `Handle::block_on` 会阻塞回调线程，需测并发与超时；必要时专用 runtime + 有界任务队列），避免把网络抖动直接放大成 Explorer 卡死。
- **cfapi 的 OS 级坑**：批量建占位致元数据损坏、Explorer 删除残留目录等社区报告，P3 引入前必须专项验证；不把 P3 能力前置到 v1。
- **信息时效**：部分仓库（RustWebDavClient、GugleFS、reqwest_dav 0.4、winfsp-rs 0.13）都是 2025–2026 的新项目/新版本，选型前复核一次 release/issue 状态。

---

## 9. 决策建议：客户端开源前提下，如何选型更健壮、更长久

> **适用范围**：仅约束 `clients/windows-winfsp/` 这一个客户端实现（WinFsp 盘符客户端）；服务端与其它客户端不受本节的绑定、许可、WinFsp 选型约束。
> 前提：该客户端开源。目标不是"哪个库现在最好用"，而是**十年后项目还在时，哪套依赖最不容易把项目拖死**。评估维度按权重排序：许可确定性 > 可退出性（换绑/换运行时的成本）> 供应链/维护风险 > API 覆盖与开发效率 > 社区热度。

### 9.1 结论

| 决策项 | 选择 | 一句话理由 |
| --- | --- | --- |
| 客户端许可 | **MIT OR Apache-2.0**（与 server 一致） | 满足 WinFsp FLOSS 例外；与 dufs 生态同构；保留未来双许可/商用可能 |
| WinFsp 运行时 | 继续用，随安装包分发**未修改**的官方 `winfsp-2.2.26323.msi` | 上游活跃、安全响应快（2.2.26323 含多个 CVE 与死锁修复）、ABI 稳定、2.x 支持无重启升级 |
| Rust 绑定 | **`winfsp_wrs` 0.4.1（MIT）**，**源码 vendor 入库**并锁版本，外加自研薄安全封装 | MIT 可自由 fork/改；绑定层足够小（~2.2k 行），单维护者风险被"源码入库"抵消 |
| 不选 `winfsp` crate | 0.13.3 起 LGPL-3.0-only（此前 GPL-3.0） | Rust 静态链接的 LGPL 义务繁琐 + 许可两次变更，长期法务不确定性高；高层 API 的收益不值这个价 |
| 不立刻自写 FFI | 仅作后备 | 手写回调 ABI 的 unsafe 成本/踩坑概率高于收益；真需要时在 `winfsp_wrs_sys` 上补即可 |
| 架构隔离 | `fs-core`（协议无关） / `fs-winfsp`（ABI 适配） / `api`（WebDAV+扩展）三层，WinFsp 类型不得外泄 | 绑定只是"适配器"；换绑、换运行时、用内存 backend 测协议逻辑都只动一处 |
| FS 宿主进程 | 独立子进程（`ShareClient.exe --fs-host`），父进程监督 | 回调崩溃/卡死/升级只影响盘符，托盘、代理、控制台不受连带 |

### 9.2 为什么不是 `winfsp` crate（即使开源）

开源只解决了"能不能用"，没有解决"十年后还省不省心"：

1. **LGPL 静态链接不是零成本**：Rust 默认把 crate 静态链接进 exe，LGPL-3.0 要求用户能用修改后的库版本重新链接程序——需要额外提供目标文件或动态库方案，属于持续性的发布合规工作，不是写个 NOTICE 就完事。
2. **许可方向不稳定**：0.13.2 及之前是 GPL-3.0，0.13.3（2026-12-14）改为 LGPL-3.0-only。两年内两次调整，说明作者仍在摸索许可策略；把产品基座押在会变的许可上不划算。
3. **它的优势可被替代**：高层 trait 与测试记录值钱，但 WinFsp 官方 C 示例 + `winfsp-tests` + GugleFS 的公开设计足以补齐；而 `winfsp_wrs` + 自研 `fs-core` 分层后，绑定层本身只有几百行胶水。

### 9.3 为什么 `winfsp_wrs` 的"单维护者"风险可以接受

它确实小（GitHub 3 star、实质一位维护者、2026-01 之后无新版本），但风险结构对我们有利：

- **退出成本极低**：MIT + 约 2.2k 行 + 预生成绑定，最坏情况是 vendor fork 自己维护，或直接以 `winfsp_wrs_sys` 为起点自己生成绑定——都是天级工作量，不是重构级。
- **上游 ABI 稳定**：WinFsp 2.x 对 1.x 无破坏性接口变更，绑定面向的是稳定 C ABI；上游停滞不等于方案失效。
- **绑定层不含业务**：缓存、增量刷新、锁、错误映射、写回都在我们自己的 `fs-core`，即使换绑也不丢资产。
- **对照与验收有权威来源**：`winfsp-tests` 与 WinFsp 官方 `memfs/ntptfs/passthrough` 是现成的行为规范，能独立验证我们的实现是否正确，不依赖绑定作者。

### 9.4 开源后必须落实的合规动作（WinFsp FLOSS 例外条件）

官方许可（`License.txt`）的 FLOSS 例外只允许：链接平台版 WinFsp DLL + 分发**未修改**的官方 MSI，且同时满足：

1. 软件按 FSF Free Software Definition 或 OSI Open Source Definition 的许可分发 → 客户端 `MIT OR Apache-2.0` 满足；**安装包内不得混入任何专有软件**（例外明确写了不能把 FLOSS 与专有软件混发）。将来若要做闭源版或捆绑专有组件：要么为闭源版购买 WinFsp 商业授权，要么完全不使用 WinFsp（走 cfapi）。
2. 在**用户界面和用户可见文档**中包含 `WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos` 及 WinFsp 仓库链接 → 控制台"关于"页、README、安装器说明、`THIRD-PARTY-NOTICES` 都要写。
3. 只分发官方原始 MSI（不得重新打包/改内容；哈希与上游 release 一致），由安装器静默调用 `msiexec`。
4. 保留 GPLv3 全文与第三方声明文件。

工程手段：CI 加 `cargo-deny`（deny GPL-3.0 / LGPL-3.0 / AGPL 等 copyleft 许可），防止某天某个传递依赖或 `winfsp` crate 被无意引入；PR 模板加许可检查项。

### 9.5 比"选哪个绑定"更影响健壮性的四件事

1. **三层隔离 + 内存 backend 测试**：`fs-core` 只暴露自己的 `FsBackend`/`Vfs` trait；WinFsp 回调、`winfsp_wrs` 类型、unsafe 全部封在 `fs-winfsp`；用内存"远端"直接驱动 `fs-core` 单元测试（GugleFS 已验证的测试方法），真实挂载只做少量端到端用例。
2. **FFI 边界必须防 panic/阻塞**：每个回调入口 `catch_unwind`（Rust panic 穿越 FFI 是 UB）；回调线程不得直接 `block_on` 共享 runtime 造成线程池饥饿——独立 runtime + 有界并发 + 超时 + 取消，网络抖动只体现为 Explorer 慢，不拖死整机文件操作。
3. **独立 FS 宿主进程**：挂载/回调放在子进程，父进程负责守护、重挂、升级时优雅卸载（先停 FS host 再 unmount，避免残留盘符/句柄）。这比把 FS 和托盘、代理塞在一个进程里抗故障得多。
4. **测试与升级门槛**：Windows CI 安装固定版本 WinFsp，跑 `winfsp-tests` 子集 + 自研协议/权限/锁/冲突集成测试；每次升级 MSI 版本必须整套回归；安装器只升不降、检测已装版本。WinFsp 上游 2025→2026 发布了多轮安全修复，**建立 6 个月一次的升级评估**比追新更重要。

### 9.6 退出策略（把"长久"写成可执行的预案）

- **触发重新评估的条件**：`winfsp_wrs` 停更超过约 12 个月且我们需要的 API 有缺口/缺陷；WinFsp 上游改变许可或停止维护；产品形态转为以占位文件为主。
- **退路优先级**：① 在库内 fork `winfsp_wrs`（MIT 允许，成本最低）→ ② 基于 `winfsp_wrs_sys` 或用 vendored 头文件自行 bindgen，自生成绑定并入库 → ③ 评估 Windows 原生 Cloud Files API（cfapi / ProjFS）承接占位与 Explorer 云状态。**不把迁往 `winfsp`(LGPL) crate 当退路**——除非整个客户端转为 GPL-3.0 并接受 LGPL 静态链接义务。
- **不把所有鸡蛋放 WinFsp**：协议层（WebDAV 标准面 + `S:*`/`REPORT`/`/__ext__/v1`）全部自研、不依赖任何文件系统框架；占位/离线能力留给 cfapi 作为独立的 P3 后端，通过 `fs-core` 抽象并存。

### 9.7 落地顺序（决策后第一步）

1. 1–2 天 POC：`winfsp_wrs` vendor 进仓库 → 跑通 memfs 挂载 → 最小 WebDAV FS（列目录/读/写/改名/删除/卷信息）打现有服务端 → `winfsp-tests` 抽测 + Explorer/Office 冒烟；记录 `winfsp_wrs` 缺失 API 清单。
2. 补许可与声明：`LICENSE-MIT`、`LICENSE-APACHE`、`THIRD-PARTY-NOTICES.md`、控制台"关于"页与 README 的 WinFsp 归属声明、安装器说明。
3. CI：`cargo-deny` 许可门禁 + Windows runner 的 `winfsp-tests` 子集。
4. 按 `clients/windows-winfsp/src/fs/` 三层骨架实现，替换 `mount.rs` 的 rclone 路径；安装包移除 `rclone.exe`，保留 WinFsp MSI 并加版本检测。
