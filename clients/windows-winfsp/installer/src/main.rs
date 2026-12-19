//! 通云梯 (CloudLadder) 安装程序：
//! 1. 自动请求管理员权限（UAC）
//! 2. 复制 cld.exe 到 %ProgramFiles%\CloudLadder（并清理旧版本遗留的 rclone）
//! 3. 如未安装 WinFsp，则静默安装内嵌的 WinFsp MSI
//! 4. 写入当前用户开机自启动（HKCU Run）
//! 5. 启动 cld.exe --setup，打开浏览器进入本地控制台完成首次连接

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::Command;#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn is_admin() -> bool {
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
    }

    pub fn message_box(text: &str, title: &str, error: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK};
        let t = wide(text);
        let c = wide(title);
        let flags = MB_OK | if error { MB_ICONERROR } else { MB_ICONINFORMATION };
        unsafe {
            MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), flags);
        }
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
}

const CLIENT_EXE_GZ: &[u8] = include_bytes!("../../../../dist/payload/cld.exe.gz");
const WINFSP_MSI_GZ: &[u8] = include_bytes!("../../../../dist/payload/winfsp.msi.gz");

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
    #[cfg(windows)]
    {
        if !win::is_admin() {
            // 非管理员：以管理员身份重新启动自身
            if let Ok(exe) = std::env::current_exe() {
                let args: Vec<String> = std::env::args().skip(1).collect();
                let joined = args.join(" ");
                if win::run_as_admin(&exe, &joined) {
                    return;
                }
                msg("安装需要管理员权限（用于安装 WinFsp 盘符挂载组件）。\n请右键以管理员身份运行本程序。", true);
            }
            return;
        }
    }

    if let Err(e) = install() {
        msg(&format!("安装失败：{e:#}"), true);
        std::process::exit(1);
    }
}

fn install_dir() -> PathBuf {
    let pf = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    pf.join("CloudLadder")
}

fn install() -> anyhow::Result<()> {
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|e| anyhow::anyhow!("创建安装目录失败（{}）：{e}", dir.display()))?;

    // 1. 结束正在运行的通云梯客户端 / 旧版 ShareClient / 旧版 rclone
    let _ = Command::new("taskkill").args(["/IM", "cld.exe", "/F"]).output();
    let _ = Command::new("taskkill").args(["/IM", "ShareClient.exe", "/F"]).output();
    let _ = Command::new("taskkill").args(["/IM", "rclone.exe", "/F"]).output();
    std::thread::sleep(std::time::Duration::from_millis(600));

    // 2. 写入主程序；清理旧版本遗留的 rclone 与挂载缓存（M1 起挂载由内嵌 WinFsp FS 直接完成）
    let client_path = dir.join("cld.exe");
    let client_bin = gunzip(CLIENT_EXE_GZ).map_err(|e| anyhow::anyhow!("解压 cld.exe 失败：{e}"))?;
    std::fs::write(&client_path, &client_bin)
        .map_err(|e| anyhow::anyhow!("写入 cld.exe 失败：{e}"))?;
    let legacy_rclone = dir.join("rclone.exe");
    if legacy_rclone.is_file() {
        let _ = std::fs::remove_file(&legacy_rclone);
    }
    cleanup_legacy_client_data();

    // 3. 安装 WinFsp（如未安装）
    let mut winfsp_ok = winfsp_installed();
    if !winfsp_ok {
        winfsp_ok = install_winfsp()?;
    }

    // 4. 开机自启动（当前用户）
    let run_value = format!("\"{}\" --autostart", client_path.display());
    set_autostart(&run_value)?;

    // 5. 启动并打开本地控制台
    let _ = Command::new(&client_path).arg("--setup").spawn();

    let mut text = String::from("安装完成！\n\n");
    text.push_str("已安装到：");
    text.push_str(&dir.display().to_string());
    text.push_str("\n• 已设置为开机自动启动\n");
    if winfsp_ok {
        text.push_str("• WinFsp 已就绪，可挂载盘符\n");
    } else {
        text.push_str("• 警告：WinFsp 安装未成功，盘符挂载将不可用（仍可使用本地网页代理）\n");
    }
    text.push_str("\n浏览器将打开本地控制台，请填写服务端地址、账号密码完成首次连接设置。");
    msg(&text, false);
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
    let status = Command::new("msiexec")
        .args(["/i", msi.to_str().unwrap_or(""), "/qn", "/norestart"])
        .status();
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
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run")
        .map_err(|e| anyhow::anyhow!("打开启动项注册表失败：{e}"))?;
    key.set_value("CloudLadder", &value)
        .map_err(|e| anyhow::anyhow!("写入开机启动项失败：{e}"))?;
    // 清理旧版遗留的启动项值名
    let _ = key.delete_value("ShareClient");
    let _ = KEY_SET_VALUE;
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: &Path) {}
