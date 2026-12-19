//! 本地配置与状态（%LOCALAPPDATA%\cld\config.json），密码使用 Windows DPAPI 加密保存。

use anyhow::Result;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_PORT: u16 = 8678;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    /// 服务端地址，如 http://192.168.1.10:5000
    pub server: String,
    pub username: String,
    /// DPAPI 加密后的密码（base64）
    pub password_enc: String,
    /// 本地监听端口（仅 127.0.0.1）
    pub port: u16,
    /// 是否挂载为 Windows 盘符
    pub mount_enabled: bool,
    /// 盘符，如 "X:"
    pub drive: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: String::new(),
            username: String::new(),
            password_enc: String::new(),
            port: DEFAULT_PORT,
            mount_enabled: false,
            drive: "X:".to_string(),
        }
    }
}

impl Config {
    pub fn is_configured(&self) -> bool {
        !self.server.is_empty() && !self.username.is_empty() && !self.password_enc.is_empty()
    }

    pub fn password(&self) -> String {
        let raw = B64.decode(self.password_enc.as_bytes()).unwrap_or_default();
        dpapi::unprotect(&raw)
            .map(|b| String::from_utf8_lossy(&b).to_string())
            .unwrap_or_default()
    }

    pub fn set_password(&mut self, pw: &str) {
        let enc = dpapi::protect(pw.as_bytes()).unwrap_or_else(|_| pw.as_bytes().to_vec());
        self.password_enc = B64.encode(enc);
    }

    /// 规范化服务端地址：补全 http://，去掉尾部斜杠
    pub fn normalized_server(&self) -> String {
        normalize_server(&self.server)
    }
}

pub fn normalize_server(input: &str) -> String {
    let mut s = input.trim().to_string();
    if s.is_empty() {
        return s;
    }
    if !s.starts_with("http://") && !s.starts_with("https://") {
        s = format!("http://{s}");
    }
    while s.ends_with('/') {
        s.pop();
    }
    s
}

/// 数据目录：%LOCALAPPDATA%\cld（进程内只初始化/迁移一次）
pub fn data_dir() -> PathBuf {
    static DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DATA_DIR
        .get_or_init(|| {
            let base = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir());
            let dir = base.join("cld");
            let _ = std::fs::create_dir_all(&dir);
            migrate_legacy_dir(&base, &dir);
            dir
        })
        .clone()
}

/// 旧版（ShareClient 时期）数据目录迁移：config.json / client.log 搬到新目录。
fn migrate_legacy_dir(base: &Path, new_dir: &Path) {
    let legacy = base.join("ShareClient");
    for name in ["config.json", "client.log"] {
        let src = legacy.join(name);
        let dst = new_dir.join(name);
        if src.is_file() && !dst.exists() {
            let _ = std::fs::copy(&src, &dst);
        }
    }
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn load_config() -> Option<Config> {
    let text = std::fs::read_to_string(config_path()).ok()?;
    let cfg: Config = serde_json::from_str(&text).ok()?;
    if cfg.is_configured() {
        Some(cfg)
    } else {
        None
    }
}

pub fn save_config(cfg: &Config) -> Result<()> {
    let path = config_path();
    let text = serde_json::to_string_pretty(cfg)?;
    std::fs::write(&path, text)?;
    Ok(())
}

/// 本机是否已安装 WinFsp（盘符挂载运行前提，读取 HKLM\SOFTWARE\WOW6432Node\WinFsp\InstallDir）。
pub fn winfsp_installed() -> bool {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey("SOFTWARE\\WOW6432Node\\WinFsp")
            .and_then(|k| k.get_value::<String, _>("InstallDir"))
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Windows DPAPI：CryptProtectData / CryptUnprotectData（当前用户范围）
pub mod dpapi {
    use anyhow::{anyhow, Result};

    #[cfg(windows)]
    pub fn protect(data: &[u8]) -> Result<Vec<u8>> {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};

        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(anyhow!("CryptProtectData 失败"));
        }
        let out = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
        unsafe {
            LocalFree(output.pbData as *mut std::ffi::c_void);
        }
        Ok(out)
    }

    #[cfg(windows)]
    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};

        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(anyhow!("CryptUnprotectData 失败"));
        }
        let out = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
        unsafe {
            LocalFree(output.pbData as *mut std::ffi::c_void);
        }
        Ok(out)
    }

    #[cfg(not(windows))]
    pub fn protect(data: &[u8]) -> Result<Vec<u8>> {
        Ok(data.to_vec())
    }

    #[cfg(not(windows))]
    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
        Ok(data.to_vec())
    }
}
