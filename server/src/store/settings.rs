//! SQLite 连接调优配置（`[storage]` 配置段）。
//!
//! 定义放在数据层（`store`），`args` 仅作为配置解析入口引用，避免数据层反向依赖 CLI 配置模块。

use serde::Deserialize;

/// SQLite WAL 同步级别（`[storage] synchronous`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SynchronousMode {
    /// `PRAGMA synchronous=FULL`（默认）：每次提交 fsync，断电不丢已提交事务。
    Full,
    /// `PRAGMA synchronous=NORMAL`：WAL 下减少 fsync，断电可能丢最近事务但不损坏库。
    Normal,
}

impl Default for SynchronousMode {
    fn default() -> Self {
        Self::Full
    }
}

impl SynchronousMode {
    pub fn pragma(self) -> &'static str {
        match self {
            Self::Full => "FULL",
            Self::Normal => "NORMAL",
        }
    }
}

/// 临时表/排序存储位置（`[storage] temp-store`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TempStoreMode {
    /// `PRAGMA temp_store=MEMORY`（默认）：小排序/临时表放内存。
    Memory,
    /// `PRAGMA temp_store=FILE`：临时表落盘，省内存。
    File,
}

impl Default for TempStoreMode {
    fn default() -> Self {
        Self::Memory
    }
}

impl TempStoreMode {
    pub fn pragma(self) -> &'static str {
        match self {
            Self::Memory => "MEMORY",
            Self::File => "FILE",
        }
    }
}

/// SQLite 连接调优（`[storage]` 配置段）。默认值保守：持久性优先，内存占用适中。
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct StorageSettings {
    /// WAL 同步模式：`full`（默认）或 `normal`。
    pub synchronous: SynchronousMode,
    /// 每连接页缓存（KiB，负值写法 `PRAGMA cache_size = -N`）；0 = 使用 SQLite 默认（2000 KiB）。
    pub cache_size_kib: u32,
    /// 临时表/排序存储：`memory`（默认）或 `file`。
    pub temp_store: TempStoreMode,
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self {
            synchronous: SynchronousMode::Full,
            cache_size_kib: 4096,
            temp_store: TempStoreMode::Memory,
        }
    }
}

impl StorageSettings {
    /// 应用到单条 SQLite 连接的 PRAGMA 语句（不含 `journal_mode`，WAL 仅在写连接设置）。
    pub fn conn_pragmas(&self) -> String {
        let mut sql = String::new();
        sql.push_str(&format!("PRAGMA synchronous = {};\n", self.synchronous.pragma()));
        sql.push_str(&format!("PRAGMA temp_store = {};\n", self.temp_store.pragma()));
        if self.cache_size_kib > 0 {
            sql.push_str(&format!("PRAGMA cache_size = -{};\n", self.cache_size_kib));
        }
        sql
    }
}
