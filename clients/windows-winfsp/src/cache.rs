//! 客户端缓存（M3 性能优化第一层）：
//! - [`MetaCache`]：PROPFIND 结果（单条 stat + 目录列表）TTL 缓存。
//!   Windows 资源管理器一次常规操作会触发大量重复 stat/枚举，TTL 内直接命中本地，
//!   消除服务端日志中同一秒数十条重复 PROPFIND 的流量放大。
//! - [`ContentCache`]：整文件 GET 结果的 LRU 缓存（单文件与总量上限）。
//!   资源管理器打开一张图片时（缩略图/预览/元数据）会连续多次完整 GET 同一文件，
//!   TTL 内的重复打开直接命中内存副本。
//!
//! 一致性策略：本客户端的所有变更（PUT/MKCOL/DELETE/MOVE，见 `FsCore` 包装方法）
//! 成功后立即失效相关条目；其它客户端/来源的外部变更依赖 TTL 过期兜底
//! （默认元数据 1s / 内容 2s）。TTL 取值与服务端多客户端并发编辑场景做了保守权衡：
//! 短到不产生可感知的脏读窗口，长到足以覆盖资源管理器一次操作风暴。

use crate::webdav::DavEntry;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// 元数据缓存默认 TTL。
pub const META_TTL: Duration = Duration::from_secs(1);
/// 内容缓存默认 TTL。
pub const CONTENT_TTL: Duration = Duration::from_secs(2);
/// 内容缓存单文件上限（超过则不缓存，直接透传）。
pub const CONTENT_FILE_MAX: usize = 64 * 1024 * 1024;
/// 内容缓存总量上限（超出按 LRU 逐出）。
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

fn parent_of(vpath: &str) -> &str {
    match vpath.rfind('/') {
        Some(0) => "/",
        Some(i) => &vpath[..i],
        None => "/",
    }
}

// ---------------------------------------------------------------------------
// 内容缓存（GET 整文件 LRU）
// ---------------------------------------------------------------------------

struct ContentItem {
    data: Vec<u8>,
    stored: Instant,
    used: Instant,
}

/// 整文件内容 LRU 缓存。
pub struct ContentCache {
    ttl: Duration,
    file_max: usize,
    total_max: usize,
    map: HashMap<String, ContentItem>,
    total: usize,
}

impl ContentCache {
    pub fn new(ttl: Duration, file_max: usize, total_max: usize) -> Self {
        Self {
            ttl,
            file_max,
            total_max,
            map: HashMap::new(),
            total: 0,
        }
    }

    /// 命中返回内容副本（过期条目惰性清除）。
    pub fn get(&mut self, vpath: &str) -> Option<Vec<u8>> {
        let ttl = self.ttl;
        let expired = self
            .map
            .get(vpath)
            .map(|item| item.stored.elapsed() >= ttl)
            .unwrap_or(false);
        if expired {
            if let Some(item) = self.map.remove(vpath) {
                self.total -= item.data.len();
            }
            return None;
        }
        let item = self.map.get_mut(vpath)?;
        item.used = Instant::now();
        Some(item.data.clone())
    }

    /// 写入缓存；超过单文件上限则跳过，超过总量上限先清过期再按 LRU 逐出。
    pub fn put(&mut self, vpath: &str, data: Vec<u8>) {
        if data.len() > self.file_max {
            return;
        }
        if let Some(old) = self.map.remove(vpath) {
            self.total -= old.data.len();
        }
        self.evict_for(data.len());
        if data.len() > self.total_max {
            return;
        }
        self.total += data.len();
        let now = Instant::now();
        self.map.insert(
            vpath.to_string(),
            ContentItem { data, stored: now, used: now },
        );
    }

    /// 变更失效（本客户端写回/删除/改名后调用）。
    pub fn invalidate(&mut self, path: &str) {
        if let Some(item) = self.map.remove(path) {
            self.total -= item.data.len();
        }
    }

    fn evict_for(&mut self, need: usize) {
        // 先清已过期条目
        let expired: Vec<String> = self
            .map
            .iter()
            .filter(|(_, item)| item.stored.elapsed() >= self.ttl)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            if self.total + need <= self.total_max {
                return;
            }
            if let Some(item) = self.map.remove(&k) {
                self.total -= item.data.len();
            }
        }
        // 仍不够则按 LRU 逐出
        while self.total + need > self.total_max {
            let victim = self
                .map
                .iter()
                .min_by_key(|(_, item)| item.used)
                .map(|(k, _)| k.clone());
            match victim {
                Some(k) => {
                    if let Some(item) = self.map.remove(&k) {
                        self.total -= item.data.len();
                    }
                }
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
    fn content_lru_eviction() {
        // 总量 25：可容纳两条 10B；第三条放入时按 LRU 逐出最久未用的
        let mut c = ContentCache::new(Duration::from_secs(60), 10, 25);
        c.put("/a", vec![0u8; 10]);
        c.put("/b", vec![0u8; 10]);
        // 访问 /a 使其比 /b 更"新"
        assert!(c.get("/a").is_some());
        // 放入 /c（6B，20+6 超出 25）需要逐出最久未用的 /b
        c.put("/c", vec![0u8; 6]);
        assert!(c.get("/a").is_some());
        assert!(c.get("/c").is_some());
        assert!(c.get("/b").is_none());
    }

    #[test]
    fn content_file_max_and_invalidate() {
        let mut c = ContentCache::new(Duration::from_secs(60), 8, 100);
        c.put("/big", vec![0u8; 9]);
        assert!(c.get("/big").is_none()); // 超单文件上限，不缓存
        c.put("/small", vec![0u8; 4]);
        assert!(c.get("/small").is_some());
        c.invalidate("/small");
        assert!(c.get("/small").is_none());
    }

    #[test]
    fn content_ttl_expiry() {
        let mut c = ContentCache::new(Duration::from_millis(20), 100, 100);
        c.put("/x", vec![1, 2, 3]);
        assert_eq!(c.get("/x"), Some(vec![1, 2, 3]));
        std::thread::sleep(Duration::from_millis(40));
        assert!(c.get("/x").is_none());
    }
}
