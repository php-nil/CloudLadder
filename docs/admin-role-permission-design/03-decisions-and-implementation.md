# 后台角色与目录权限设计（RBAC + 可视化授权） — 待决策、附录与实施结果

> 所属主文档：[后台角色与目录权限设计（RBAC + 可视化授权）](../admin-role-permission-design.md)；本文档覆盖 §9–§11。
> 返回主文档导航：[`../admin-role-permission-design.md`](../admin-role-permission-design.md)

---


## 9. 待决策问题（含建议）

| # | 问题 | 建议 | 备选/代价 |
| --- | --- | --- | --- |
| D1 | 单角色还是多角色 | **多角色、权限并集**（同路径取宽）；UI 明示来源与实时预览，避免“权限放大却不自知” | 单角色模型更简单，但无法表达“部门 + 项目组”，且换角色会丢权 |
| D2 | 是否保留个人附加权限 | **保留但默认折叠**，作为例外授权；旧 `perms` 原位变成个人附加，升级零感知 | 全量迁入角色需自动造“用户专属角色”，不直观且难管理 |
| D3 | 是否需要显式“禁止访问（deny）”级别 | **首版不做**，列为 P1 评估：需改 `AccessPerm` 偏序、`guard` 与递归操作 `has_stricter_descendant` 语义，并重验 WebDAV/共享/SMB | 当前可用“上层不授权 + 下层单独授权”近似；deny 适合“/ 全读写但 /人事 禁止”类场景 |
| D4 | 角色/成员变更审计 | **MVP 先落 tracing 日志 + 既有访问日志**；后续新增 `audit_log`（操作人、对象、变更前后 diff）或接入 changes 机制 | 直接建审计表并加管理页成本更高，但“谁改了权限”迟早需要 |
| D5 | 手动输入/API 是否允许保存不存在的目录 | **前端强校验并拦截**；后端保持格式校验+允许（兼容脚本预配置、目录稍后创建）；可加 `strict_dir` 可选参数 | 后端强校验能防脚本写错路径，但会破坏预配置与大小写/并发场景 |
| D6 | 删除角色时成员如何处置 | **解除该角色；仅剩此角色者自动转入「普通成员」**，确认框具名说明 | 备选：有成员时禁止删除（需先手动迁移，步骤多） |
| D7 | 系统「普通成员」角色权限是否可改 | **允许修改目录权限**（相当于全员默认权限），仅名称/删除受保护 | 备选：系统角色全部只读，另设“默认权限”配置项（多一处配置） |
| D8 | 是否做“按目录看角色”的权限矩阵 | 放 P4：在角色页增加第二视图（行=目录，列=角色，可反向查询） | 首版聚焦可视化编辑与有效权限预览，避免范围膨胀 |

## 10. 附录

- **交互原型**：`docs/prototypes/admin-role-permission.html`（无外部依赖；演示数据：系统管理员、普通成员、财务部、研发团队、只读访客 5 个角色与 7 位用户；覆盖新建/编辑角色、目录选择器多选与搜索、手动输入校验、子路径覆盖提示、成员双列移动、实时有效权限预览与目录测试器、新建/编辑用户、删除角色影响确认等）。
- **现有代码索引**：`server/src/store/`（`users.rs` 的用户/个人权限、`roles.rs` 的角色与 `effective_perms`、`schema.rs` 的 `SCHEMA_VERSION`）、`server/src/api/users.rs`（`user_json/resolve_role/resolve_update_perms/parse_perms_text/validate_perms`）与 `api/roles.rs`、`server/src/auth.rs`（`AccessPaths/AccessPerm/guard`）、`server/assets/web/pages/admin-users.json`、`server/assets/web/app.js`、`tests/ui/ui_test_flows.mjs`。
- **语义测试向量（建议直接转成单测）**：
  1. 规则 `/a ro` + `/a/b rw` → `/a/b` 读写、`/a/b/c` 读写（继承子规则）、`/a` 只读、`/x` 不可访问；
  2. 角色1 `/a rw` + 角色2 `/a ro` → `/a` 读写（同路径取宽，来源两条）；
  3. 个人附加 `/p ro` + 角色 `/p rw` → `/p` 读写；
  4. 管理员角色成员 → 全部路径读写；移除后仅保留普通成员权限。


## 11. 实施结果（2026-12-20）

按 §9 落地 P1–P3（多角色并集、个人附加 `perms` 保留折叠、无 deny、删角色零角色转 member、系统角色保护、手动输入前端校验/后端仅格式、审计 `log::info!`）：

- P1 `store/`（`schema.rs` 迁移、`roles.rs` 与 `users.rs`）：schema v4（`roles`/`role_perms`/`user_roles`，v3 幂等迁移，`users.is_admin` 同步）；`effective_perms`（同路径 `rw>ro`，来源 `role:<id>`/`direct`）；管理员/零角色/系统角色保护与删除兜底；单测。
- P2 `api/roles.rs` 与 `api/users.rs`：`/admin/roles*`、`/admin/dirs`、用户 `role_ids`/`roles`/`effective_perms` 与旧字段兼容，写后统一 `refresh_auth`；集成测试 `server/tests/rbac_api.rs`；不存在 404、重名 409、校验 400。
- P3 Web：`rbac.js`（`window.CldRbac` + 内联渲染器 `cld:rbac`，经 `embed.renderers` 注入；`roles.json`/`admin-users.json` 为 `page` + `cld:rbac` 节点）、`rbac.css`、`app.js` 路由 `/roles`「角色与权限」与 `/users`「用户管理」、`web.rs` 分发；`ui_test*.mjs` 重写并通过。（2026-12-22 起改为声明式 Schema、移除自定义渲染器，见下）

### 后续演进（2026-12-22，Budding 1.9.8 同步）

> 2026-12-24 注记：内嵌 Budding 已升级到 **1.9.11**，宿主侧移除冗余剪贴板适配并适配主题/导出等能力，最新缺口清单见 `docs/changes/2026-12-24.md`。
>
> 2026-12-25 注记：内嵌 Budding 已升级到 **1.9.16**；经复核管理端目录树规模小，角色页与用户页目录选择器均保持 `GET /api/admin/dirs?recursive=1` 一次取整树 + `openAll` + 前端过滤，保证搜索/展开覆盖完整目录；未采用 `tree-view.loadChildren` 懒加载。最新缺口清单见 `docs/changes/2026-12-25.md`。

- 上游 Budding 升级到 **1.9.8** 后，`tree-view`、`transfer`、`checkbox` 编组、`dialog/drawer` 的 `data` 深度求值与 `successMessage/onSuccess/onError`、`copy`、`confirm`、`onEvent.submit` 等能力已可完整表达角色页/用户页，§7 中"手写 DOM / 独立 HTML 页"的方案 B 已废弃：
  - `roles.json`、`admin-users.json` 改为纯 Budding 声明式 Schema（`pages/roles.json`、`pages/admin-users.json`，由内嵌 1.9.8 运行时渲染）；
  - `rbac.js` 删去约 1700 行手写 DOM/渲染器实现，只保留 `window.CldRbac.helpers`（纯计算：`effectivePerms` 合并预览、`previewChips/Sources`、`testerResult`、角色/用户校验等）与一个自定义动作 `rbacManualAdd`（手动路径先格式校验再 `GET /.cld/api/admin/dirs?path=...` 确认存在）；
  - `rbac.css` 从 306 行精简为十几个 `.cld-*` 钩子类；`app.js` 不再注册 `cld:rbac` 内联渲染器，改为注入 `helpers` 与 `actions`；
  - 目录选择器改用 `GET /.cld/api/admin/dirs?recursive=1` 一次取整树（`tree-view` 无声明式懒加载）；
  - CDP 测试（`tests/ui/ui_test_flows.mjs`）改为按 `.v-overlay--active` / `.cld-*` 钩子驱动新交互并覆盖成员穿梭框回填、复制/删除角色、最后管理员保护等。
- 上游缺口与宿主适配见 `docs/changes/2026-12-22.md`（如 `file.uploadApi` 不支持分片/进度、表达式沙箱无数组 `.join/.map`、`setValue` 数组字面量被字符串化、`api` 对象内写 `successMessage` 不生效、非安全上下文 `navigator.clipboard` 不可用等）。
