# 后台角色与目录权限设计（RBAC + 可视化授权）

> 日期：2026-12-20 ｜ 状态：**已实施（P1–P3）**，见 §11 ｜ 交互原型：`docs/prototypes/admin-role-permission.html`（纯静态，可直接在浏览器打开）
> 范围：服务端数据/鉴权/API + 内置 Web 管理后台。WebDAV、客户端挂载、SMB 网关、CLI 的访问语义不变，只是“权限从哪来”由逐用户规则升级为角色 + 个人例外。
> 说明：2026-12-24 按文档体积规范拆分为同名目录，子文档保留原章节编号。

---

## 文档导航

| 原章节 | 子文档 | 内容 |
| --- | --- | --- |
| §1–§4 | [01-background-and-model.md](admin-role-permission-design/01-background-and-model.md) | 现状与痛点、设计目标、权限模型与 schema v4 |
| §5–§8 | [02-interfaces-and-ui.md](admin-role-permission-design/02-interfaces-and-ui.md) | 服务端接口、前端交互、Budding 技术约束与分阶段实施 |
| §9–§11 | [03-decisions-and-implementation.md](admin-role-permission-design/03-decisions-and-implementation.md) | 待决策问题、附录与实施结果（含 2026-12-22 后续演进） |
