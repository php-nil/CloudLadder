//! Schema 版本与迁移：基线建表、逐版本幂等迁移与 `user_version` 维护。

use super::*;


/// 当前数据库结构版本（写入 `PRAGMA user_version`）。
/// 1 = 基线（users/perms/sessions/logs/meta）；2 = M2 功能表（版本/回收站/共享/上传会话/配额/设备/变更日志）；
/// 3 = 文件归属索引 file_owners（配额用量统计与用户维度归属）；
/// 4 = 角色与权限（roles/role_perms/user_roles；存量用户按 is_admin 映射到内置角色）；
/// 5 = 历史版本内容对象库（objects/blob_refs；版本 blob 去重与引用计数，`versions.blob_id` 改存 sha256）；
/// 6 = 表治理索引（logs 按用户/方法过滤、changes 按时间裁剪）；
/// 7 = 用户 SMB 凭据（users.nt_hash，与登录密码同明文生成，供内嵌 SMB 的 NTLMv2 校验）。
pub const SCHEMA_VERSION: i64 = 7;

/// v1 基线表（users/perms/sessions/logs/meta）与连接级 PRAGMA，`open_with_settings` 建库时应用。
/// 新增/变更表结构统一写入本文件，`conn.rs` 不再内联 DDL。
pub(super) const BASELINE_SCHEMA: &str = r#"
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
"#;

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

/// v4：角色维度（RBAC）。`perms` 表保留为「个人附加权限」；内置角色 admin/member 承担默认授权，
/// 用户可多角色（有效权限取并集，同路径取宽），`users.is_admin` 作为 admin 角色成员关系的冗余缓存同步维护。
const M4_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS roles (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    description TEXT NOT NULL DEFAULT '',
    builtin_key TEXT UNIQUE,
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
"#;

/// v5：历史版本内容对象库（CAS）。
/// - `objects`：内容对象元数据 + 引用计数 + 归零时间（延迟清理宽限期）；
/// - `blob_refs`：引用关系（当前 `kind='version'`，`ref_id=versions.id`）。
/// 文件本体位于 `data-dir/objects/<sha 前 2 位>/<sha256>`，由 `FileService` 落盘与对账。
const M5_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS objects (
    sha256 TEXT PRIMARY KEY,
    size INTEGER NOT NULL DEFAULT 0,
    refcount INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    unlinked_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_objects_unlinked ON objects(refcount, unlinked_at);
CREATE TABLE IF NOT EXISTS blob_refs (
    kind TEXT NOT NULL,
    ref_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY(kind, ref_id)
);
CREATE INDEX IF NOT EXISTS idx_blob_refs_sha ON blob_refs(sha256);
"#;

/// v6：日志与变更日志的表治理索引（按用户/方法过滤日志、按时间裁剪变更日志）。
/// `idx_changes_ts` 在迁移时按 changes 表存在与否条件创建（极简模拟库可能没有该表）。
const M6_SCHEMA: &str = r#"
CREATE INDEX IF NOT EXISTS idx_logs_user_id ON logs(username, id DESC);
CREATE INDEX IF NOT EXISTS idx_logs_method_id ON logs(method, id DESC);
"#;

/// v7：用户 SMB 凭据。`nt_hash` 为 32 位十六进制 NT hash；空串表示尚未生成（存量库需重设密码）。
const M7_SCHEMA: &str = r#"
ALTER TABLE users ADD COLUMN nt_hash TEXT NOT NULL DEFAULT '';
"#;

/// 内置系统角色说明（初始数据）。
const BUILTIN_ADMIN_NAME: &str = "系统管理员";
const BUILTIN_ADMIN_DESC: &str =
    "拥有全部目录的读写权限，并可进入管理后台管理用户、角色与系统设置。";
const BUILTIN_MEMBER_NAME: &str = "普通成员";
const BUILTIN_MEMBER_DESC: &str =
    "新建用户的默认角色。可在此设置全员默认的目录权限，再为部门单独建立角色。";

/// 按 `PRAGMA user_version` 增量迁移到 `SCHEMA_VERSION`。
/// 旧库（没有 user_version 或较早版本）只补建缺失的表，不改动既有数据。
pub(super) fn migrate(conn: &Connection) -> Result<()> {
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
        if version < 4 {
            migrate_v4(&tx)?;
        }
        if version < 5 {
            tx.execute_batch(M5_SCHEMA)?;
            // 正常 v3+ 库必带 versions 表；仅在极简/人工模拟库缺表时跳过（避免建索引失败）。
            let has_versions: i64 = tx.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'versions'",
                [],
                |r| r.get(0),
            )?;
            if has_versions > 0 {
                tx.execute_batch(
                    "CREATE INDEX IF NOT EXISTS idx_versions_blob ON versions(blob_id);",
                )?;
            }
        }
        if version < 6 {
            tx.execute_batch(M6_SCHEMA)?;
            let has_changes: i64 = tx.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'changes'",
                [],
                |r| r.get(0),
            )?;
            if has_changes > 0 {
                tx.execute_batch("CREATE INDEX IF NOT EXISTS idx_changes_ts ON changes(ts);")?;
            }
        }
        if version < 7 {
            tx.execute_batch(M7_SCHEMA)?;
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }
    Ok(())
}

/// v3 → v4：建角色表、写入内置角色、把存量用户按 is_admin 归入 admin/member 角色。
/// 幂等：已存在的内置角色复用，只为尚无任何角色的用户补默认角色（`perms` 原样保留为个人附加权限）。
fn migrate_v4(tx: &Connection) -> Result<()> {
    tx.execute_batch(M4_SCHEMA)?;
    let now = now_ts();
    let admin_role = ensure_builtin_role(
        tx,
        BUILTIN_ROLE_ADMIN,
        BUILTIN_ADMIN_NAME,
        BUILTIN_ADMIN_DESC,
        now,
    )?;
    let member_role = ensure_builtin_role(
        tx,
        BUILTIN_ROLE_MEMBER,
        BUILTIN_MEMBER_NAME,
        BUILTIN_MEMBER_DESC,
        now,
    )?;
    let rows: Vec<(i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT id, is_admin FROM users WHERE id NOT IN (SELECT user_id FROM user_roles)",
        )?;
        let mapped = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        mapped
    };
    for (user_id, is_admin) in rows {
        let role_id = if is_admin != 0 { admin_role } else { member_role };
        tx.execute(
            "INSERT OR IGNORE INTO user_roles(user_id, role_id) VALUES(?1, ?2)",
            params![user_id, role_id],
        )?;
    }
    sync_is_admin(tx)?;
    Ok(())
}

pub(super) fn ensure_builtin_role(
    tx: &Connection,
    key: &str,
    name: &str,
    description: &str,
    now: i64,
) -> Result<i64> {
    if let Some(id) = tx
        .query_row(
            "SELECT id FROM roles WHERE builtin_key = ?1",
            params![key],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    tx.execute(
        "INSERT INTO roles(name, description, builtin_key, created_at, updated_at) VALUES(?1, ?2, ?3, ?4, ?4)",
        params![name, description, key, now],
    )?;
    Ok(tx.last_insert_rowid())
}

/// 把 `users.is_admin` 同步为“是否属于 admin 内置角色”。所有角色成员/用户角色写操作后调用。
pub(super) fn sync_is_admin(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE users SET is_admin = CASE WHEN EXISTS (
             SELECT 1 FROM user_roles ur JOIN roles r ON r.id = ur.role_id
             WHERE ur.user_id = users.id AND r.builtin_key = 'admin'
         ) THEN 1 ELSE 0 END",
        [],
    )?;
    Ok(())
}
