# WinFsp / WebDAV 客户端开源方案调研（供客户端自研 FS 选型） — 复用落点、风险与决策建议

> 所属主文档：[WinFsp / WebDAV 客户端开源方案调研（供客户端自研 FS 选型）](../winfsp-oss-research.md)；本文档覆盖 §7–§9。
> 返回主文档导航：[`../winfsp-oss-research.md`](../winfsp-oss-research.md)

---

## 7. 建议的复用 / 改造落点

| ShareClient 模块（对应设计方案 §6） | 直接复用 | 借鉴（不改代码/自写） | 自研（无现成可抄） |
| --- | --- | --- | --- |
| `fs/winfsp.rs`（WinFsp host、回调注册、挂载/卸载） | `winfsp_wrs 0.4.1`；WinFsp 运行时 | `memfs` 示例；GugleFS `winfsp.rs` 的回调翻译/边界处理；RustWebDavClient 的 DLL 延迟加载与首次安装引导 | 挂载参数、网络盘标志、与 tokio 的桥接（回调线程同步、超时/取消） |
| `fs/vfs.rs`（平台无关文件系统逻辑） | — | GugleFS 的 `core/mount/remote` 分层与"内存 remote 驱动回调层测试"方法 | 全部自研（我们的语义不同：权限只读、回收站、版本、冲突提示） |
| `api/dav.rs`（标准 WebDAV 客户端） | `reqwest_dav 0.4`（+ 自定义 reqwest client） | 自签证书指纹固定、连接池参数 | `S:*` 属性拼装/解析、`REPORT S:changes/stat` 的 XML |
| `api/ext.rs`（`/.cld/ext/v1`） | reqwest | 无 | 设备凭据、SSE、上传会话、版本/回收站/共享/租约 |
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
- **不把所有鸡蛋放 WinFsp**：协议层（WebDAV 标准面 + `S:*`/`REPORT`/`/.cld/ext/v1`）全部自研、不依赖任何文件系统框架；占位/离线能力留给 cfapi 作为独立的 P3 后端，通过 `fs-core` 抽象并存。

### 9.7 落地顺序（决策后第一步）

1. 1–2 天 POC：`winfsp_wrs` vendor 进仓库 → 跑通 memfs 挂载 → 最小 WebDAV FS（列目录/读/写/改名/删除/卷信息）打现有服务端 → `winfsp-tests` 抽测 + Explorer/Office 冒烟；记录 `winfsp_wrs` 缺失 API 清单。
2. 补许可与声明：`LICENSE-MIT`、`LICENSE-APACHE`、`THIRD-PARTY-NOTICES.md`、控制台"关于"页与 README 的 WinFsp 归属声明、安装器说明。
3. CI：`cargo-deny` 许可门禁 + Windows runner 的 `winfsp-tests` 子集。
4. 按 `clients/windows-winfsp/src/fs/` 三层骨架实现，替换 `mount.rs` 的 rclone 路径；安装包移除 `rclone.exe`，保留 WinFsp MSI 并加版本检测。
