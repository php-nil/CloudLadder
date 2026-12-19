use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermInfo {
    pub path: String,
    pub perm: String, // "ro" | "rw"
}

#[derive(Debug, Clone, Serialize)]
pub struct UserInfo {
    pub id: i64,
    pub username: String,
    pub is_admin: bool,
    pub perms: Vec<PermInfo>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionUser {
    pub id: i64,
    pub username: String,
    pub is_admin: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogRow {
    pub id: i64,
    pub ts: i64,
    pub username: String,
    pub method: String,
    pub path: String,
    pub status: i64,
    pub ip: String,
}

/// 鉴权构建使用的结构化账号条目（用户名、密码哈希、权限列表）。
#[derive(Debug, Clone)]
pub struct AuthAccount {
    pub username: String,
    pub password_hash: String,
    pub perms: Vec<PermInfo>,
}

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).ok();
            }
        }
        let conn = Connection::open(path).with_context(|| format!("open sqlite {}", path.display()))?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            CREATE TABLE IF NOT EXISTS users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                username TEXT NOT NULL UNIQUE COLLATE NOCASE,
                password_hash TEXT NOT NULL,
                is_admin INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS perms (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                path TEXT NOT NULL,
                perm TEXT NOT NULL CHECK(perm IN ('ro','rw')),
                UNIQUE(user_id, path)
            );
            CREATE TABLE IF NOT EXISTS sessions (
                token TEXT PRIMARY KEY,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                expires_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts INTEGER NOT NULL,
                username TEXT NOT NULL DEFAULT '',
                method TEXT NOT NULL,
                path TEXT NOT NULL,
                status INTEGER NOT NULL,
                ip TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_logs_ts ON logs(ts DESC);
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
        )?;
        Ok(Self { conn: Arc::new(Mutex::new(conn)) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---------- meta ----------
    pub fn get_meta(&self, key: &str) -> Option<String> {
        self.lock()
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ---------- users ----------
    pub fn user_count(&self) -> i64 {
        self.lock()
            .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
            .unwrap_or(0)
    }

    fn load_perms(conn: &Connection, user_id: i64) -> Vec<PermInfo> {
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
        let username = username.trim();
        if username.is_empty() {
            bail!("用户名不能为空");
        }
        if password.len() < 4 {
            bail!("密码至少 4 位");
        }
        if username.contains(':') || username.contains('@') {
            bail!("用户名不能包含 : 或 @");
        }
        let hash = hash_password(password)?;
        let conn = self.lock();
        let now = now_ts();
        conn.execute(
            "INSERT INTO users(username, password_hash, is_admin, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![username, hash, is_admin as i64, now],
        )
        .map_err(|e| anyhow!("创建用户失败: {e}"))?;
        let id = conn.last_insert_rowid();
        for p in perms {
            let perm = normalize_perm(&p.perm)?;
            let path = normalize_perm_path(&p.path)?;
            conn.execute(
                "INSERT OR REPLACE INTO perms(user_id, path, perm) VALUES(?1, ?2, ?3)",
                params![id, path, perm],
            )?;
        }
        let perms = Self::load_perms(&conn, id);
        Ok(UserInfo { id, username: username.to_string(), is_admin, perms, created_at: now })
    }

    pub fn get_user(&self, username: &str) -> Option<UserInfo> {
        let conn = self.lock();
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
            let conn = self.lock();
            conn.query_row("SELECT username FROM users WHERE id = ?1", params![id], |r| r.get(0))
                .optional()
                .ok()
                .flatten()?
        };
        self.get_user(&username)
    }

    pub fn verify_password(&self, username: &str, password: &str) -> Option<SessionUser> {
        let conn = self.lock();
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

    pub fn list_users(&self) -> Result<Vec<UserInfo>> {
        let conn = self.lock();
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

    pub fn update_user(
        &self,
        id: i64,
        password: Option<&str>,
        is_admin: Option<bool>,
        perms: Option<&[PermInfo]>,
    ) -> Result<UserInfo> {
        let conn = self.lock();
        let exists: Option<i64> = conn
            .query_row("SELECT id FROM users WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?;
        if exists.is_none() {
            bail!("用户不存在");
        }
        if let Some(pw) = password {
            if pw.len() < 4 {
                bail!("密码至少 4 位");
            }
            let hash = hash_password(pw)?;
            conn.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", params![hash, id])?;
            // 修改密码后使旧会话失效
            conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![id])?;
        }
        if let Some(admin) = is_admin {
            conn.execute("UPDATE users SET is_admin = ?1 WHERE id = ?2", params![admin as i64, id])?;
        }
        if let Some(perms) = perms {
            conn.execute("DELETE FROM perms WHERE user_id = ?1", params![id])?;
            for p in perms {
                let perm = normalize_perm(&p.perm)?;
                let path = normalize_perm_path(&p.path)?;
                conn.execute(
                    "INSERT OR REPLACE INTO perms(user_id, path, perm) VALUES(?1, ?2, ?3)",
                    params![id, path, perm],
                )?;
            }
        }
        let (username, is_admin, created_at): (String, i64, i64) = conn.query_row(
            "SELECT username, is_admin, created_at FROM users WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let perms = Self::load_perms(&conn, id);
        Ok(UserInfo { id, username, is_admin: is_admin != 0, perms, created_at })
    }

    pub fn delete_user(&self, id: i64) -> Result<()> {
        let conn = self.lock();
        let n = conn.execute("DELETE FROM users WHERE id = ?1", params![id])?;
        if n == 0 {
            bail!("用户不存在");
        }
        Ok(())
    }

    /// 所有需要鉴权的账号条目，供 `AccessControl::from_accounts` 结构化构建（不经 `--auth` 文本往返）。
    /// 管理员固定拥有根目录读写权限；普通用户只包含有权限条目，无任何权限的用户不加入。
    pub fn auth_accounts(&self) -> Result<Vec<AuthAccount>> {
        let users = self.list_users()?;
        let mut accounts = Vec::new();
        let conn = self.lock();
        for u in users {
            let hash: String = conn.query_row(
                "SELECT password_hash FROM users WHERE id = ?1",
                params![u.id],
                |r| r.get(0),
            )?;
            if u.is_admin {
                accounts.push(AuthAccount {
                    username: u.username,
                    password_hash: hash,
                    perms: vec![PermInfo { path: "/".to_string(), perm: "rw".to_string() }],
                });
            } else if !u.perms.is_empty() {
                accounts.push(AuthAccount { username: u.username, password_hash: hash, perms: u.perms });
            }
        }
        Ok(accounts)
    }

    // ---------- sessions ----------
    pub fn create_session(&self, user_id: i64, ttl_secs: i64) -> Result<String> {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let now = now_ts();
        self.lock().execute(
            "INSERT INTO sessions(token, user_id, expires_at, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![token, user_id, now + ttl_secs, now],
        )?;
        Ok(token)
    }

    pub fn get_session(&self, token: &str) -> Option<SessionUser> {
        let conn = self.lock();
        let now = now_ts();
        let row: Option<(i64, String, i64, i64)> = conn
            .query_row(
                "SELECT u.id, u.username, u.is_admin, s.expires_at FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token = ?1",
                params![token],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (id, username, is_admin, expires_at) = row?;
        if expires_at < now {
            let _ = conn.execute("DELETE FROM sessions WHERE token = ?1", params![token]);
            return None;
        }
        Some(SessionUser { id, username, is_admin: is_admin != 0 })
    }

    pub fn delete_session(&self, token: &str) {
        let _ = self.lock().execute("DELETE FROM sessions WHERE token = ?1", params![token]);
    }

    // ---------- logs ----------
    pub fn add_log(&self, username: Option<&str>, method: &str, path: &str, status: u16, ip: &str) {
        let _ = self.lock().execute(
            "INSERT INTO logs(ts, username, method, path, status, ip) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![now_ts(), username.unwrap_or(""), method, path, status as i64, ip],
        );
    }

    pub fn list_logs(&self, limit: i64, offset: i64, filter_user: Option<&str>, filter_method: Option<&str>) -> Result<(i64, Vec<LogRow>)> {
        let conn = self.lock();
        let fu = filter_user.unwrap_or("").trim().to_string();
        let fm = filter_method.unwrap_or("").trim().to_uppercase();
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM logs WHERE (?1 = '' OR username = ?1) AND (?2 = '' OR method = ?2)",
            params![fu, fm],
            |r| r.get(0),
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, ts, username, method, path, status, ip FROM logs
             WHERE (?1 = '' OR username = ?1) AND (?2 = '' OR method = ?2)
             ORDER BY id DESC LIMIT ?3 OFFSET ?4",
        )?;
        let rows = stmt
            .query_map(params![fu, fm, limit, offset], |r| {
                Ok(LogRow {
                    id: r.get(0)?,
                    ts: r.get(1)?,
                    username: r.get(2)?,
                    method: r.get(3)?,
                    path: r.get(4)?,
                    status: r.get(5)?,
                    ip: r.get(6)?,
                })
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok((total, rows))
    }

    pub fn log_stats(&self) -> (i64, i64, i64) {
        let conn = self.lock();
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap_or(0);
        let logs: i64 = conn.query_row("SELECT COUNT(*) FROM logs", [], |r| r.get(0)).unwrap_or(0);
        let day_start = now_ts() - 86400;
        let recent: i64 = conn
            .query_row("SELECT COUNT(*) FROM logs WHERE ts >= ?1", params![day_start], |r| r.get(0))
            .unwrap_or(0);
        (users, logs, recent)
    }
}

pub fn normalize_perm_path(path: &str) -> Result<String> {
    let p = path.trim();
    if p.is_empty() || p == "/" {
        return Ok("/".to_string());
    }
    let trimmed = p.trim_matches('/');
    if trimmed.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        bail!("权限路径不合法: {path}");
    }
    if trimmed.contains(':') || trimmed.contains(',') || trimmed.contains('@') {
        bail!("权限路径不能包含 : , @");
    }
    Ok(format!("/{trimmed}"))
}

pub fn normalize_perm(perm: &str) -> Result<String> {
    match perm.trim().to_lowercase().as_str() {
        "ro" | "read" | "readonly" => Ok("ro".to_string()),
        "rw" | "write" | "readwrite" => Ok("rw".to_string()),
        other => bail!("未知权限: {other}"),
    }
}

pub fn hash_password(password: &str) -> Result<String> {
    use sha_crypt::{PasswordHasher, ShaCrypt};
    const CHARSET: &[u8] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut salt = String::with_capacity(16);
    // uuid v4 提供 16 字节随机数，取低 6 位映射到 crypt base64 字符集
    for _ in 0..2 {
        for b in uuid::Uuid::new_v4().as_bytes() {
            if salt.len() < 16 {
                salt.push(CHARSET[(b & 0x3f) as usize] as char);
            }
        }
    }
    let hash = ShaCrypt::SHA512
        .hash_password_with_salt(password.as_bytes(), salt.as_bytes())
        .map_err(|e| anyhow!("密码哈希失败: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password_hash(password: &str, hash: &str) -> bool {
    use sha_crypt::PasswordVerifier;
    if hash.starts_with("$6$") {
        sha_crypt::ShaCrypt::SHA512
            .verify_password(password.as_bytes(), hash)
            .is_ok()
    } else {
        password == hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_roundtrip() {
        let h = hash_password("secret123").unwrap();
        assert!(h.starts_with("$6$"));
        assert!(verify_password_hash("secret123", &h));
        assert!(!verify_password_hash("wrong", &h));
    }

    #[test]
    fn store_crud() {
        let dir = std::env::temp_dir().join(format!("share-store-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let u = store
            .create_user("alice", "pass1234", false, &[PermInfo { path: "/team".into(), perm: "rw".into() }])
            .unwrap();
        assert_eq!(u.username, "alice");
        assert!(store.verify_password("alice", "pass1234").is_some());
        assert!(store.verify_password("alice", "bad").is_none());
        let accounts = store.auth_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].username, "alice");
        assert!(accounts[0].password_hash.starts_with("$6$"));
        assert_eq!(accounts[0].perms.len(), 1);
        assert_eq!(accounts[0].perms[0].path, "/team");
        assert_eq!(accounts[0].perms[0].perm, "rw");
        let admin = store.create_user("admin", "admin123", true, &[]).unwrap();
        let accounts = store.auth_accounts().unwrap();
        assert_eq!(accounts.len(), 2);
        let admin_entry = accounts.iter().find(|a| a.username == admin.username).unwrap();
        assert_eq!(admin_entry.perms.len(), 1);
        assert_eq!(admin_entry.perms[0].path, "/");
        assert_eq!(admin_entry.perms[0].perm, "rw");
        store.create_user("nobody", "pass1234", false, &[]).unwrap();
        assert_eq!(store.auth_accounts().unwrap().len(), 2, "无权限普通用户不进入鉴权账号表");
        let sessions = store.create_session(u.id, 3600).unwrap();
        assert_eq!(store.get_session(&sessions).unwrap().username, "alice");
        store.add_log(Some("alice"), "PUT", "/team/a.txt", 201, "127.0.0.1");
        let (total, logs) = store.list_logs(10, 0, Some("alice"), None).unwrap();
        assert_eq!(total, 1);
        assert_eq!(logs[0].status, 201);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
