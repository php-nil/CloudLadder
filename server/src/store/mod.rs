//! SQLite 存储层（schema v6）：类型定义、连接/日志队列编排、鉴权缓存与基础辅助。
//!
//! - 连接管理与连接池见 `conn`；访问日志异步队列与日志总数缓存见 `log_queue`；
//! - 错误分类见 `error`，连接调优见 `settings`；
//! - 各业务域方法见同目录 `changes/devices/logs/objects/quotas/recycle/roles/sessions/shares/uploads/users/versions.rs`。

use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
mod changes;
mod conn;
mod devices;
mod error;
mod log_queue;
mod logs;
mod objects;
mod quotas;
mod recycle;
mod roles;
mod schema;
mod sessions;
mod settings;
mod shares;
mod uploads;
mod users;
mod versions;

#[cfg(test)]
mod tests;

use conn::ReadPool;
use log_queue::LogCountCache;
pub use error::StoreError;
pub use log_queue::{AccessLogQueue, LogEntry};
pub use settings::{StorageSettings, SynchronousMode, TempStoreMode};

/// 内置角色 key（schema 迁移与用户/角色写路径共用）。
pub const BUILTIN_ROLE_ADMIN: &str = "admin";
pub const BUILTIN_ROLE_MEMBER: &str = "member";

// RBAC 归一化辅助：管理 API（`api/`）直接复用，路径保持在 `crate::store::*`。
pub use roles::{normalize_perm, normalize_perm_path};


pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// 角色摘要（用户所属角色、接口返回）。
#[derive(Debug, Clone, Serialize)]
pub struct RoleSummary {
    pub id: i64,
    pub name: String,
    pub builtin_key: Option<String>,
}

/// 角色信息（含目录权限与成员数）。
#[derive(Debug, Clone, Serialize)]
pub struct RoleInfo {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub builtin_key: Option<String>,
    pub permissions: Vec<PermInfo>,
    pub member_count: i64,
    /// 成员用户 ID（与 `member_count` 同源，供前端成员管理初始化）。
    pub member_ids: Vec<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 最小用户引用（角色成员列表）。
#[derive(Debug, Clone, Serialize)]
pub struct UserRef {
    pub id: i64,
    pub username: String,
}

/// 合并后的有效权限规则：同路径取更宽（rw > ro），`sources` 记录来源（`role:<id>` / `direct`）。
#[derive(Debug, Clone, Serialize)]
pub struct EffectiveRule {
    pub path: String,
    pub perm: String,
    pub sources: Vec<String>,
}

/// 用户有效权限：管理员角色返回 `admin=true`（规则由鉴权层注入根目录读写）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct EffectivePerms {
    pub admin: bool,
    pub rules: Vec<EffectiveRule>,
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

/// 内容对象（`data-dir/objects/<sha 前 2 位>/<sha256>`）的元数据与引用计数。
#[derive(Debug, Clone, Serialize)]
pub struct ObjectRow {
    pub sha256: String,
    pub size: i64,
    pub refcount: i64,
    pub created_at: i64,
    /// 引用归零的时间（Unix 秒）；重新被引用时清空。延迟清理按它计算宽限期。
    pub unlinked_at: Option<i64>,
}

/// 版本历史在对象库中的引用 kind。
pub const BLOB_REF_VERSION: &str = "version";

/// 是否为 64 位小写十六进制 SHA-256（对象库 blob 名；旧格式 `v_<uuid>` 返回 false）。
pub fn looks_like_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
    /// 写连接：所有写操作与迁移串行化（单写者）。
    conn: Arc<Mutex<Connection>>,
    /// 只读连接池：WAL 下读不阻塞写、写不阻塞读。
    readers: Arc<ReadPool>,
    /// 连接调优配置（`[storage]`）。
    settings: Arc<StorageSettings>,
    /// 会话/设备/密码校验结果的短 TTL 内存缓存。
    auth_cache: Arc<AuthCache>,
    /// 访问日志总数缓存（避免每页列表都 `COUNT(*)`）。
    log_counts: Arc<LogCountCache>,
    /// 轻量运行指标（DB 等待/耗时、缓存命中、日志队列）。
    metrics: Arc<DbMetrics>,
}

/// 轻量运行指标（原子计数，零锁；供 `/admin/metrics` 与管理排查读取）。
#[derive(Default)]
pub struct DbMetrics {
    pub blocking_calls: AtomicU64,
    pub blocking_micros: AtomicU64,
    pub writer_locks: AtomicU64,
    pub writer_wait_micros: AtomicU64,
    pub writer_wait_max_micros: AtomicU64,
    pub reader_checkouts: AtomicU64,
    pub reader_wait_micros: AtomicU64,
    pub reader_opens: AtomicU64,
    pub session_cache_hits: AtomicU64,
    pub session_cache_misses: AtomicU64,
    pub device_cache_hits: AtomicU64,
    pub device_cache_misses: AtomicU64,
    pub password_cache_hits: AtomicU64,
    pub password_cache_misses: AtomicU64,
}

/// 指标快照（序列化为 `/api/admin/metrics` 的 `db` / `auth_cache` 字段）。
#[derive(Debug, Clone, Serialize)]
pub struct StoreMetricsSnapshot {
    pub blocking_calls: u64,
    pub blocking_micros: u64,
    pub writer_locks: u64,
    pub writer_wait_micros: u64,
    pub writer_wait_max_micros: u64,
    pub reader_checkouts: u64,
    pub reader_wait_micros: u64,
    pub reader_opens: u64,
    pub session_cache_hits: u64,
    pub session_cache_misses: u64,
    pub device_cache_hits: u64,
    pub device_cache_misses: u64,
    pub password_cache_hits: u64,
    pub password_cache_misses: u64,
}

/// 会话/设备令牌/密码校验结果缓存：正结果 TTL 30s、负结果 5s，表项上限 1024
/// （达到上限整体清空）。任何影响鉴权的 Store 写操作都会调用 `clear()` 立即失效，
/// TTL 仅作为兜底与内存上限。
const AUTH_POS_TTL: Duration = Duration::from_secs(30);
const AUTH_NEG_TTL: Duration = Duration::from_secs(5);
const AUTH_CACHE_MAX: usize = 1024;

#[derive(Default)]
struct AuthCache {
    /// session token → 用户
    sessions: Mutex<HashMap<String, (Instant, Option<SessionUser>)>>,
    /// (设备令牌摘要, 可选用户名限制) → 用户
    devices: Mutex<HashMap<(String, Option<String>), (Instant, Option<SessionUser>)>>,
    /// (用户名小写, 密码 sha256 hex) → 用户
    passwords: Mutex<HashMap<(String, String), (Instant, Option<SessionUser>)>>,
}

impl AuthCache {
    fn clear(&self) {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.devices.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.passwords.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

fn cache_expiry(positive: bool) -> Instant {
    Instant::now() + if positive { AUTH_POS_TTL } else { AUTH_NEG_TTL }
}

impl Store {
    /// 指标快照（原子读数，不加任何锁）。
    pub fn metrics_snapshot(&self) -> StoreMetricsSnapshot {
        let m = &self.metrics;
        StoreMetricsSnapshot {
            blocking_calls: m.blocking_calls.load(Ordering::Relaxed),
            blocking_micros: m.blocking_micros.load(Ordering::Relaxed),
            writer_locks: m.writer_locks.load(Ordering::Relaxed),
            writer_wait_micros: m.writer_wait_micros.load(Ordering::Relaxed),
            writer_wait_max_micros: m.writer_wait_max_micros.load(Ordering::Relaxed),
            reader_checkouts: m.reader_checkouts.load(Ordering::Relaxed),
            reader_wait_micros: m.reader_wait_micros.load(Ordering::Relaxed),
            reader_opens: m.reader_opens.load(Ordering::Relaxed),
            session_cache_hits: m.session_cache_hits.load(Ordering::Relaxed),
            session_cache_misses: m.session_cache_misses.load(Ordering::Relaxed),
            device_cache_hits: m.device_cache_hits.load(Ordering::Relaxed),
            device_cache_misses: m.device_cache_misses.load(Ordering::Relaxed),
            password_cache_hits: m.password_cache_hits.load(Ordering::Relaxed),
            password_cache_misses: m.password_cache_misses.load(Ordering::Relaxed),
        }
    }

    /// 把一次同步 `Store` 操作放到 blocking 线程池执行，不占用 tokio worker 线程。
    ///
    /// 异步处理入口统一用 `store.blocking(|s| s.xxx()).await`；闭包需为 `'static`，
    /// 捕获的参数用 `String`/`Vec` 所有权传入。同步/事务性内部代码（如 `FileService`）
    /// 仍可直接调用同步方法。
    pub async fn blocking<T, F>(&self, f: F) -> T
    where
        T: Send + 'static,
        F: FnOnce(Store) -> T + Send + 'static,
    {
        let store = self.clone();
        let metrics = self.metrics.clone();
        let joined = tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            let out = f(store);
            metrics.blocking_calls.fetch_add(1, Ordering::Relaxed);
            metrics
                .blocking_micros
                .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            out
        })
        .await;
        match joined {
            Ok(v) => v,
            Err(e) => match e.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(_) => panic!("blocking db task cancelled"),
            },
        }
    }

    // ---------- meta ----------
    pub fn get_meta(&self, key: &str) -> Option<String> {
        self.reader()
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.writer().execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}


/// 鉴权结果缓存项读取：命中未过期返回 `Some(值)`；过期条目顺手删除，返回 `None` 表示需回源。
fn auth_cache_peek<K: std::hash::Hash + Eq, V: Clone>(
    map: &Mutex<HashMap<K, (Instant, V)>>,
    key: &K,
) -> Option<V> {
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    match guard.get(key) {
        Some((exp, v)) if *exp > Instant::now() => Some(v.clone()),
        Some(_) => {
            guard.remove(key);
            None
        }
        None => None,
    }
}

/// 写入缓存项（正/负结果不同 TTL）；达到上限整体清空，防止异常输入撑大内存。
fn auth_cache_put<K: std::hash::Hash + Eq, V>(
    map: &Mutex<HashMap<K, (Instant, V)>>,
    key: K,
    value: V,
    positive: bool,
) {
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= AUTH_CACHE_MAX {
        guard.clear();
    }
    guard.insert(key, (cache_expiry(positive), value));
}

/// 设备令牌 `last_seen_at` 的最小刷新间隔（秒）。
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

