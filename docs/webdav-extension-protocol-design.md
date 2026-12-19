# WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案）

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；下文 ShareClient / ShareClient.exe / share-server / share-server.exe 分别对应现在的 cld（cld.exe）/ cld-server，历史部分保留原称以便对照当时代码。
>
> 状态：**已降级为服务端契约草稿（暂缓）**——按《multi-client-mvp-plan》改为功能优先：先实现服务端功能并让客户端跑起来，接口稳定后再回填/冻结本协议。下文保留作为服务端扩展面的设计参考。
> 范围：`server/`（协议与功能的唯一实现方）；`clients/windows-winfsp/` 只是其中一种客户端实现。
> 目标：在不破坏标准 WebDAV 互操作性的前提下，为 ShareClient 与复杂功能建立一层可演进的协议扩展，并明确 Windows 客户端（自研 WinFsp 挂载为主，Explorer / Office / 原生 WebClient 兼容）的落地路径。

---

## 文档导航

| 原章节 | 子文档 | 内容 |
| --- | --- | --- |
| §0–§2 | [01-background-and-architecture.md](webdav-extension-protocol-design/01-background-and-architecture.md) | 结论、现状与总体架构 |
| §3 | [02-standard-conformance.md](webdav-extension-protocol-design/02-standard-conformance.md) | 标准面完善（P0/P1） |
| §4 | [03-extension-layer.md](webdav-extension-protocol-design/03-extension-layer.md) | 扩展层设计 |
| §5 | [04-data-model.md](webdav-extension-protocol-design/04-data-model.md) | 数据模型（SQLite 增量） |
| §6–§7 | [05-windows-client.md](webdav-extension-protocol-design/05-windows-client.md) | Windows 客户端适配与关键流程 |
| §8–§10、附录 | [06-roadmap-and-open-issues.md](webdav-extension-protocol-design/06-roadmap-and-open-issues.md) | 路线图、待确认决策、风险与附录 |
