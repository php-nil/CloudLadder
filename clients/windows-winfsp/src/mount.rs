//! 挂载管理：用内嵌的 WinFsp 文件系统（crate::fs）把服务端标准 WebDAV 挂载为 Windows 盘符或目录挂载点。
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
                    if !cfg.mount_enabled || cfg.mount_target().trim().is_empty() {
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
                                    cfg.mount_target()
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
        .name("CldWinFsp".to_string())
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
        .thread_name("cld-fs-io")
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

    // 挂载点解析：目录模式（含 \）需要存在性/空目录检查
    let target = cfg.mount_target();
    if target.contains('\\') {
        if let Err(e) = prepare_mount_dir(&target) {
            let _ = ready_tx.send(Err(e));
            drop(core);
            rt.shutdown_timeout(Duration::from_millis(500));
            done.store(true, Ordering::SeqCst);
            return;
        }
    }

    let fs = match start_filesystem(core.clone(), &target) {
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

/// 目录挂载点准备。
///
/// Windows/WinFsp 限制：挂载点目录必须**不存在**，由 WinFsp 创建（含卷挂载点 reparse），
/// 卸载时自动移除；已存在的普通目录（即使为空）会以 OBJECT_NAME_COLLISION 被拒绝。
/// 因此：
/// - 叶子目录已存在：若为空目录或崩溃遗留的挂载点 reparse，先移除再由 WinFsp 重建；
///   非空普通目录拒绝（防止用户误以为内容被遮蔽/丢失）；
/// - 叶子目录不存在：逐级创建父目录，叶子留给 WinFsp。
#[cfg(windows)]
fn prepare_mount_dir(path: &str) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let p = std::path::Path::new(path);
    match p.symlink_metadata() {
        Ok(md) if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
            // 崩溃遗留的挂载点（reparse），移除 reparse 本身即可
            std::fs::remove_dir(p)
                .map_err(|e| format!("移除遗留挂载点失败 {path}：{e}"))?;
            log_line(format!("已移除遗留挂载点 {path}（将由 WinFsp 重建）"));
        }
        Ok(md) if md.is_dir() => {
            let mut it =
                std::fs::read_dir(p).map_err(|e| format!("读取挂载目录失败 {path}：{e}"))?;
            if it.next().is_some() {
                return Err(format!(
                    "挂载目录 {path} 非空（Windows 要求挂载点目录由 WinFsp 创建并在卸载时移除，不能使用已有内容的目录）"
                ));
            }
            std::fs::remove_dir(p)
                .map_err(|e| format!("移除空挂载目录失败 {path}：{e}"))?;
            log_line(format!("已移除空挂载目录 {path}（将由 WinFsp 重建）"));
        }
        Ok(_) => {
            return Err(format!("挂载点 {path} 已存在且不是目录，请更换挂载目录"));
        }
        Err(_) => {
            if let Some(parent) = p.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("创建父目录失败 {}：{e}", parent.display()))?;
                }
            }
        }
    }
    Ok(())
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
    // 清理崩溃遗留的块级写入暂存文件（单实例启动时不会再有其它句柄占用）
    let tmp_dir = data_dir().join("tmp");
    if let Ok(entries) = std::fs::read_dir(&tmp_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("write-") && name.ends_with(".spool") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}
