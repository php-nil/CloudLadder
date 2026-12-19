# WinFsp / WebDAV 客户端开源方案调研（供客户端自研 FS 选型） — 运行时评估、可借鉴实现与许可合规

> 所属主文档：[WinFsp / WebDAV 客户端开源方案调研（供客户端自研 FS 选型）](../winfsp-oss-research.md)；本文档覆盖 §3–§6。
> 返回主文档导航：[`../winfsp-oss-research.md`](../winfsp-oss-research.md)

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
- 对我们：标准 WebDAV 方法 + 自定义 `REPORT`（`S:changes`/`S:stat`）可直接用；`/.cld/ext/v1` 用同一个 `reqwest::Client` 或手写薄客户端；`S:*` 属性只需在 PROPFIND body 里拼 XML 并解析响应（`quick-xml`/`roxmltree`）。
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

