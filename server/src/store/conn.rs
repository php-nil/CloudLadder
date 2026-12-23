//! SQLite 连接管理：写连接、只读连接池、打开/迁移与连接级辅助。

use super::*;
use anyhow::Context;
use rusqlite::OpenFlags;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 所有连接的 SQLite 锁等待上限。
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// 只读连接池最多缓存的空闲连接数（超出直接关闭）。
const MAX_IDLE_READERS: usize = 8;

fn record_wait(metric: &AtomicU64, max: Option<&AtomicU64>, elapsed: Duration) {
    let us = elapsed.as_micros() as u64;
    metric.fetch_add(us, Ordering::Relaxed);
    if let Some(max) = max {
        max.fetch_max(us, Ordering::Relaxed);
    }
}

/// 只读连接池（按需创建、用完归还、空闲上限 `MAX_IDLE_READERS`）。
pub(super) struct ReadPool {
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

    pub(super) fn checkout(&self) -> Result<Connection> {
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
pub(super) struct ReadConn<'a> {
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

impl Store {
    /// 默认配置打开（仅单测使用；服务端主入口用 `open_with_settings` 应用 `[storage]`）。
    #[cfg(test)]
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
        schema::migrate(&conn)?;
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

    /// 执行 `PRAGMA optimize`（周期维护结束时调用，按查询模式更新统计信息）。
    pub fn optimize(&self) {
        let _ = self.writer().execute_batch("PRAGMA optimize;");
    }

    /// 使会话/设备/密码校验缓存全部失效（鉴权相关写操作统一调用）。
    pub(super) fn invalidate_auth_cache(&self) {
        self.auth_cache.clear();
    }

    /// 数据库结构版本（`PRAGMA user_version`）。
    #[cfg(test)]
    pub(super) fn schema_version(&self) -> i64 {
        self.reader()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0)
    }

    /// 指定表是否存在（供迁移测试与运维诊断使用）。
    #[cfg(test)]
    pub(super) fn has_table(&self, name: &str) -> bool {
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
    pub(super) fn writer(&self) -> std::sync::MutexGuard<'_, Connection> {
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
    pub(super) fn reader(&self) -> ReadConn<'_> {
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
}
