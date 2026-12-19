//! 原生创建 Windows 快捷方式（.lnk）。
//!
//! 早期实现走 powershell.exe + WScript.Shell COM：在系统 ANSI 代码页不含
//! 中文名字符的环境（如 en-US 的 cp1252）下 `Save()` 会抛
//! "Unable to save shortcut"，导致英文环境安装失败。此处改为直接调用
//! ShellLink COM（IShellLinkW + IPersistFile），全程 UTF-16，任何系统区域
//! 设置下都能创建中文命名的快捷方式。
//!
//! windows-sys 0.59 未提供 IShellLinkW / IPersistFile 的接口定义，
//! 依 MS-SHLLINK / shobjidl_core.h 在此手工声明 vtable 与 IID。

#![cfg(windows)]

use std::path::Path;

use windows_sys::core::{GUID, HRESULT, PCWSTR};
use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER};

/// {00021401-0000-0000-C000-000000000046} CLSID_ShellLink
const CLSID_SHELL_LINK: GUID = guid(0x00021401, 0x0000, 0x0000, [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
/// {000214F9-0000-0000-C000-000000000046} IID_IShellLinkW
const IID_ISHELL_LINK_W: GUID = guid(0x000214F9, 0x0000, 0x0000, [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
/// {0000010B-0000-0000-C000-000000000046} IID_IPersistFile
const IID_IPERSIST_FILE: GUID = guid(0x0000010B, 0x0000, 0x0000, [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID { data1: d1, data2: d2, data3: d3, data4: d4 }
}

const fn ok(hr: HRESULT) -> Result<(), HRESULT> {
    if hr >= 0 { Ok(()) } else { Err(hr) }
}

/// UTF-8 → UTF-16（含结尾 NUL）。
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

type HrFn<A1, A2> = unsafe fn(A1, A2) -> HRESULT;

#[repr(C)]
struct IShellLinkWVtbl {
    // IUnknown
    query_interface: unsafe fn(*mut std::ffi::c_void, *const GUID, *mut *mut std::ffi::c_void) -> HRESULT,
    add_ref: unsafe fn(*mut std::ffi::c_void) -> u32,
    release: unsafe fn(*mut std::ffi::c_void) -> u32,
    // IShellLinkW（本实现只用 Set* 五个写接口，其余按 vtable 顺序占位）
    get_path: unsafe fn(*mut std::ffi::c_void, *mut u32, *mut u16, i32, u32) -> HRESULT,
    get_id_list: unsafe fn(*mut std::ffi::c_void, *mut *mut std::ffi::c_void) -> HRESULT,
    set_id_list: unsafe fn(*mut std::ffi::c_void, *mut std::ffi::c_void) -> HRESULT,
    get_description: unsafe fn(*mut std::ffi::c_void, *mut u16, i32) -> HRESULT,
    set_description: HrFn<*mut std::ffi::c_void, PCWSTR>,
    get_working_directory: unsafe fn(*mut std::ffi::c_void, *mut u16, i32) -> HRESULT,
    set_working_directory: HrFn<*mut std::ffi::c_void, PCWSTR>,
    get_arguments: unsafe fn(*mut std::ffi::c_void, *mut u16, i32) -> HRESULT,
    set_arguments: HrFn<*mut std::ffi::c_void, PCWSTR>,
    get_hotkey: unsafe fn(*mut std::ffi::c_void, *mut u16) -> HRESULT,
    set_hotkey: unsafe fn(*mut std::ffi::c_void, u16) -> HRESULT,
    get_show_cmd: unsafe fn(*mut std::ffi::c_void, *mut i32) -> HRESULT,
    set_show_cmd: unsafe fn(*mut std::ffi::c_void, i32) -> HRESULT,
    get_icon_location: unsafe fn(*mut std::ffi::c_void, *mut u16, i32, *mut i32) -> HRESULT,
    set_icon_location: unsafe fn(*mut std::ffi::c_void, PCWSTR, i32) -> HRESULT,
    set_relative_path: unsafe fn(*mut std::ffi::c_void, PCWSTR, u32) -> HRESULT,
    resolve: unsafe fn(*mut std::ffi::c_void, isize, u32) -> HRESULT,
    set_path: HrFn<*mut std::ffi::c_void, PCWSTR>,
}

#[repr(C)]
struct IShellLinkW {
    lp_vtbl: *const IShellLinkWVtbl,
}

#[repr(C)]
struct IPersistFileVtbl {
    // IUnknown
    query_interface: unsafe fn(*mut std::ffi::c_void, *const GUID, *mut *mut std::ffi::c_void) -> HRESULT,
    add_ref: unsafe fn(*mut std::ffi::c_void) -> u32,
    release: unsafe fn(*mut std::ffi::c_void) -> u32,
    // IPersist
    get_class_id: unsafe fn(*mut std::ffi::c_void, *mut GUID) -> HRESULT,
    // IPersistFile
    is_dirty: unsafe fn(*mut std::ffi::c_void) -> HRESULT,
    load: unsafe fn(*mut std::ffi::c_void, PCWSTR, u32) -> HRESULT,
    save: unsafe fn(*mut std::ffi::c_void, PCWSTR, i32) -> HRESULT,
    save_completed: unsafe fn(*mut std::ffi::c_void, PCWSTR) -> HRESULT,
    get_cur_file: unsafe fn(*mut std::ffi::c_void, *mut *mut u16) -> HRESULT,
}

#[repr(C)]
struct IPersistFile {
    lp_vtbl: *const IPersistFileVtbl,
}

/// 创建 .lnk 快捷方式（目标、参数、图标、说明、工作目录），全程 Unicode。
pub fn create_shortcut(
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
    let lnk_w = wide(&lnk.to_string_lossy());
    let target_w = wide(&target.to_string_lossy());
    let args_w = wide(args);
    let icon_w = wide(icon);
    let desc_w = wide(description);
    let workdir_w = wide(&workdir.to_string_lossy());

    unsafe {
        // STA 初始化；已按其它模式初始化时（RPC_E_CHANGED_MODE）继续使用
        let hr = CoInitializeEx(std::ptr::null(), 0x2 /* COINIT_APARTMENTTHREADED */);
        // RPC_E_CHANGED_MODE：已按其它线程模型初始化，直接继续使用
        if hr < 0 && hr != 0x80010106u32 as i32 {
            anyhow::bail!("CoInitializeEx 失败：0x{hr:08X}");
        }

        let result = create_shortcut_inner(&lnk_w, &target_w, &args_w, &icon_w, &desc_w, &workdir_w);

        CoUninitialize();
        result
    }
}

unsafe fn create_shortcut_inner(
    lnk_w: &[u16],
    target_w: &[u16],
    args_w: &[u16],
    icon_w: &[u16],
    desc_w: &[u16],
    workdir_w: &[u16],
) -> anyhow::Result<()> {
    let mut link: *mut IShellLinkW = std::ptr::null_mut();
    ok(CoCreateInstance(
        &CLSID_SHELL_LINK,
        std::ptr::null_mut(),
        CLSCTX_INPROC_SERVER,
        &IID_ISHELL_LINK_W,
        &mut link as *mut *mut IShellLinkW as *mut *mut std::ffi::c_void,
    ))
    .map_err(|hr| anyhow::anyhow!("CoCreateInstance(CLSID_ShellLink) 失败：0x{hr:08X}"))?;

    let set = |hr: HRESULT, what: &str| -> anyhow::Result<()> {
        ok(hr).map_err(|hr| anyhow::anyhow!("IShellLinkW::{what} 失败：0x{hr:08X}"))
    };

    let vt = (*link).lp_vtbl;
    set(((*vt).set_path)(link as *mut _, target_w.as_ptr()), "SetPath")?;
    set(((*vt).set_arguments)(link as *mut _, args_w.as_ptr()), "SetArguments")?;
    set(((*vt).set_working_directory)(link as *mut _, workdir_w.as_ptr()), "SetWorkingDirectory")?;
    set(((*vt).set_icon_location)(link as *mut _, icon_w.as_ptr(), 0), "SetIconLocation")?;
    set(((*vt).set_description)(link as *mut _, desc_w.as_ptr()), "SetDescription")?;

    let mut persist: *mut IPersistFile = std::ptr::null_mut();
    ok(((*vt).query_interface)(
        link as *mut _,
        &IID_IPERSIST_FILE,
        &mut persist as *mut *mut IPersistFile as *mut *mut std::ffi::c_void,
    ))
    .map_err(|hr| anyhow::anyhow!("IShellLinkW 未实现 IPersistFile：0x{hr:08X}"))?;

    let save_hr = ((*(*persist).lp_vtbl).save)(persist as *mut _, lnk_w.as_ptr(), 1 /* TRUE：记住目标 */);
    ((*(*persist).lp_vtbl).release)(persist as *mut _);
    ((*vt).release)(link as *mut _);
    set(save_hr, "IPersistFile::Save")?;

    if !lnk_w_slice_is_file(lnk_w) {
        anyhow::bail!("快捷方式文件未生成：{}", String::from_utf16_lossy(&lnk_w[..lnk_w.len() - 1]));
    }
    Ok(())
}

/// 宽字符串尾巴去掉 NUL 后判断对应文件是否存在。
fn lnk_w_slice_is_file(w: &[u16]) -> bool {
    let s = String::from_utf16_lossy(&w[..w.len().saturating_sub(1)]);
    Path::new(&s).is_file()
}
