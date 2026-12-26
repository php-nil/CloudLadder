//! Store 领域方法：用户、个人附加权限（`perms`）与账号读取。

use super::*;
use super::roles::{
    builtin_role_id, effective_perms_conn, normalize_perm_list, role_exists, user_role_ids_conn,
};
use super::schema::sync_is_admin;

impl Store {
    // ---------- users ----------
    pub fn user_count(&self) -> i64 {
        self.reader()
            .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
            .unwrap_or(0)
    }

    pub(super) fn load_perms(conn: &Connection, user_id: i64) -> Vec<PermInfo> {
        let mut stmt = conn
            .prepare("SELECT path, perm FROM perms WHERE user_id = ?1 ORDER BY path")
            .unwrap();
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(PermInfo { path: r.get(0)?, perm: r.get(1)? })
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    pub fn create_user(&self, username: &str, password: &str, is_admin: bool, perms: &[PermInfo]) -> Result<UserInfo> {
        self.create_user_with_roles(username, password, None, is_admin, perms)
    }

    /// 创建用户并显式指定角色（`role_ids` 优先于 `is_admin`）。
    /// `role_ids=None` 时按旧语义分配：管理员 → admin 角色，否则 → member 角色。
    pub fn create_user_with_roles(
        &self,
        username: &str,
        password: &str,
        role_ids: Option<&[i64]>,
        is_admin: bool,
        perms: &[PermInfo],
    ) -> Result<UserInfo> {
        let username = username.trim();
        if username.is_empty() {
            return Err(StoreError::invalid("用户名不能为空"));
        }
        if password.len() < 4 {
            return Err(StoreError::invalid("密码至少 4 位"));
        }
        if username.contains(':') || username.contains('@') {
            return Err(StoreError::invalid("用户名不能包含 : 或 @"));
        }
        let perms = normalize_perm_list(perms)?;
        let hash = hash_password(password)?;
        let nt_hash = hex::encode(crate::utils::nt_hash(password));
        let conn = self.writer();
        let role_ids: Vec<i64> = match role_ids {
            Some(ids) => {
                let mut v: Vec<i64> = Vec::new();
                for id in ids {
                    if !v.contains(id) {
                        v.push(*id);
                    }
                }
                if v.is_empty() {
                    return Err(StoreError::invalid("请至少为该用户分配一个角色"));
                }
                for id in &v {
                    if !role_exists(&conn, *id)? {
                        return Err(StoreError::not_found(format!("角色不存在: {id}")));
                    }
                }
                v
            }
            None => {
                let key = if is_admin { BUILTIN_ROLE_ADMIN } else { BUILTIN_ROLE_MEMBER };
                let id = builtin_role_id(&conn, key)?
                    .ok_or_else(|| StoreError::internal(format!("内置角色缺失: {key}")))?;
                vec![id]
            }
        };
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO users(username, password_hash, nt_hash, is_admin, created_at) VALUES(?1, ?2, ?3, 0, ?4)",
            params![username, hash, nt_hash, now],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                StoreError::conflict("用户名已存在")
            } else {
                StoreError::internal(format!("创建用户失败: {e}"))
            }
        })?;
        let id = tx.last_insert_rowid();
        for rid in &role_ids {
            tx.execute(
                "INSERT OR IGNORE INTO user_roles(user_id, role_id) VALUES(?1, ?2)",
                params![id, rid],
            )?;
        }
        sync_is_admin(&tx)?;
        for p in &perms {
            tx.execute(
                "INSERT OR REPLACE INTO perms(user_id, path, perm) VALUES(?1, ?2, ?3)",
                params![id, p.path, p.perm],
            )?;
        }
        tx.commit()?;
        self.invalidate_auth_cache();
        drop(conn);
        self.get_user_by_id(id).ok_or_else(|| StoreError::internal("创建用户失败"))
    }

    pub fn get_user(&self, username: &str) -> Option<UserInfo> {
        let conn = self.reader();
        let (id, username, is_admin, created_at): (i64, String, i64, i64) = conn
            .query_row(
                "SELECT id, username, is_admin, created_at FROM users WHERE username = ?1",
                params![username],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .ok()
            .flatten()?;
        let perms = Self::load_perms(&conn, id);
        Some(UserInfo { id, username, is_admin: is_admin != 0, perms, created_at })
    }

    pub fn get_user_by_id(&self, id: i64) -> Option<UserInfo> {
        let username: String = {
            let conn = self.reader();
            conn.query_row("SELECT username FROM users WHERE id = ?1", params![id], |r| r.get(0))
                .optional()
                .ok()
                .flatten()?
        };
        self.get_user(&username)
    }

    pub fn verify_password(&self, username: &str, password: &str) -> Option<SessionUser> {
        let conn = self.reader();
        let row: Option<(i64, String, String, i64)> = conn
            .query_row(
                "SELECT id, username, password_hash, is_admin FROM users WHERE username = ?1",
                params![username],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .ok()
            .flatten();
        drop(conn);
        let (id, username, hash, is_admin) = row?;
        if verify_password_hash(password, &hash) {
            Some(SessionUser { id, username, is_admin: is_admin != 0 })
        } else {
            None
        }
    }

    fn password_cache_key(username: &str, password: &str) -> (String, String) {
        (
            username.to_ascii_lowercase(),
            hex::encode(Sha256::digest(password.as_bytes())),
        )
    }

    fn verify_password_and_cache(&self, username: &str, password: &str) -> Option<SessionUser> {
        let user = self.verify_password(username, password);
        auth_cache_put(
            &self.auth_cache.passwords,
            Self::password_cache_key(username, password),
            user.clone(),
            user.is_some(),
        );
        user
    }

    /// 同步密码校验（带短 TTL 缓存；命中不再查库、不重算 sha512-crypt）。仅单测使用。
    #[cfg(test)]
    pub fn verify_password_cached(&self, username: &str, password: &str) -> Option<SessionUser> {
        let key = Self::password_cache_key(username, password);
        if let Some(hit) = auth_cache_peek(&self.auth_cache.passwords, &key) {
            self.metrics.password_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.password_cache_misses.fetch_add(1, Ordering::Relaxed);
        self.verify_password_and_cache(username, password)
    }

    /// 异步密码校验：命中内存缓存直接返回；未命中在 blocking 线程池查库 + sha512-crypt。
    pub async fn verify_password_async(&self, username: String, password: String) -> Option<SessionUser> {
        let key = Self::password_cache_key(&username, &password);
        if let Some(hit) = auth_cache_peek(&self.auth_cache.passwords, &key) {
            self.metrics.password_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.password_cache_misses.fetch_add(1, Ordering::Relaxed);
        self.blocking(move |s| s.verify_password_and_cache(&username, &password))
            .await
    }

    pub fn list_users(&self) -> Result<Vec<UserInfo>> {
        let conn = self.reader();
        let mut stmt = conn.prepare("SELECT id, username, is_admin, created_at FROM users ORDER BY id")?;
        let rows: Vec<(i64, String, i64, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        let mut out = Vec::new();
        for (id, username, is_admin, created_at) in rows {
            let perms = Self::load_perms(&conn, id);
            out.push(UserInfo { id, username, is_admin: is_admin != 0, perms, created_at });
        }
        Ok(out)
    }

    /// 兼容包装：不带显式角色集合（仅单测使用）。
    #[cfg(test)]
    pub fn update_user(
        &self,
        id: i64,
        password: Option<&str>,
        is_admin: Option<bool>,
        perms: Option<&[PermInfo]>,
    ) -> Result<UserInfo> {
        self.update_user_with_roles(id, password, is_admin, perms, None)
    }

    /// 更新用户（密码 / 旧语义管理员开关 / 个人附加权限 / 显式角色集合）。
    /// - `role_ids=Some`：按集合全量替换用户角色（优先级最高，忽略 `is_admin`）；
    /// - `role_ids=None, is_admin=Some`：旧字段兼容，只增删 admin 角色（降级后无角色则回到 member）；
    /// - `perms` 表示个人附加权限（`None` 表示不改）。
    pub fn update_user_with_roles(
        &self,
        id: i64,
        password: Option<&str>,
        is_admin: Option<bool>,
        perms: Option<&[PermInfo]>,
        role_ids: Option<&[i64]>,
    ) -> Result<UserInfo> {
        let conn = self.writer();
        let existing: Option<i64> = conn
            .query_row("SELECT id FROM users WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?;
        if existing.is_none() {
            return Err(StoreError::not_found("用户不存在"));
        }
        if let Some(pw) = password {
            if pw.len() < 4 {
                return Err(StoreError::invalid("密码至少 4 位"));
            }
        }
        let perms_norm = match perms {
            Some(p) => Some(normalize_perm_list(p)?),
            None => None,
        };
        let current_roles: Vec<i64> = user_role_ids_conn(&conn, id)?;
        let admin_role = builtin_role_id(&conn, BUILTIN_ROLE_ADMIN)?;
        let new_roles: Option<Vec<i64>> = if let Some(ids) = role_ids {
            let mut v: Vec<i64> = Vec::new();
            for rid in ids {
                if !v.contains(rid) {
                    v.push(*rid);
                }
            }
            if v.is_empty() {
                return Err(StoreError::invalid("请至少为该用户分配一个角色"));
            }
            for rid in &v {
                if !role_exists(&conn, *rid)? {
                    return Err(StoreError::not_found(format!("角色不存在: {rid}")));
                }
            }
            Some(v)
        } else if let Some(flag) = is_admin {
            let admin_id = admin_role.ok_or_else(|| StoreError::internal("内置角色缺失: admin"))?;
            let mut v = current_roles.clone();
            if flag {
                if !v.contains(&admin_id) {
                    v.push(admin_id);
                }
            } else {
                v.retain(|x| *x != admin_id);
                if v.is_empty() {
                    let member_id = builtin_role_id(&conn, BUILTIN_ROLE_MEMBER)?
                        .ok_or_else(|| StoreError::internal("内置角色缺失: member"))?;
                    v.push(member_id);
                }
            }
            Some(v)
        } else {
            None
        };
        if let (Some(aid), Some(nr)) = (admin_role, new_roles.as_ref()) {
            let was_admin = current_roles.contains(&aid);
            let will_admin = nr.contains(&aid);
            if was_admin && !will_admin {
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
        let pw_hash = match password {
            Some(pw) => Some((hash_password(pw)?, hex::encode(crate::utils::nt_hash(pw)))),
            None => None,
        };
        let tx = conn.unchecked_transaction()?;
        if let Some((hash, nt_hash)) = pw_hash {
            tx.execute(
                "UPDATE users SET password_hash = ?1, nt_hash = ?2 WHERE id = ?3",
                params![hash, nt_hash, id],
            )?;
            // 修改密码后使该用户旧网页会话失效
            tx.execute("DELETE FROM sessions WHERE user_id = ?1", params![id])?;
        }
        if let Some(nr) = new_roles.as_ref() {
            tx.execute("DELETE FROM user_roles WHERE user_id = ?1", params![id])?;
            for rid in nr {
                tx.execute(
                    "INSERT OR IGNORE INTO user_roles(user_id, role_id) VALUES(?1, ?2)",
                    params![id, rid],
                )?;
            }
            sync_is_admin(&tx)?;
        }
        if let Some(np) = perms_norm.as_ref() {
            tx.execute("DELETE FROM perms WHERE user_id = ?1", params![id])?;
            for p in np {
                tx.execute(
                    "INSERT OR REPLACE INTO perms(user_id, path, perm) VALUES(?1, ?2, ?3)",
                    params![id, p.path, p.perm],
                )?;
            }
        }
        tx.commit()?;
        self.invalidate_auth_cache();
        drop(conn);
        self.get_user_by_id(id).ok_or_else(|| StoreError::not_found("用户不存在"))
    }

    pub fn delete_user(&self, id: i64) -> Result<()> {
        let conn = self.writer();
        if let Some(aid) = builtin_role_id(&conn, BUILTIN_ROLE_ADMIN)? {
            let is_admin_member: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM user_roles WHERE user_id = ?1 AND role_id = ?2)",
                params![id, aid],
                |r| r.get(0),
            )?;
            if is_admin_member != 0 {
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
        let n = conn.execute("DELETE FROM users WHERE id = ?1", params![id])?;
        if n == 0 {
            return Err(StoreError::not_found("用户不存在"));
        }
        self.invalidate_auth_cache();
        Ok(())
    }

    /// SMB 登录凭据快照：用户名 → NT hash（仅包含已生成凭据的用户）。
    pub fn smb_credentials(&self) -> Result<Vec<(String, [u8; 16])>> {
        let conn = self.reader();
        let mut stmt = conn.prepare("SELECT username, nt_hash FROM users WHERE nt_hash <> ''")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (username, nt_hex) = row?;
            if let Ok(bytes) = hex::decode(&nt_hex) {
                if let Ok(hash) = <[u8; 16]>::try_from(bytes.as_slice()) {
                    out.push((username, hash));
                }
            }
        }
        Ok(out)
    }

    /// 尚未生成 SMB 凭据的用户（存量库迁移后需重设密码；启动时提示用）。
    pub fn users_without_smb_credentials(&self) -> Vec<String> {
        let conn = self.reader();
        let Ok(mut stmt) = conn.prepare("SELECT username FROM users WHERE nt_hash = '' ORDER BY id")
        else {
            return Vec::new();
        };
        stmt.query_map([], |r| r.get::<_, String>(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    /// 所有需要鉴权的账号条目，供 `AccessControl::from_accounts` 结构化构建（不经 `--auth` 文本往返）。
    /// 管理员（属于 admin 角色）固定拥有根目录读写权限；普通用户使用「角色并集 + 个人附加权限」
    /// 合并后的有效规则，无任何有效规则的用户不加入。
    pub fn auth_accounts(&self) -> Result<Vec<AuthAccount>> {
        let conn = self.reader();
        let users: Vec<(i64, String, String)> = {
            let mut stmt = conn.prepare("SELECT id, username, password_hash FROM users ORDER BY id")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut accounts = Vec::new();
        for (id, username, password_hash) in users {
            let eff = effective_perms_conn(&conn, id)?;
            if eff.admin {
                accounts.push(AuthAccount {
                    username,
                    password_hash,
                    perms: vec![PermInfo { path: "/".to_string(), perm: "rw".to_string() }],
                });
            } else if !eff.rules.is_empty() {
                accounts.push(AuthAccount {
                    username,
                    password_hash,
                    perms: eff
                        .rules
                        .into_iter()
                        .map(|r| PermInfo { path: r.path, perm: r.perm })
                        .collect(),
                });
            }
        }
        Ok(accounts)
    }
}

