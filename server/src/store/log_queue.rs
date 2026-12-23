//! 访问日志：异步批量写入队列（`AccessLogQueue`）与日志总数缓存（`LogCountCache`）。

use super::Store;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 访问日志总数缓存：按 (用户名过滤, 方法过滤) 缓存 15 秒；批量写入时对已缓存键增量修正，
/// 裁剪时整体清空。页面翻页不再每次都 `COUNT(*)`。
const LOG_COUNT_TTL: Duration = Duration::from_secs(15);
const LOG_COUNT_MAX: usize = 64;

#[derive(Default)]
pub(crate) struct LogCountCache {
    entries: Mutex<HashMap<(String, String), (i64, Instant)>>,
}

impl LogCountCache {
    pub(crate) fn clear(&self) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub(crate) fn note_insert(&self, entries: &[LogEntry]) {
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

/// 访问日志总数缓存查询辅助（供 `logs.rs` 使用）：`LOG_COUNT_MAX` 达到上限时整体清空。
impl LogCountCache {
    pub(crate) fn get_cached(&self, key: &(String, String)) -> Option<i64> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(key) {
            Some((count, exp)) if *exp > Instant::now() => Some(*count),
            Some(_) => {
                map.remove(key);
                None
            }
            None => None,
        }
    }

    pub(crate) fn put_cached(&self, key: (String, String), count: i64) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= LOG_COUNT_MAX {
            map.clear();
        }
        map.insert(key, (count, Instant::now() + LOG_COUNT_TTL));
    }
}
