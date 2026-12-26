//! 客户端缓存（M3 块级缓存）：
//! - [`MetaCache`]：PROPFIND 结果（单条 stat + 目录列表）TTL 缓存。
//!   Windows 资源管理器一次常规操作会触发大量重复 stat/枚举，TTL 内直接命中本地，
//!   消除服务端日志中同一秒数十条重复 PROPFIND 的流量放大。
//! - [`BlockCache`]：Range GET 分块结果的 LRU 缓存（按 `(文件路径, 块号)` 存储）。
//!   文件句柄按需只读取所需 1 MiB 块，重复打开/预览同一区域直接命中内存块；
//!   不再整文件读入内存，总量上限按 LRU 逐出。
//!
//! 一致性策略：本客户端的所有变更（PUT/分块上传/MKCOL/DELETE/MOVE，见 `FsCore`）
//! 成功后立即失效相关条目；其它客户端/来源的外部变更依赖 TTL 过期兜底
//! （默认元数据 1s / 块内容 2s）。TTL 取值与服务端多客户端并发编辑场景做了保守权衡：
//! 短到不产生可感知的脏读窗口，长到足以覆盖资源管理器一次操作风暴。

use crate::vpath::parent_of;
use crate::webdav::DavEntry;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// 元数据缓存默认 TTL。
pub const META_TTL: Duration = Duration::from_secs(1);
/// 块内容缓存默认 TTL。
pub const CONTENT_TTL: Duration = Duration::from_secs(2);
/// 块内容缓存总量上限（超出按 LRU 逐出）。
pub const CONTENT_TOTAL_MAX: usize = 256 * 1024 * 1024;

// ---------------------------------------------------------------------------
// 元数据缓存（stat / list）
// ---------------------------------------------------------------------------

struct MetaItem {
    entry: DavEntry,
    at: Instant,
}

struct ListMetaItem {
    children: Vec<DavEntry>,
    at: Instant,
}

/// PROPFIND 结果 TTL 缓存。键为虚拟路径（`/a/b`，大小写敏感，与 `to_vpath` 输出一致）。
#[derive(Default)]
pub struct MetaCache {
    stat_ttl: Duration,
    list_ttl: Duration,
    stat_map: HashMap<String, MetaItem>,
    list_map: HashMap<String, ListMetaItem>,
}

impl MetaCache {
    pub fn new(stat_ttl: Duration, list_ttl: Duration) -> Self {
        Self {
            stat_ttl,
            list_ttl,
            stat_map: HashMap::new(),
            list_map: HashMap::new(),
        }
    }

    /// 取单条 stat 缓存（过期视为未命中）。
    pub fn stat_get(&mut self, vpath: &str) -> Option<DavEntry> {
        let ttl = self.stat_ttl;
        let item = self.stat_map.get(vpath)?;
        if item.at.elapsed() >= ttl {
            self.stat_map.remove(vpath);
            return None;
        }
        Some(item.entry.clone())
    }

    /// 写入单条 stat 缓存。
    pub fn stat_put(&mut self, vpath: &str, entry: DavEntry) {
        self.stat_map
            .insert(vpath.to_string(), MetaItem { entry, at: Instant::now() });
    }

    /// 取目录列表缓存。
    pub fn list_get(&mut self, dir_vpath: &str) -> Option<Vec<DavEntry>> {
        let ttl = self.list_ttl;
        let item = self.list_map.get(dir_vpath)?;
        if item.at.elapsed() >= ttl {
            self.list_map.remove(dir_vpath);
            return None;
        }
        Some(item.children.clone())
    }

    /// 写入目录列表缓存。
    pub fn list_put(&mut self, dir_vpath: &str, children: Vec<DavEntry>) {
        self.list_map.insert(
            dir_vpath.to_string(),
            ListMetaItem { children, at: Instant::now() },
        );
    }

    /// 变更失效：清除 `path` 自身的 stat/list，以及其父目录的 stat/list。
    /// 父目录条目一并失效是为了让下一轮枚举看到新增/消失的子项与父目录 mtime。
    pub fn invalidate(&mut self, path: &str) {
        self.stat_map.remove(path);
        self.list_map.remove(path);
        let parent = parent_of(path);
        self.stat_map.remove(parent);
        self.list_map.remove(parent);
    }
}

// ---------------------------------------------------------------------------
// 块内容缓存（Range GET 分块 LRU）
// ---------------------------------------------------------------------------

struct BlockItem {
    data: Vec<u8>,
    stored: Instant,
    used: Instant,
}

/// 按 `(vpath, block_idx)` 索引的块内容 LRU 缓存。
pub struct BlockCache {
    ttl: Duration,
    total_max: usize,
    files: HashMap<String, HashMap<u64, BlockItem>>,
    total: usize,
}

impl BlockCache {
    pub fn new(ttl: Duration, total_max: usize) -> Self {
        Self {
            ttl,
            total_max,
            files: HashMap::new(),
            total: 0,
        }
    }

    /// 命中返回块内容副本（过期条目惰性清除）。
    pub fn get(&mut self, vpath: &str, block_idx: u64) -> Option<Vec<u8>> {
        let ttl = self.ttl;
        let expired = self
            .files
            .get(vpath)
            .and_then(|blocks| blocks.get(&block_idx))
            .map(|item| item.stored.elapsed() >= ttl)
            .unwrap_or(false);
        if expired {
            self.remove_block(vpath, block_idx);
            return None;
        }
        let item = self.files.get_mut(vpath)?.get_mut(&block_idx)?;
        item.used = Instant::now();
        Some(item.data.clone())
    }

    /// 写入缓存块；超过总量上限先清过期再按 LRU 逐出。
    pub fn put(&mut self, vpath: &str, block_idx: u64, data: Vec<u8>) {
        if data.len() > self.total_max {
            return;
        }
        if let Some(old) = self
            .files
            .get_mut(vpath)
            .and_then(|blocks| blocks.remove(&block_idx))
        {
            self.total -= old.data.len();
        }
        self.evict_for(data.len());
        if data.len() > self.total_max {
            return;
        }
        self.total += data.len();
        let now = Instant::now();
        self.files
            .entry(vpath.to_string())
            .or_default()
            .insert(block_idx, BlockItem { data, stored: now, used: now });
    }

    /// 失效整个文件路径的所有缓存块（本客户端写回/删除/改名后调用）。
    pub fn invalidate(&mut self, path: &str) {
        if let Some(blocks) = self.files.remove(path) {
            self.total -= blocks.values().map(|b| b.data.len()).sum::<usize>();
        }
    }

    fn remove_block(&mut self, path: &str, block_idx: u64) {
        let mut empty = false;
        if let Some(blocks) = self.files.get_mut(path) {
            if let Some(item) = blocks.remove(&block_idx) {
                self.total -= item.data.len();
            }
            empty = blocks.is_empty();
        }
        if empty {
            self.files.remove(path);
        }
    }

    fn evict_for(&mut self, need: usize) {
        // 先清已过期条目
        let expired: Vec<(String, u64)> = self
            .files
            .iter()
            .flat_map(|(path, blocks)| {
                blocks
                    .iter()
                    .filter(|(_, item)| item.stored.elapsed() >= self.ttl)
                    .map(move |(idx, _)| (path.clone(), *idx))
            })
            .collect();
        for (path, idx) in expired {
            if self.total + need <= self.total_max {
                return;
            }
            self.remove_block(&path, idx);
        }
        // 仍不够则按 LRU 逐出
        while self.total + need > self.total_max {
            let victim = self
                .files
                .iter()
                .flat_map(|(path, blocks)| {
                    blocks
                        .iter()
                        .map(move |(idx, item)| (path.clone(), *idx, item.used))
                })
                .min_by_key(|(_, _, used)| *used)
                .map(|(path, idx, _)| (path, idx));
            match victim {
                Some((path, idx)) => self.remove_block(&path, idx),
                None => return,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn entry(name: &str, is_dir: bool, size: u64) -> DavEntry {
        DavEntry {
            name: name.to_string(),
            is_dir,
            size,
            mtime: Some(SystemTime::UNIX_EPOCH),
        }
    }

    #[test]
    fn meta_ttl_expiry() {
        let mut c = MetaCache::new(Duration::from_millis(20), Duration::from_millis(20));
        c.stat_put("/a.txt", entry("a.txt", false, 1));
        c.list_put("/dir", vec![entry("b.txt", false, 2)]);
        assert!(c.stat_get("/a.txt").is_some());
        assert!(c.list_get("/dir").is_some());
        std::thread::sleep(Duration::from_millis(40));
        assert!(c.stat_get("/a.txt").is_none());
        assert!(c.list_get("/dir").is_none());
    }

    #[test]
    fn meta_invalidate_path_and_parent() {
        let mut c = MetaCache::default_ttl();
        c.stat_put("/docs", entry("docs", true, 0));
        c.list_put("/docs", vec![entry("a.txt", false, 1)]);
        c.stat_put("/docs/a.txt", entry("a.txt", false, 1));
        c.list_put("/", vec![entry("docs", true, 0)]);

        c.invalidate("/docs/a.txt");
        // 自身与父目录均已失效，但祖父级（"/" 的 stat 无意义，list_put("/") 不在父链上保留）
        assert!(c.stat_get("/docs/a.txt").is_none());
        assert!(c.list_get("/docs").is_none());
        assert!(c.stat_get("/docs").is_none());
    }

    impl MetaCache {
        fn default_ttl() -> Self {
            Self::new(META_TTL, META_TTL)
        }
    }

    #[test]
    fn block_cache_ttl_expiry() {
        let mut c = BlockCache::new(Duration::from_millis(20), 100);
        c.put("/x", 0, vec![1, 2, 3]);
        assert_eq!(c.get("/x", 0), Some(vec![1, 2, 3]));
        std::thread::sleep(Duration::from_millis(40));
        assert!(c.get("/x", 0).is_none());
    }

    #[test]
    fn block_cache_lru_eviction() {
        // 总量 25：可容纳两条 10B；第三条放入时按 LRU 逐出最久未用的块
        let mut c = BlockCache::new(Duration::from_secs(60), 25);
        c.put("/a", 0, vec![0u8; 10]);
        c.put("/b", 0, vec![0u8; 10]);
        // 访问 /a 使其比 /b 更"新"
        assert!(c.get("/a", 0).is_some());
        // 放入 /c（6B，20+6 超出 25）需要逐出最久未用的 /b
        c.put("/c", 0, vec![0u8; 6]);
        assert!(c.get("/a", 0).is_some());
        assert!(c.get("/c", 0).is_some());
        assert!(c.get("/b", 0).is_none());
    }

    #[test]
    fn block_cache_invalidate_removes_all_blocks_of_path() {
        let mut c = BlockCache::new(Duration::from_secs(60), 100);
        c.put("/docs/a.txt", 0, vec![0u8; 8]);
        c.put("/docs/a.txt", 1, vec![0u8; 8]);
        c.put("/docs/b.txt", 0, vec![0u8; 8]);
        c.invalidate("/docs/a.txt");
        assert!(c.get("/docs/a.txt", 0).is_none());
        assert!(c.get("/docs/a.txt", 1).is_none());
        assert!(c.get("/docs/b.txt", 0).is_some());
    }

    #[test]
    fn block_cache_overwrite_updates_total() {
        let mut c = BlockCache::new(Duration::from_secs(60), 20);
        c.put("/a", 0, vec![0u8; 10]);
        c.put("/a", 0, vec![0u8; 10]);
        // 旧条目已被替换，不应把总量重复累计到 20
        c.put("/b", 0, vec![0u8; 10]);
        assert!(c.get("/a", 0).is_some());
        assert!(c.get("/b", 0).is_some());
    }
}
