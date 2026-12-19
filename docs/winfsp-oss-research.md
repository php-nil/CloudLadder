# WinFsp / WebDAV 客户端开源方案调研（供客户端自研 FS 选型）

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；下文 ShareClient / share-server 对应现在的 cld（cld.exe）/ cld-server，历史部分保留原称。
>
> 调研日期：2026-12-18。目的：客户端（现 cld.exe，文中称 ShareClient）要用**自研的 WinFsp 文件系统**替换 rclone（直连标准 WebDAV + 我方扩展协议），先摸清社区里能复用、能借鉴、能改造的现成资产与许可边界。
> 结论集中在 §0 / §7；详细证据见各节链接。

---

> 适用范围注记：本调研的选型结论（§9）仅针对 `clients/windows-winfsp/` 这一个客户端（M1 已落地），不影响 `server/` 与未来其它客户端；见 `clients/README.md`。

## 文档导航

| 原章节 | 子文档 | 内容 |
| --- | --- | --- |
| §0–§2 | [01-summary-and-candidates.md](winfsp-oss-research/01-summary-and-candidates.md) | 结论摘要、调研范围与候选清单 |
| §3–§6 | [02-evaluation-and-compliance.md](winfsp-oss-research/02-evaluation-and-compliance.md) | 运行时评估、可借鉴实现与许可合规 |
| §7–§9 | [03-decision-and-reuse.md](winfsp-oss-research/03-decision-and-reuse.md) | 复用落点、风险与决策建议 |
