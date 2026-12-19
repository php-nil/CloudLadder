use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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

#[derive(Debug, Clone, Serialize)]
pub struct VersionRow {
    pub id: i64,
    pub path: String,
    pub version: i64,
    pub blob_id: String,
    pub size: i64,
    pub mtime: i64,
    pub sha256: String,
    pub created_by: String,
    pub created_at: i64,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecycleRow {
    pub id: String,
    pub orig_path: String,
    pub kind: String,
    pub size: i64,
    pub blob_id: String,
    pub deleted_by: String,
    pub deleted_at: i64,
    pub expires_at: Option<i64>,
    pub restored_at: Option<i64>,
    pub meta: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShareRow {
    pub token: String,
    pub path: String,
    pub perm: String,
    #[serde(skip_serializing)]
    pub password_hash: Option<String>,
    pub expires_at: Option<i64>,
    pub max_downloads: Option<i64>,
    pub downloads: i64,
    pub created_by: String,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadSessionRow {
    pub id: String,
    pub path: String,
    pub username: String,
    pub total_size: i64,
    pub chunk_size: i64,
    pub received_bytes: i64,
    pub state: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadChunkRow {
    pub session_id: String,
    pub idx: i64,
    pub offset: i64,
    pub size: i64,
    pub sha256: String,
    pub received_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaRow {
    pub id: i64,
    pub scope: String,
    pub target: String,
    pub limit_bytes: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceRow {
    pub id: String,
    pub user_id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionRow {
    #[serde(skip_serializing)]
    pub token: String,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangeRow {
    pub seq: i64,
    pub ts: i64,
    pub path: String,
    pub kind: String,
    pub username: String,
    pub detail: String,
}

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

/// 当前数据库结构版本（写入 `PRAGMA user_version`）。
/// 1 = 基线（users/perms/sessions/logs/meta）；2 = M2 功能表（版本/回收站/共享/上传会话/配额/设备/变更日志）；
/// 3 = 文件归属索引 file_owners（配额用量统计与用户维度归属）。
pub const SCHEMA_VERSION: i64 = 3;

/// M2 功能表。所有表在 v2 一次性建好，各功能按需接入；表结构稳定后再单独演进。
const M2_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS versions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    path TEXT NOT NULL,
    version INTEGER NOT NULL,
    blob_id TEXT NOT NULL,
    size INTEGER NOT NULL DEFAULT 0,
    mtime INTEGER NOT NULL DEFAULT 0,
    sha256 TEXT,
    created_by TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    UNIQUE(path, version)
);
CREATE INDEX IF NOT EXISTS idx_versions_path ON versions(path, version DESC);
CREATE INDEX IF NOT EXISTS idx_versions_created ON versions(created_at);

CREATE TABLE IF NOT EXISTS recycle (
    id TEXT PRIMARY KEY,
    orig_path TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('file','dir')),
    size INTEGER NOT NULL DEFAULT 0,
    blob_id TEXT,
    deleted_by TEXT NOT NULL DEFAULT '',
    deleted_at INTEGER NOT NULL,
    expires_at INTEGER,
    restored_at INTEGER,
    meta TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_recycle_deleted ON recycle(deleted_at DESC);
CREATE INDEX IF NOT EXISTS idx_recycle_orig ON recycle(orig_path);

CREATE TABLE IF NOT EXISTS shares (
    token TEXT PRIMARY KEY,
    path TEXT NOT NULL,
    perm TEXT NOT NULL DEFAULT 'ro' CHECK(perm IN ('ro','rw')),
    password_hash TEXT,
    expires_at INTEGER,
    max_downloads INTEGER,
    downloads INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    revoked_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_shares_path ON shares(path);

CREATE TABLE IF NOT EXISTS upload_sessions (
    id TEXT PRIMARY KEY,
    path TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    total_size INTEGER NOT NULL,
    chunk_size INTEGER NOT NULL,
    received_bytes INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'open' CHECK(state IN ('open','completed','aborted')),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    expires_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_upload_sessions_user ON upload_sessions(username, updated_at DESC);

CREATE TABLE IF NOT EXISTS upload_chunks (
    session_id TEXT NOT NULL REFERENCES upload_sessions(id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    offset INTEGER NOT NULL,
    size INTEGER NOT NULL,
    sha256 TEXT,
    received_at INTEGER NOT NULL,
    PRIMARY KEY(session_id, idx)
);

CREATE TABLE IF NOT EXISTS quotas (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    scope TEXT NOT NULL CHECK(scope IN ('user','path')),
    target TEXT NOT NULL,
    limit_bytes INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(scope, target)
);

CREATE TABLE IF NOT EXISTS devices (
    id TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL DEFAULT '',
    token_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    last_seen_at INTEGER,
    revoked_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_devices_user ON devices(user_id);

CREATE TABLE IF NOT EXISTS changes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_changes_path ON changes(path, seq);
"#;

/// v3：文件归属与大小索引。配额按目录（前缀求和）与用户（按归属求和）计算都必须有它；
/// 启动时由 FileService 扫描共享目录补齐存量文件（owner 为空串表示未知归属）。
const M3_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS file_owners (
    path TEXT PRIMARY KEY,
    owner TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_file_owners_owner ON file_owners(owner);
"#;

/// 按 `PRAGMA user_version` 增量迁移到 `SCHEMA_VERSION`。
/// 旧库（没有 user_version 或较早版本）只补建缺失的表，不改动既有数据。
fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        bail!(
            "数据库结构版本 {version} 高于当前程序支持的版本 {SCHEMA_VERSION}，请升级 cld-server"
        );
    }
    if version < SCHEMA_VERSION {
        let tx = conn.unchecked_transaction()?;
        if version < 2 {
            tx.execute_batch(M2_SCHEMA)?;
        }
        if version < 3 {
            tx.execute_batch(M3_SCHEMA)?;
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }
    Ok(())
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
        migrate(&conn)?;
        Ok(Self { conn: Arc::new(Mutex::new(conn)) })
    }

    /// 数据库结构版本（`PRAGMA user_version`）。
    #[allow(dead_code)]
    pub fn schema_version(&self) -> i64 {
        self.lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0)
    }

    /// 指定表是否存在（供迁移测试与运维诊断使用）。
    #[cfg(test)]
    fn has_table(&self, name: &str) -> bool {
        self.lock()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![name],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0)
            .unwrap_or(false)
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

    // ---------- versions ----------
    pub fn insert_version(
        &self,
        path: &str,
        blob_id: &str,
        size: i64,
        mtime: i64,
        sha256: &str,
        created_by: &str,
        note: &str,
    ) -> Result<VersionRow> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        let version: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM versions WHERE path = ?1",
            params![path],
            |r| r.get(0),
        )?;
        let now = now_ts();
        tx.execute(
            "INSERT INTO versions(path, version, blob_id, size, mtime, sha256, created_by, created_at, note)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![path, version, blob_id, size, mtime, sha256, created_by, now, note],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(VersionRow {
            id,
            path: path.to_string(),
            version,
            blob_id: blob_id.to_string(),
            size,
            mtime,
            sha256: sha256.to_string(),
            created_by: created_by.to_string(),
            created_at: now,
            note: note.to_string(),
        })
    }

    pub fn list_versions(&self, path: &str) -> Result<Vec<VersionRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, path, version, blob_id, size, mtime, COALESCE(sha256, ''), created_by, created_at, note
             FROM versions WHERE path = ?1 ORDER BY version DESC",
        )?;
        let rows = stmt
            .query_map(params![path], map_version_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_version(&self, path: &str, version: i64) -> Result<Option<VersionRow>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT id, path, version, blob_id, size, mtime, COALESCE(sha256, ''), created_by, created_at, note
                 FROM versions WHERE path = ?1 AND version = ?2",
                params![path, version],
                map_version_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn distinct_version_paths(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT DISTINCT path FROM versions")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 按数量上限与过期时间裁剪某路径的版本，返回被删除的行（调用方负责删除对应 blob 文件）。
    pub fn prune_versions(
        &self,
        path: &str,
        max_keep: usize,
        cutoff_ts: Option<i64>,
    ) -> Result<Vec<VersionRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, path, version, blob_id, size, mtime, COALESCE(sha256, ''), created_by, created_at, note
             FROM versions WHERE path = ?1 ORDER BY version DESC",
        )?;
        let rows = stmt
            .query_map(params![path], map_version_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        let mut removed = Vec::new();
        let mut kept = 0usize;
        for row in rows {
            let expired = cutoff_ts.map(|c| row.created_at < c).unwrap_or(false);
            let over_limit = kept >= max_keep;
            if expired || over_limit {
                removed.push(row);
            } else {
                kept += 1;
            }
        }
        for r in &removed {
            conn.execute("DELETE FROM versions WHERE id = ?1", params![r.id])?;
        }
        Ok(removed)
    }

    /// 文件改名后把版本记录迁移到新路径（版本号整体偏移，保持递增且不冲突）。
    pub fn relabel_versions(&self, from: &str, to: &str) -> Result<usize> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        let offset: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM versions WHERE path = ?1",
            params![to],
            |r| r.get(0),
        )?;
        let n = tx.execute(
            "UPDATE versions SET path = ?1, version = version + ?2 WHERE path = ?3",
            params![to, offset, from],
        )?;
        tx.commit()?;
        Ok(n)
    }

    // ---------- recycle ----------
    pub fn insert_recycle(
        &self,
        id: &str,
        orig_path: &str,
        kind: &str,
        size: i64,
        blob_id: &str,
        deleted_by: &str,
        deleted_at: i64,
        expires_at: Option<i64>,
        meta: &str,
    ) -> Result<()> {
        self.lock().execute(
            "INSERT INTO recycle(id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, restored_at, meta)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)",
            params![id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, meta],
        )?;
        Ok(())
    }

    pub fn get_recycle(&self, id: &str) -> Result<Option<RecycleRow>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, restored_at, meta
                 FROM recycle WHERE id = ?1",
                params![id],
                map_recycle_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_recycle(&self) -> Result<Vec<RecycleRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, restored_at, meta
             FROM recycle ORDER BY deleted_at DESC, rowid DESC",
        )?;
        let rows = stmt
            .query_map([], map_recycle_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn delete_recycle_row(&self, id: &str) -> Result<bool> {
        let n = self
            .lock()
            .execute("DELETE FROM recycle WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- shares ----------
    pub fn create_share(
        &self,
        token: &str,
        path: &str,
        perm: &str,
        password_hash: Option<&str>,
        expires_at: Option<i64>,
        max_downloads: Option<i64>,
        created_by: &str,
    ) -> Result<ShareRow> {
        let now = now_ts();
        self.lock().execute(
            "INSERT INTO shares(token, path, perm, password_hash, expires_at, max_downloads, downloads, created_by, created_at, revoked_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, NULL)",
            params![token, path, perm, password_hash, expires_at, max_downloads, created_by, now],
        )?;
        Ok(ShareRow {
            token: token.to_string(),
            path: path.to_string(),
            perm: perm.to_string(),
            password_hash: password_hash.map(|s| s.to_string()),
            expires_at,
            max_downloads,
            downloads: 0,
            created_by: created_by.to_string(),
            created_at: now,
            revoked_at: None,
        })
    }

    pub fn get_share(&self, token: &str) -> Result<Option<ShareRow>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT token, path, perm, password_hash, expires_at, max_downloads, downloads, created_by, created_at, revoked_at
                 FROM shares WHERE token = ?1",
                params![token],
                map_share_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_shares(&self, created_by: Option<&str>) -> Result<Vec<ShareRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT token, path, perm, password_hash, expires_at, max_downloads, downloads, created_by, created_at, revoked_at
             FROM shares WHERE (?1 = '' OR created_by = ?1) ORDER BY created_at DESC, token",
        )?;
        let rows = stmt
            .query_map(params![created_by.unwrap_or("")], map_share_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn revoke_share(&self, token: &str) -> Result<bool> {
        let n = self.lock().execute(
            "UPDATE shares SET revoked_at = ?1 WHERE token = ?2 AND revoked_at IS NULL",
            params![now_ts(), token],
        )?;
        Ok(n > 0)
    }

    /// 尝试消耗一次下载次数：仅在未撤销、未过期、未超过 max_downloads 时成功。
    pub fn consume_share_download(&self, token: &str) -> Result<bool> {
        let now = now_ts();
        let n = self.lock().execute(
            "UPDATE shares SET downloads = downloads + 1
             WHERE token = ?1 AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > ?2)
               AND (max_downloads IS NULL OR downloads < max_downloads)",
            params![token, now],
        )?;
        Ok(n > 0)
    }

    // ---------- upload sessions ----------
    pub fn create_upload_session(
        &self,
        id: &str,
        path: &str,
        username: &str,
        total_size: i64,
        chunk_size: i64,
        expires_at: Option<i64>,
    ) -> Result<UploadSessionRow> {
        let now = now_ts();
        self.lock().execute(
            "INSERT INTO upload_sessions(id, path, username, total_size, chunk_size, received_bytes, state, created_at, updated_at, expires_at)
             VALUES(?1, ?2, ?3, ?4, ?5, 0, 'open', ?6, ?6, ?7)",
            params![id, path, username, total_size, chunk_size, now, expires_at],
        )?;
        Ok(UploadSessionRow {
            id: id.to_string(),
            path: path.to_string(),
            username: username.to_string(),
            total_size,
            chunk_size,
            received_bytes: 0,
            state: "open".to_string(),
            created_at: now,
            updated_at: now,
            expires_at,
        })
    }

    pub fn get_upload_session(&self, id: &str) -> Result<Option<UploadSessionRow>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT id, path, username, total_size, chunk_size, received_bytes, state, created_at, updated_at, expires_at
                 FROM upload_sessions WHERE id = ?1",
                params![id],
                map_upload_session_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_upload_sessions(&self, username: &str, state: &str) -> Result<Vec<UploadSessionRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, path, username, total_size, chunk_size, received_bytes, state, created_at, updated_at, expires_at
             FROM upload_sessions WHERE username = ?1 AND (?2 = '' OR state = ?2)
             ORDER BY updated_at DESC",
        )?;
        let rows = stmt
            .query_map(params![username, state], map_upload_session_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_expired_upload_sessions(&self, now: i64) -> Result<Vec<UploadSessionRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, path, username, total_size, chunk_size, received_bytes, state, created_at, updated_at, expires_at
             FROM upload_sessions WHERE state = 'open' AND expires_at IS NOT NULL AND expires_at < ?1",
        )?;
        let rows = stmt
            .query_map(params![now], map_upload_session_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn upsert_upload_chunk(
        &self,
        session_id: &str,
        idx: i64,
        offset: i64,
        size: i64,
        sha256: &str,
    ) -> Result<i64> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        let now = now_ts();
        tx.execute(
            "INSERT INTO upload_chunks(session_id, idx, offset, size, sha256, received_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(session_id, idx) DO UPDATE SET
                offset = excluded.offset, size = excluded.size,
                sha256 = excluded.sha256, received_at = excluded.received_at",
            params![session_id, idx, offset, size, sha256, now],
        )?;
        let received: i64 = tx.query_row(
            "SELECT COALESCE(SUM(size), 0) FROM upload_chunks WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE upload_sessions SET received_bytes = ?1, updated_at = ?2 WHERE id = ?3",
            params![received, now, session_id],
        )?;
        tx.commit()?;
        Ok(received)
    }

    pub fn list_upload_chunks(&self, session_id: &str) -> Result<Vec<UploadChunkRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT session_id, idx, offset, size, COALESCE(sha256, ''), received_at
             FROM upload_chunks WHERE session_id = ?1 ORDER BY idx",
        )?;
        let rows = stmt
            .query_map(params![session_id], |r| {
                Ok(UploadChunkRow {
                    session_id: r.get(0)?,
                    idx: r.get(1)?,
                    offset: r.get(2)?,
                    size: r.get(3)?,
                    sha256: r.get(4)?,
                    received_at: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn set_upload_state(&self, id: &str, state: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE upload_sessions SET state = ?1, updated_at = ?2 WHERE id = ?3",
            params![state, now_ts(), id],
        )?;
        Ok(())
    }

    pub fn delete_upload_session(&self, id: &str) -> Result<bool> {
        let n = self
            .lock()
            .execute("DELETE FROM upload_sessions WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- quotas ----------
    pub fn list_quotas(&self) -> Result<Vec<QuotaRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, scope, target, limit_bytes, updated_at FROM quotas ORDER BY scope, target",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(QuotaRow {
                    id: r.get(0)?,
                    scope: r.get(1)?,
                    target: r.get(2)?,
                    limit_bytes: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn upsert_quota(&self, scope: &str, target: &str, limit_bytes: i64) -> Result<QuotaRow> {
        let conn = self.lock();
        let now = now_ts();
        conn.execute(
            "INSERT INTO quotas(scope, target, limit_bytes, updated_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(scope, target) DO UPDATE SET limit_bytes = excluded.limit_bytes, updated_at = excluded.updated_at",
            params![scope, target, limit_bytes, now],
        )?;
        let row = conn.query_row(
            "SELECT id, scope, target, limit_bytes, updated_at FROM quotas WHERE scope = ?1 AND target = ?2",
            params![scope, target],
            |r| {
                Ok(QuotaRow {
                    id: r.get(0)?,
                    scope: r.get(1)?,
                    target: r.get(2)?,
                    limit_bytes: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            },
        )?;
        Ok(row)
    }

    pub fn delete_quota(&self, id: i64) -> Result<bool> {
        let n = self.lock().execute("DELETE FROM quotas WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- file owners / usage ----------
    pub fn set_file_owner(&self, path: &str, owner: &str, size: i64) -> Result<()> {
        self.lock().execute(
            "INSERT INTO file_owners(path, owner, size, updated_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET owner = excluded.owner, size = excluded.size, updated_at = excluded.updated_at",
            params![path, owner, size, now_ts()],
        )?;
        Ok(())
    }

    pub fn get_file_owner(&self, path: &str) -> Result<Option<(String, i64)>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT owner, size FROM file_owners WHERE path = ?1",
                params![path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_file_owner_paths(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT path FROM file_owners")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 删除单个文件（`is_dir=false`）或整个目录前缀（`is_dir=true`）的归属记录。
    pub fn remove_file_owner(&self, path: &str, is_dir: bool) -> Result<()> {
        let conn = self.lock();
        if is_dir && path != "/" {
            conn.execute(
                "DELETE FROM file_owners WHERE path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/'",
                params![path],
            )?;
        } else if path == "/" {
            conn.execute("DELETE FROM file_owners", [])?;
        } else {
            conn.execute("DELETE FROM file_owners WHERE path = ?1", params![path])?;
        }
        Ok(())
    }

    pub fn remove_file_owner_exact(&self, path: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM file_owners WHERE path = ?1", params![path])?;
        Ok(())
    }

    /// 移动/改名后同步归属记录；目标位置已有记录时先清除。
    pub fn rename_file_owner(&self, from: &str, to: &str, is_dir: bool) -> Result<()> {
        let conn = self.lock();
        if is_dir && to != "/" {
            conn.execute(
                "DELETE FROM file_owners WHERE path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/'",
                params![to],
            )?;
        } else if to == "/" {
            conn.execute("DELETE FROM file_owners", [])?;
        } else {
            conn.execute("DELETE FROM file_owners WHERE path = ?1", params![to])?;
        }
        if is_dir && from != "/" {
            conn.execute(
                "UPDATE file_owners SET path = ?1 || substr(path, length(?2) + 1)
                 WHERE path = ?2 OR substr(path, 1, length(?2) + 1) = ?2 || '/'",
                params![to, from],
            )?;
        } else {
            conn.execute(
                "UPDATE file_owners SET path = ?1 WHERE path = ?2",
                params![to, from],
            )?;
        }
        Ok(())
    }

    pub fn file_owner_usage(&self, owner: &str) -> Result<i64> {
        let total: i64 = self.lock().query_row(
            "SELECT COALESCE(SUM(size), 0) FROM file_owners WHERE owner = ?1",
            params![owner],
            |r| r.get(0),
        )?;
        Ok(total)
    }

    /// 目录（前缀）下已跟踪文件的总大小；`/` 表示整个共享根。
    pub fn file_usage_under(&self, dir: &str) -> Result<i64> {
        let conn = self.lock();
        let total: i64 = if dir == "/" || dir.is_empty() {
            conn.query_row("SELECT COALESCE(SUM(size), 0) FROM file_owners", [], |r| r.get(0))?
        } else {
            conn.query_row(
                "SELECT COALESCE(SUM(size), 0) FROM file_owners WHERE path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/'",
                params![dir],
                |r| r.get(0),
            )?
        };
        Ok(total)
    }

    pub fn total_tracked_usage(&self) -> Result<i64> {
        self.file_usage_under("/")
    }

    // ---------- devices ----------
    pub fn create_device(&self, user_id: i64, name: &str) -> Result<(DeviceRow, String)> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let token = format!(
            "cld_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let token_hash = hash_device_token(&token);
        let now = now_ts();
        self.lock().execute(
            "INSERT INTO devices(id, user_id, name, token_hash, created_at, last_seen_at, revoked_at)
             VALUES(?1, ?2, ?3, ?4, ?5, NULL, NULL)",
            params![id, user_id, name, token_hash, now],
        )?;
        Ok((
            DeviceRow {
                id,
                user_id,
                name: name.to_string(),
                created_at: now,
                last_seen_at: None,
                revoked_at: None,
            },
            token,
        ))
    }

    pub fn list_devices(&self, user_id: i64) -> Result<Vec<DeviceRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, name, created_at, last_seen_at, revoked_at
             FROM devices WHERE user_id = ?1 ORDER BY created_at DESC, id",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(DeviceRow {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    name: r.get(2)?,
                    created_at: r.get(3)?,
                    last_seen_at: r.get(4)?,
                    revoked_at: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn revoke_device(&self, user_id: Option<i64>, id: &str) -> Result<bool> {
        let n = self.lock().execute(
            "UPDATE devices SET revoked_at = ?1
             WHERE id = ?2 AND revoked_at IS NULL AND (?3 IS NULL OR user_id = ?3)",
            params![now_ts(), id, user_id],
        )?;
        Ok(n > 0)
    }

    /// 用设备令牌解析用户（`username` 为 `Some` 时要求令牌归属该用户，用于 Basic 密码位）。
    pub fn device_user_by_token(&self, token: &str, username: Option<&str>) -> Option<SessionUser> {
        let hash = hash_device_token(token);
        let conn = self.lock();
        let row: Option<(i64, String, i64, String)> = conn
            .query_row(
                "SELECT u.id, u.username, u.is_admin, d.id FROM devices d JOIN users u ON u.id = d.user_id
                 WHERE d.token_hash = ?1 AND d.revoked_at IS NULL AND (?2 IS NULL OR u.username = ?2)
                 LIMIT 1",
                params![hash, username],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .ok()
            .flatten();
        drop(conn);
        let (id, uname, is_admin, device_id) = row?;
        let _ = self.lock().execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2",
            params![now_ts(), device_id],
        );
        Some(SessionUser { id, username: uname, is_admin: is_admin != 0 })
    }

    // ---------- sessions (list/revoke) ----------
    pub fn list_sessions(&self, user_id: i64) -> Result<Vec<SessionRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT token, created_at, expires_at FROM sessions WHERE user_id = ?1 AND expires_at > ?2 ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![user_id, now_ts()], |r| {
                Ok(SessionRow { token: r.get(0)?, created_at: r.get(1)?, expires_at: r.get(2)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 注销该用户除 `keep_token` 之外的全部网页会话（`None` 表示全部注销）。
    pub fn delete_other_sessions(&self, user_id: i64, keep_token: Option<&str>) -> Result<usize> {
        let conn = self.lock();
        let n = match keep_token {
            Some(tok) => conn.execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND token <> ?2",
                params![user_id, tok],
            )?,
            None => conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?,
        };
        Ok(n)
    }

    pub fn delete_expired_sessions(&self) -> Result<usize> {
        let n = self
            .lock()
            .execute("DELETE FROM sessions WHERE expires_at <= ?1", params![now_ts()])?;
        Ok(n)
    }

    // ---------- changes ----------
    pub fn add_change(&self, path: &str, kind: &str, username: &str, detail: &str) {
        let _ = self.lock().execute(
            "INSERT INTO changes(ts, path, kind, username, detail) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![now_ts(), path, kind, username, detail],
        );
    }

    pub fn list_changes(&self, since: i64, limit: i64) -> Result<Vec<ChangeRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT seq, ts, path, kind, username, detail FROM changes WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![since, limit], |r| {
                Ok(ChangeRow {
                    seq: r.get(0)?,
                    ts: r.get(1)?,
                    path: r.get(2)?,
                    kind: r.get(3)?,
                    username: r.get(4)?,
                    detail: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn latest_change_seq(&self) -> i64 {
        self.lock()
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM changes", [], |r| r.get(0))
            .unwrap_or(0)
    }
}

pub fn hash_device_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn map_version_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<VersionRow> {
    Ok(VersionRow {
        id: r.get(0)?,
        path: r.get(1)?,
        version: r.get(2)?,
        blob_id: r.get(3)?,
        size: r.get(4)?,
        mtime: r.get(5)?,
        sha256: r.get(6)?,
        created_by: r.get(7)?,
        created_at: r.get(8)?,
        note: r.get(9)?,
    })
}

fn map_recycle_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RecycleRow> {
    Ok(RecycleRow {
        id: r.get(0)?,
        orig_path: r.get(1)?,
        kind: r.get(2)?,
        size: r.get(3)?,
        blob_id: r.get(4)?,
        deleted_by: r.get(5)?,
        deleted_at: r.get(6)?,
        expires_at: r.get(7)?,
        restored_at: r.get(8)?,
        meta: r.get(9)?,
    })
}

fn map_share_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ShareRow> {
    Ok(ShareRow {
        token: r.get(0)?,
        path: r.get(1)?,
        perm: r.get(2)?,
        password_hash: r.get(3)?,
        expires_at: r.get(4)?,
        max_downloads: r.get(5)?,
        downloads: r.get(6)?,
        created_by: r.get(7)?,
        created_at: r.get(8)?,
        revoked_at: r.get(9)?,
    })
}

fn map_upload_session_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<UploadSessionRow> {
    Ok(UploadSessionRow {
        id: r.get(0)?,
        path: r.get(1)?,
        username: r.get(2)?,
        total_size: r.get(3)?,
        chunk_size: r.get(4)?,
        received_bytes: r.get(5)?,
        state: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        expires_at: r.get(9)?,
    })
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

    #[test]
    fn schema_v2_tables_created() {
        let dir = std::env::temp_dir().join(format!("cld-store-v2-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        assert_eq!(store.schema_version(), SCHEMA_VERSION);
        for table in [
            "users",
            "perms",
            "sessions",
            "logs",
            "meta",
            "versions",
            "recycle",
            "shares",
            "upload_sessions",
            "upload_chunks",
            "quotas",
            "devices",
            "changes",
            "file_owners",
        ] {
            assert!(store.has_table(table), "missing table {table}");
        }
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_db_without_user_version_migrates() {
        let dir = std::env::temp_dir().join(format!("cld-store-legacy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("legacy.db");
        {
            // 模拟 M2 之前的老库：只有 users 表与一条管理员记录，user_version = 0。
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE users (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
                    password_hash TEXT NOT NULL,
                    is_admin INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL
                );
                INSERT INTO users(username, password_hash, is_admin, created_at)
                VALUES('legacy', '$6$legacyhash', 1, 100);
                "#,
            )
            .unwrap();
        }
        let store = Store::open(&db).unwrap();
        assert_eq!(store.schema_version(), SCHEMA_VERSION);
        let user = store.get_user("legacy").expect("existing user must survive migration");
        assert!(user.is_admin);
        assert!(store.has_table("versions"));
        assert!(store.has_table("recycle"));
        assert!(store.has_table("file_owners"));
        drop(store);
        // 再次打开幂等，不重复建表报错、不丢数据。
        let store = Store::open(&db).unwrap();
        assert_eq!(store.schema_version(), SCHEMA_VERSION);
        assert!(store.get_user("legacy").is_some());
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn newer_schema_version_is_rejected() {
        let dir = std::env::temp_dir().join(format!("cld-store-future-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("future.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("PRAGMA user_version = 99;").unwrap();
        }
        let err = match Store::open(&db) {
            Ok(_) => panic!("expected schema version error"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("高于当前程序支持"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
