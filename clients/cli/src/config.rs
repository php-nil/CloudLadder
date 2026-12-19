//! 本地配置与上传续传状态。
//!
//! 配置目录优先级：环境变量 `CLD_CLI_CONFIG_DIR` >（Windows）`%APPDATA%\cld-cli`
//! >（macOS/Linux）`$XDG_CONFIG_HOME/cld-cli` 或 `~/.config/cld-cli`。
//! - `config.json`：服务端地址、用户名、设备令牌（`cld_...`）与设备 id；
//!   Unix 下权限设为 0600。
//! - `uploads.json`：未完成分块上传会话与本地文件指纹的对应关系，用于跨进程续传。

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    pub server: String,
    pub username: String,
    /// 设备令牌（`cld_...`），不是登录密码。
    pub token: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UploadEntry {
    pub local_path: String,
    pub remote: String,
    pub size: u64,
    pub mtime_ns: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct UploadState {
    #[serde(default)]
    pub sessions: HashMap<String, UploadEntry>,
}

pub fn config_dir() -> Result<PathBuf> {
    if let Some(v) = env::var_os("CLD_CLI_CONFIG_DIR") {
        if !v.is_empty() {
            return Ok(PathBuf::from(v));
        }
    }
    #[cfg(windows)]
    {
        if let Some(v) = env::var_os("APPDATA") {
            if !v.is_empty() {
                return Ok(PathBuf::from(v).join("cld-cli"));
            }
        }
        if let Some(v) = env::var_os("USERPROFILE") {
            if !v.is_empty() {
                return Ok(PathBuf::from(v).join(".config").join("cld-cli"));
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(v) = env::var_os("XDG_CONFIG_HOME") {
            if !v.is_empty() {
                return Ok(PathBuf::from(v).join("cld-cli"));
            }
        }
        if let Some(v) = env::var_os("HOME") {
            if !v.is_empty() {
                return Ok(PathBuf::from(v).join(".config").join("cld-cli"));
            }
        }
    }
    bail!("无法确定配置目录，请设置环境变量 CLD_CLI_CONFIG_DIR")
}

pub fn config_file() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.json"))
}

pub fn upload_state_file() -> Result<PathBuf> {
    Ok(config_dir()?.join("uploads.json"))
}

fn write_private(path: &PathBuf, data: &[u8]) -> Result<()> {
    fs::write(path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn save_config(cfg: &Config) -> Result<PathBuf> {
    let dir = config_dir()?;
    fs::create_dir_all(&dir)?;
    let path = dir.join("config.json");
    let data = serde_json::to_vec_pretty(cfg)?;
    write_private(&path, &data)?;
    Ok(path)
}

pub fn load_config() -> Result<Config> {
    let path = config_file()?;
    let data = fs::read(&path).map_err(|e| {
        anyhow::anyhow!(
            "尚未登录（读取配置失败 {}: {e}）。请先执行 `cld-cli login`",
            path.display()
        )
    })?;
    let cfg: Config = serde_json::from_slice(&data)
        .map_err(|e| anyhow::anyhow!("配置文件损坏 {}: {e}", path.display()))?;
    if cfg.server.is_empty() || cfg.token.is_empty() {
        bail!("配置文件缺少服务端地址或设备令牌，请重新执行 `cld-cli login`");
    }
    Ok(cfg)
}

pub fn remove_config() -> Result<()> {
    let path = config_file()?;
    if path.exists() {
        fs::remove_file(&path)?;
    }
    Ok(())
}

pub fn load_upload_state() -> UploadState {
    let Ok(path) = upload_state_file() else {
        return UploadState::default();
    };
    let Ok(data) = fs::read(&path) else {
        return UploadState::default();
    };
    serde_json::from_slice(&data).unwrap_or_default()
}

pub fn save_upload_state(state: &UploadState) -> Result<()> {
    let dir = config_dir()?;
    fs::create_dir_all(&dir)?;
    let path = dir.join("uploads.json");
    let data = serde_json::to_vec_pretty(state)?;
    write_private(&path, &data)
}
