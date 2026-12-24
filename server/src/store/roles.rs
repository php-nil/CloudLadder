//! Store 领域方法：RBAC 角色/权限/成员与有效权限合并（schema v4）。

use super::*;
use super::schema::sync_is_admin;

impl Store {
    // ---------- roles (RBAC) ----------
    pub fn list_roles(&self) -> Result<Vec<RoleInfo>> {
        let conn = self.reader();
        let ids: Vec<i64> = {
            let mut stmt = conn.prepare(
                "SELECT id FROM roles ORDER BY CASE builtin_key WHEN 'admin' THEN 0 WHEN 'member' THEN 1 ELSE 2 END, id",
            )?;
            let rows = stmt
                .query_map([], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut out = Vec::new();
        for id in ids {
            if let Some(info) = role_from_conn(&conn, id)? {
                out.push(info);
            }
        }
        Ok(out)
    }

    pub fn get_role(&self, id: i64) -> Result<Option<RoleInfo>> {
        let conn = self.reader();
        role_from_conn(&conn, id)
    }

    pub fn role_members(&self, role_id: i64) -> Result<Vec<UserRef>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT u.id, u.username FROM user_roles ur JOIN users u ON u.id = ur.user_id
             WHERE ur.role_id = ?1 ORDER BY u.id",
        )?;
        let rows = stmt
            .query_map(params![role_id], |r| {
                Ok(UserRef { id: r.get(0)?, username: r.get(1)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 用户所属角色（内置角色在前）。
    pub fn user_roles(&self, user_id: i64) -> Result<Vec<RoleSummary>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT r.id, r.name, r.builtin_key FROM user_roles ur JOIN roles r ON r.id = ur.role_id
             WHERE ur.user_id = ?1
             ORDER BY CASE r.builtin_key WHEN 'admin' THEN 0 WHEN 'member' THEN 1 ELSE 2 END, r.id",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(RoleSummary { id: r.get(0)?, name: r.get(1)?, builtin_key: r.get(2)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 用户有效权限：管理员角色 → admin；否则角色权限 + 个人附加权限按路径合并（同路径取宽 rw > ro）。
    pub fn effective_perms(&self, user_id: i64) -> Result<EffectivePerms> {
        let conn = self.reader();
        effective_perms_conn(&conn, user_id)
    }

    pub fn create_role(&self, name: &str, description: &str, perms: &[PermInfo]) -> Result<RoleInfo> {
        let name = normalize_role_name(name)?;
        let description = normalize_role_desc(description)?;
        let perms = normalize_perm_list(perms)?;
        let conn = self.writer();
        if role_name_exists(&conn, &name, None)? {
            return Err(StoreError::conflict(format!("角色名称「{name}」已存在")));
        }
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO roles(name, description, builtin_key, created_at, updated_at) VALUES(?1, ?2, NULL, ?3, ?3)",
            params![name, description, now],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                StoreError::conflict(format!("角色名称「{name}」已存在"))
            } else {
                StoreError::internal(format!("创建角色失败: {e}"))
            }
        })?;
        let id = tx.last_insert_rowid();
        for p in &perms {
            tx.execute(
                "INSERT INTO role_perms(role_id, path, perm) VALUES(?1, ?2, ?3)",
                params![id, p.path, p.perm],
            )?;
        }
        tx.commit()?;
        self.invalidate_auth_cache();
        drop(conn);
        self.get_role(id)?.ok_or_else(|| StoreError::internal("创建角色失败"))
    }

    pub fn update_role(
        &self,
        id: i64,
        name: Option<&str>,
        description: Option<&str>,
        perms: Option<&[PermInfo]>,
    ) -> Result<RoleInfo> {
        let conn = self.writer();
        let cur = role_from_conn(&conn, id)?.ok_or_else(|| StoreError::not_found(format!("角色不存在: {id}")))?;
        let is_admin_role = cur.builtin_key.as_deref() == Some(BUILTIN_ROLE_ADMIN);
        let new_name = match name {
            Some(raw) => {
                let n = normalize_role_name(raw)?;
                if cur.builtin_key.is_some() && n != cur.name {
                    return Err(StoreError::invalid("系统角色不可重命名"));
                }
                if n != cur.name && role_name_exists(&conn, &n, Some(id))? {
                    return Err(StoreError::conflict(format!("角色名称「{n}」已存在")));
                }
                n
            }
            None => cur.name.clone(),
        };
        if perms.is_some() && is_admin_role {
            return Err(StoreError::invalid("系统管理员角色的权限固定，不可修改"));
        }
        let new_desc = match description {
            Some(d) => normalize_role_desc(d)?,
            None => cur.description.clone(),
        };
        let perms_norm = match perms {
            Some(p) => Some(normalize_perm_list(p)?),
            None => None,
        };
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE roles SET name = ?1, description = ?2, updated_at = ?3 WHERE id = ?4",
            params![new_name, new_desc, now, id],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                StoreError::conflict(format!("角色名称「{new_name}」已存在"))
            } else {
                StoreError::internal(format!("更新角色失败: {e}"))
            }
        })?;
        if let Some(np) = perms_norm.as_ref() {
            tx.execute("DELETE FROM role_perms WHERE role_id = ?1", params![id])?;
            for p in np {
                tx.execute(
                    "INSERT INTO role_perms(role_id, path, perm) VALUES(?1, ?2, ?3)",
                    params![id, p.path, p.perm],
                )?;
            }
        }
        tx.commit()?;
        self.invalidate_auth_cache();
        drop(conn);
        self.get_role(id)?.ok_or_else(|| StoreError::not_found(format!("角色不存在: {id}")))
    }

    /// 复制自定义角色（系统角色不可复制）；未指定名称时自动生成不冲突的「XX 副本」。
    pub fn copy_role(&self, id: i64, name: Option<&str>) -> Result<RoleInfo> {
        let src = self.get_role(id)?.ok_or_else(|| StoreError::not_found(format!("角色不存在: {id}")))?;
        if src.builtin_key.is_some() {
            return Err(StoreError::invalid("系统角色不可复制"));
        }
        let target_name = match name {
            Some(n) => normalize_role_name(n)?,
            None => {
                let conn = self.reader();
                let mut candidate = default_copy_name(&src.name, None);
                let mut n = 2usize;
                while role_name_exists(&conn, &candidate, None)? {
                    candidate = default_copy_name(&src.name, Some(n));
                    n += 1;
                    if n > 1000 {
                        return Err(StoreError::conflict("无法生成不重复的角色名称，请手动指定名称"));
                    }
                }
                candidate
            }
        };
        self.create_role(&target_name, &src.description, &src.permissions)
    }

    /// 删除自定义角色：成员仅解除该角色；仅属于该角色的用户自动转入「普通成员」并返回其用户名。
    pub fn delete_role(&self, id: i64) -> Result<Vec<String>> {
        let conn = self.writer();
        let cur = role_from_conn(&conn, id)?.ok_or_else(|| StoreError::not_found(format!("角色不存在: {id}")))?;
        if cur.builtin_key.is_some() {
            return Err(StoreError::invalid("系统角色不可删除"));
        }
        let member_role = builtin_role_id(&conn, BUILTIN_ROLE_MEMBER)?
            .ok_or_else(|| StoreError::internal("内置角色缺失: member"))?;
        let members: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT user_id FROM user_roles WHERE role_id = ?1")?;
            let rows = stmt
                .query_map(params![id], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let tx = conn.unchecked_transaction()?;
        let mut moved = Vec::new();
        for uid in &members {
            let remaining: i64 = tx.query_row(
                "SELECT COUNT(*) FROM user_roles WHERE user_id = ?1 AND role_id <> ?2",
                params![uid, id],
                |r| r.get(0),
            )?;
            if remaining == 0 {
                let uname: String = tx.query_row(
                    "SELECT username FROM users WHERE id = ?1",
                    params![uid],
                    |r| r.get(0),
                )?;
                moved.push(uname);
                tx.execute(
                    "INSERT OR IGNORE INTO user_roles(user_id, role_id) VALUES(?1, ?2)",
                    params![uid, member_role],
                )?;
            }
        }
        tx.execute("DELETE FROM role_perms WHERE role_id = ?1", params![id])?;
        tx.execute("DELETE FROM user_roles WHERE role_id = ?1", params![id])?;
        tx.execute("DELETE FROM roles WHERE id = ?1", params![id])?;
        sync_is_admin(&tx)?;
        tx.commit()?;
        self.invalidate_auth_cache();
        Ok(moved)
    }

    /// 全量替换角色成员（旧字段角色页双列表保存）。校验：管理员角色至少 1 人、成员移除后不得零角色。
    pub fn set_role_members(&self, role_id: i64, user_ids: &[i64]) -> Result<()> {
        let conn = self.writer();
        let role = role_from_conn(&conn, role_id)?.ok_or_else(|| StoreError::not_found(format!("角色不存在: {role_id}")))?;
        let mut new_ids: Vec<i64> = Vec::new();
        for id in user_ids {
            if !new_ids.contains(id) {
                new_ids.push(*id);
            }
        }
        for uid in &new_ids {
            if !user_exists(&conn, *uid)? {
                return Err(StoreError::not_found(format!("用户不存在: {uid}")));
            }
        }
        let current: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT user_id FROM user_roles WHERE role_id = ?1")?;
            let rows = stmt
                .query_map(params![role_id], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for uid in current.iter().filter(|uid| !new_ids.contains(uid)) {
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM user_roles WHERE user_id = ?1",
                params![uid],
                |r| r.get(0),
            )?;
            if total <= 1 {
                let uname: String = conn.query_row(
                    "SELECT username FROM users WHERE id = ?1",
                    params![uid],
                    |r| r.get(0),
                )?;
                return Err(StoreError::invalid(format!(
                    "用户「{uname}」仅属于该角色，移出后将没有任何角色，请先在用户管理中为其分配其他角色"
                )));
            }
        }
        if role.builtin_key.as_deref() == Some(BUILTIN_ROLE_ADMIN) && new_ids.is_empty() {
            return Err(StoreError::invalid("至少保留一名管理员"));
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM user_roles WHERE role_id = ?1", params![role_id])?;
        for uid in &new_ids {
            tx.execute(
                "INSERT OR IGNORE INTO user_roles(user_id, role_id) VALUES(?1, ?2)",
                params![uid, role_id],
            )?;
        }
        sync_is_admin(&tx)?;
        tx.commit()?;
        self.invalidate_auth_cache();
        Ok(())
    }

    /// 全量替换用户角色（至少一个角色；移除最后一名管理员被拒绝）。仅单测直接调用，
    /// 接口层走 `update_user_with_roles` / `create_user_with_roles`。
    #[cfg(test)]
    pub fn set_user_roles(&self, user_id: i64, role_ids: &[i64]) -> Result<()> {
        let conn = self.writer();
        if !user_exists(&conn, user_id)? {
            return Err(StoreError::not_found(format!("用户不存在: {user_id}")));
        }
        let mut new_ids: Vec<i64> = Vec::new();
        for id in role_ids {
            if !new_ids.contains(id) {
                new_ids.push(*id);
            }
        }
        if new_ids.is_empty() {
            return Err(StoreError::invalid("请至少为该用户分配一个角色"));
        }
        for rid in &new_ids {
            if !role_exists(&conn, *rid)? {
                return Err(StoreError::not_found(format!("角色不存在: {rid}")));
            }
        }
        let current = user_role_ids_conn(&conn, user_id)?;
        if let Some(aid) = builtin_role_id(&conn, BUILTIN_ROLE_ADMIN)? {
            if current.contains(&aid) && !new_ids.contains(&aid) {
                let cnt: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM user_roles WHERE role_id = ?1",
                    params![aid],
                    |r| r.get(0),
                )?;
                if cnt <= 1 {
                    return Err(StoreError::invalid("至少保留一名管理员"));
                }
            }
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM user_roles WHERE user_id = ?1", params![user_id])?;
        for rid in &new_ids {
            tx.execute(
                "INSERT OR IGNORE INTO user_roles(user_id, role_id) VALUES(?1, ?2)",
                params![user_id, rid],
            )?;
        }
        sync_is_admin(&tx)?;
        tx.commit()?;
        self.invalidate_auth_cache();
        Ok(())
    }
}

pub const ROLE_NAME_MIN: usize = 2;
pub const ROLE_NAME_MAX: usize = 20;
pub const ROLE_DESC_MAX: usize = 60;

pub fn normalize_role_name(name: &str) -> Result<String> {
    let n = name.trim();
    let len = n.chars().count();
    if n.is_empty() {
        return Err(StoreError::invalid("角色名称不能为空"));
    }
    if len < ROLE_NAME_MIN {
        return Err(StoreError::invalid("角色名称至少 2 个字符"));
    }
    if len > ROLE_NAME_MAX {
        return Err(StoreError::invalid("角色名称不能超过 20 个字符"));
    }
    Ok(n.to_string())
}

pub fn normalize_role_desc(description: &str) -> Result<String> {
    let d = description.trim();
    if d.chars().count() > ROLE_DESC_MAX {
        return Err(StoreError::invalid("角色描述不能超过 60 个字符"));
    }
    Ok(d.to_string())
}

/// 校验并规范化权限列表：路径/级别归一化、同列表内路径去重。
pub(super) fn normalize_perm_list(perms: &[PermInfo]) -> Result<Vec<PermInfo>> {
    let mut out: Vec<PermInfo> = Vec::new();
    for p in perms {
        let path = normalize_perm_path(&p.path)?;
        let perm = normalize_perm(&p.perm)?;
        if out.iter().any(|x| x.path == path) {
            return Err(StoreError::invalid(format!("权限路径重复: {path}")));
        }
        out.push(PermInfo { path, perm });
    }
    Ok(out)
}

pub(super) fn builtin_role_id(conn: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM roles WHERE builtin_key = ?1",
            params![key],
            |r| r.get::<_, i64>(0),
        )
        .optional()?)
}

pub(super) fn role_exists(conn: &Connection, id: i64) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM roles WHERE id = ?1",
        params![id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

pub(super) fn user_exists(conn: &Connection, id: i64) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM users WHERE id = ?1",
        params![id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn role_name_exists(conn: &Connection, name: &str, exclude_id: Option<i64>) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM roles WHERE name = ?1 COLLATE NOCASE AND (?2 IS NULL OR id <> ?2)",
        params![name, exclude_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

pub(super) fn user_role_ids_conn(conn: &Connection, user_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT role_id FROM user_roles WHERE user_id = ?1 ORDER BY role_id")?;
    let rows = stmt
        .query_map(params![user_id], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_role_perms(conn: &Connection, role_id: i64) -> Result<Vec<PermInfo>> {
    let mut stmt = conn.prepare("SELECT path, perm FROM role_perms WHERE role_id = ?1 ORDER BY path")?;
    let rows = stmt
        .query_map(params![role_id], |r| {
            Ok(PermInfo { path: r.get(0)?, perm: r.get(1)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn role_from_conn(conn: &Connection, id: i64) -> Result<Option<RoleInfo>> {
    let row = conn
        .query_row(
            "SELECT id, name, description, builtin_key, created_at, updated_at FROM roles WHERE id = ?1",
            params![id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((id, name, description, builtin_key, created_at, updated_at)) = row else {
        return Ok(None);
    };
    let permissions = load_role_perms(conn, id)?;
    let member_ids: Vec<i64> = {
        let mut stmt =
            conn.prepare("SELECT user_id FROM user_roles WHERE role_id = ?1 ORDER BY user_id")?;
        let rows = stmt
            .query_map(params![id], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let member_count = member_ids.len() as i64;
    Ok(Some(RoleInfo {
        id,
        name,
        description,
        builtin_key,
        permissions,
        member_count,
        member_ids,
        created_at,
        updated_at,
    }))
}

/// 合并后的有效权限（纯连接实现，供 `auth_accounts` 与 `effective_perms` 共用）。
pub(super) fn effective_perms_conn(conn: &Connection, user_id: i64) -> Result<EffectivePerms> {
    use std::collections::BTreeMap;
    let rows: Vec<(i64, Option<String>, Option<String>, Option<String>)> = {
        let mut stmt = conn.prepare(
            "SELECT r.id, r.builtin_key, rp.path, rp.perm
             FROM user_roles ur
             JOIN roles r ON r.id = ur.role_id
             LEFT JOIN role_perms rp ON rp.role_id = r.id
             WHERE ur.user_id = ?1
             ORDER BY r.id, rp.path",
        )?;
        let mapped = stmt
            .query_map(params![user_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        mapped
    };
    if rows
        .iter()
        .any(|(_, key, _, _)| key.as_deref() == Some(BUILTIN_ROLE_ADMIN))
    {
        return Ok(EffectivePerms { admin: true, rules: Vec::new() });
    }
    let mut map: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    let mut merge = |path: String, perm: String, source: String| {
        let e = map.entry(path).or_insert_with(|| (perm.clone(), Vec::new()));
        if perm == "rw" {
            e.0 = "rw".to_string();
        }
        if !e.1.contains(&source) {
            e.1.push(source);
        }
    };
    for (role_id, _key, path, perm) in rows {
        if let (Some(path), Some(perm)) = (path, perm) {
            let source = format!("role:{role_id}");
            merge(path, perm, source);
        }
    }
    for p in Store::load_perms(conn, user_id) {
        merge(p.path, p.perm, "direct".to_string());
    }
    let rules = map
        .into_iter()
        .map(|(path, (perm, sources))| EffectiveRule { path, perm, sources })
        .collect();
    Ok(EffectivePerms { admin: false, rules })
}

/// 复制角色默认名：「源名 副本」截断到 20 字符；`n` 为去重序号（None 表示首个候选）。
fn default_copy_name(src: &str, n: Option<usize>) -> String {
    let suffix = " 副本";
    let extra = n.map(|v| format!(" {v}")).unwrap_or_default();
    let used = suffix.chars().count() + extra.chars().count();
    let take = ROLE_NAME_MAX.saturating_sub(used);
    let base: String = src.trim().chars().take(take).collect();
    format!("{base}{suffix}{extra}")
}

pub fn normalize_perm_path(path: &str) -> Result<String> {
    let p = path.trim();
    if p.is_empty() || p == "/" {
        return Ok("/".to_string());
    }
    let trimmed = p.trim_matches('/');
    if trimmed.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return Err(StoreError::invalid(format!("权限路径不合法: {path}")));
    }
    if trimmed.contains(':') || trimmed.contains(',') || trimmed.contains('@') {
        return Err(StoreError::invalid("权限路径不能包含 : , @"));
    }
    Ok(format!("/{trimmed}"))
}

pub fn normalize_perm(perm: &str) -> Result<String> {
    match perm.trim().to_lowercase().as_str() {
        "ro" | "read" | "readonly" => Ok("ro".to_string()),
        "rw" | "write" | "readwrite" => Ok("rw".to_string()),
        other => return Err(StoreError::invalid(format!("未知权限: {other}"))),
    }
}


