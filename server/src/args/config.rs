use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use std::env;
use std::path::{Path, PathBuf};

use super::DEFAULT_CONFIG_FILE_NAME;

/// Known top-level keys of the configuration file (kebab-case, matching `Args`).
const CONFIG_KEYS: &[&str] = &[
    "serve-path",
    "bind",
    "port",
    "path-prefix",
    "hidden",
    "auth",
    "tokengen-secret",
    "external-symlinks",
    "enable-cors",
    "log-format",
    "log-file",
    "compress",
    "set",
    "tls-cert",
    "tls-key",
    "db",
    "data-dir",
    "retention",
    "storage",
    "smb",
    "admin-password",
];

/// dufs 原生页与操作开关相关选项已移除；旧配置文件中的这些键仍接受但被忽略。
/// （操作开关已由 SQLite 细粒度权限接管，等价于全部放开。）
const LEGACY_CONFIG_KEYS: &[&str] = &[
    "allow-search",
    "render-index",
    "render-try-index",
    "render-spa",
    "assets",
    "error-page",
    "allow-all",
    "allow-upload",
    "allow-delete",
    "allow-archive",
    "allow-hash",
];

/// Advanced settings that belong under `[set]` rather than at the top level.
const ADVANCED_SETTING_KEYS: &[&str] = &[
    "token-expiration",
    "digest-auth-timeout",
    "resumable-upload-min-size",
];

/// Advanced settings removed together with the dufs native pages.
const LEGACY_ADVANCED_SETTING_KEYS: &[&str] = &[
    "sort",
    "order",
    "upload-concurrency",
    "edit-max-size",
];

/// Locate `config.toml` next to the current executable, if it exists.
pub(super) fn default_config_path() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    config_in_dir(exe.parent()?)
}

pub(super) fn config_in_dir(dir: &Path) -> Option<PathBuf> {
    let candidate = dir.join(DEFAULT_CONFIG_FILE_NAME);
    candidate.is_file().then_some(candidate)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LegacyAdvancedKeys {
    #[serde(rename = "token-expiration")]
    token_expiration: Option<serde::de::IgnoredAny>,
    #[serde(rename = "digest-auth-timeout")]
    digest_auth_timeout: Option<serde::de::IgnoredAny>,
    #[serde(rename = "resumable-upload-min-size")]
    resumable_upload_min_size: Option<serde::de::IgnoredAny>,
}

pub(super) fn check_legacy_advanced_keys(contents: &str) -> Result<()> {
    let legacy: LegacyAdvancedKeys = serde_saphyr::from_str(contents)?;
    let mut keys = vec![];
    if legacy.token_expiration.is_some() {
        keys.push("token-expiration");
    }
    if legacy.digest_auth_timeout.is_some() {
        keys.push("digest-auth-timeout");
    }
    if legacy.resumable_upload_min_size.is_some() {
        keys.push("resumable-upload-min-size");
    }
    if !keys.is_empty() {
        bail!(
            "Advanced settings must be placed under `set:` in config.yaml, found top-level keys: {}",
            keys.join(", ")
        );
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct ConfigPresence {
    #[serde(rename = "serve-path")]
    pub(super) serve_path: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RemovedKeys {
    #[serde(rename = "allow-symlink")]
    allow_symlink: Option<serde::de::IgnoredAny>,
}

pub(super) fn check_removed_keys(contents: &str) -> Result<()> {
    let removed: RemovedKeys = serde_saphyr::from_str(contents)?;
    if removed.allow_symlink.is_some() {
        bail!("`allow-symlink` has been removed, use `external-symlinks` instead");
    }
    Ok(())
}

/// Validate top-level (and `[set]`) keys of a TOML config file so typos are
/// reported instead of being silently ignored.
pub(super) fn check_toml_config(contents: &str) -> Result<()> {
    let table: toml::Table = contents
        .parse()
        .map_err(|e| anyhow!("Invalid TOML: {e}"))?;
    let mut unknown = vec![];
    let mut misplaced = vec![];
    for key in table.keys() {
        if CONFIG_KEYS.contains(&key.as_str()) || LEGACY_CONFIG_KEYS.contains(&key.as_str()) {
            continue;
        }
        if ADVANCED_SETTING_KEYS.contains(&key.as_str()) {
            misplaced.push(key.as_str());
        } else {
            unknown.push(key.as_str());
        }
    }
    if !misplaced.is_empty() {
        bail!(
            "Advanced settings must be placed under `[set]` in config.toml, found top-level keys: {}",
            misplaced.join(", ")
        );
    }
    if !unknown.is_empty() {
        bail!(
            "Unknown config key(s) in config.toml: {}",
            unknown.join(", ")
        );
    }
    if let Some(set) = table.get("set") {
        let Some(set_table) = set.as_table() else {
            bail!("`set` in config.toml must be a table (e.g. `[set]` section)");
        };
        let set_unknown: Vec<&str> = set_table
            .keys()
            .map(|k| k.as_str())
            .filter(|k| {
                !ADVANCED_SETTING_KEYS.contains(k) && !LEGACY_ADVANCED_SETTING_KEYS.contains(k)
            })
            .collect();
        if !set_unknown.is_empty() {
            bail!(
                "Unknown advanced setting(s) under `[set]` in config.toml: {}",
                set_unknown.join(", ")
            );
        }
    }
    Ok(())
}
