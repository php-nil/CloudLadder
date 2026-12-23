# 后台角色与目录权限设计（RBAC + 可视化授权）

> 日期：2026-12-20 ｜ 状态：**已实施（P1–P3）**，见 §11 ｜ 交互原型：`docs/prototypes/admin-role-permission.html`（纯静态，可直接在浏览器打开）
> 范围：服务端数据/鉴权/API + 内置 Web 管理后台。WebDAV、客户端挂载、SMB 网关、CLI 的访问语义不变，只是“权限从哪来”由逐用户规则升级为角色 + 个人例外。

## 1. 现状与问题

### 1.1 现状模型（代码事实）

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

> 由于 WebDAV、`/.cld/api/files`、公开分享校验、SMB 网关映射账号、`cld-cli` 全部经 `auth_accounts()`/`can_access`，角色权限自动在全部入口生效，无需逐端改造。

## 4. 数据模型（Schema v4）

`server/src/store.rs`：`SCHEMA_VERSION` 3 → 4，新增迁移（单事务、幂等，旧库自动升级、未来版本拒绝打开）。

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

## 5. 服务端与接口设计

### 5.1 Store 新增/调整方法（建议命名）

- `list_roles() -> Vec<RoleInfo>`（含 `perms`、`member_count`、`builtin_key`、时间）
- `get_role(id)` / `role_members(id)`
- `create_role(name, description, perms)` / `update_role(id, name?, description?, perms?)`
- `set_role_members(id, user_ids)`（校验：管理员保护、零角色保护；事务更新 `user_roles` 与 `is_admin`）
- `delete_role(id) -> Vec<String>`（返回被自动转入普通成员的用户名，供前端提示）
- `copy_role(id)`（可选，服务端复制；或前端用 create 完成）
- `user_roles(user_id)`、`user_role_ids(user_id)`
- `effective_perms(user_id) -> EffectivePerms { admin: bool, rules: Vec<PermInfo> }`
- `auth_accounts()` 改为使用 `effective_perms`（管理员分支不变）
- 写操作统一触发 `refresh_auth(server)`；角色/权限校验复用 `normalize_perm_path`、`normalize_perm`、`validate_perms`（同角色内重复路径 400；跨来源重复路径交给合并算法取宽）。

### 5.2 REST API（`/.cld/api`，均为管理员）

| 方法与路径 | 请求 | 说明 |
| --- | --- | --- |
| `GET /admin/roles` | — | `{items:[{id,name,description,builtin_key,permissions:[{path,perm}],member_count,created_at,updated_at}]}` |
| `POST /admin/roles` | `{name, description?, permissions:[{path,perm}]}` | 创建；重名 409（或 400，统一错误体） |
| `GET /admin/roles/{id}` | — | 角色详情 + 成员列表（`{id,username}`） |
| `PUT /admin/roles/{id}` | `{name?, description?, permissions?}` | 系统角色改名 → 400；admin 角色改权限 → 400 |
| `DELETE /admin/roles/{id}` | — | 仅自定义角色；返回 `{moved_to_member:[username]}` |
| `PUT /admin/roles/{id}/members` | `{user_ids:[...]}` | 全量替换成员；校验管理员/零角色保护 |
| `POST /admin/roles/{id}/copy` | `{name?}` | 复制角色（可选，若不做则由前端 `POST /admin/roles` 实现） |
| `GET /admin/users` | — | 列表项新增 `roles:[{id,name,builtin_key}]`、`effective_perms:[{path,perm,source?}]`；保留 `is_admin`、`role_mode`、`perms`（个人附加）、`perms_text` |
| `POST /admin/users`、`PUT /admin/users/{id}` | 新增 `role_ids?:[..]`；旧字段兼容 | 优先级：`role_ids` > `role_mode` > `is_admin`；`perms`/`perms_text` 仍表示个人附加权限（不传表示不改） |
| `GET /admin/dirs?path=/` | `path`（可选 `q` 搜索） | 目录选择器数据源：`{path,name,has_children,children?}`，只返回目录项，过滤 `.cld-tmp-*` 与保留名；按层懒加载 |
| `GET /me` | — | 保留 `perms`（合并后），新增 `roles`（用于前端展示来源） |

**兼容细则**

- 旧脚本 `PUT /admin/users/{id}` 传 `perms_text` 仍写入个人附加权限（不再承担角色授权）；传 `role_mode:"admin"` 等价于加入 admin 角色；`role_mode:"user"` 仅移除 admin 角色（保留其他角色）。
- 角色权限保存时后端保持“格式校验 + 同角色去重”，**不强制目录存在**（允许预置尚未创建的目录）；可视化选择天然只产生已存在目录，手动输入由前端校验存在性并提示（见待决策 D5）。
- 所有变更接口成功后调用 `refresh_auth`；错误统一 `{code,msg}`；管理员鉴权沿用 `user.is_admin`（由角色同步保证）。

## 6. 前端交互设计（配合交互原型阅读）

> 原型文件：`docs/prototypes/admin-role-permission.html`。演示数据含 5 个角色、7 位用户与一棵虚拟目录树，完整实现下列交互，可点击走通。

### 6.1 信息架构

- 管理组导航新增 **「角色与权限」**（`/roles`，排在用户管理之前，新功能可带「新」标识）；原「用户与权限」更名为 **「用户管理」**（`/users`）。
- **角色页 = 权限配置主入口**；用户页聚焦账号生命周期与角色分配；个人附加权限收敛到用户编辑抽屉的高级折叠区。

### 6.2 角色与权限页（卡片网格）

- 页头：标题、副标题（“为角色配置目录权限，再把角色分配给成员：权限只需配置一次，修改后对所有成员立即生效。”）、刷新、`+ 新建角色`。
- 规则说明条：继承规则 / 更具体子路径优先 / 多角色取并集（同路径读写优先）/ 保存即时生效。
- 角色卡片（`minmax(352px, 1fr)` 自适应列）：
  - 顶部：角色色图标（管理员用盾牌）+ 名称 + 「系统角色」badge + 描述；管理员卡片用淡紫渐变区分。
  - 目录权限：chips 形式 `读写 /财务部`、`只读 /公告`（hover 提示完整路径与权限）；无权限显示虚线空态“尚未配置目录权限 — 成员无法访问任何目录”。
  - 成员行：头像堆叠（最多 5 个 + `+N`）、`N 位成员`、右侧「管理成员」链接。
  - 操作：`编辑权限`（主操作 tonal）、`成员`、`复制`、`删除`（danger；系统角色隐藏复制/删除，管理员仅保留成员）。
  - 末尾虚线「新建角色」卡片。
- 底部统计行：角色数（含自定义数）、规则总数、用户数。

### 6.3 目录权限编辑器（核心复用组件）

用于「角色权限」与「个人附加权限」，交互一致：

- **规则行**：文件夹图标 + 面包屑路径（`根目录 › 财务部 › 报表`，`title` 为完整路径）+ 权限分段控件 `[只读 | 读写]` + 移除按钮。
- **行内提示**（解释继承/覆盖，降低理解成本）：
  - 默认：`含子目录：可浏览与下载，不可修改` / `含子目录：可浏览、上传、修改与删除`；
  - 存在祖先规则且级别不同（橙色标签）：`子路径优先，覆盖 /财务部（只读）`；
  - 存在祖先规则且级别相同：`与上级 /财务部 权限相同`；
  - 无祖先规则且非根：`仅该目录及其子目录，上级目录仅作索引入口`。
- **添加目录**：打开「目录选择器」弹窗（见 6.4）——首选项，零语法。
- **手动输入路径**（高级兜底）：内联展开输入框 + `只读/读写` 切换 + 添加/取消；即时校验并 inline 报错：空、不以 `/` 开头、含 `: @ ,`、含 `.`/`..`、已存在（“可直接修改其权限级别”）、目录不存在（提示改用目录树选择）。
- **重复处理**：不产生重复行；再次选择已有目录即“更新”该行权限。
- **空态**：虚线框引导“尚未添加任何目录权限 … 点击下方「添加目录」”。
- **未保存提示**：抽屉页脚左侧显示橙色圆点 +「有未保存的修改」；列表变更实时计入（实现时离开/取消需二次确认，见第 8 节）。

### 6.4 目录选择器（「添加目录」弹窗，宽 ~804px）

- **双栏布局**：左侧目录树（约 55%），右侧已选清单（约 45%）。
- 左侧：
  - 搜索框：按目录名或路径过滤，命中项扁平展示；无结果时给出“未找到包含「X」的目录”。
  - 目录树：根节点「根目录（全部文件）」（勾选即授权全部目录，对应 `/`）；支持展开/折叠、整行点击勾选（原生 checkbox）、文件夹图标；已配置规则的目录显示徽标 `已授权·只读/读写`。
  - 数据来自 `/api/admin/dirs` 懒加载（每层一次请求）；过滤临时/保留名。
- 右侧：
  - 已选目录列表（可逐项移除；已有规则的项显示 `更新` 徽标）；空态引导“在左侧勾选需要授权的目录”。
  - 权限级别分段 `[只读 | 读写]` + 动态说明：“只读：可浏览、下载、预览文件；不能上传、修改或删除。” / “读写：可浏览、下载、上传、修改、删除与重命名，含子目录继承。”
  - 底部说明：`将以「只读」添加 N 个目录（其中 M 个已有规则将被更新）`。
- 页脚：取消 / `添加 N 个目录`（0 选中禁用）；确认后回到编辑器并实时重算提示。
- 关闭（Esc / 遮罩 / 取消）不产生任何变更。

### 6.5 新建 / 编辑角色抽屉（宽 600px）

- 头部标题 + 副标题（编辑时写明“保存后对 N 位成员立即生效”）。
- 表单：角色名称（系统角色只读并说明原因）、角色描述（选填 60 字）、目录权限编辑器。
- 校验：名称必填、≥2 字符、不区分大小写防重名；错误 inline 展示在字段下方并聚焦。
- 页脚：脏状态 + 取消 + 创建角色/保存；成功后 toast 说明影响人数并刷新卡片。
- 管理员角色不提供编辑入口（权限固定）。

### 6.6 角色成员弹窗（宽 ~688px）

- 双列表：**可选用户** / **当前成员**，各带搜索框和人数；点击用户行在两栏间移动（`+` / `×`）。
- 用户行展示头像、姓名、其他角色 mini chips；若该用户仅属于当前角色，标注「仅此角色」。
- 保存校验：
  - 管理员角色至少保留 1 名成员；
  - 移出后会导致某用户零角色 → 阻止并明确提示“「X」仅属于该角色…请先在用户管理中为其分配其他角色”；
  - 普通角色移除仅提示，保存后 toast 更新成员数。
- 修改管理员角色成员即授予/收回管理员权限，已在顶部副标题与用户页角色卡片中明示后果。

### 6.7 用户管理页

- 页头 + 刷新 / 新建用户；卡片内搜索框（用户名或角色名，实时筛选）+ 用户数/角色数统计。
- 表格列：
  1. **用户**：头像 + 姓名 + 「当前账号」标签；
  2. **角色**：角色色 chips（管理员带盾牌图标）；无角色理论不存在（政策保证），兜底显示 `未分配角色`；
  3. **目录权限（有效）**：最多 2 个权限 chip + `+N`（悬浮显示剩余），下方小字来源 `来自 2 个角色 + 个人附加 1 项` / `系统管理员角色`；管理员显示“全部目录 · 读写”；
  4. **操作**：`编辑`、`删除`；当前登录账号与最后一名管理员禁用删除并给出 title 原因。
- 删除确认：说明账号立即失效、会话失效、个人附加权限一并清除、不可恢复。
- **新建用户弹窗**（宽 580px）：用户名（2+、不含 `: @`、不重名）、初始密码（≥4）、角色勾选卡片（默认勾选普通成员，多选）+ 底部实时“该用户预计获得的目录权限”预览卡片；校验 inline 提示。
- **编辑用户抽屉**（宽 620px）：
  - 账号信息：用户名只读、重置密码（留空不改，≥4）；
  - 分配角色：与新建一致的勾选卡片（名称 + badge + 描述 + 权限 chips），勾选态高亮整卡；至少 1 个角色；不能移除最后一名管理员的系统管理员角色（行内报错）；
  - **有效权限预览**：实时计算 chips + 按来源列出原始规则（`角色「财务部」：/财务部（读写）、/公告（读写）`）+ **验证目录权限** 下拉（全部目录树）→ 结果徽标 `可读写/只读/不可访问` + `命中规则 /财务部（角色「财务部」），精确匹配/子目录继承` + 合并规则说明；
  - 个人附加权限折叠区：已有数据时默认展开，否则收起；内含同一目录权限编辑器与“优先用角色授权”的说明，改动即时反映到预览；
  - 页脚脏状态 + 取消/保存；保存成功 toast“已保存，「X」的新权限立即生效（密码已重置）”。

### 6.8 文案与状态规范（摘要）

| 场景 | 文案 / 表现 |
| --- | --- |
| 角色无权限 | `尚未配置目录权限 — 成员无法访问任何目录`（虚线空态） |
| 覆盖提示 | `子路径优先，覆盖 /财务部（只读）`（橙色标签） |
| 脏状态 | 橙色圆点 + `有未保存的修改` |
| 至少一名管理员 | `至少保留一名管理员` |
| 至少一个角色 | `请至少为该用户分配一个角色` |
| 删除角色影响 | 具名列出成员数、失去权限说明、零角色成员自动转「普通成员」、`此操作不可撤销` |
| 目录不存在（手动） | `目录不存在：/no/such/dir。请检查拼写，或使用「添加目录」从目录树选择` |

### 6.9 可用性与响应式

- 抽屉/弹窗 `max-width: 96vw`、弹窗 `max-height: calc(100vh - 48px)` 内部滚动；`<920px` 时双列表/双列表单变单列。
- 键盘：`Esc` 关闭最上层浮层；新建弹窗自动聚焦首字段；图标按钮均带 `title`/`aria-label`。
- 颜色不唯一承载信息：权限级别始终有文字“只读/读写”，状态同时有图标/文案。

## 7. Budding 技术约束下的实现建议

- 现状：管理后台由 `server/assets/web` 的 Budding 运行时渲染 JSON 页面（`app.js` 注入 `helpers`/`actions`）；可用组件有限（无 tree/transfer 等复杂控件）；内建动作（dialog/drawer/confirm/submit 等）仅 `page` 根注册，根为 `query-table` 的页面不可用（近期已踩坑）。复杂交互可走 `type: "custom"` + `app.js` 原生 DOM，或独立 HTML 页（如 `versions.html`、`upload.html`）。
- **推荐方案 B**：新增 `pages/roles.json`（`type: "page"` + 少量标题/说明 + `custom` 节点 `rolesPage`），在 `app.js` 中挂载原生 JS 模块渲染角色页与所有浮层；`admin-users.json` 改为 `page` 根包裹 `custom` 节点（或保留 Budding 表单但把角色勾选/预览做成 custom）并用同一套模块渲染编辑抽屉。好处：保持统一导航/路由/登录壳。
  - 需先做小规模 spike：确认 `custom` host 的 DOM 容器尺寸、路由切换时卸载重建、组件内事件清理（避免重复绑定）。若 custom 方案受限，退回方案 A：`roles.html` 独立整页（复用 `versions.html` 风格 + 顶部返回入口），牺牲一点壳一致性换开发确定性。
  - **不推荐方案 C**：改内嵌 Budding 运行时新增组件（成本高、升级风险大）。
- 核心组件建议写成不依赖框架的普通 JS 模块（`rbac.js`：PermissionEditor / DirectoryPicker / RoleEditor / MembersDialog / UserEditor / EffectivePreview），输入输出为纯数据；原型里的 DOM/CSS/交互可直接迁移并补测试。
- 目录树懒加载：`GET /.cld/api/admin/dirs?path=/` 每次一层；搜索可先在前端已加载节点过滤，后续再加服务端 `?q=`（避免首版递归全盘扫描）。
- 复用页面内 `fetch(..., {credentials:'same-origin'})`；基址取 `window.__CLD_BASE__`（支持 `--path-prefix`），不要硬编码 `/.cld`。
- 页面卸载：路由离开时销毁挂在 `document` 上的键盘监听与全局浮层栈。

## 8. 分阶段实施与测试

| 阶段 | 内容 | 验收 |
| --- | --- | --- |
| P1 数据与鉴权 | schema v4 迁移、Store 角色/成员/有效权限方法、`auth_accounts` 改用合并权限、兼容旧字段 | 单测：v3→v4 迁移幂等与数据保真；多角色并集/同路径取宽/子路径覆盖；管理员保护/零角色保护/删除角色兜底；旧 `role_mode`/`perms_text` 行为不变 |
| P2 API | roles CRUD/members、`admin/users` 扩展 `role_ids`/`roles`/`effective_perms`、`/admin/dirs` | HTTP 级测试：增删改查、400/403/404/409、权限热生效（改角色后旧会话立即按新权限） |
| P3 Web | `roles.json` + rbac 模块（角色卡/权限编辑器/目录选择器/角色抽屉/成员弹窗）、用户页重构与编辑抽屉、导航更名与「新」标识 | CDP UI 用例：角色创建/编辑/目录选择/手动输入校验/保存生效；用户新建/编辑角色/实时预览/测试器；重写 `tests/ui/ui_test_flows.mjs` 依赖 textarea 的旧步骤并新增角色流程 |
| P4 打磨（可选） | 未保存离开确认、权限矩阵/反向查询（某目录对谁可见）、角色模板、操作审计表 | 逐项评审后排期 |

**回归范围**：现有 `cargo test --release`（95 项）、`tests/smoke-cli.ps1`（78 项）、`tests/smoke-smb.py`（10 项）、`tests/corpus/run_corpus.py`（12 项）、`tests/ui/ui_test*.mjs`（需按新交互更新）与 `tests/smoke-client.ps1` 均应保持通过；WebDAV 权限语义不变是回归重点。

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
- **现有代码索引**：`server/src/store/`（`users.rs` 的 `users/perms/auth_accounts`、`schema.rs` 的 `SCHEMA_VERSION`）、`server/src/api/users.rs`（`user_json/resolve_role/resolve_update_perms/parse_perms_text/validate_perms`）与 `api/roles.rs`、`server/src/auth.rs`（`AccessPaths/AccessPerm/guard`）、`server/assets/web/pages/admin-users.json`、`server/assets/web/app.js`、`tests/ui/ui_test_flows.mjs`。
- **语义测试向量（建议直接转成单测）**：
  1. 规则 `/a ro` + `/a/b rw` → `/a/b` 读写、`/a/b/c` 读写（继承子规则）、`/a` 只读、`/x` 不可访问；
  2. 角色1 `/a rw` + 角色2 `/a ro` → `/a` 读写（同路径取宽，来源两条）；
  3. 个人附加 `/p ro` + 角色 `/p rw` → `/p` 读写；
  4. 管理员角色成员 → 全部路径读写；移除后仅保留普通成员权限。


## 11. 实施结果（2026-12-20）

按 §9 落地 P1–P3（多角色并集、个人附加 `perms` 保留折叠、无 deny、删角色零角色转 member、系统角色保护、手动输入前端校验/后端仅格式、审计 `log::info!`）：

- P1 `store.rs`：schema v4（`roles`/`role_perms`/`user_roles`，v3 幂等迁移，`users.is_admin` 同步）；`effective_perms`（同路径 `rw>ro`，来源 `role:<id>`/`direct`）；管理员/零角色/系统角色保护与删除兜底；单测。
- P2 `api/roles.rs` 与 `api/users.rs`：`/admin/roles*`、`/admin/dirs`、用户 `role_ids`/`roles`/`effective_perms` 与旧字段兼容，写后统一 `refresh_auth`；集成测试 `server/tests/rbac_api.rs`；不存在 404、重名 409、校验 400。
- P3 Web：`rbac.js`（`window.CldRbac` + 内联渲染器 `cld:rbac`，经 `embed.renderers` 注入；`roles.json`/`admin-users.json` 为 `page` + `cld:rbac` 节点）、`rbac.css`、`app.js` 路由 `/roles`「角色与权限」与 `/users`「用户管理」、`web.rs` 分发；`ui_test*.mjs` 重写并通过。

### 后续演进（2026-12-22，Budding 1.9.8 同步）

- 上游 Budding 升级到 **1.9.8** 后，`tree-view`、`transfer`、`checkbox` 编组、`dialog/drawer` 的 `data` 深度求值与 `successMessage/onSuccess/onError`、`copy`、`confirm`、`onEvent.submit` 等能力已可完整表达角色页/用户页，§7 中"手写 DOM / 独立 HTML 页"的方案 B 已废弃：
  - `roles.json`、`admin-users.json` 改为纯 Budding 声明式 Schema（`pages/roles.json`、`pages/admin-users.json`，由内嵌 1.9.8 运行时渲染）；
  - `rbac.js` 删去约 1700 行手写 DOM/渲染器实现，只保留 `window.CldRbac.helpers`（纯计算：`effectivePerms` 合并预览、`previewChips/Sources`、`testerResult`、角色/用户校验等）与一个自定义动作 `rbacManualAdd`（手动路径先格式校验再 `GET /api/admin/dirs?path=...` 确认存在）；
  - `rbac.css` 从 306 行精简为十几个 `.cld-*` 钩子类；`app.js` 不再注册 `cld:rbac` 内联渲染器，改为注入 `helpers` 与 `actions`；
  - 目录选择器改用 `GET /api/admin/dirs?recursive=1` 一次取整树（`tree-view` 无声明式懒加载）；
  - CDP 测试（`tests/ui/ui_test_flows.mjs`）改为按 `.v-overlay--active` / `.cld-*` 钩子驱动新交互并覆盖成员穿梭框回填、复制/删除角色、最后管理员保护等。
- 上游缺口与宿主适配见 `docs/changes/2026-12-22.md`（如 `file.uploadApi` 不支持分片/进度、表达式沙箱无数组 `.join/.map`、`setValue` 数组字面量被字符串化、`api` 对象内写 `successMessage` 不生效、非安全上下文 `navigator.clipboard` 不可用等）。
