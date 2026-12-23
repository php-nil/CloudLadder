#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
#[cfg(windows)]
mod cache;
#[cfg(windows)]
mod fs;
mod mount;
mod proxy;
#[cfg(windows)]
mod vpath;
#[cfg(windows)]
mod webdav;

use config::{load_config, Config, DEFAULT_PORT};
use mount::MountCmd;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct App {
    pub cfg: RwLock<Option<Config>>,
    pub port: u16,
    pub http: reqwest::Client,
    pub mount_tx: tokio::sync::mpsc::UnboundedSender<MountCmd>,
    pub mounted: AtomicBool,
    /// 最近一次挂载失败原因（控制台展示）
    pub mount_error: RwLock<String>,
}

/// 写入本地日志（%LOCALAPPDATA%\cld\client.log）
pub fn log_line(msg: impl AsRef<str>) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{}] {}\r\n", fmt_ts(now), msg.as_ref());
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config::data_dir().join("client.log"))
    {
        let _ = f.write_all(line.as_bytes());
    }
}

fn fmt_ts(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[cfg(windows)]
fn acquire_singleton() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\CldSingleton\0".encode_utf16().collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() {
            return true;
        }
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
fn acquire_singleton() -> bool {
    true
}

#[cfg(windows)]
fn open_browser(url: &str) {
    use std::os::windows::process::CommandExt;
    // cmd /C start 会由 Shell 打开默认浏览器；CREATE_NO_WINDOW 避免闪出控制台窗口
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .creation_flags(0x0800_0000)
        .spawn();
}

#[cfg(not(windows))]
fn open_browser(url: &str) {
    let _ = url;
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let setup = args.iter().any(|a| a == "--setup" || a == "--open");

    if !acquire_singleton() {
        // 已有实例在运行：--setup / --open 时直接打开已运行实例的控制台页面
        if setup {
            let port = load_config().map(|c| c.port).unwrap_or(DEFAULT_PORT);
            open_browser(&format!("http://127.0.0.1:{port}/local/"));
        }
        return;
    }

    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(_) => return,
    };
    rt.block_on(async_main(setup));
}

async fn async_main(setup: bool) {
    let loaded = load_config();
    let first_run = loaded.is_none();
    log_line(format!("通云梯(cld) 启动（first_run={first_run}, setup={setup}）"));

    // 清理旧版本遗留的 rclone 挂载进程/配置（升级兼容）
    mount::cleanup_stale();

    // 选择本地监听端口：优先使用配置中的端口，被占用则顺延
    let preferred = loaded.as_ref().map(|c| c.port).unwrap_or(DEFAULT_PORT);
    let mut listener = None;
    let mut actual_port = preferred;
    for offset in 0..40u16 {
        let p = preferred.saturating_add(offset);
        if p == 0 {
            continue;
        }
        match std::net::TcpListener::bind(("127.0.0.1", p)) {
            Ok(l) => {
                let _ = l.set_nonblocking(true);
                actual_port = p;
                listener = Some(l);
                break;
            }
            Err(_) => continue,
        }
    }
    let Some(std_listener) = listener else {
        log_line("无法绑定本地端口");
        return;
    };
    let tokio_listener = match tokio::net::TcpListener::from_std(std_listener) {
        Ok(l) => l,
        Err(e) => {
            log_line(format!("监听端口失败：{e}"));
            return;
        }
    };

    let http = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            log_line(format!("初始化 HTTP 客户端失败：{e}"));
            return;
        }
    };

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let app = Arc::new(App {
        cfg: RwLock::new(loaded),
        port: actual_port,
        http,
        mount_tx: tx,
        mounted: AtomicBool::new(false),
        mount_error: RwLock::new(String::new()),
    });

    mount::spawn_manager(app.clone(), rx);
    tokio::spawn(proxy::serve(tokio_listener, app.clone()));

    let console_url = format!("http://127.0.0.1:{actual_port}/local/");
    log_line(format!("本地代理已监听 127.0.0.1:{actual_port}"));
    if (setup || first_run) && std::env::var_os("CLD_NO_BROWSER").is_none() {
        open_browser(&console_url);
    }

    // 常驻
    futures_util::future::pending::<()>().await;
}
