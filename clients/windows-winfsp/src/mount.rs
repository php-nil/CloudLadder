//! 盘符挂载管理：用内嵌的 WinFsp 文件系统（crate::fs）把服务端标准 WebDAV 挂载为 Windows 盘符。
//!
//! 每个挂载跑在独立的文件系统线程里（自带 tokio runtime，供 WinFsp 同步回调 block_on 网络请求），
//! 挂载管理器负责启动、失败重试、清理旧 rclone 遗留与停止。

use crate::config::{data_dir, Config};
use crate::{log_line, App};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub enum MountCmd {
    /// 配置变更：结束现有挂载并按新配置重启
    Reload,
    /// 用户手动卸载：暂停自动挂载直到下次 Remount / Reload
    Unmount,
    /// 重新挂载
    Remount,
}

struct ActiveMount {
    stop_tx: std::sync::mpsc::Sender<()>,
    done: Arc<AtomicBool>,
}

pub fn spawn_manager(app: Arc<App>, mut rx: tokio::sync::mpsc::UnboundedReceiver<MountCmd>) {
    tokio::spawn(async move {
        let mut active: Option<ActiveMount> = None;
        let mut paused = false;
        let mut last_start: Option<Instant> = None;
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                cmd = rx.recv() => {
                    match cmd {
                        Some(MountCmd::Unmount) => {
                            stop_mount(&mut active).await;
                            paused = true;
                            app.mounted.store(false, Ordering::SeqCst);
                            log_line("挂载已手动卸载");
                        }
                        Some(MountCmd::Remount) => {
                            stop_mount(&mut active).await;
                            paused = false;
                            last_start = None;
                            log_line("重新挂载");
                        }
                        Some(MountCmd::Reload) | None => {
                            stop_mount(&mut active).await;
                            paused = false;
                            last_start = None;
                            if rx.is_closed() {
                                break;
                            }
                        }
                    }
                }
                _ = tick.tick() => {
                    // 文件系统线程是否已退出
                    if let Some(a) = active.as_ref() {
                        if a.done.load(Ordering::SeqCst) {
                            active = None;
                            app.mounted.store(false, Ordering::SeqCst);
                            log_line("WinFsp 文件系统线程已退出");
                        }
                    }
                    if paused {
                        continue;
                    }
                    let Some(cfg) = app.cfg.read().unwrap().clone() else {
                        app.mounted.store(false, Ordering::SeqCst);
                        continue;
                    };
                    if !cfg.mount_enabled || cfg.drive.is_empty() {
                        app.mounted.store(false, Ordering::SeqCst);
                        continue;
                    }
                    if active.is_none() {
                        if let Some(t) = last_start {
                            if t.elapsed() < Duration::from_secs(5) {
                                continue;
                            }
                        }
                        last_start = Some(Instant::now());
                        match start_mount(&app, &cfg).await {
                            Ok(a) => {
                                log_line(format!(
                                    "已启动 WinFsp 挂载：{} -> {}",
                                    cfg.normalized_server(),
                                    cfg.drive
                                ));
                                active = Some(a);
                                app.mounted.store(true, Ordering::SeqCst);
                            }
                            Err(e) => {
                                app.mounted.store(false, Ordering::SeqCst);
                                if let Ok(mut g) = app.mount_error.write() {
                                    *g = e.clone();
                                }
                                log_line(format!("启动挂载失败：{e}"));
                            }
                        }
                    }
                }
            }
        }
    });
}

async fn stop_mount(active: &mut Option<ActiveMount>) {
    if let Some(a) = active.take() {
        let _ = a.stop_tx.send(());
        // 等待文件系统线程停止（最多约 6 秒），避免旧盘符未释放就重挂
        for _ in 0..60 {
            if a.done.load(Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        log_line("等待 WinFsp 文件系统停止超时（继续后续操作）");
    }
}

async fn start_mount(app: &Arc<App>, cfg: &Config) -> Result<ActiveMount, String> {
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
    let done = Arc::new(AtomicBool::new(false));
    let done_thread = done.clone();
    let cfg_thread = cfg.clone();
    let app_thread = app.clone();

    std::thread::Builder::new()
        .name("ShareWinFsp".to_string())
        .spawn(move || run_fs_thread(cfg_thread, stop_rx, ready_tx, app_thread, done_thread))
        .map_err(|e| format!("创建文件系统线程失败：{e}"))?;

    match tokio::time::timeout(Duration::from_secs(20), ready_rx).await {
        Ok(Ok(Ok(()))) => Ok(ActiveMount { stop_tx, done }),
        Ok(Ok(Err(e))) => {
            let _ = stop_tx.send(());
            Err(e)
        }
        Ok(Err(_)) => Err("文件系统线程提前退出".to_string()),
        Err(_) => {
            let _ = stop_tx.send(());
            Err("启动文件系统超时".to_string())
        }
    }
}

#[cfg(windows)]
fn run_fs_thread(
    cfg: Config,
    stop_rx: std::sync::mpsc::Receiver<()>,
    ready_tx: tokio::sync::oneshot::Sender<Result<(), String>>,
    app: Arc<App>,
    done: Arc<AtomicBool>,
) {
    use crate::fs::{start_filesystem, FsCore};

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("share-fs-io")
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("创建文件系统运行时失败：{e}")));
            done.store(true, Ordering::SeqCst);
            return;
        }
    };

    let core = match FsCore::new(rt.handle().clone(), &cfg) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            rt.shutdown_timeout(Duration::from_millis(500));
            done.store(true, Ordering::SeqCst);
            return;
        }
    };

    let fs = match start_filesystem(core.clone(), &cfg.drive) {
        Ok(f) => f,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            drop(core);
            rt.shutdown_timeout(Duration::from_millis(500));
            done.store(true, Ordering::SeqCst);
            return;
        }
    };

    if let Ok(mut g) = app.mount_error.write() {
        g.clear();
    }
    let _ = ready_tx.send(Ok(()));

    // 阻塞等待停止信号（挂载管理器丢弃 sender 也会让 recv 返回 Err）
    let _ = stop_rx.recv();

    fs.stop();
    drop(core);
    rt.shutdown_timeout(Duration::from_secs(2));
    done.store(true, Ordering::SeqCst);
    log_line("WinFsp 文件系统已停止");
}

#[cfg(not(windows))]
fn run_fs_thread(
    _cfg: Config,
    _stop_rx: std::sync::mpsc::Receiver<()>,
    ready_tx: tokio::sync::oneshot::Sender<Result<(), String>>,
    _app: Arc<App>,
    done: Arc<AtomicBool>,
) {
    let _ = ready_tx.send(Err("盘符挂载仅支持 Windows".to_string()));
    done.store(true, Ordering::SeqCst);
}

/// 启动时清理旧版本（rclone 挂载时期）遗留的进程与文件。
pub fn cleanup_stale() {
    let pid_path = data_dir().join("rclone.pid");
    if let Ok(s) = std::fs::read_to_string(&pid_path) {
        if let Ok(pid) = s.trim().parse::<u32>() {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/F", "/T"])
                    .creation_flags(0x0800_0000)
                    .output();
            }
            let _ = pid;
        }
        let _ = std::fs::remove_file(&pid_path);
    }
    for name in ["rclone.conf", "rclone-mount.log"] {
        let p = data_dir().join(name);
        if p.is_file() {
            let _ = std::fs::remove_file(p);
        }
    }
}
