use crate::args::StorageSettings;
use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use rusqlite::OpenFlags;
use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender},
    Arc, Mutex,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

/// 所有连接的 SQLite 锁等待上限。
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// 只读连接池最多缓存的空闲连接数（超出直接关闭）。
const MAX_IDLE_READERS: usize = 8;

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

fn record_wait(metric: &AtomicU64, max: Option<&AtomicU64>, elapsed: Duration) {
    let us = elapsed.as_micros() as u64;
    metric.fetch_add(us, Ordering::Relaxed);
    if let Some(max) = max {
        max.fetch_max(us, Ordering::Relaxed);
    }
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

/// 访问日志总数缓存：按 (用户名过滤, 方法过滤) 缓存 15 秒；批量写入时对已缓存键增量修正，
/// 裁剪时整体清空。页面翻页不再每次都 `COUNT(*)`。
const LOG_COUNT_TTL: Duration = Duration::from_secs(15);
const LOG_COUNT_MAX: usize = 64;

#[derive(Default)]
struct LogCountCache {
    entries: Mutex<HashMap<(String, String), (i64, Instant)>>,
}

impl LogCountCache {
    fn clear(&self) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn note_insert(&self, entries: &[LogEntry]) {
        if entries.is_empty() {
            return;
        }
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        for ((fu, fm), (count, _)) in map.iter_mut() {
            let delta = entries
                .iter()
                .filter(|e| (fu.is_empty() || e.username == *fu) && (fm.is_empty() || e.method == *fm))
                .count() as i64;
            *count += delta;
        }
    }
}

/// 一条访问日志（异步批量写入与同步单条写入共用）。
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub ts: i64,
    pub username: String,
    pub method: String,
    pub path: String,
    pub status: i64,
    pub ip: String,
}

impl LogEntry {
    pub fn new(username: Option<&str>, method: &str, path: &str, status: u16, ip: &str, ts: i64) -> Self {
        Self {
            ts,
            username: username.unwrap_or("").to_string(),
            method: method.to_string(),
            path: path.to_string(),
            status: status as i64,
            ip: ip.to_string(),
        }
    }
}

/// 有界异步访问日志队列上限（队列满时丢弃新日志并计入 `dropped`，不阻塞请求线程）。
pub const ACCESS_LOG_QUEUE_CAP: usize = 4096;
/// 单批最多写入条数。
const ACCESS_LOG_BATCH_MAX: usize = 256;
/// 无新日志时的最长攒批时间（毫秒）。
const ACCESS_LOG_FLUSH_MS: u64 = 100;

#[derive(Default)]
struct LogQueueStats {
    enqueued: AtomicU64,
    dropped: AtomicU64,
    batches: AtomicU64,
    inserted: AtomicU64,
}

/// 访问日志异步写入器：专用线程 + 有界队列批量事务插入。
///
/// 请求线程只做非阻塞 `try_send`；队列满时丢弃并计数（不阻塞请求）。
/// 后台线程每 100ms 或攒够 256 条提交一个事务；进程退出/崩溃最多丢最近一小批日志。
#[derive(Clone)]
pub struct AccessLogQueue {
    tx: SyncSender<LogEntry>,
    stats: Arc<LogQueueStats>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccessLogQueueSnapshot {
    pub capacity: usize,
    pub batch_max: usize,
    pub flush_ms: u64,
    pub enqueued: u64,
    pub dropped: u64,
    pub batches: u64,
    pub inserted: u64,
}

impl AccessLogQueue {
    pub fn spawn(store: Store) -> Self {
        let (tx, rx) = sync_channel::<LogEntry>(ACCESS_LOG_QUEUE_CAP);
        let stats = Arc::new(LogQueueStats::default());
        let thread_stats = stats.clone();
        let spawned = std::thread::Builder::new()
            .name("cld-access-log".to_string())
            .spawn(move || access_log_writer_loop(store, rx, thread_stats));
        if let Err(e) = spawned {
            log::warn!("failed to spawn access log writer thread: {e}");
        }
        Self { tx, stats }
    }

    /// 非阻塞入队；队列满或后台线程不可用时丢弃（计入 `dropped`）。
    pub fn record(&self, entry: LogEntry) {
        self.stats.enqueued.fetch_add(1, Ordering::Relaxed);
        if self.tx.try_send(entry).is_err() {
            self.stats.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn snapshot(&self) -> AccessLogQueueSnapshot {
        AccessLogQueueSnapshot {
            capacity: ACCESS_LOG_QUEUE_CAP,
            batch_max: ACCESS_LOG_BATCH_MAX,
            flush_ms: ACCESS_LOG_FLUSH_MS,
            enqueued: self.stats.enqueued.load(Ordering::Relaxed),
            dropped: self.stats.dropped.load(Ordering::Relaxed),
            batches: self.stats.batches.load(Ordering::Relaxed),
            inserted: self.stats.inserted.load(Ordering::Relaxed),
        }
    }
}

fn access_log_writer_loop(store: Store, rx: Receiver<LogEntry>, stats: Arc<LogQueueStats>) {
    let mut batch: Vec<LogEntry> = Vec::with_capacity(ACCESS_LOG_BATCH_MAX);
    let flush = |batch: &mut Vec<LogEntry>, stats: &Arc<LogQueueStats>| {
        if batch.is_empty() {
            return;
        }
        stats.batches.fetch_add(1, Ordering::Relaxed);
        match store.add_logs_batch(batch) {
            Ok(n) => {
                stats.inserted.fetch_add(n as u64, Ordering::Relaxed);
            }
            Err(e) => log::warn!("access log batch insert failed ({} rows): {e}", batch.len()),
        }
        batch.clear();
    };
    loop {
        match rx.recv_timeout(Duration::from_millis(ACCESS_LOG_FLUSH_MS)) {
            Ok(entry) => {
                batch.push(entry);
                while batch.len() < ACCESS_LOG_BATCH_MAX {
                    match rx.try_recv() {
                        Ok(e) => batch.push(e),
                        Err(_) => break,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                while let Ok(e) = rx.try_recv() {
                    batch.push(e);
                    if batch.len() >= ACCESS_LOG_BATCH_MAX {
                        flush(&mut batch, &stats);
                    }
                }
                flush(&mut batch, &stats);
                break;
            }
        }
        flush(&mut batch, &stats);
    }
}

/// 只读连接池（按需创建、用完归还、空闲上限 `MAX_IDLE_READERS`）。
struct ReadPool {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
    settings: Arc<StorageSettings>,
    metrics: Arc<DbMetrics>,
}

impl ReadPool {
    fn new(path: &Path, settings: Arc<StorageSettings>, metrics: Arc<DbMetrics>) -> Self {
        Self {
            path: path.to_path_buf(),
            idle: Mutex::new(Vec::new()),
            settings,
            metrics,
        }
    }

    fn checkout(&self) -> Result<Connection> {
        if let Some(conn) = self.idle.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Ok(conn);
        }
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("open sqlite reader {}", self.path.display()))?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.execute_batch(&self.settings.conn_pragmas())
            .context("apply sqlite reader pragmas")?;
        self.metrics.reader_opens.fetch_add(1, Ordering::Relaxed);
        Ok(conn)
    }

    fn checkin(&self, conn: Connection) {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        if idle.len() < MAX_IDLE_READERS {
            idle.push(conn);
        }
    }
}

enum ReadSource<'a> {
    Pooled { pool: &'a ReadPool, conn: Option<Connection> },
    /// 读连接打开失败时退回写连接（保证可用性，不改变调用方语义）。
    Writer(std::sync::MutexGuard<'a, Connection>),
}

/// 读连接租借守卫：`Deref<Target = Connection>`，归还由 `Drop` 完成。
struct ReadConn<'a> {
    source: ReadSource<'a>,
}

impl Deref for ReadConn<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match &self.source {
            ReadSource::Pooled { conn, .. } => conn.as_ref().expect("pooled reader present"),
            ReadSource::Writer(guard) => guard,
        }
    }
}

impl Drop for ReadConn<'_> {
    fn drop(&mut self) {
        if let ReadSource::Pooled { pool, conn } = &mut self.source {
            if let Some(conn) = conn.take() {
                (*pool).checkin(conn);
            }
        }
    }
}

/// 当前数据库结构版本（写入 `PRAGMA user_version`）。
/// 1 = 基线（users/perms/sessions/logs/meta）；2 = M2 功能表（版本/回收站/共享/上传会话/配额/设备/变更日志）；
/// 3 = 文件归属索引 file_owners（配额用量统计与用户维度归属）；
/// 4 = 角色与权限（roles/role_perms/user_roles；存量用户按 is_admin 映射到内置角色）；
/// 5 = 历史版本内容对象库（objects/blob_refs；版本 blob 去重与引用计数，`versions.blob_id` 改存 sha256）；
/// 6 = 表治理索引（logs 按用户/方法过滤、changes 按时间裁剪）。
pub const SCHEMA_VERSION: i64 = 6;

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

/// 内置系统角色说明（初始数据）。
pub const BUILTIN_ROLE_ADMIN: &str = "admin";
pub const BUILTIN_ROLE_MEMBER: &str = "member";
const BUILTIN_ADMIN_NAME: &str = "系统管理员";
const BUILTIN_ADMIN_DESC: &str =
    "拥有全部目录的读写权限，并可进入管理后台管理用户、角色与系统设置。";
const BUILTIN_MEMBER_NAME: &str = "普通成员";
const BUILTIN_MEMBER_DESC: &str =
    "新建用户的默认角色。可在此设置全员默认的目录权限，再为部门单独建立角色。";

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

fn ensure_builtin_role(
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
fn sync_is_admin(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE users SET is_admin = CASE WHEN EXISTS (
             SELECT 1 FROM user_roles ur JOIN roles r ON r.id = ur.role_id
             WHERE ur.user_id = users.id AND r.builtin_key = 'admin'
         ) THEN 1 ELSE 0 END",
        [],
    )?;
    Ok(())
}

impl Store {
    /// 默认配置打开（单元测试/工具用；服务端主入口用 `open_with_settings` 应用 `[storage]`）。
    #[allow(dead_code)]
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_settings(path, StorageSettings::default())
    }

    /// 按 `[storage]` 配置打开数据库并应用连接 PRAGMA。
    pub fn open_with_settings(path: &Path, settings: StorageSettings) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).ok();
            }
        }
        let conn = Connection::open(path).with_context(|| format!("open sqlite {}", path.display()))?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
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
        conn.execute_batch(&settings.conn_pragmas())
            .context("apply sqlite writer pragmas")?;
        migrate(&conn)?;
        let settings = Arc::new(settings);
        let metrics = Arc::new(DbMetrics::default());
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            readers: Arc::new(ReadPool::new(path, settings.clone(), metrics.clone())),
            settings,
            auth_cache: Arc::new(AuthCache::default()),
            log_counts: Arc::new(LogCountCache::default()),
            metrics,
        })
    }

    /// 当前生效的连接调优配置。
    pub fn storage_settings(&self) -> StorageSettings {
        (*self.settings).clone()
    }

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

    /// 执行 `PRAGMA optimize`（周期维护结束时调用，按查询模式更新统计信息）。
    pub fn optimize(&self) {
        let _ = self.writer().execute_batch("PRAGMA optimize;");
    }

    /// 使会话/设备/密码校验缓存全部失效（鉴权相关写操作统一调用）。
    fn invalidate_auth_cache(&self) {
        self.auth_cache.clear();
    }

    /// 数据库结构版本（`PRAGMA user_version`）。
    #[allow(dead_code)]
    pub fn schema_version(&self) -> i64 {
        self.reader()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0)
    }

    /// 指定表是否存在（供迁移测试与运维诊断使用）。
    #[cfg(test)]
    fn has_table(&self, name: &str) -> bool {
        self.reader()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![name],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0)
            .unwrap_or(false)
    }

    /// 写连接（写操作与需要一致读写的路径）。
    fn writer(&self) -> std::sync::MutexGuard<'_, Connection> {
        let started = Instant::now();
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        self.metrics.writer_locks.fetch_add(1, Ordering::Relaxed);
        record_wait(
            &self.metrics.writer_wait_micros,
            Some(&self.metrics.writer_wait_max_micros),
            started.elapsed(),
        );
        guard
    }

    /// 只读连接（来自只读连接池；打开失败时退回写连接）。
    fn reader(&self) -> ReadConn<'_> {
        let started = Instant::now();
        let conn = match self.readers.checkout() {
            Ok(conn) => ReadConn {
                source: ReadSource::Pooled {
                    pool: &self.readers,
                    conn: Some(conn),
                },
            },
            Err(_) => ReadConn {
                source: ReadSource::Writer(
                    self.conn.lock().unwrap_or_else(|e| e.into_inner()),
                ),
            },
        };
        self.metrics.reader_checkouts.fetch_add(1, Ordering::Relaxed);
        record_wait(&self.metrics.reader_wait_micros, None, started.elapsed());
        conn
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

    // ---------- users ----------
    pub fn user_count(&self) -> i64 {
        self.reader()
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
            bail!("用户名不能为空");
        }
        if password.len() < 4 {
            bail!("密码至少 4 位");
        }
        if username.contains(':') || username.contains('@') {
            bail!("用户名不能包含 : 或 @");
        }
        let perms = normalize_perm_list(perms)?;
        let hash = hash_password(password)?;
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
                    bail!("请至少为该用户分配一个角色");
                }
                for id in &v {
                    if !role_exists(&conn, *id)? {
                        bail!("角色不存在: {id}");
                    }
                }
                v
            }
            None => {
                let key = if is_admin { BUILTIN_ROLE_ADMIN } else { BUILTIN_ROLE_MEMBER };
                let id = builtin_role_id(&conn, key)?
                    .ok_or_else(|| anyhow!("内置角色缺失: {key}"))?;
                vec![id]
            }
        };
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO users(username, password_hash, is_admin, created_at) VALUES(?1, ?2, 0, ?3)",
            params![username, hash, now],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                anyhow!("用户名已存在")
            } else {
                anyhow!("创建用户失败: {e}")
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
        self.get_user_by_id(id).ok_or_else(|| anyhow!("创建用户失败"))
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

    /// 同步密码校验（带短 TTL 缓存；命中不再查库、不重算 sha512-crypt）。供单测与同步调用方。
    #[allow(dead_code)]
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

    /// 兼容包装：不带显式角色集合（仅测试与旧调用方使用）。
    #[allow(dead_code)]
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
            bail!("用户不存在");
        }
        if let Some(pw) = password {
            if pw.len() < 4 {
                bail!("密码至少 4 位");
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
                bail!("请至少为该用户分配一个角色");
            }
            for rid in &v {
                if !role_exists(&conn, *rid)? {
                    bail!("角色不存在: {rid}");
                }
            }
            Some(v)
        } else if let Some(flag) = is_admin {
            let admin_id = admin_role.ok_or_else(|| anyhow!("内置角色缺失: admin"))?;
            let mut v = current_roles.clone();
            if flag {
                if !v.contains(&admin_id) {
                    v.push(admin_id);
                }
            } else {
                v.retain(|x| *x != admin_id);
                if v.is_empty() {
                    let member_id = builtin_role_id(&conn, BUILTIN_ROLE_MEMBER)?
                        .ok_or_else(|| anyhow!("内置角色缺失: member"))?;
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
                    bail!("至少保留一名管理员");
                }
            }
        }
        let pw_hash = match password {
            Some(pw) => Some(hash_password(pw)?),
            None => None,
        };
        let tx = conn.unchecked_transaction()?;
        if let Some(hash) = pw_hash {
            tx.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", params![hash, id])?;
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
        self.get_user_by_id(id).ok_or_else(|| anyhow!("用户不存在"))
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
                    bail!("至少保留一名管理员");
                }
            }
        }
        let n = conn.execute("DELETE FROM users WHERE id = ?1", params![id])?;
        if n == 0 {
            bail!("用户不存在");
        }
        self.invalidate_auth_cache();
        Ok(())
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
            bail!("角色名称「{name}」已存在");
        }
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO roles(name, description, builtin_key, created_at, updated_at) VALUES(?1, ?2, NULL, ?3, ?3)",
            params![name, description, now],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                anyhow!("角色名称「{name}」已存在")
            } else {
                anyhow!("创建角色失败: {e}")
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
        self.get_role(id)?.ok_or_else(|| anyhow!("创建角色失败"))
    }

    pub fn update_role(
        &self,
        id: i64,
        name: Option<&str>,
        description: Option<&str>,
        perms: Option<&[PermInfo]>,
    ) -> Result<RoleInfo> {
        let conn = self.writer();
        let cur = role_from_conn(&conn, id)?.ok_or_else(|| anyhow!("角色不存在: {id}"))?;
        let is_admin_role = cur.builtin_key.as_deref() == Some(BUILTIN_ROLE_ADMIN);
        let new_name = match name {
            Some(raw) => {
                let n = normalize_role_name(raw)?;
                if cur.builtin_key.is_some() && n != cur.name {
                    bail!("系统角色不可重命名");
                }
                if n != cur.name && role_name_exists(&conn, &n, Some(id))? {
                    bail!("角色名称「{n}」已存在");
                }
                n
            }
            None => cur.name.clone(),
        };
        if perms.is_some() && is_admin_role {
            bail!("系统管理员角色的权限固定，不可修改");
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
                anyhow!("角色名称「{new_name}」已存在")
            } else {
                anyhow!("更新角色失败: {e}")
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
        self.get_role(id)?.ok_or_else(|| anyhow!("角色不存在: {id}"))
    }

    /// 复制自定义角色（系统角色不可复制）；未指定名称时自动生成不冲突的「XX 副本」。
    pub fn copy_role(&self, id: i64, name: Option<&str>) -> Result<RoleInfo> {
        let src = self.get_role(id)?.ok_or_else(|| anyhow!("角色不存在: {id}"))?;
        if src.builtin_key.is_some() {
            bail!("系统角色不可复制");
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
                        bail!("无法生成不重复的角色名称，请手动指定名称");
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
        let cur = role_from_conn(&conn, id)?.ok_or_else(|| anyhow!("角色不存在: {id}"))?;
        if cur.builtin_key.is_some() {
            bail!("系统角色不可删除");
        }
        let member_role = builtin_role_id(&conn, BUILTIN_ROLE_MEMBER)?
            .ok_or_else(|| anyhow!("内置角色缺失: member"))?;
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
        let role = role_from_conn(&conn, role_id)?.ok_or_else(|| anyhow!("角色不存在: {role_id}"))?;
        let mut new_ids: Vec<i64> = Vec::new();
        for id in user_ids {
            if !new_ids.contains(id) {
                new_ids.push(*id);
            }
        }
        for uid in &new_ids {
            if !user_exists(&conn, *uid)? {
                bail!("用户不存在: {uid}");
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
                bail!(
                    "用户「{uname}」仅属于该角色，移出后将没有任何角色，请先在用户管理中为其分配其他角色"
                );
            }
        }
        if role.builtin_key.as_deref() == Some(BUILTIN_ROLE_ADMIN) && new_ids.is_empty() {
            bail!("至少保留一名管理员");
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

    /// 全量替换用户角色（用户编辑抽屉/新建接口）。至少一个角色；移除最后一名管理员被拒绝。
    #[allow(dead_code)]
    pub fn set_user_roles(&self, user_id: i64, role_ids: &[i64]) -> Result<()> {
        let conn = self.writer();
        if !user_exists(&conn, user_id)? {
            bail!("用户不存在: {user_id}");
        }
        let mut new_ids: Vec<i64> = Vec::new();
        for id in role_ids {
            if !new_ids.contains(id) {
                new_ids.push(*id);
            }
        }
        if new_ids.is_empty() {
            bail!("请至少为该用户分配一个角色");
        }
        for rid in &new_ids {
            if !role_exists(&conn, *rid)? {
                bail!("角色不存在: {rid}");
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
                    bail!("至少保留一名管理员");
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

    // ---------- sessions ----------
    pub fn create_session(&self, user_id: i64, ttl_secs: i64) -> Result<String> {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let now = now_ts();
        self.writer().execute(
            "INSERT INTO sessions(token, user_id, expires_at, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![token, user_id, now + ttl_secs, now],
        )?;
        self.invalidate_auth_cache();
        Ok(token)
    }

    pub fn get_session(&self, token: &str) -> Option<SessionUser> {
        let conn = self.reader();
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
            drop(conn);
            self.delete_session(token);
            return None;
        }
        Some(SessionUser { id, username, is_admin: is_admin != 0 })
    }

    /// 同步会话解析（带短 TTL 内存缓存：命中不查库；过期/无效结果也做 5s 负缓存）。供单测与同步调用方。
    #[allow(dead_code)]
    pub fn get_session_cached(&self, token: &str) -> Option<SessionUser> {
        let key = token.to_string();
        if let Some(hit) = auth_cache_peek(&self.auth_cache.sessions, &key) {
            self.metrics.session_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.session_cache_misses.fetch_add(1, Ordering::Relaxed);
        let user = self.get_session(token);
        auth_cache_put(
            &self.auth_cache.sessions,
            key,
            user.clone(),
            user.is_some(),
        );
        user
    }

    /// 异步会话解析：命中内存缓存直接返回；未命中才 `spawn_blocking` 查库。
    pub async fn resolve_session(&self, token: String) -> Option<SessionUser> {
        if let Some(hit) = auth_cache_peek(&self.auth_cache.sessions, &token) {
            self.metrics.session_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.session_cache_misses.fetch_add(1, Ordering::Relaxed);
        self.blocking(move |s| {
            let user = s.get_session(&token);
            auth_cache_put(
                &s.auth_cache.sessions,
                token,
                user.clone(),
                user.is_some(),
            );
            user
        })
        .await
    }

    pub fn delete_session(&self, token: &str) {
        let _ = self.writer().execute("DELETE FROM sessions WHERE token = ?1", params![token]);
        self.invalidate_auth_cache();
    }

    // ---------- logs ----------
    /// 单条写入访问日志（测试/同步代码用；HTTP 请求走 `AccessLogQueue` 异步批量）。
    #[allow(dead_code)]
    pub fn add_log(&self, username: Option<&str>, method: &str, path: &str, status: u16, ip: &str) {
        let entry = LogEntry::new(username, method, path, status, ip, now_ts());
        let _ = self.add_logs_batch(std::slice::from_ref(&entry));
    }

    /// 批量插入访问日志（单事务；异步日志队列与单条写入共用），并增量修正已缓存的总数。
    pub fn add_logs_batch(&self, entries: &[LogEntry]) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        let mut conn = self.writer();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO logs(ts, username, method, path, status, ip) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for e in entries {
                stmt.execute(params![e.ts, e.username, e.method, e.path, e.status, e.ip])?;
            }
        }
        tx.commit()?;
        self.log_counts.note_insert(entries);
        Ok(entries.len())
    }

    /// 读取（或按 15s TTL 重算）某过滤条件下的日志总数。
    fn log_count_cached(&self, filters: &LogFilters) -> Result<i64> {
        let key = (filters.fu.clone(), filters.fm.clone());
        {
            let map = self.log_counts.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((count, exp)) = map.get(&key) {
                if *exp > Instant::now() {
                    return Ok(*count);
                }
            }
        }
        let conn = self.reader();
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM logs{}", filters.where_sql),
            rusqlite::params_from_iter(filters.vals.iter()),
            |r| r.get(0),
        )?;
        drop(conn);
        let mut map = self.log_counts.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= LOG_COUNT_MAX {
            map.clear();
        }
        map.insert(key, (total, Instant::now() + LOG_COUNT_TTL));
        Ok(total)
    }

    /// 分页查询访问日志（页码模式，供内置 Web 表格使用）。过滤条件动态拼接让 SQLite 能命中
    /// `idx_logs_user_id(username, id DESC)` / `idx_logs_method_id(method, id DESC)`；
    /// 总数来自 `LogCountCache`（15s TTL，插入/裁剪时维护），不再每页 `COUNT(*)`。
    pub fn list_logs(&self, limit: i64, offset: i64, filter_user: Option<&str>, filter_method: Option<&str>) -> Result<(i64, Vec<LogRow>)> {
        let filters = log_filters(filter_user, filter_method);
        let total = self.log_count_cached(&filters)?;
        let conn = self.reader();
        let mut vals = filters.vals.clone();
        vals.push(limit.into());
        vals.push(offset.into());
        let mut stmt = conn.prepare(&format!(
            "SELECT id, ts, username, method, path, status, ip FROM logs{}
             ORDER BY id DESC LIMIT ? OFFSET ?",
            filters.where_sql
        ))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals.iter()), map_log_row)?
            .filter_map(|r| r.ok())
            .collect();
        Ok((total, rows))
    }

    /// 键集分页（按 `id DESC`，`before_id` 为上一页最后一条的 id）：条件走主键范围，
    /// 翻深层页不随页码变慢；返回 `(本页行, 下一页游标)`，游标为 `None` 表示没有更多。
    pub fn list_logs_before(
        &self,
        before_id: Option<i64>,
        limit: i64,
        filter_user: Option<&str>,
        filter_method: Option<&str>,
    ) -> Result<(Vec<LogRow>, Option<i64>)> {
        let filters = log_filters(filter_user, filter_method);
        let mut cond = filters.where_sql.clone();
        let mut vals = filters.vals.clone();
        if let Some(before) = before_id {
            if cond.is_empty() {
                cond.push_str(" WHERE ");
            } else {
                cond.push_str(" AND ");
            }
            cond.push_str("id < ?");
            vals.push(before.into());
        }
        let limit = limit.clamp(1, 500);
        vals.push((limit + 1).into());
        let conn = self.reader();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, ts, username, method, path, status, ip FROM logs{}
             ORDER BY id DESC LIMIT ?",
            cond
        ))?;
        let mut rows: Vec<LogRow> = stmt
            .query_map(rusqlite::params_from_iter(vals.iter()), map_log_row)?
            .filter_map(|r| r.ok())
            .collect();
        let next_before = if rows.len() > limit as usize {
            rows.truncate(limit as usize);
            rows.last().map(|r| r.id)
        } else {
            None
        };
        Ok((rows, next_before))
    }

    /// 清理 `ts < cutoff_ts` 的访问日志（按 `idx_logs_ts` 范围删除），返回删除行数。
    pub fn prune_logs_before(&self, cutoff_ts: i64) -> Result<usize> {
        let n = self
            .writer()
            .execute("DELETE FROM logs WHERE ts < ?1", params![cutoff_ts])?;
        if n > 0 {
            self.log_counts.clear();
        }
        Ok(n)
    }

    /// 当前过滤条件下的访问日志总数（带 15s 缓存）。
    pub fn log_total(&self, filter_user: Option<&str>, filter_method: Option<&str>) -> Result<i64> {
        self.log_count_cached(&log_filters(filter_user, filter_method))
    }

    pub fn log_stats(&self) -> (i64, i64, i64) {
        let logs = self
            .log_count_cached(&log_filters(None, None))
            .unwrap_or(0);
        let conn = self.reader();
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap_or(0);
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
        let conn = self.writer();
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
        // 新格式（schema v5）：`blob_id` 直接是对象 sha256，同事务登记引用计数。
        if looks_like_sha256(blob_id) {
            Self::ref_add_tx(&tx, BLOB_REF_VERSION, &id.to_string(), blob_id, size, now)?;
        }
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
        let conn = self.reader();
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
        let conn = self.reader();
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
        let conn = self.reader();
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
        let conn = self.writer();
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
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        for r in &removed {
            Self::ref_release_tx(&tx, BLOB_REF_VERSION, &r.id.to_string(), now)?;
            tx.execute("DELETE FROM versions WHERE id = ?1", params![r.id])?;
        }
        tx.commit()?;
        Ok(removed)
    }

    /// 文件改名后把版本记录迁移到新路径（版本号整体偏移，保持递增且不冲突）。
    pub fn relabel_versions(&self, from: &str, to: &str) -> Result<usize> {
        let conn = self.writer();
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

    // ---------- 内容对象库（CAS，schema v5） ----------
    // 对象文件本体位于 `data-dir/objects/<sha 前 2 位>/<sha256>`；这里只维护元数据与引用计数。

    /// 同一事务内加一条引用（对象不存在则建行；同一 `(kind, ref_id)` 重复加只记一次）。
    fn ref_add_tx(
        tx: &Connection,
        kind: &str,
        ref_id: &str,
        sha256: &str,
        size: i64,
        now: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO objects(sha256, size, refcount, created_at) VALUES(?1, ?2, 0, ?3)
             ON CONFLICT(sha256) DO UPDATE SET size = excluded.size",
            params![sha256, size, now],
        )?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO blob_refs(kind, ref_id, sha256) VALUES(?1, ?2, ?3)",
            params![kind, ref_id, sha256],
        )?;
        if inserted > 0 {
            tx.execute(
                "UPDATE objects SET refcount = refcount + 1, unlinked_at = NULL WHERE sha256 = ?1",
                params![sha256],
            )?;
        }
        Ok(())
    }

    /// 同一事务内移除一条引用；计数归零时记录 `unlinked_at`（延迟清理宽限期起点）。
    fn ref_release_tx(tx: &Connection, kind: &str, ref_id: &str, now: i64) -> Result<Option<String>> {
        let sha: Option<String> = tx
            .query_row(
                "SELECT sha256 FROM blob_refs WHERE kind = ?1 AND ref_id = ?2",
                params![kind, ref_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(sha) = sha else { return Ok(None) };
        tx.execute(
            "DELETE FROM blob_refs WHERE kind = ?1 AND ref_id = ?2",
            params![kind, ref_id],
        )?;
        tx.execute(
            "UPDATE objects SET refcount = MAX(refcount - 1, 0),
                    unlinked_at = CASE WHEN refcount <= 1 THEN ?2 ELSE unlinked_at END
             WHERE sha256 = ?1",
            params![sha, now],
        )?;
        Ok(Some(sha))
    }

    /// 迁移用：把旧格式版本行（`blob_id = v_<uuid>`）改为引用对象库的 `sha256`。
    /// 幂等：重复调用不会重复计数（引用主键唯一）。
    pub fn adopt_version_object(&self, version_id: i64, sha256: &str) -> Result<()> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let size: i64 = tx.query_row(
            "SELECT size FROM versions WHERE id = ?1",
            params![version_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE versions SET blob_id = ?1, sha256 = ?2 WHERE id = ?3",
            params![sha256, sha256, version_id],
        )?;
        Self::ref_add_tx(&tx, BLOB_REF_VERSION, &version_id.to_string(), sha256, size, now_ts())?;
        tx.commit()?;
        Ok(())
    }

    /// 尚未迁移到对象库的旧版本行（`blob_id` 不是 64 位 sha256）。
    pub fn list_legacy_versions(&self) -> Result<Vec<VersionRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, path, version, blob_id, size, mtime, COALESCE(sha256, ''), created_by, created_at, note
             FROM versions ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], map_version_row)?
            .filter_map(|r| r.ok())
            .filter(|r: &VersionRow| !looks_like_sha256(&r.blob_id))
            .collect();
        Ok(rows)
    }

    #[allow(dead_code)]
    pub fn get_object(&self, sha256: &str) -> Result<Option<ObjectRow>> {
        let conn = self.reader();
        let row = conn
            .query_row(
                "SELECT sha256, size, refcount, created_at, unlinked_at FROM objects WHERE sha256 = ?1",
                params![sha256],
                map_object_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_objects(&self) -> Result<Vec<ObjectRow>> {
        let conn = self.reader();
        let mut stmt = conn
            .prepare("SELECT sha256, size, refcount, created_at, unlinked_at FROM objects ORDER BY sha256")?;
        let rows = stmt
            .query_map([], map_object_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 删除从未被引用（或已归零）的对象行（版本写入失败回滚时用）；返回是否删除。
    pub fn drop_object_if_unreferenced(&self, sha256: &str) -> Result<bool> {
        let conn = self.writer();
        let n = conn.execute(
            "DELETE FROM objects WHERE sha256 = ?1 AND refcount <= 0",
            params![sha256],
        )?;
        Ok(n > 0)
    }

    /// 删除引用归零且已过宽限期的对象行，返回其 sha256（调用方负责删除对象文件）。
    pub fn sweep_unlinked_objects(&self, cutoff_ts: i64) -> Result<Vec<String>> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let shas: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT sha256 FROM objects
                 WHERE refcount <= 0 AND unlinked_at IS NOT NULL AND unlinked_at <= ?1",
            )?;
            let rows = stmt
                .query_map(params![cutoff_ts], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for sha in &shas {
            tx.execute("DELETE FROM objects WHERE sha256 = ?1", params![sha])?;
            tx.execute("DELETE FROM blob_refs WHERE sha256 = ?1", params![sha])?;
        }
        tx.commit()?;
        Ok(shas)
    }

    /// 以 `versions` 为事实源重建 `blob_refs` 与 `objects.refcount`（启动对账，幂等）。
    /// 为缺少元数据行的对象补行；归零对象保留原 `unlinked_at`，新归零的记当前时间。
    pub fn reconcile_blob_refs(&self) -> Result<()> {
        let conn = self.writer();
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM blob_refs", [])?;
        tx.execute(
            "INSERT INTO blob_refs(kind, ref_id, sha256)
             SELECT 'version', CAST(id AS TEXT), blob_id FROM versions
             WHERE length(blob_id) = 64 AND blob_id NOT GLOB '*[^0-9a-f]*'",
            [],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO objects(sha256, size, refcount, created_at)
             SELECT blob_id, MAX(size), 0, ?1 FROM versions
             WHERE length(blob_id) = 64 AND blob_id NOT GLOB '*[^0-9a-f]*'
             GROUP BY blob_id",
            params![now],
        )?;
        tx.execute(
            "UPDATE objects SET size = COALESCE(
                 (SELECT MAX(v.size) FROM versions v WHERE v.blob_id = objects.sha256), size)",
            [],
        )?;
        tx.execute(
            "UPDATE objects SET refcount = (SELECT COUNT(*) FROM blob_refs r WHERE r.sha256 = objects.sha256)",
            [],
        )?;
        tx.execute("UPDATE objects SET unlinked_at = NULL WHERE refcount > 0", [])?;
        tx.execute(
            "UPDATE objects SET unlinked_at = ?1 WHERE refcount <= 0 AND unlinked_at IS NULL",
            params![now],
        )?;
        tx.commit()?;
        Ok(())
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
        self.writer().execute(
            "INSERT INTO recycle(id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, restored_at, meta)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)",
            params![id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, meta],
        )?;
        Ok(())
    }

    pub fn get_recycle(&self, id: &str) -> Result<Option<RecycleRow>> {
        let conn = self.reader();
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
        let conn = self.reader();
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
            .writer()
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
        self.writer().execute(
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
        let conn = self.reader();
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
        let conn = self.reader();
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
        let n = self.writer().execute(
            "UPDATE shares SET revoked_at = ?1 WHERE token = ?2 AND revoked_at IS NULL",
            params![now_ts(), token],
        )?;
        Ok(n > 0)
    }

    /// 尝试消耗一次下载次数：仅在未撤销、未过期、未超过 max_downloads 时成功。
    pub fn consume_share_download(&self, token: &str) -> Result<bool> {
        let now = now_ts();
        let n = self.writer().execute(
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
        self.writer().execute(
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
        let conn = self.reader();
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
        let conn = self.reader();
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
        let conn = self.reader();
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
        let conn = self.writer();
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
        let conn = self.reader();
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
        self.writer().execute(
            "UPDATE upload_sessions SET state = ?1, updated_at = ?2 WHERE id = ?3",
            params![state, now_ts(), id],
        )?;
        Ok(())
    }

    pub fn delete_upload_session(&self, id: &str) -> Result<bool> {
        let n = self
            .writer()
            .execute("DELETE FROM upload_sessions WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- quotas ----------
    pub fn list_quotas(&self) -> Result<Vec<QuotaRow>> {
        let conn = self.reader();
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
        let conn = self.writer();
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
        let n = self.writer().execute("DELETE FROM quotas WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- file owners / usage ----------
    pub fn set_file_owner(&self, path: &str, owner: &str, size: i64) -> Result<()> {
        self.writer().execute(
            "INSERT INTO file_owners(path, owner, size, updated_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET owner = excluded.owner, size = excluded.size, updated_at = excluded.updated_at",
            params![path, owner, size, now_ts()],
        )?;
        Ok(())
    }

    pub fn get_file_owner(&self, path: &str) -> Result<Option<(String, i64)>> {
        let conn = self.reader();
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
        let conn = self.reader();
        let mut stmt = conn.prepare("SELECT path FROM file_owners")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 删除单个文件（`is_dir=false`）或整个目录前缀（`is_dir=true`）的归属记录。
    pub fn remove_file_owner(&self, path: &str, is_dir: bool) -> Result<()> {
        let conn = self.writer();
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
        self.writer()
            .execute("DELETE FROM file_owners WHERE path = ?1", params![path])?;
        Ok(())
    }

    /// 移动/改名后同步归属记录；目标位置已有记录时先清除。
    pub fn rename_file_owner(&self, from: &str, to: &str, is_dir: bool) -> Result<()> {
        let conn = self.writer();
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
        let total: i64 = self.reader().query_row(
            "SELECT COALESCE(SUM(size), 0) FROM file_owners WHERE owner = ?1",
            params![owner],
            |r| r.get(0),
        )?;
        Ok(total)
    }

    /// 目录（前缀）下已跟踪文件的总大小；`/` 表示整个共享根。
    pub fn file_usage_under(&self, dir: &str) -> Result<i64> {
        let dir = dir.trim_end_matches('/');
        let conn = self.reader();
        if dir.is_empty() {
            let total = conn.query_row(
                "SELECT COALESCE(SUM(size), 0) FROM file_owners",
                [],
                |r| r.get(0),
            )?;
            return Ok(total);
        }
        // 走 `path` 主键索引范围扫描：前缀 `dir + '/'` 的路径恰好落在 [dir+"/", dir+"0") 内
        // （'/' 0x2f 的下一个字节是 '0' 0x30，默认 BINARY 排序），再并上精确路径 `dir` 本身。
        // 旧写法 `substr(path,1,...)` 无法命中索引，每次配额校验都会全表 SUM。
        let lower = format!("{dir}/");
        let upper = format!("{dir}0");
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(size), 0) FROM file_owners
             WHERE path = ?1 OR (path >= ?2 AND path < ?3)",
            params![dir, lower, upper],
            |r| r.get(0),
        )?;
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
        self.writer().execute(
            "INSERT INTO devices(id, user_id, name, token_hash, created_at, last_seen_at, revoked_at)
             VALUES(?1, ?2, ?3, ?4, ?5, NULL, NULL)",
            params![id, user_id, name, token_hash, now],
        )?;
        self.invalidate_auth_cache();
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
        let conn = self.reader();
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
        let n = self.writer().execute(
            "UPDATE devices SET revoked_at = ?1
             WHERE id = ?2 AND revoked_at IS NULL AND (?3 IS NULL OR user_id = ?3)",
            params![now_ts(), id, user_id],
        )?;
        if n > 0 {
            self.invalidate_auth_cache();
        }
        Ok(n > 0)
    }

    /// 用设备令牌解析用户（`username` 为 `Some` 时要求令牌归属该用户，用于 Basic 密码位）。
    /// `last_seen_at` 每 60 秒最多写一次，避免逐请求写放大。
    pub fn device_user_by_token(&self, token: &str, username: Option<&str>) -> Option<SessionUser> {
        let hash = hash_device_token(token);
        let conn = self.reader();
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
        let now = now_ts();
        let _ = self.writer().execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2 AND (last_seen_at IS NULL OR last_seen_at <= ?3)",
            params![now, device_id, now - DEVICE_SEEN_STALE_SECS],
        );
        Some(SessionUser { id, username: uname, is_admin: is_admin != 0 })
    }

    /// 同步设备令牌解析（带短 TTL 内存缓存）。供单测与同步调用方。
    #[allow(dead_code)]
    pub fn device_user_cached(&self, token: &str, username: Option<&str>) -> Option<SessionUser> {
        let key = (hash_device_token(token), username.map(|s| s.to_string()));
        if let Some(hit) = auth_cache_peek(&self.auth_cache.devices, &key) {
            self.metrics.device_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.device_cache_misses.fetch_add(1, Ordering::Relaxed);
        let user = self.device_user_by_token(token, username);
        auth_cache_put(&self.auth_cache.devices, key, user.clone(), user.is_some());
        user
    }

    /// 异步设备令牌解析：命中内存缓存直接返回；未命中才 `spawn_blocking` 查库。
    pub async fn resolve_device_token(
        &self,
        token: String,
        username: Option<String>,
    ) -> Option<SessionUser> {
        let key = (hash_device_token(&token), username.clone());
        if let Some(hit) = auth_cache_peek(&self.auth_cache.devices, &key) {
            self.metrics.device_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.device_cache_misses.fetch_add(1, Ordering::Relaxed);
        self.blocking(move |s| {
            let user = s.device_user_by_token(&token, username.as_deref());
            auth_cache_put(&s.auth_cache.devices, key, user.clone(), user.is_some());
            user
        })
        .await
    }

    // ---------- sessions (list/revoke) ----------
    pub fn list_sessions(&self, user_id: i64) -> Result<Vec<SessionRow>> {
        let conn = self.reader();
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
        let conn = self.writer();
        let n = match keep_token {
            Some(tok) => conn.execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND token <> ?2",
                params![user_id, tok],
            )?,
            None => conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?,
        };
        if n > 0 {
            self.invalidate_auth_cache();
        }
        Ok(n)
    }

    pub fn delete_expired_sessions(&self) -> Result<usize> {
        let n = self
            .writer()
            .execute("DELETE FROM sessions WHERE expires_at <= ?1", params![now_ts()])?;
        if n > 0 {
            self.invalidate_auth_cache();
        }
        Ok(n)
    }

    // ---------- changes ----------
    pub fn add_change(&self, path: &str, kind: &str, username: &str, detail: &str) {
        let _ = self.writer().execute(
            "INSERT INTO changes(ts, path, kind, username, detail) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![now_ts(), path, kind, username, detail],
        );
    }

    pub fn list_changes(&self, since: i64, limit: i64) -> Result<Vec<ChangeRow>> {
        let conn = self.reader();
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

    /// 当前游标水位：`MAX(changes.seq)` 与已裁剪水位 `changes_purged_seq` 的较大值。
    /// 裁剪后表可能为空，水位不能回退——否则全量重扫后的游标会再次被判定为过期。
    pub fn latest_change_seq(&self) -> i64 {
        let conn = self.reader();
        let max_seq: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM changes", [], |r| r.get(0))
            .unwrap_or(0);
        let purged: i64 = conn
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'changes_purged_seq'",
                [],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0);
        max_seq.max(purged)
    }

    /// 已裁剪变更日志的最大 `seq`（0 表示从未裁剪）。游标小于该值的客户端错过了已删除的变更，
    /// 服务端据此返回“游标过期，需全量重扫”，避免静默漏同步。
    pub fn changes_purged_seq(&self) -> i64 {
        self.reader()
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'changes_purged_seq'",
                [],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    /// 清理 `ts < cutoff_ts` 的变更日志，并在同一事务内推进 `changes_purged_seq`（幂等）。
    pub fn prune_changes_before(&self, cutoff_ts: i64) -> Result<usize> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let max_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM changes WHERE ts < ?1",
            params![cutoff_ts],
            |r| r.get(0),
        )?;
        let n = tx.execute("DELETE FROM changes WHERE ts < ?1", params![cutoff_ts])?;
        if max_seq > 0 {
            let current: i64 = tx
                .query_row(
                    "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'changes_purged_seq'",
                    [],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let next = current.max(max_seq);
            tx.execute(
                "INSERT INTO meta(key, value) VALUES('changes_purged_seq', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![next.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(n)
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
const DEVICE_SEEN_STALE_SECS: i64 = 60;

/// 访问日志过滤条件（动态 SQL 片段 + 绑定值，供分页/计数共用）。
#[derive(Clone)]
struct LogFilters {
    fu: String,
    fm: String,
    where_sql: String,
    vals: Vec<rusqlite::types::Value>,
}

fn log_filters(filter_user: Option<&str>, filter_method: Option<&str>) -> LogFilters {
    let fu = filter_user.unwrap_or("").trim().to_string();
    let fm = filter_method.unwrap_or("").trim().to_uppercase();
    let mut cond = String::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    if !fu.is_empty() {
        cond.push_str("username = ?");
        vals.push(fu.clone().into());
    }
    if !fm.is_empty() {
        if !cond.is_empty() {
            cond.push_str(" AND ");
        }
        cond.push_str("method = ?");
        vals.push(fm.clone().into());
    }
    let where_sql = if cond.is_empty() { String::new() } else { format!(" WHERE {cond}") };
    LogFilters { fu, fm, where_sql, vals }
}

fn map_log_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<LogRow> {
    Ok(LogRow {
        id: r.get(0)?,
        ts: r.get(1)?,
        username: r.get(2)?,
        method: r.get(3)?,
        path: r.get(4)?,
        status: r.get(5)?,
        ip: r.get(6)?,
    })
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

fn map_object_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ObjectRow> {
    Ok(ObjectRow {
        sha256: r.get(0)?,
        size: r.get(1)?,
        refcount: r.get(2)?,
        created_at: r.get(3)?,
        unlinked_at: r.get(4)?,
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

pub const ROLE_NAME_MIN: usize = 2;
pub const ROLE_NAME_MAX: usize = 20;
pub const ROLE_DESC_MAX: usize = 60;

pub fn normalize_role_name(name: &str) -> Result<String> {
    let n = name.trim();
    let len = n.chars().count();
    if n.is_empty() {
        bail!("角色名称不能为空");
    }
    if len < ROLE_NAME_MIN {
        bail!("角色名称至少 2 个字符");
    }
    if len > ROLE_NAME_MAX {
        bail!("角色名称不能超过 20 个字符");
    }
    Ok(n.to_string())
}

pub fn normalize_role_desc(description: &str) -> Result<String> {
    let d = description.trim();
    if d.chars().count() > ROLE_DESC_MAX {
        bail!("角色描述不能超过 60 个字符");
    }
    Ok(d.to_string())
}

/// 校验并规范化权限列表：路径/级别归一化、同列表内路径去重。
pub fn normalize_perm_list(perms: &[PermInfo]) -> Result<Vec<PermInfo>> {
    let mut out: Vec<PermInfo> = Vec::new();
    for p in perms {
        let path = normalize_perm_path(&p.path)?;
        let perm = normalize_perm(&p.perm)?;
        if out.iter().any(|x| x.path == path) {
            bail!("权限路径重复: {path}");
        }
        out.push(PermInfo { path, perm });
    }
    Ok(out)
}

fn builtin_role_id(conn: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM roles WHERE builtin_key = ?1",
            params![key],
            |r| r.get::<_, i64>(0),
        )
        .optional()?)
}

fn role_exists(conn: &Connection, id: i64) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM roles WHERE id = ?1",
        params![id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn user_exists(conn: &Connection, id: i64) -> Result<bool> {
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

fn user_role_ids_conn(conn: &Connection, user_id: i64) -> Result<Vec<i64>> {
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
    let member_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM user_roles WHERE role_id = ?1",
        params![id],
        |r| r.get(0),
    )?;
    Ok(Some(RoleInfo {
        id,
        name,
        description,
        builtin_key,
        permissions,
        member_count,
        created_at,
        updated_at,
    }))
}

/// 合并后的有效权限（纯连接实现，供 `auth_accounts` 与 `effective_perms` 共用）。
fn effective_perms_conn(conn: &Connection, user_id: i64) -> Result<EffectivePerms> {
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
            "roles",
            "role_perms",
            "user_roles",
        ] {
            assert!(store.has_table(table), "missing table {table}");
        }
        let roles = store.list_roles().unwrap();
        assert_eq!(roles.len(), 2, "内置角色应初始化为 2 个");
        assert_eq!(roles[0].builtin_key.as_deref(), Some("admin"));
        assert_eq!(roles[1].builtin_key.as_deref(), Some("member"));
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

    #[test]
    fn schema_v3_to_v4_migration_preserves_access() {
        let dir = std::env::temp_dir().join(format!("cld-store-v3v4-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("v3.db");
        {
            // 模拟 v3 数据库：users/perms 存量数据 + user_version = 3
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
                CREATE TABLE perms (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    path TEXT NOT NULL,
                    perm TEXT NOT NULL CHECK(perm IN ('ro','rw')),
                    UNIQUE(user_id, path)
                );
                CREATE TABLE sessions (
                    token TEXT PRIMARY KEY,
                    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    expires_at INTEGER NOT NULL,
                    created_at INTEGER NOT NULL
                );
                CREATE TABLE logs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    ts INTEGER NOT NULL,
                    username TEXT NOT NULL DEFAULT '',
                    method TEXT NOT NULL,
                    path TEXT NOT NULL,
                    status INTEGER NOT NULL,
                    ip TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                INSERT INTO users(id, username, password_hash, is_admin, created_at) VALUES
                    (1, 'root', '$6$hash1', 1, 100),
                    (2, 'alice', '$6$hash2', 0, 101),
                    (3, 'bob', '$6$hash3', 0, 102);
                INSERT INTO perms(user_id, path, perm) VALUES
                    (2, '/docs', 'ro'),
                    (2, '/team', 'rw'),
                    (3, '/pub', 'ro');
                PRAGMA user_version = 3;
                "#,
            )
            .unwrap();
        }
        let store = Store::open(&db).unwrap();
        assert_eq!(store.schema_version(), SCHEMA_VERSION);
        let roles = store.list_roles().unwrap();
        assert_eq!(roles.len(), 2);
        let admin_role = roles.iter().find(|r| r.builtin_key.as_deref() == Some("admin")).unwrap();
        let member_role = roles.iter().find(|r| r.builtin_key.as_deref() == Some("member")).unwrap();
        assert_eq!(admin_role.member_count, 1);
        assert_eq!(member_role.member_count, 2);

        let root = store.get_user("root").unwrap();
        assert!(root.is_admin);
        let root_roles = store.user_roles(root.id).unwrap();
        assert_eq!(root_roles.len(), 1);
        assert_eq!(root_roles[0].builtin_key.as_deref(), Some("admin"));

        let alice = store.get_user("alice").unwrap();
        assert_eq!(alice.perms.len(), 2, "旧 perms 原样保留为个人附加权限");
        let alice_roles = store.user_roles(alice.id).unwrap();
        assert_eq!(alice_roles.len(), 1);
        assert_eq!(alice_roles[0].builtin_key.as_deref(), Some("member"));
        let eff = store.effective_perms(alice.id).unwrap();
        assert!(!eff.admin);
        assert_eq!(eff.rules.len(), 2);
        assert_eq!(eff.rules[0].path, "/docs");
        assert_eq!(eff.rules[0].perm, "ro");
        assert_eq!(eff.rules[0].sources, vec!["direct".to_string()]);
        assert_eq!(eff.rules[1].path, "/team");
        assert_eq!(eff.rules[1].perm, "rw");

        // 迁移后实际鉴权范围与旧行为一致
        let accounts = store.auth_accounts().unwrap();
        assert_eq!(accounts.len(), 3);
        let alice_acc = accounts.iter().find(|a| a.username == "alice").unwrap();
        assert_eq!(alice_acc.perms.len(), 2);
        let root_acc = accounts.iter().find(|a| a.username == "root").unwrap();
        assert_eq!(root_acc.perms[0].path, "/");
        assert_eq!(root_acc.perms[0].perm, "rw");
        drop(store);

        // 再次打开幂等：不重复建内置角色、不重复映射角色
        let store = Store::open(&db).unwrap();
        assert_eq!(store.list_roles().unwrap().len(), 2);
        assert_eq!(store.user_roles(alice.id).unwrap().len(), 1);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn perm(path: &str, perm: &str) -> PermInfo {
        PermInfo { path: path.to_string(), perm: perm.to_string() }
    }

    #[tokio::test]
    async fn multi_role_union_subpath_override_and_direct_perms() {
        use crate::auth::AccessControl;
        use hyper::Method;
        use std::path::Path;
        let dir = std::env::temp_dir().join(format!("cld-store-rbac-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();

        // 向量 1：规则 /a ro + /a/b rw → /a/b 读写、/a/b/c 继承读写、/a 只读、/x 不可访问
        let r_over = store
            .create_role("覆盖规则", "", &[perm("/a", "ro"), perm("/a/b", "rw")])
            .unwrap();
        let u1 = store.create_user("u1", "pass1234", false, &[]).unwrap();
        store.set_user_roles(u1.id, &[r_over.id]).unwrap();
        let eff = store.effective_perms(u1.id).unwrap();
        assert_eq!(
            eff.rules.iter().map(|r| (r.path.as_str(), r.perm.as_str())).collect::<Vec<_>>(),
            vec![("/a", "ro"), ("/a/b", "rw")]
        );
        // 向量 2：同路径多角色取宽并合并来源
        let r_union1 = store
            .create_role("联合一", "", &[perm("/a", "rw"), perm("/p", "rw")])
            .unwrap();
        let r_union2 = store
            .create_role("联合二", "", &[perm("/a", "ro"), perm("/x", "ro")])
            .unwrap();
        let u2 = store.create_user("u2", "pass1234", false, &[]).unwrap();
        store.set_user_roles(u2.id, &[r_union1.id, r_union2.id]).unwrap();
        let eff2 = store.effective_perms(u2.id).unwrap();
        let rule_a = eff2.rules.iter().find(|r| r.path == "/a").unwrap();
        assert_eq!(rule_a.perm, "rw");
        assert_eq!(
            rule_a.sources,
            vec![format!("role:{}", r_union1.id), format!("role:{}", r_union2.id)]
        );
        assert!(eff2.rules.iter().any(|r| r.path == "/x" && r.perm == "ro"));
        // 向量 3：个人附加 /p ro + 角色 /p rw → /p 读写（来源含 direct）
        let u3 = store
            .create_user_with_roles("u3", "pass1234", Some(&[r_union1.id]), false, &[perm("/p", "ro")])
            .unwrap();
        let eff3 = store.effective_perms(u3.id).unwrap();
        let rule_p = eff3.rules.iter().find(|r| r.path == "/p").unwrap();
        assert_eq!(rule_p.perm, "rw");
        assert_eq!(
            rule_p.sources,
            vec![format!("role:{}", r_union1.id), "direct".to_string()]
        );

        // 通过 AccessControl 验证鉴权结果（与 WebDAV/API/SMB 共用同一份账号规则）
        let ac = AccessControl::from_accounts(&store.auth_accounts().unwrap()).unwrap();
        let root = Path::new(".");
        assert!(ac.can_access(Some("u1"), "a", &Method::GET, root).await, "/a 只读可读");
        assert!(!ac.can_access(Some("u1"), "a", &Method::PUT, root).await, "/a 只读不可写");
        assert!(ac.can_access(Some("u1"), "a/b/c.txt", &Method::PUT, root).await, "/a/b 子路径读写");
        assert!(ac.can_access(Some("u1"), "a/b/c.txt", &Method::GET, root).await);
        assert!(!ac.can_access(Some("u1"), "x/file.txt", &Method::GET, root).await, "未命中规则不可访问");
        assert!(ac.can_access(Some("u2"), "x/file.txt", &Method::GET, root).await, "角色并集命中 /x");
        assert!(!ac.can_access(Some("u2"), "x/file.txt", &Method::PUT, root).await);
        assert!(ac.can_access(Some("u2"), "a/file.txt", &Method::PUT, root).await, "同路径取宽 rw");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn role_protections_and_delete_fallback() {
        let dir = std::env::temp_dir().join(format!("cld-store-roles-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let admin_role = store.list_roles().unwrap().into_iter().find(|r| r.builtin_key.as_deref() == Some("admin")).unwrap();
        let member_role = store.list_roles().unwrap().into_iter().find(|r| r.builtin_key.as_deref() == Some("member")).unwrap();

        // 管理员角色固定：不可改权限/重命名/删除；member 可改权限但不可重命名/删除
        assert!(store.update_role(admin_role.id, None, None, Some(&[perm("/", "ro")])).is_err());
        assert!(store.update_role(admin_role.id, Some("改名"), None, None).is_err());
        assert!(store.delete_role(admin_role.id).is_err());
        assert!(store.update_role(member_role.id, Some("改名"), None, None).is_err());
        assert!(store.delete_role(member_role.id).is_err());
        let member_updated = store
            .update_role(member_role.id, None, Some("默认权限说明"), Some(&[perm("/public", "ro")]))
            .unwrap();
        assert_eq!(member_updated.permissions, vec![perm("/public", "ro")]);

        // 名称校验 / 重名 / 目录规则去重
        assert!(store.create_role("A", "", &[]).is_err());
        assert!(store.create_role("财务部", "", &[perm("/fin", "rw")]).unwrap().id > 0);
        assert!(store.create_role("财务部", "", &[]).unwrap_err().to_string().contains("已存在"));
        assert!(store.create_role("重复规则", "", &[perm("/a", "ro"), perm("/a/", "rw")]).is_err());

        let finance = store.list_roles().unwrap().into_iter().find(|r| r.name == "财务部").unwrap();
        let copied = store.copy_role(finance.id, None).unwrap();
        assert_eq!(copied.name, "财务部 副本");
        assert_eq!(copied.permissions, finance.permissions);
        let copied2 = store.copy_role(finance.id, None).unwrap();
        assert_eq!(copied2.name, "财务部 副本 2");

        // 删除角色兜底：仅属于该角色者自动转普通成员，仍有其他角色者仅解除
        let u1 = store.create_user("u1", "pass1234", false, &[]).unwrap();
        let u2 = store.create_user("u2", "pass1234", false, &[]).unwrap();
        store.set_user_roles(u1.id, &[finance.id]).unwrap();
        store.set_user_roles(u2.id, &[member_role.id, finance.id]).unwrap();
        // member 默认权限对所有属于 member 角色的成员生效
        let e1 = store.effective_perms(u1.id).unwrap();
        assert!(e1.rules.iter().any(|r| r.path == "/fin" && r.perm == "rw"));
        assert!(!e1.rules.iter().any(|r| r.path == "/public"));
        let e2 = store.effective_perms(u2.id).unwrap();
        assert!(e2.rules.iter().any(|r| r.path == "/fin" && r.perm == "rw"));
        assert!(e2.rules.iter().any(|r| r.path == "/public" && r.perm == "ro"));
        let moved = store.delete_role(finance.id).unwrap();
        assert_eq!(moved, vec!["u1".to_string()]);
        let r1 = store.user_roles(u1.id).unwrap();
        assert_eq!(r1.len(), 1);
        assert_eq!(r1[0].builtin_key.as_deref(), Some("member"));
        let r2 = store.user_roles(u2.id).unwrap();
        assert_eq!(r2.len(), 1);
        assert_eq!(r2[0].builtin_key.as_deref(), Some("member"));
        assert!(store.get_role(finance.id).unwrap().is_none());

        // 至少保留一名管理员 + 至少一个角色
        let a1 = store.create_user("admin1", "pass1234", true, &[]).unwrap();
        let a2 = store.create_user("admin2", "pass1234", true, &[]).unwrap();
        assert!(store.auth_accounts().unwrap().iter().find(|a| a.username == "admin1").unwrap().perms[0].path == "/");
        assert!(store.set_user_roles(a1.id, &[]).unwrap_err().to_string().contains("至少"));
        // 先给 admin2 加 member 角色，再移出 admin 角色组
        store.set_user_roles(a2.id, &[member_role.id, admin_role.id]).unwrap();
        store.set_role_members(admin_role.id, &[]).unwrap_err();
        store.set_role_members(admin_role.id, &[a1.id]).unwrap();
        // 此时仅剩 a1 一名管理员：移除其管理员角色被拒绝
        assert!(store.set_user_roles(a1.id, &[member_role.id]).unwrap_err().to_string().contains("至少保留一名管理员"));
        let a2_after = store.get_user_by_id(a2.id).unwrap();
        assert!(!a2_after.is_admin);
        assert_eq!(store.user_roles(a2.id).unwrap()[0].builtin_key.as_deref(), Some("member"));
        let a1_after = store.get_user_by_id(a1.id).unwrap();
        assert!(a1_after.is_admin);
        // u1 仅属于 member：从 member 移出将导致零角色，拒绝并指名
        let err = store.set_role_members(member_role.id, &[a2.id]).unwrap_err().to_string();
        assert!(err.contains("仅属于该角色") && err.contains("没有任何角色"), "{err}");
        assert!(store.delete_user(a1.id).unwrap_err().to_string().contains("至少保留一名管理员"));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_role_flags_and_password_reset() {
        let dir = std::env::temp_dir().join(format!("cld-store-legacy-flags-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let admin_role = store.list_roles().unwrap().into_iter().find(|r| r.builtin_key.as_deref() == Some("admin")).unwrap();
        let member_role = store.list_roles().unwrap().into_iter().find(|r| r.builtin_key.as_deref() == Some("member")).unwrap();
        let a = store.create_user("boss", "pass1234", true, &[]).unwrap();
        let _boss2 = store.create_user("boss2", "pass1234", true, &[]).unwrap();
        assert_eq!(store.user_roles(a.id).unwrap()[0].id, admin_role.id);
        // 旧接口 role_mode:"user"：移除 admin 角色，若没有其他角色则回到 member
        let demoted = store.update_user(a.id, None, Some(false), None).unwrap();
        assert!(!demoted.is_admin);
        let demoted_roles = store.user_roles(a.id).unwrap();
        assert_eq!(demoted_roles.len(), 1);
        assert_eq!(demoted_roles[0].id, member_role.id);
        assert_eq!(demoted_roles[0].builtin_key.as_deref(), Some("member"));
        // 再升级为管理员 + 改密：旧会话失效
        let token = store.create_session(a.id, 3600).unwrap();
        assert!(store.get_session(&token).is_some());
        let promoted = store.update_user(a.id, Some("newpass"), Some(true), None).unwrap();
        assert!(promoted.is_admin);
        assert!(store.get_session(&token).is_none(), "改密后旧会话应失效");
        assert!(store.verify_password("boss", "newpass").is_some());
        // 用户创建/更新 perms 仍表示个人附加权限
        let u = store
            .create_user_with_roles("carol", "pass1234", Some(&[member_role.id]), false, &[perm("/p", "ro")])
            .unwrap();
        assert_eq!(u.perms, vec![perm("/p", "ro")]);
        assert_eq!(store.effective_perms(u.id).unwrap().rules[0].sources, vec!["direct".to_string()]);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_objects_refcount_reconcile_and_adopt() {
        let dir = std::env::temp_dir().join(format!("cld-store-objects-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let sha = "a".repeat(64);
        let sha2 = "b".repeat(64);
        let v1 = store.insert_version("/a", &sha, 10, 0, &sha, "alice", "").unwrap();
        let _v2 = store.insert_version("/a", &sha, 10, 0, &sha, "bob", "").unwrap();
        let other = store.insert_version("/b", &sha, 10, 0, &sha, "carol", "").unwrap();
        assert_eq!(store.get_object(&sha).unwrap().unwrap().refcount, 3);
        assert!(store.get_object(&sha).unwrap().unwrap().unlinked_at.is_none());

        // 裁剪 /a 只留最新一份：v1 释放引用，计数 3 -> 2
        let removed = store.prune_versions("/a", 1, None).unwrap();
        assert_eq!(removed.iter().map(|r| r.id).collect::<Vec<_>>(), vec![v1.id]);
        assert_eq!(store.get_object(&sha).unwrap().unwrap().refcount, 2);
        // 裁剪 /b 全部：计数 2 -> 1，仍被 /a 最新版引用
        let removed_b = store.prune_versions("/b", 0, None).unwrap();
        assert_eq!(removed_b.len(), 1);
        assert_eq!(removed_b[0].id, other.id);
        let obj = store.get_object(&sha).unwrap().unwrap();
        assert_eq!(obj.refcount, 1);
        assert!(obj.unlinked_at.is_none());
        // 裁剪 /a 最新一份：计数归零并记录 unlinked_at
        let _ = store.prune_versions("/a", 0, None).unwrap();
        let obj = store.get_object(&sha).unwrap().unwrap();
        assert_eq!(obj.refcount, 0);
        assert!(obj.unlinked_at.is_some());
        // 宽限期内不清理；过期后返回待删对象并删除元数据
        assert!(store.sweep_unlinked_objects(0).unwrap().is_empty());
        let swept = store.sweep_unlinked_objects(now_ts() + 10).unwrap();
        assert_eq!(swept, vec![sha.clone()]);
        assert!(store.get_object(&sha).unwrap().is_none());

        // 幂等插引：同一版本重复 adopt 不会重复计数
        let legacy = store.insert_version("/legacy", "v_legacy", 7, 0, "", "alice", "").unwrap();
        assert_eq!(store.list_legacy_versions().unwrap().len(), 1);
        assert!(store.get_object("v_legacy").unwrap().is_none(), "旧 blob_id 不建对象引用");
        store.adopt_version_object(legacy.id, &sha2).unwrap();
        store.adopt_version_object(legacy.id, &sha2).unwrap();
        assert!(store.list_legacy_versions().unwrap().is_empty());
        assert_eq!(store.get_object(&sha2).unwrap().unwrap().refcount, 1);
        let row = store.get_version("/legacy", 1).unwrap().unwrap();
        assert_eq!(row.blob_id, sha2);
        assert_eq!(row.sha256, sha2);

        // 对账：人为改坏 refcount 后按 versions 表重建
        {
            let conn = store.writer();
            conn.execute("UPDATE objects SET refcount = 99 WHERE sha256 = ?1", params![sha2])
                .unwrap();
        }
        store.reconcile_blob_refs().unwrap();
        assert_eq!(store.get_object(&sha2).unwrap().unwrap().refcount, 1);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rw_split_reads_visibility_and_reader_readonly() {
        let dir = std::env::temp_dir().join(format!("cld-store-rw-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        store.set_meta("k", "v").unwrap();
        // 预热只读连接池（同时验证只读打开 WAL 库可用）
        assert_eq!(store.get_meta("k").as_deref(), Some("v"));
        {
            // 持有写连接互斥锁期间，只读池连接仍可查询（读不被写阻塞）
            let _w = store.writer();
            assert_eq!(store.get_meta("k").as_deref(), Some("v"));
        }
        // 只读连接拒绝写入：误用读连接会直接报错而不是悄悄写坏数据
        let reader = store.readers.checkout().unwrap();
        assert!(reader
            .execute("INSERT INTO meta(key, value) VALUES('x', 'y')", [])
            .is_err());
        drop(reader);
        assert_eq!(store.get_meta("x"), None);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_usage_under_is_index_friendly_and_excludes_siblings() {
        let dir = std::env::temp_dir().join(format!("cld-store-usage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        store.set_file_owner("/sub", "alice", 1).unwrap();
        store.set_file_owner("/sub/a.bin", "alice", 10).unwrap();
        store.set_file_owner("/sub/nested/b.bin", "alice", 20).unwrap();
        store.set_file_owner("/sub.txt", "alice", 100).unwrap();
        store.set_file_owner("/sub0/c.bin", "alice", 1000).unwrap();
        store.set_file_owner("/sub-a/d.bin", "alice", 2000).unwrap();
        assert_eq!(store.file_usage_under("/sub").unwrap(), 31, "含精确路径与子路径，不含 /sub.txt、/sub0、/sub-a");
        assert_eq!(store.file_usage_under("/sub/").unwrap(), 31, "尾斜杠等价");
        assert_eq!(store.file_usage_under("/").unwrap(), 3131);
        assert_eq!(store.file_usage_under("").unwrap(), 3131);
        assert_eq!(store.file_usage_under("/missing").unwrap(), 0);

        // 查询计划必须命中 path 索引，不能退化为全表扫描
        let conn = store.reader();
        let mut stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT COALESCE(SUM(size), 0) FROM file_owners
                 WHERE path = ?1 OR (path >= ?2 AND path < ?3)",
            )
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(params!["/sub", "/sub/", "/sub0"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan_text = plan.join("\n");
        assert!(plan_text.contains("USING INDEX") || plan_text.contains("USING COVERING INDEX"), "{plan_text}");
        assert!(!plan_text.contains("SCAN file_owners"), "{plan_text}");
        drop(stmt);
        drop(conn);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_logs_filters_and_retention_prune() {
        let dir = std::env::temp_dir().join(format!("cld-store-logs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        store.add_log(Some("alice"), "PUT", "/a.txt", 201, "10.0.0.1");
        store.add_log(Some("bob"), "GET", "/b.txt", 200, "10.0.0.2");
        store.add_log(Some("alice"), "GET", "/c.txt", 200, "10.0.0.3");
        store.add_log(Some("alice"), "GET", "/d.txt", 200, "10.0.0.4");

        let (total, rows) = store.list_logs(10, 0, Some("alice"), Some("GET")).unwrap();
        assert_eq!(total, 2);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.username == "alice" && r.method == "GET"));
        let (total, rows) = store.list_logs(1, 1, Some("alice"), Some("GET")).unwrap();
        assert_eq!(total, 2);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, "/c.txt", "按 id 倒序：/d 第一、/c 第二");
        assert_eq!(store.list_logs(10, 0, None, Some("PUT")).unwrap().0, 1);
        assert_eq!(store.list_logs(10, 0, Some("bob"), None).unwrap().0, 1);
        assert_eq!(store.list_logs(10, 0, None, None).unwrap().0, 4);
        assert_eq!(store.list_logs(10, 0, Some("nobody"), None).unwrap().0, 0);

        // 保留期清理：只删 ts < cutoff 的行
        let old_ts = now_ts() - 100 * 86400;
        store
            .writer()
            .execute("UPDATE logs SET ts = ?1 WHERE path = '/a.txt'", params![old_ts])
            .unwrap();
        assert_eq!(store.prune_logs_before(now_ts() - 90 * 86400).unwrap(), 1);
        let (left, _) = store.list_logs(10, 0, None, None).unwrap();
        assert_eq!(left, 3);
        assert_eq!(store.prune_logs_before(now_ts() - 90 * 86400).unwrap(), 0, "重复裁剪幂等");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_changes_tracks_purged_watermark_idempotently() {
        let dir = std::env::temp_dir().join(format!("cld-store-changes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        store.add_change("/a.txt", "put", "alice", "");
        let old_seq = store.latest_change_seq();
        store
            .writer()
            .execute("UPDATE changes SET ts = 1 WHERE seq = ?1", params![old_seq])
            .unwrap();
        store.add_change("/b.txt", "put", "bob", "");
        let new_seq = store.latest_change_seq();
        assert!(new_seq > old_seq);
        assert_eq!(store.changes_purged_seq(), 0);

        assert_eq!(store.prune_changes_before(1000).unwrap(), 1);
        assert_eq!(store.changes_purged_seq(), old_seq);
        let rows = store.list_changes(0, 100).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].seq, new_seq);
        // 幂等：再裁剪无新删除，水位不变
        assert_eq!(store.prune_changes_before(1000).unwrap(), 0);
        assert_eq!(store.changes_purged_seq(), old_seq);
        // 新写入的变更正常追加，继续裁剪推进水位
        store.add_change("/c.txt", "put", "carol", "");
        let c_seq = store.latest_change_seq();
        assert!(c_seq > new_seq);
        store
            .writer()
            .execute("UPDATE changes SET ts = 2 WHERE seq = ?1", params![new_seq])
            .unwrap();
        assert_eq!(store.prune_changes_before(1000).unwrap(), 1);
        assert_eq!(store.changes_purged_seq(), new_seq);
        // 再裁掉剩余行：表已空，但游标水位不回退（否则全量重扫拿到的游标仍被判过期）
        store
            .writer()
            .execute("UPDATE changes SET ts = 3 WHERE seq = ?1", params![c_seq])
            .unwrap();
        assert_eq!(store.prune_changes_before(1000).unwrap(), 1);
        assert_eq!(store.changes_purged_seq(), c_seq);
        assert_eq!(store.latest_change_seq(), c_seq);
        assert!(store.list_changes(0, 100).unwrap().is_empty());
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn storage_pragmas_apply_to_writer_and_readers() {
        use crate::args::{StorageSettings, SynchronousMode, TempStoreMode};
        let dir = std::env::temp_dir().join(format!("cld-store-pragma-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = StorageSettings {
            synchronous: SynchronousMode::Normal,
            cache_size_kib: 8192,
            temp_store: TempStoreMode::File,
        };
        let store = Store::open_with_settings(&dir.join("t.db"), settings).unwrap();
        assert_eq!(store.storage_settings().synchronous, SynchronousMode::Normal);
        {
            let conn = store.writer();
            let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
            assert_eq!(sync, 1, "NORMAL");
            let cache: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
            assert_eq!(cache, -8192);
            let temp: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0)).unwrap();
            assert_eq!(temp, 1, "FILE");
        }
        // 只读连接池新建的连接同样应用 PRAGMA
        {
            let conn = store.reader();
            let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
            assert_eq!(sync, 1);
            let cache: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
            assert_eq!(cache, -8192);
            let temp: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0)).unwrap();
            assert_eq!(temp, 1);
        }
        // 默认配置：FULL + 4096 KiB + MEMORY
        let default_store = Store::open(&dir.join("d.db")).unwrap();
        {
            let conn = default_store.writer();
            let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
            assert_eq!(sync, 2, "FULL");
            let cache: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
            assert_eq!(cache, -4096);
            let temp: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0)).unwrap();
            assert_eq!(temp, 2, "MEMORY");
        }
        drop(store);
        drop(default_store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn logs_batch_cached_count_and_keyset_pagination() {
        let dir = std::env::temp_dir().join(format!("cld-store-logp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let ts = now_ts();
        let entries: Vec<LogEntry> = (0..5)
            .map(|i| {
                LogEntry::new(
                    Some(if i % 2 == 0 { "alice" } else { "bob" }),
                    if i % 2 == 0 { "GET" } else { "PUT" },
                    &format!("/f{i}.txt"),
                    200,
                    "10.0.0.1",
                    ts + i,
                )
            })
            .collect();
        assert_eq!(store.add_logs_batch(&entries).unwrap(), 5);
        // 缓存总数：首次计算 + 后续插入增量维护
        assert_eq!(store.list_logs(10, 0, None, None).unwrap().0, 5);
        store.add_log(Some("alice"), "DELETE", "/old.txt", 204, "10.0.0.2");
        let (total, rows) = store.list_logs(10, 0, None, None).unwrap();
        assert_eq!(total, 6);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0].path, "/old.txt");
        // 过滤条件缓存同样增量维护
        assert_eq!(store.list_logs(10, 0, Some("alice"), Some("GET")).unwrap().0, 3);

        // 键集分页：id 倒序、无重叠、游标到最后为 None
        let (p1, next1) = store.list_logs_before(None, 2, None, None).unwrap();
        assert_eq!(p1.len(), 2);
        assert!(p1[0].id > p1[1].id);
        let next1 = next1.expect("还有下一页");
        assert_eq!(next1, p1[1].id);
        let (p2, next2) = store.list_logs_before(Some(next1), 2, None, None).unwrap();
        assert_eq!(p2.len(), 2);
        assert!(p2[0].id < next1);
        let (p3, next3) = store.list_logs_before(Some(next2.unwrap()), 2, None, None).unwrap();
        assert_eq!(p3.len(), 2, "总数 6，每页 2，共 3 页");
        assert_eq!(next3, None);
        let ids: Vec<i64> = p1.iter().chain(p2.iter()).chain(p3.iter()).map(|r| r.id).collect();
        let mut uniq = ids.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), 6);
        // 带过滤条件的键集分页
        let (fa, _) = store.list_logs_before(None, 10, Some("alice"), Some("GET")).unwrap();
        assert_eq!(fa.len(), 3);
        assert!(fa.iter().all(|r| r.username == "alice" && r.method == "GET"));

        // 裁剪后总数缓存清空并重算
        let old_ts = now_ts() - 100 * 86400;
        store
            .writer()
            .execute("UPDATE logs SET ts = ?1 WHERE path = '/f0.txt'", params![old_ts])
            .unwrap();
        assert_eq!(store.prune_logs_before(now_ts() - 90 * 86400).unwrap(), 1);
        assert_eq!(store.list_logs(10, 0, None, None).unwrap().0, 5);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auth_caches_hit_and_invalidate_on_writes() {
        let dir = std::env::temp_dir().join(format!("cld-store-authcache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let u = store.create_user("alice", "pass1234", false, &[]).unwrap();

        // 密码校验缓存：第二次命中；改密后旧缓存立即失效
        assert!(store.verify_password_cached("alice", "pass1234").is_some());
        assert!(store.verify_password_cached("Alice", "pass1234").is_some(), "用户名大小写不敏感");
        assert!(store.metrics_snapshot().password_cache_hits >= 1);
        assert!(store.verify_password_cached("alice", "wrong").is_none());
        store
            .update_user_with_roles(u.id, Some("newpass1"), None, None, None)
            .unwrap();
        assert!(store.verify_password_cached("alice", "pass1234").is_none());
        assert!(store.verify_password_cached("alice", "newpass1").is_some());

        // 会话缓存：命中；注销后立即失效
        let token = store.create_session(u.id, 3600).unwrap();
        assert_eq!(store.get_session_cached(&token).map(|s| s.username), Some("alice".into()));
        assert_eq!(store.get_session_cached(&token).map(|s| s.username), Some("alice".into()));
        assert!(store.metrics_snapshot().session_cache_hits >= 1);
        store.delete_session(&token);
        assert!(store.get_session_cached(&token).is_none());

        // 设备令牌缓存：命中；吊销后立即失效
        let (dev, dtok) = store.create_device(u.id, "laptop").unwrap();
        assert!(store.device_user_cached(&dtok, None).is_some());
        assert!(store.device_user_cached(&dtok, None).is_some());
        assert!(store.device_user_cached(&dtok, Some("alice")).is_some());
        assert!(store.metrics_snapshot().device_cache_hits >= 1);
        assert!(store.revoke_device(Some(u.id), &dev.id).unwrap());
        assert!(store.device_user_cached(&dtok, None).is_none());
        assert!(store.device_user_cached(&dtok, Some("alice")).is_none());

        // 删除用户后所有缓存失效
        let token2 = store.create_session(u.id, 3600).unwrap();
        assert!(store.get_session_cached(&token2).is_some());
        store.delete_user(u.id).unwrap();
        assert!(store.get_session_cached(&token2).is_none());
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn blocking_offloads_store_calls_and_counts_metrics() {
        let dir = std::env::temp_dir().join(format!("cld-store-blocking-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let missing = store.blocking(|s| s.get_meta("k")).await;
        assert_eq!(missing, None);
        store.set_meta("k", "v").unwrap();
        let got = store.blocking(|s| s.get_meta("k")).await;
        assert_eq!(got.as_deref(), Some("v"));
        let m = store.metrics_snapshot();
        assert!(m.blocking_calls >= 2);
        assert!(m.writer_locks >= 1);
        assert!(m.reader_checkouts >= 1);

        store.create_user("bob", "pass1234", false, &[]).unwrap();
        assert!(store
            .verify_password_async("bob".into(), "pass1234".into())
            .await
            .is_some());
        let hits_before = store.metrics_snapshot().password_cache_hits;
        assert!(store
            .verify_password_async("bob".into(), "pass1234".into())
            .await
            .is_some());
        assert!(
            store.metrics_snapshot().password_cache_hits > hits_before,
            "异步密码校验命中缓存时不重新计算 sha512-crypt"
        );
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn access_log_queue_batches_entries_into_store() {
        let dir = std::env::temp_dir().join(format!("cld-store-logq-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let queue = AccessLogQueue::spawn(store.clone());
        let ts = now_ts();
        for i in 0..3 {
            queue.record(LogEntry::new(
                Some("alice"),
                "GET",
                &format!("/q{i}.txt"),
                200,
                "127.0.0.1",
                ts + i,
            ));
        }
        // 后台线程最多 100ms 刷一批；轮询等待落库
        let mut rows = Vec::new();
        for _ in 0..40 {
            rows = store.list_logs(10, 0, None, None).unwrap().1;
            if rows.len() == 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(rows.len(), 3, "异步队列应在短时间后批量落库");
        assert_eq!(store.list_logs(10, 0, None, None).unwrap().0, 3);
        let snap = queue.snapshot();
        assert_eq!(snap.enqueued, 3);
        assert_eq!(snap.dropped, 0);
        assert_eq!(snap.inserted, 3);
        assert!(snap.batches >= 1);
        drop(queue);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
