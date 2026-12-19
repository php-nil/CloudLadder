# WinFsp / WebDAV 客户端开源方案调研（供客户端自研 FS 选型） — 结论摘要、调研范围与候选清单

> 所属主文档：[WinFsp / WebDAV 客户端开源方案调研（供客户端自研 FS 选型）](../winfsp-oss-research.md)；本文档覆盖 §0–§2。
> 返回主文档导航：[`../winfsp-oss-research.md`](../winfsp-oss-research.md)

---

## 0. 结论摘要（TL;DR）

1. **没有一个开源项目能直接"拿来即用"**：开源 WebDAV 挂载器（rclone、KS2.Drive、RustWebDavClient、GugleFS）都只实现标准 WebDAV，没有任何一家认识我们的 `S:*` 属性、`REPORT S:changes`、`/.cld/ext/v1`。协议层（对接我们扩展）必须自研。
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
| L3 协议客户端 | 标准 WebDAV 方法 + 我们的 `S:*` / `REPORT` / `/.cld/ext/v1` | `reqwest_dav`、自定义 HTTP/XML 层 |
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

