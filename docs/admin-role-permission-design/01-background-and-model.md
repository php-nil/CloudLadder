# 后台角色与目录权限设计（RBAC + 可视化授权） — 背景与权限模型

> 所属主文档：[后台角色与目录权限设计（RBAC + 可视化授权）](../admin-role-permission-design.md)；本文档覆盖 §1–§4。
> 返回主文档导航：[`../admin-role-permission-design.md`](../admin-role-permission-design.md)

---


## 1. 现状与问题

### 1.1 现状模型（RBAC 之前，代码事实）

| 层 | 现状 |
| --- | --- |
| 数据 | `users(id, username, password_hash, is_admin, created_at)`；`perms(user_id, path, perm)`，`perm ∈ ro/rw`。没有“角色”实体，角色只有 `is_admin` 二值。 |
| 鉴权构建 | `Store::auth_accounts()`：管理员固定注入 `/` rw；普通用户仅当 `perms` 非空时加入账号，逐条 `add_rule(path, perm)` 构建 `AccessPaths`（每个用户一棵权限树），再交给 `AccessControl` 热更新。 |
| 权限语义 | `AccessPaths::resolve_from` 逐级匹配：**未命中的目录继承最近祖先规则；命中子路径规则则覆盖祖先（更具体优先，可收紧也可放宽）**；中间节点为 index-only 索引入口；没有任何命中规则即不可访问（ReadOnly 以下视为无权）。 |
| 运行期 | 任何账号/权限写操作后 `refresh_auth(server)` 重建 `AccessControl`，已登录会话立即生效（无需重登）。 |
| 管理入口 | `server/assets/web/pages/admin-users.json`：新建/编辑用户对话框内用 `textarea` 填写 `perms_text`（每行 `/路径:ro` 或 `/路径:rw`）；后端 `api/users.rs::parse_perms_text` → `validate_perms` → `normalize_perm_path`。 |
| 列表展示 | 用户表“目录权限”列显示 `permSummary` 拼接文本（`/docs · 只读　/newdir · 读写`）。 |

### 1.2 痛点诊断

| # | 问题 | 用户感受 | 产品影响 |
| --- | --- | --- | --- |
| 1 | **没有角色维度** | 10 个人同权限要配 10 次；调一次权限要逐个用户改；新同事入职靠“照着某人抄一遍” | 管理成本随人数线性增长，权限漂移、漏授权、离职未回收是常态 |
| 2 | **角色只有管理员/普通用户** | 财务部、研发、外部顾问、只读访客等真实职责无法表达；管理员要么给全权要么手工堆路径 | 过度授权（安全隐患）或维护负担，没有“部门/职责”这个组织概念 |
| 3 | **目录权限靠手输文本** | 要记语法 `/路径:ro`、自己拼路径；全角冒号、少斜杠、大小写/尾空格都会出错；根本不知道服务器上有哪些目录 | 上手门槛高、错误率高，是“不想配权限”的主要心理阻力 |
| 4 | **不可发现、不可校验** | 目录写错/不存在也能保存；重复路径提交后才报 400；父子覆盖关系（`/docs:ro` 下 `/docs/pub:rw`）只能靠想象 | 配置完心里没底，出问题（403/越权）只能反复试 |
| 5 | **没有有效权限视图** | 一个用户叠加多条规则后“最终能看什么、能改什么”没人能一眼说清；改权限前不知道影响谁 | 变更风险高，不敢动权限，管理员倾向于“都给 rw” |
| 6 | **危险操作缺保护** | 改权限无变更汇总、无影响范围；删除角色/成员会让谁失去访问没有提示 | 误操作代价大，且难以追责/回滚 |

## 2. 设计目标与原则

1. **角色是权限的主载体**：权限配在角色上，人通过角色获得权限；改一处、全员即时生效。
2. **目录权限“零语法”**：默认从真实目录树中点选 + 点选权限级别；手动输入降级为高级兜底，仍带完整校验。
3. **所见即所得**：编辑时实时显示合并后的有效权限，并提供“目录测试器”验证任意目录对某用户的最终结果；父子覆盖、来源一清二楚。
4. **兼容且单一裁决**：保留现有 `perms` 数据与写接口字段（变为“个人附加权限”）；有效权限只在服务端计算并热更；`AccessControl` 权限树与 WebDAV 语义不动，控制影响面。
5. **防呆优于提示**：至少一名管理员、每位用户至少一个角色、系统角色保护、危险操作说明影响范围并二次确认。

## 3. 目标权限模型

### 3.1 角色

- **内置系统角色**（`roles.builtin_key` 非空，不可重命名、不可删除）：

  | 角色 | 权限 | 目录权限可改？ | 说明 |
  | --- | --- | --- | --- |
  | 管理员 `admin` | 全部目录读写 + 管理后台 | 否（固定） | 至少保留 1 名成员；写路径同步维护 `users.is_admin`，现有所有 `user.is_admin` 判断零改动 |
  | 普通成员 `member` | 默认角色，目录权限由管理员配置（初始为空） | 是 | 新用户默认归属；也是“零角色兜底角色”：删除角色/移出成员若会让人没有角色，自动转入普通成员（删除确认框明确写出） |

- **自定义角色**：由管理员创建，例如“财务部”“研发团队”“只读访客”“项目经理”。
  - 名称：2–20 字符、唯一（不区分大小写）；描述选填（≤60 字，用于解释适用人群）。
  - 权限：0..N 条目录规则 `(path, perm)`；`perm ∈ ro | rw`。
  - 可复制（生成“XX 副本”作为模板起点）；可删除（非系统角色；成员账号保留，只解除该角色）。
- **用户 ↔ 角色**：多对多。**每位用户至少保留一个角色**（角色页移出成员、用户编辑取消最后角色都会被拒绝并给出行内错误）。
- **个人附加权限**：沿用 `perms` 表，作为用户级例外授权（例如临时给周杰开放 `/项目资料` 只读）。默认折叠在用户编辑抽屉的高级区域，文案明确“优先用角色统一授权”。

### 3.2 权限级别与继承语义（保持现有 `AccessControl` 不变）

- 级别：`ro` 只读（浏览、下载、预览、只读类方法）；`rw` 读写（含上传、修改、删除、移动、重命名、建目录）。
- 路径：复用 `normalize_perm_path`（`/` 表示全部；拒绝空段、`.`、`..`、`: , @`）；Windows 大小写/别名安全由现有 `fs_path.rs` 与 `AccessPaths::find_alias` 兜底。
- 继承与覆盖：**子目录默认继承最近的祖先规则；为子目录单独设置的规则更具体，优先于祖先（可收紧为只读，也可放宽为读写）**。
- 未命中任何规则 = 不可访问；已授权深层路径的上级目录自动作为索引节点允许逐级导航，但不会因此暴露未授权兄弟目录（现有 `index-only` 行为）。

### 3.3 合并算法（唯一事实源：`Store::effective_perms`）

1. 若用户属于 `admin` 角色 → 返回“管理员”标记；`auth_accounts()` 仍按现有方式注入 `/ rw`（不参与合并）。
2. 收集所有角色权限 + 个人附加权限，每项带来源 `role:<id>` 或 `direct`。
3. 路径归一化；**同一路径多条规则合并：`rw > ro`（取更宽），来源合并去重**。
4. 得到去重规则集，按原有方式构建 `AccessPaths`（不改 `AccessControl`）。
5. 任何角色、角色成员、角色权限、用户角色、个人附加权限、用户删除/改密后统一 `refresh_auth(server)`，已登录会话立即生效。

**示例**（王芳：普通成员[`/公告 ro`, `/公共资料 ro`] + 财务部[`/财务部 rw`, `/公告 ro`]）：

| 请求目录 | 有效结果 | 依据 |
| --- | --- | --- |
| `/公告` | 只读 | 两个角色都有 `ro`，来源合并 |
| `/财务部/2025年度/预算` | 读写 | 子目录继承 `/财务部 rw` |
| `/公共资料/模板` | 只读 | 继承 `/公共资料 ro` |
| `/人事档案` | 不可访问 | 未命中任何规则 |

> 由于 WebDAV、`/.cld/api/files`、公开分享校验、SMB 网关登录账号、`cld-cli` 全部经 `auth_accounts()`/`can_access`，角色权限自动在全部入口生效，无需逐端改造。

## 4. 数据模型（Schema v4）

`server/src/store/`（`schema.rs` 的 `SCHEMA_VERSION` 与迁移、`roles.rs` 的角色/有效权限）：3 → 4，新增迁移（单事务、幂等，旧库自动升级、未来版本拒绝打开）。

```sql
CREATE TABLE IF NOT EXISTS roles (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    description TEXT NOT NULL DEFAULT '',
    builtin_key TEXT UNIQUE,                 -- 'admin' | 'member' | NULL(自定义)
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS role_perms (
    role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    perm TEXT NOT NULL CHECK(perm IN ('ro','rw')),
    PRIMARY KEY(role_id, path)
);
CREATE TABLE IF NOT EXISTS user_roles (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    PRIMARY KEY(user_id, role_id)
);
CREATE INDEX IF NOT EXISTS idx_user_roles_role ON user_roles(role_id);
```

**迁移步骤（v3 → v4）**

1. 建表；
2. 写入内置角色“系统管理员”（`builtin_key='admin'`）与“普通成员”（`builtin_key='member'`）；
3. 存量 `users.is_admin = 1` → `user_roles(admin)`；其余用户 → `user_roles(member)`；
4. `perms` 表**原样保留**，语义变为“个人附加权限”（升级后每个用户的实际可访问范围与原行为完全一致）；
5. `PRAGMA user_version = 4`。

**一致性约束（实现层，全部数据变更走 Store 事务）**

- `users.is_admin` 作为冗余缓存保留：`set_role_members` / `set_user_roles` / `delete_role` 同步维护；管理员数量为 0 时返回 400「至少保留一名管理员」。
- 每位用户至少 1 个角色：`set_user_roles([])` → 400；角色成员移除会让某成员零角色时拒绝并提示先分配其他角色；`delete_role` 自动把零角色成员补为 `member`。
- 删除用户：`user_roles`、`perms`、`devices`、`sessions` 级联/现有逻辑清理。
- 系统角色：`admin` 不可改权限/重命名/删除；`member` 不可重命名/删除，但可编辑描述与目录权限。
