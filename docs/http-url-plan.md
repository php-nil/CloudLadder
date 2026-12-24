# HTTP 服务 URL 路径清单与统一规划

> 日期：2026-12-19。状态：**定稿 v4（已实施，2026-12-19；见下方实施进展注记）**。方案版本：v4——保留根定为 `/.cld/`；**直接切换，不保留任何旧前缀别名、`Deprecation` 头或 `legacy_prefixes` 开关**，旧 `__*__` 路径实施后直接 404（见 §4.4、§5）。
> 范围：`cld-server`（通云梯服务端）对外的全部 HTTP URL——保留命名空间、内置 Web、JSON API、公开分享、健康检查、用户文件空间（WebDAV）；客户端本地代理 `/local/*` 仅登记不规划。
> 依据：`server/src/{server.rs,share.rs,web.rs,dav.rs,session.rs}`、`api/`、`m2_api/`（起草时各为单文件 `api.rs` / `m2_api.rs`，后已按域拆分）、`server/assets/web/**`、`clients/windows-winfsp/src/proxy.rs`。§2 清单按**实施前实现**（旧 `__` 前缀）记录，迁移映射见 §4.6。

---

## 文档导航

> 实施进展注记（2026-12-19）：本方案已按 §4–§5 落地代码（唯一路由事实源为 `server/src/routes.rs`）；§2 保留为实施前快照，现行行为以代码与仓库根 `AGENTS.md` 为准。

| 原章节 | 子文档 | 内容 |
| --- | --- | --- |
| §1–§3 | [01-overview-and-current-state.md](http-url-plan/01-overview-and-current-state.md) | 总览、现状清单与问题 |
| §4 | [02-unified-plan.md](http-url-plan/02-unified-plan.md) | 统一规划方案 |
| §5–§6 | [03-implementation-and-decisions.md](http-url-plan/03-implementation-and-decisions.md) | 实施清单与拍板决策 |
