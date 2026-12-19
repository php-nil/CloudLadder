//! 通云梯 (CloudLadder) 安装 / 卸载程序（同一个可执行文件）：
//!
//! 安装（默认，无参数）：
//! 1. 自动请求管理员权限（UAC）
//! 2. 复制 cld.exe 到 %ProgramFiles%\CloudLadder（并清理旧版本遗留的 rclone）
//! 3. 如未安装 WinFsp，则静默安装内嵌的 WinFsp MSI
//! 4. 写入当前用户开机自启动（HKCU Run）
//! 5. 复制自身为 Uninstall.exe，并注册「应用和功能」卸载项（HKLM Uninstall）
//! 6. 创建桌面 / 开始菜单快捷方式（点击以 cld.exe --setup 打开本地控制台，可修改账号密码、重新绑定盘符）
//! 7. 启动 cld.exe --setup，打开浏览器进入本地控制台完成首次连接
//!
//! 卸载（`Uninstall.exe`，或 `CloudLadder-Setup.exe --uninstall`）：
//! - 结束客户端进程、删除开机自启动、删除快捷方式、删除卸载注册项；
//! - 按用户选择清理 %LOCALAPPDATA%\cld 中的账号配置与日志；
//! - 删除安装目录（自身运行中时延迟 2 秒由 cmd 删除）；
//! - WinFsp 不自动卸载（可能被其他软件共用）。
//! - 静默参数：`--uninstall --yes [--purge-config]`
//!
//! 测试用环境变量（自动化验证时隔离真实安装，不在用户文档中列出）：
//! `CLD_INSTALL_DIR`、`CLD_DESKTOP_DIR`、`CLD_START_MENU_DIR`、`CLD_UNINSTALL_KEY`、`CLD_NO_LAUNCH`

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::Command;

const APP_DISPLAY_NAME: &str = "通云梯 (CloudLadder)";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const UNINSTALL_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\CloudLadder";
const SHORTCUT_NAME: &str = "通云梯.lnk";
const UNINSTALL_SHORTCUT_NAME: &str = "卸载 通云梯.lnk";
const START_MENU_FOLDER: &str = "通云梯";
const UNINSTALL_EXE: &str = "Uninstall.exe";
const UNINSTALL_EXE_OLD: &str = "ShareClient-Uninstall.exe";

#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;

    pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn is_admin() -> bool {
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
    }

    pub fn message_box(text: &str, title: &str, error: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION, MB_OK};
        let flags = MB_OK | if error { MB_ICONERROR } else { MB_ICONINFORMATION };
        message_box_raw(text, title, flags);
    }

    /// 是 / 否 / 取消 对话框，返回 windows_sys 的 IDYES / IDNO / IDCANCEL。
    pub fn message_box_yes_no_cancel(text: &str, title: &str) -> i32 {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONQUESTION, MB_YESNOCANCEL};
        message_box_raw(text, title, MB_YESNOCANCEL | MB_ICONQUESTION)
    }

    fn message_box_raw(text: &str, title: &str, flags: u32) -> i32 {
        use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
        let t = wide(text);
        let c = wide(title);
        unsafe { MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), flags) }
    }

    pub fn run_as_admin(exe: &std::path::Path, args: &str) -> bool {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let verb = wide("runas");
        let file = wide(exe);
        let params = wide(args);
        let ret = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        (ret as isize) > 32
    }

    /// 解析系统已知文件夹（桌面、开始菜单程序目录等）。
    pub fn known_folder(rfid: &windows_sys::core::GUID) -> Option<PathBuf> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
        let mut ptr: *mut u16 = std::ptr::null_mut();
        let hr = unsafe { SHGetKnownFolderPath(rfid, KF_FLAG_DEFAULT as u32, std::ptr::null_mut(), &mut ptr) };
        if hr < 0 || ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
        }
        let s = unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)) };
        unsafe { CoTaskMemFree(ptr as *const _) };
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }
}

// 负载路径由 build.rs 解析（默认 dist/payload，可用 CLD_PAYLOAD_DIR 覆盖）
const CLIENT_EXE_GZ: &[u8] = include_bytes!(env!("CLD_PAYLOAD_CLIENT_GZ"));
const WINFSP_MSI_GZ: &[u8] = include_bytes!(env!("CLD_PAYLOAD_WINFSP_MSI_GZ"));

fn gunzip(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    let mut dec = flate2::read::GzDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    Ok(out)
}

fn msg(text: &str, error: bool) {
    #[cfg(windows)]
    win::message_box(text, "通云梯 安装程序", error);
    #[cfg(not(windows))]
    {
        let _ = error;
        eprintln!("{text}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exe_stem = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let has_uninstall_flag = args.iter().any(|a| a == "--uninstall");
    let uninstall_mode = has_uninstall_flag || exe_stem == "uninstall";

    #[cfg(windows)]
    {
        if !win::is_admin() {
            if let Ok(exe) = std::env::current_exe() {
                let mut relaunch: Vec<String> = args.clone();
                if uninstall_mode && !has_uninstall_flag {
                    relaunch.insert(0, "--uninstall".to_string());
                }
                if win::run_as_admin(&exe, &relaunch.join(" ")) {
                    return;
                }
                let tip = if uninstall_mode {
                    "卸载需要管理员权限。\n请右键以管理员身份运行本程序。"
                } else {
                    "安装需要管理员权限（用于安装 WinFsp 盘符挂载组件）。\n请右键以管理员身份运行本程序。"
                };
                msg(tip, true);
            }
            return;
        }
    }

    if uninstall_mode {
        let silent = args.iter().any(|a| a == "--yes" || a == "-y");
        let mut purge_config = args.iter().any(|a| a == "--purge-config");
        if !silent {
            #[cfg(windows)]
            {
                use windows_sys::Win32::UI::WindowsAndMessaging::{IDCANCEL, IDNO, IDYES};
                let choice = win::message_box_yes_no_cancel(
                    "确定要卸载「通云梯」吗？\n\n\
                     将移除：\n\
                     • 客户端程序与卸载程序\n\
                     • 开机自启动项\n\
                     • 桌面与开始菜单快捷方式\n\n\
                     请选择：\n\
                     「是」：卸载并同时清除本机保存的账号配置与日志\n\
                     「否」：仅卸载程序，保留账号配置与日志\n\
                     「取消」：放弃卸载",
                    "卸载 通云梯",
                );
                if choice == IDCANCEL {
                    return;
                }
                purge_config = choice == IDYES;
                let _ = IDNO;
            }
        }
        match uninstall(purge_config) {
            Ok(text) => {
                if !silent {
                    msg(&text, false);
                }
            }
            Err(e) => {
                if !silent {
                    msg(&format!("卸载失败：{e:#}"), true);
                }
                std::process::exit(1);
            }
        }
        return;
    }

    let silent = args.iter().any(|a| a == "--silent" || a == "--quiet" || a == "-q");
    if let Err(e) = install(silent) {
        if !silent {
            msg(&format!("安装失败：{e:#}"), true);
        } else {
            eprintln!("安装失败：{e:#}");
        }
        std::process::exit(1);
    }
}

fn install_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CLD_INSTALL_DIR") {
        return PathBuf::from(dir);
    }
    let pf = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    pf.join("CloudLadder")
}

fn uninstall_key() -> String {
    std::env::var("CLD_UNINSTALL_KEY").unwrap_or_else(|_| UNINSTALL_KEY.to_string())
}

/// 测试隔离模式（CLD_INSTALL_DIR 存在）：不改动/结束用户真实安装的客户端进程。
fn isolated_test() -> bool {
    std::env::var_os("CLD_INSTALL_DIR").is_some()
}

fn desktop_dir() -> anyhow::Result<PathBuf> {
    if let Some(d) = std::env::var_os("CLD_DESKTOP_DIR") {
        return Ok(PathBuf::from(d));
    }
    #[cfg(windows)]
    {
        return win::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Desktop)
            .ok_or_else(|| anyhow::anyhow!("无法获取当前用户的桌面目录"));
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("仅支持 Windows")
    }
}

fn start_menu_dir() -> anyhow::Result<PathBuf> {
    if let Some(d) = std::env::var_os("CLD_START_MENU_DIR") {
        return Ok(PathBuf::from(d));
    }
    #[cfg(windows)]
    {
        return win::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Programs)
            .ok_or_else(|| anyhow::anyhow!("无法获取当前用户的开始菜单程序目录"));
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("仅支持 Windows")
    }
}

#[cfg(windows)]
fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}

#[cfg(not(windows))]
fn hide_window(_cmd: &mut Command) {}

fn kill_client_processes() {
    for image in ["cld.exe", "ShareClient.exe", "rclone.exe"] {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/IM", image, "/F"]);
        hide_window(&mut cmd);
        let _ = cmd.output();
    }
    std::thread::sleep(std::time::Duration::from_millis(600));
}

fn install(silent: bool) -> anyhow::Result<()> {
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|e| anyhow::anyhow!("创建安装目录失败（{}）：{e}", dir.display()))?;

    // 1. 结束正在运行的通云梯客户端 / 旧版 ShareClient / 旧版 rclone
    if !isolated_test() {
        kill_client_processes();
    }

    // 2. 写入主程序；清理旧版本遗留的 rclone 与挂载缓存（M1 起挂载由内嵌 WinFsp FS 直接完成）
    let client_path = dir.join("cld.exe");
    let client_bin = gunzip(CLIENT_EXE_GZ).map_err(|e| anyhow::anyhow!("解压 cld.exe 失败：{e}"))?;
    std::fs::write(&client_path, &client_bin).map_err(|e| anyhow::anyhow!("写入 cld.exe 失败：{e}"))?;
    let legacy_rclone = dir.join("rclone.exe");
    if legacy_rclone.is_file() {
        let _ = std::fs::remove_file(&legacy_rclone);
    }
    cleanup_legacy_client_data();

    // 3. 安装 WinFsp（如未安装则跳过）
    let mut winfsp_ok = winfsp_installed();
    if !winfsp_ok {
        winfsp_ok = install_winfsp()?;
    }

    // 4. 开机自启动（当前用户）
    let run_value = format!("\"{}\" --autostart", client_path.display());
    set_autostart(&run_value)?;

    // 5. 放置卸载程序并注册「应用和功能」卸载项
    let uninstaller_path = dir.join(UNINSTALL_EXE);
    copy_self_to(&uninstaller_path)?;
    // 清理极早期版本可能遗留的独立卸载程序名
    let _ = std::fs::remove_file(dir.join(UNINSTALL_EXE_OLD));
    register_uninstall_entry(&dir, &uninstaller_path, &client_path)?;

    // 6. 桌面与开始菜单快捷方式（点击打开本地控制台：修改账号密码、重新绑定盘符）
    let icon = format!("{},0", client_path.display());
    let desc = "通云梯控制台：修改账号密码、更换服务端地址、重新绑定盘符";
    let desktop_lnk = desktop_dir()?.join(SHORTCUT_NAME);
    create_shortcut(&desktop_lnk, &client_path, "--setup", &icon, desc, &dir)
        .map_err(|e| anyhow::anyhow!("创建桌面快捷方式失败：{e}"))?;
    let menu_folder = start_menu_dir()?.join(START_MENU_FOLDER);
    if menu_folder.is_dir() {
        let _ = std::fs::remove_dir_all(&menu_folder);
    }
    let start_lnk = menu_folder.join(SHORTCUT_NAME);
    create_shortcut(&start_lnk, &client_path, "--setup", &icon, desc, &dir)
        .map_err(|e| anyhow::anyhow!("创建开始菜单快捷方式失败：{e}"))?;
    let uninstall_icon = format!("{},0", uninstaller_path.display());
    let uninstall_lnk = menu_folder.join(UNINSTALL_SHORTCUT_NAME);
    create_shortcut(
        &uninstall_lnk,
        &uninstaller_path,
        "",
        &uninstall_icon,
        "卸载通云梯（保留或清除本机账号配置）",
        &dir,
    )
    .map_err(|e| anyhow::anyhow!("创建开始菜单卸载快捷方式失败：{e}"))?;

    // 7. 启动并打开本地控制台（隔离测试模式不启动）
    if std::env::var_os("CLD_NO_LAUNCH").is_none() {
        let _ = Command::new(&client_path).arg("--setup").spawn();
    }

    let mut text = String::from("安装完成！\n\n");
    text.push_str("已安装到：");
    text.push_str(&dir.display().to_string());
    text.push_str("\n• 已设置为开机自动启动\n");
    text.push_str("• 已创建桌面快捷方式「通云梯」，点击可修改账号密码、重新绑定盘符\n");
    text.push_str("• 已在「设置 → 应用」注册卸载程序（开始菜单也有「卸载 通云梯」）\n");
    if winfsp_ok {
        text.push_str("• WinFsp 已就绪，可挂载盘符\n");
    } else {
        text.push_str("• 警告：WinFsp 安装未成功，盘符挂载将不可用（仍可使用本地网页代理）\n");
    }
    text.push_str("\n浏览器将打开本地控制台，请填写服务端地址、账号密码完成首次连接设置。");
    if !silent {
        msg(&text, false);
    }
    Ok(())
}

/// 把当前安装程序自身复制到安装目录，作为卸载程序（运行后按 --uninstall 处理）。
fn copy_self_to(dst: &Path) -> anyhow::Result<()> {
    let me = std::env::current_exe().map_err(|e| anyhow::anyhow!("获取当前程序路径失败：{e}"))?;
    if let (Ok(a), Ok(b)) = (me.canonicalize(), dst.canonicalize()) {
        if a == b {
            return Ok(());
        }
    }
    std::fs::copy(&me, dst).map_err(|e| anyhow::anyhow!("写入卸载程序失败（{}）：{e}", dst.display()))?;
    Ok(())
}

/// 清理旧版（rclone 挂载时期 / ShareClient 时期）留在 %LOCALAPPDATA%\ShareClient 的文件。
fn cleanup_legacy_client_data() {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = PathBuf::from(local).join("ShareClient");
    for name in ["rclone.exe", "rclone.conf", "rclone.pid", "rclone-mount.log"] {
        let p = dir.join(name);
        if p.is_file() {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn winfsp_installed() -> bool {
    let pf86 = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let candidates = [
        pf86.join("WinFsp").join("bin").join("winfsp-x64.dll"),
        PathBuf::from(r"C:\Program Files\WinFsp\bin\winfsp-x64.dll"),
    ];
    candidates.iter().any(|p| p.is_file()) || reg_key_exists(r"SOFTWARE\WOW6432Node\WinFsp")
}

fn reg_key_exists(subkey: &str) -> bool {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;
    RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(subkey).is_ok()
}

fn install_winfsp() -> anyhow::Result<bool> {
    let msi = std::env::temp_dir().join("cld-winfsp.msi");
    let msi_bin = gunzip(WINFSP_MSI_GZ).map_err(|e| anyhow::anyhow!("解压 WinFsp 安装包失败：{e}"))?;
    std::fs::write(&msi, &msi_bin)?;
    let mut cmd = Command::new("msiexec");
    cmd.args(["/i", msi.to_str().unwrap_or(""), "/qn", "/norestart"]);
    let status = cmd.status();
    let _ = std::fs::remove_file(&msi);
    match status {
        Ok(st) => {
            let code = st.code().unwrap_or(-1);
            // 0 成功；3010 需重启；1638 已安装其他版本
            Ok(code == 0 || code == 3010 || code == 1638)
        }
        Err(e) => Err(anyhow::anyhow!("启动 msiexec 安装 WinFsp 失败：{e}")),
    }
}

fn set_autostart(value: &str) -> anyhow::Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run")
        .map_err(|e| anyhow::anyhow!("打开启动项注册表失败：{e}"))?;
    key.set_value("CloudLadder", &value)
        .map_err(|e| anyhow::anyhow!("写入开机启动项失败：{e}"))?;
    // 清理旧版遗留的启动项值名
    let _ = key.delete_value("ShareClient");
    Ok(())
}

/// 在 HKLM 的 Uninstall 键下注册卸载信息，使「设置 → 应用和功能」中可看到并卸载通云梯。
fn register_uninstall_entry(dir: &Path, uninstaller: &Path, client: &Path) -> anyhow::Result<()> {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;
    let mut size_kb: u64 = 0;
    for p in [client, uninstaller] {
        size_kb += std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    }
    size_kb = (size_kb + 1023) / 1024;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let (key, _) = hklm
        .create_subkey(uninstall_key())
        .map_err(|e| anyhow::anyhow!("写入卸载注册表项失败：{e}"))?;
    let set = |name: &str, value: &str| -> anyhow::Result<()> {
        key.set_value(name, &value)
            .map_err(|e| anyhow::anyhow!("写入卸载注册表值 {name} 失败：{e}"))
    };
    set("DisplayName", APP_DISPLAY_NAME)?;
    set("DisplayVersion", APP_VERSION)?;
    set("Publisher", "CloudLadder")?;
    set("DisplayIcon", &format!("{},0", client.display()))?;
    set("InstallLocation", &dir.to_string_lossy())?;
    set("UninstallString", &format!("\"{}\"", uninstaller.display()))?;
    set("QuietUninstallString", &format!("\"{}\" --uninstall --yes", uninstaller.display()))?;
    key.set_value("NoModify", &1u32)?;
    key.set_value("NoRepair", &1u32)?;
    key.set_value("EstimatedSize", &(size_kb as u32))?;
    Ok(())
}

/// 用 PowerShell 的 WScript.Shell 创建 .lnk 快捷方式（含目标、参数、图标、说明）。
fn create_shortcut(
    lnk: &Path,
    target: &Path,
    args: &str,
    icon: &str,
    description: &str,
    workdir: &Path,
) -> anyhow::Result<()> {
    if let Some(parent) = lnk.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let script = format!(
        "$ErrorActionPreference='Stop'; \
         $ws = New-Object -ComObject WScript.Shell; \
         $s = $ws.CreateShortcut({lnk}); \
         $s.TargetPath = {target}; \
         $s.Arguments = {args}; \
         $s.WorkingDirectory = {workdir}; \
         $s.IconLocation = {icon}; \
         $s.Description = {desc}; \
         $s.Save()",
        lnk = ps_quote(&lnk.to_string_lossy()),
        target = ps_quote(&target.to_string_lossy()),
        args = ps_quote(args),
        workdir = ps_quote(&workdir.to_string_lossy()),
        icon = ps_quote(icon),
        desc = ps_quote(description),
    );
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script]);
    hide_window(&mut cmd);
    let out = cmd.output().map_err(|e| anyhow::anyhow!("启动 PowerShell 失败：{e}"))?;
    if !out.status.success() {
        return Err(anyhow::anyhow!(
            "PowerShell 返回失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    if !lnk.is_file() {
        return Err(anyhow::anyhow!("快捷方式文件未生成：{}", lnk.display()));
    }
    Ok(())
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// 卸载程序自身位于待删除目录内：交给独立的 cmd 进程延迟 2 秒后递归删除目录。
/// 用 raw_arg 原样传命令行，避免 Rust 的转义引号与 cmd.exe 解析规则冲突。
#[cfg(windows)]
fn schedule_dir_removal(dir: &Path) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("cmd.exe");
    cmd.raw_arg(format!("/C ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display()));
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd.spawn()
        .map_err(|e| anyhow::anyhow!("安排清理安装目录失败：{e}"))?;
    Ok(())
}

#[cfg(not(windows))]
fn schedule_dir_removal(_dir: &Path) -> anyhow::Result<()> {
    anyhow::bail!("仅支持 Windows")
}

/// 卸载：清理程序、自启动、快捷方式、卸载项；按需清除账号配置；移除安装目录。
fn uninstall(purge_config: bool) -> anyhow::Result<String> {
    let dir = install_dir();
    let client = dir.join("cld.exe");

    // 1. 结束客户端（隔离测试模式不碰用户真实进程）
    if !isolated_test() {
        kill_client_processes();
    }

    // 2. 删除开机自启动
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            winreg::enums::KEY_SET_VALUE,
        ) {
            let _ = key.delete_value("CloudLadder");
            let _ = key.delete_value("ShareClient");
        }
    }

    // 3. 删除卸载注册项
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        let _ = RegKey::predef(HKEY_LOCAL_MACHINE).delete_subkey_all(uninstall_key());
    }

    // 4. 删除快捷方式（含历史命名）
    if let Ok(desktop) = desktop_dir() {
        for name in [
            SHORTCUT_NAME,
            "通云梯 控制台.lnk",
            "ShareClient.lnk",
            "ShareClient 控制台.lnk",
        ] {
            let p = desktop.join(name);
            if p.is_file() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    if let Ok(programs) = start_menu_dir() {
        let folder = programs.join(START_MENU_FOLDER);
        if folder.is_dir() {
            let _ = std::fs::remove_dir_all(&folder);
        }
        for legacy in ["ShareClient.lnk", "ShareClient 控制台.lnk"] {
            let p = programs.join(legacy);
            if p.is_file() {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    // 5. 按用户选择清除本机账号配置与日志
    if purge_config {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let base = PathBuf::from(local);
            for name in ["cld", "ShareClient"] {
                let p = base.join(name);
                if p.is_dir() {
                    let _ = std::fs::remove_dir_all(&p);
                }
            }
        }
    }

    // 6. 删除安装目录：卸载程序正在目录内运行时无法立即删除，交给 cmd 延迟 2 秒清理
    let self_in_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .map(|parent| parent == dir || parent == dir.canonicalize().unwrap_or_else(|_| dir.clone()))
        .unwrap_or(false);
    let mut note = String::new();
    if dir.is_dir() {
        if self_in_dir {
            schedule_dir_removal(&dir)?;
            note = "安装目录将在 2 秒内自动清理。\n".to_string();
        } else {
            std::fs::remove_dir_all(&dir)
                .map_err(|e| anyhow::anyhow!("删除安装目录失败（{}）：{e}", dir.display()))?;
        }
    }

    let mut text = format!("已卸载「{}」：\n\n", APP_DISPLAY_NAME);
    text.push_str("• 客户端程序、开机自启动、快捷方式与卸载项已移除\n");
    if purge_config {
        text.push_str("• 本机保存的账号配置与日志已清除\n");
    } else {
        text.push_str("• 已保留本机账号配置与日志（%LOCALAPPDATA%\\cld）\n");
    }
    text.push_str(&note);
    text.push_str("\n提示：WinFsp 盘符挂载组件未自动卸载；如不再被其他软件使用，\n可在「设置 → 应用」中单独卸载 WinFsp。\n");
    text.push_str("服务端共享目录中的文件不受影响。");
    let _ = client;
    Ok(text)
}
