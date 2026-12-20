//! Command-line argument definition, config loading and validation.
//!
//! Public surface is re-exported here so callers keep using `crate::args::*`.

mod cli;
mod config;
mod parse;
mod settings;
#[cfg(test)]
mod tests;
mod types;

pub use self::cli::{build_cli, print_completions, print_settings_help};
pub use self::types::{BindAddr, Compress};

/// Config file automatically loaded from the directory containing the executable.
pub const DEFAULT_CONFIG_FILE_NAME: &str = "config.toml";

use serde::Deserialize;
use smart_default::SmartDefault;
use std::path::PathBuf;
use std::time::Duration;

use crate::auth::AuthHandle;
use crate::http_logger::HttpLogger;
use crate::smb::SmbSettings;

use self::settings::{
    deserialize_access_control, deserialize_bind_addrs, deserialize_duration, deserialize_log_http,
    deserialize_size, deserialize_string_or_vec,
};
use self::types::{
    default_addrs, default_digest_auth_timeout, default_port, default_resumable_upload_min_size,
    default_serve_path, default_token_expiration,
};

pub const DEFAULT_TOKEN_EXPIRATION: Duration = Duration::from_secs(60 * 60 * 24 * 3);
pub const DEFAULT_DIGEST_AUTH_TIMEOUT: Duration = Duration::from_secs(60 * 60);
pub const DEFAULT_RESUMABLE_UPLOAD_MIN_SIZE: u64 = 20 * 1024 * 1024;

/// M2 数据保留策略（`[retention]` 配置段）。回收站与历史版本共用这一组默认值。
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct RetentionSettings {
    /// 每个文件保留的历史版本数（0 = 不保留版本）
    pub version_max_per_file: u32,
    /// 历史版本保留天数（0 = 永久保留）
    pub version_retain_days: u32,
    /// 回收站保留天数（0 = 永久保留）
    pub trash_retain_days: u32,
    /// 回收站容量上限；超过后从最旧的条目开始清理（0 = 不限制）
    #[serde(deserialize_with = "deserialize_size")]
    pub trash_max_bytes: u64,
    /// 访问日志保留天数（0 = 永久保留）
    pub log_retain_days: u32,
    /// 变更日志保留天数（0 = 永久保留；裁剪后旧游标客户端会被要求全量重扫）
    pub change_retain_days: u32,
}

impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            version_max_per_file: 20,
            version_retain_days: 30,
            trash_retain_days: 30,
            trash_max_bytes: 5 * 1024 * 1024 * 1024,
            log_retain_days: 90,
            change_retain_days: 90,
        }
    }
}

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

#[derive(Debug, Deserialize, SmartDefault, PartialEq)]
#[serde(default, deny_unknown_fields)]
#[serde(rename_all = "kebab-case")]
pub struct AdvancedSettings {
    #[serde(
        default = "default_token_expiration",
        deserialize_with = "deserialize_duration"
    )]
    #[default(default_token_expiration())]
    pub token_expiration: Duration,
    #[serde(
        default = "default_digest_auth_timeout",
        deserialize_with = "deserialize_duration"
    )]
    #[default(default_digest_auth_timeout())]
    pub digest_auth_timeout: Duration,
    #[serde(
        default = "default_resumable_upload_min_size",
        deserialize_with = "deserialize_size"
    )]
    #[default(default_resumable_upload_min_size())]
    pub resumable_upload_min_size: u64,
    // 以下四项随 dufs 原生页移除而失效；旧配置文件中仍可出现，加载时忽略。
    #[serde(rename = "sort")]
    #[allow(dead_code)]
    legacy_sort: Option<serde::de::IgnoredAny>,
    #[serde(rename = "order")]
    #[allow(dead_code)]
    legacy_order: Option<serde::de::IgnoredAny>,
    #[serde(rename = "upload-concurrency")]
    #[allow(dead_code)]
    legacy_upload_concurrency: Option<serde::de::IgnoredAny>,
    #[serde(rename = "edit-max-size")]
    #[allow(dead_code)]
    legacy_edit_max_size: Option<serde::de::IgnoredAny>,
    // 操作开关（allow-all/allow-upload/allow-delete/allow-archive/allow-hash）已随
    // SQLite 细粒度权限接管而失效；旧配置文件中仍可出现，加载时忽略。
    #[serde(rename = "allow-all")]
    #[allow(dead_code)]
    legacy_allow_all: Option<serde::de::IgnoredAny>,
    #[serde(rename = "allow-upload")]
    #[allow(dead_code)]
    legacy_allow_upload: Option<serde::de::IgnoredAny>,
    #[serde(rename = "allow-delete")]
    #[allow(dead_code)]
    legacy_allow_delete: Option<serde::de::IgnoredAny>,
    #[serde(rename = "allow-archive")]
    #[allow(dead_code)]
    legacy_allow_archive: Option<serde::de::IgnoredAny>,
    #[serde(rename = "allow-hash")]
    #[allow(dead_code)]
    legacy_allow_hash: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Deserialize, SmartDefault, PartialEq)]
#[serde(default)]
#[serde(rename_all = "kebab-case")]
pub struct Args {
    #[serde(default = "default_serve_path")]
    #[default(default_serve_path())]
    pub serve_path: PathBuf,
    #[serde(deserialize_with = "deserialize_bind_addrs")]
    #[serde(rename = "bind")]
    #[serde(default = "default_addrs")]
    #[default(default_addrs())]
    pub addrs: Vec<BindAddr>,
    #[serde(default = "default_port")]
    #[default(default_port())]
    pub port: u16,
    #[serde(skip)]
    pub path_is_file: bool,
    pub path_prefix: String,
    #[serde(skip)]
    pub uri_prefix: String,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub hidden: Vec<String>,
    #[serde(deserialize_with = "deserialize_access_control")]
    pub auth: AuthHandle,
    pub tokengen_secret: Option<String>,
    pub external_symlinks: bool,
    pub enable_cors: bool,
    #[serde(deserialize_with = "deserialize_log_http")]
    #[serde(rename = "log-format")]
    pub http_logger: HttpLogger,
    pub log_file: Option<PathBuf>,
    pub compress: Compress,
    #[serde(default)]
    pub set: AdvancedSettings,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    #[serde(rename = "db", alias = "db-path")]
    pub db_path: Option<PathBuf>,
    /// M2 数据目录（回收站 / 历史版本 / 上传会话等）；默认取数据库同级的 `cld-data`。
    #[serde(rename = "data-dir")]
    pub data_dir: Option<PathBuf>,
    /// M2 回收站与历史版本保留策略。
    #[serde(default)]
    pub retention: RetentionSettings,
    /// SQLite 连接调优（同步级别 / 页缓存 / 临时表）。
    #[serde(default)]
    pub storage: StorageSettings,
    /// 可选 SMB 网关（默认关闭；启用后需配置独立 SMB 账号）。
    #[serde(default)]
    pub smb: SmbSettings,
    #[serde(rename = "admin-password")]
    pub admin_password: Option<String>,
    /// Path of the configuration file that was actually loaded (for diagnostics).
    #[serde(skip)]
    pub config_path: Option<PathBuf>,
}
