//! WinFsp 回调适配与挂载入口：只负责 WinFsp 类型/语义映射，业务操作委托给句柄与核心层。

use super::block::FileContent;
use super::convert::{
    dir_info_stub, entry_to_info, join_vpath, now_filetime, to_vpath, u16_to_string,
};
use super::core::FsCore;
use super::handle::{FileCtx, FileHandle};
use crate::log_line;
use crate::vpath::{basename_of, parent_of};
use crate::webdav::DavEntry;
use std::sync::Arc;
use std::time::SystemTime;
use winfsp_wrs::{
    u16cstr, u16str, CleanupFlags, CreateFileInfo, CreateOptions, DirInfo, FileAccessRights,
    FileAttributes, FileInfo, FileSystem, FileSystemInterface, PSecurityDescriptor, Params,
    SecurityDescriptor, U16CStr, U16CString, VolumeInfo, VolumeParams, WriteMode, NTSTATUS,
    STATUS_ACCESS_DENIED, STATUS_DIRECTORY_NOT_EMPTY, STATUS_FILE_IS_A_DIRECTORY,
    STATUS_INVALID_PARAMETER, STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_COLLISION,
    STATUS_OBJECT_NAME_INVALID, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_UNEXPECTED_IO_ERROR,
};

/// 卷信息占位容量（挂载层不映射服务端配额，固定返回占位值）。
const VOLUME_TOTAL: u64 = 1024 * 1024 * 1024 * 1024; // 1 TiB
const VOLUME_FREE: u64 = 512 * 1024 * 1024 * 1024; // 512 GiB

/// 拦截回调中的 panic，避免 unwind 穿越 WinFsp 的 C 调用栈。
fn guard<T>(what: &'static str, f: impl FnOnce() -> Result<T, NTSTATUS>) -> Result<T, NTSTATUS> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => {
            log_line(format!("WinFsp 回调 {what} 发生 panic（已拦截）"));
            Err(STATUS_UNEXPECTED_IO_ERROR)
        }
    }
}

fn guard_unit(what: &'static str, f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        log_line(format!("WinFsp 回调 {what} 发生 panic（已拦截）"));
    }
}

pub struct ShareFs {
    core: Arc<FsCore>,
}

impl FileSystemInterface for ShareFs {
    type FileContext = FileCtx;

    // ---- 卷信息 ----
    const GET_VOLUME_INFO_DEFINED: bool = true;

    fn get_volume_info(&self) -> Result<VolumeInfo, NTSTATUS> {
        guard("get_volume_info", || {
            Ok(VolumeInfo::new(VOLUME_TOTAL, VOLUME_FREE, u16str!("通云梯")).unwrap())
        })
    }

    // ---- 名称 → 属性/安全描述符（存在性检查） ----
    const GET_SECURITY_BY_NAME_DEFINED: bool = true;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _find_reparse_point: impl Fn() -> Option<FileAttributes>,
    ) -> Result<(FileAttributes, PSecurityDescriptor, bool), NTSTATUS> {
        guard("get_security_by_name", || {
            let vpath = to_vpath(file_name)?;
            let entry = self.core.stat(&vpath)?;
            let attrs = if entry.is_dir {
                FileAttributes::DIRECTORY
            } else {
                FileAttributes::ARCHIVE
            };
            Ok((attrs, self.core.security_descriptor(), false))
        })
    }

    // ---- 创建 ----
    const CREATE_DEFINED: bool = true;

    fn create(
        &self,
        file_name: &U16CStr,
        create_file_info: CreateFileInfo,
        _security_descriptor: SecurityDescriptor,
    ) -> Result<(FileCtx, FileInfo), NTSTATUS> {
        guard("create", || {
            let vpath = to_vpath(file_name)?;
            if vpath == "/" {
                return Err(STATUS_ACCESS_DENIED);
            }
            match self.core.stat(&vpath) {
                Ok(_) => return Err(STATUS_OBJECT_NAME_COLLISION),
                Err(STATUS_OBJECT_NAME_NOT_FOUND) => {}
                Err(e) => return Err(e),
            }
            let is_dir = create_file_info
                .create_options
                .is(CreateOptions::FILE_DIRECTORY_FILE);
            let handle = if is_dir {
                self.core.dav_mkcol(&vpath)?;
                let entry = DavEntry {
                    name: basename_of(&vpath).to_string(),
                    is_dir: true,
                    size: 0,
                    mtime: Some(SystemTime::now()),
                };
                let info = entry_to_info(&entry, &vpath);
                FileHandle::directory(vpath, info)
            } else {
                self.core.dav_put(&vpath, &[])?;
                let entry = DavEntry {
                    name: basename_of(&vpath).to_string(),
                    is_dir: false,
                    size: 0,
                    mtime: Some(SystemTime::now()),
                };
                let info = entry_to_info(&entry, &vpath);
                FileHandle::file(vpath, info, FileContent::new(0))
            };
            let info = handle.file_info();
            Ok((Arc::new(handle), info))
        })
    }

    // ---- 打开 ----
    const OPEN_DEFINED: bool = true;

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: CreateOptions,
        _granted_access: FileAccessRights,
    ) -> Result<(FileCtx, FileInfo), NTSTATUS> {
        guard("open", || {
            let vpath0 = to_vpath(file_name)?;
            let (vpath, entry) = self.core.resolve(&vpath0)?;
            let wants_dir = create_options.is(CreateOptions::FILE_DIRECTORY_FILE);
            if wants_dir && !entry.is_dir {
                return Err(STATUS_NOT_A_DIRECTORY);
            }
            if create_options.is(CreateOptions::FILE_NON_DIRECTORY_FILE) && entry.is_dir {
                return Err(STATUS_FILE_IS_A_DIRECTORY);
            }
            let info = entry_to_info(&entry, &vpath);
            let handle = if entry.is_dir {
                FileHandle::directory(vpath, info)
            } else {
                FileHandle::file(vpath, info, FileContent::new(entry.size))
            };
            Ok((Arc::new(handle), info))
        })
    }

    // ---- 覆盖写（截断为空并重新写入） ----
    const OVERWRITE_DEFINED: bool = true;

    fn overwrite(
        &self,
        file_context: FileCtx,
        file_attributes: FileAttributes,
        replace_file_attributes: bool,
        allocation_size: u64,
    ) -> Result<FileInfo, NTSTATUS> {
        guard("overwrite", || {
            if file_context.is_dir() {
                return Err(STATUS_FILE_IS_A_DIRECTORY);
            }
            file_context.overwrite(file_attributes, replace_file_attributes, allocation_size)
        })
    }

    // ---- 关闭前的清理：写回 / 删除 ----
    const CLEANUP_DEFINED: bool = true;

    fn cleanup(
        &self,
        file_context: FileCtx,
        file_name: Option<&U16CStr>,
        flags: CleanupFlags,
    ) {
        guard_unit("cleanup", || {
            let deleting = flags.is(CleanupFlags::DELETE) && file_name.is_some();
            if deleting {
                let path = file_context.current_path();
                if path == "/" {
                    return;
                }
                if file_context.is_dir() {
                    // 仅允许删除空目录（服务端 DELETE 对目录是递归删除，不能误删）
                    match self.core.list(&path) {
                        Ok(children) if !children.is_empty() => return,
                        Ok(_) => {}
                        Err(e) => {
                            log_line(format!("检查待删目录失败 {path}：0x{:08X}", e as u32));
                            return;
                        }
                    }
                }
                match self.core.dav_delete(&path) {
                    Ok(()) => file_context.discard_content(),
                    Err(e) if e == STATUS_OBJECT_NAME_NOT_FOUND => {
                        file_context.discard_content()
                    }
                    Err(e) => {
                        log_line(format!("删除远端失败 {path}：0x{:08X}", e as u32));
                    }
                }
                return;
            }

            if let Err(e) = file_context.flush(&self.core) {
                let path = file_context.current_path();
                log_line(format!("写回远端失败 {path}：0x{:08X}", e as u32));
            }
        })
    }

    // ---- 读取 ----
    const READ_DEFINED: bool = true;

    fn read(
        &self,
        file_context: FileCtx,
        buffer: &mut [u8],
        offset: u64,
    ) -> Result<usize, NTSTATUS> {
        guard("read", || {
            if file_context.is_dir() {
                return Err(STATUS_INVALID_PARAMETER);
            }
            file_context.read(&self.core, offset, buffer)
        })
    }

    // ---- 写入 ----
    const WRITE_DEFINED: bool = true;

    fn write(
        &self,
        file_context: FileCtx,
        buffer: &[u8],
        mode: WriteMode,
    ) -> Result<(usize, FileInfo), NTSTATUS> {
        guard("write", || {
            if file_context.is_dir() {
                return Err(STATUS_FILE_IS_A_DIRECTORY);
            }
            file_context.write(&self.core, buffer, mode)
        })
    }

    // ---- 属性 ----
    const GET_FILE_INFO_DEFINED: bool = true;

    fn get_file_info(&self, file_context: FileCtx) -> Result<FileInfo, NTSTATUS> {
        guard("get_file_info", || Ok(file_context.file_info()))
    }

    const SET_BASIC_INFO_DEFINED: bool = true;

    fn set_basic_info(
        &self,
        file_context: FileCtx,
        file_attributes: FileAttributes,
        creation_time: u64,
        last_access_time: u64,
        last_write_time: u64,
        change_time: u64,
    ) -> Result<FileInfo, NTSTATUS> {
        guard("set_basic_info", || {
            file_context.set_basic_info(
                file_attributes,
                creation_time,
                last_access_time,
                last_write_time,
                change_time,
            )
        })
    }

    const SET_FILE_SIZE_DEFINED: bool = true;

    fn set_file_size(
        &self,
        file_context: FileCtx,
        new_size: u64,
        set_allocation_size: bool,
    ) -> Result<FileInfo, NTSTATUS> {
        guard("set_file_size", || {
            if file_context.is_dir() {
                return Err(STATUS_FILE_IS_A_DIRECTORY);
            }
            file_context.set_file_size(new_size, set_allocation_size)
        })
    }

    // ---- 改名/移动 ----
    const RENAME_DEFINED: bool = true;

    fn rename(
        &self,
        file_context: FileCtx,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> Result<(), NTSTATUS> {
        guard("rename", || {
            let old = to_vpath(file_name)?;
            let new = to_vpath(new_file_name)?;
            if new == "/" {
                return Err(STATUS_ACCESS_DENIED);
            }
            if old == new {
                return Ok(());
            }
            match self.core.stat(&new) {
                Ok(_) => {
                    if !replace_if_exists {
                        return Err(STATUS_OBJECT_NAME_COLLISION);
                    }
                    // 目录覆盖已有目标不安全，直接拒绝（与 WinFsp memfs 示例一致）
                    if file_context.is_dir() {
                        return Err(STATUS_ACCESS_DENIED);
                    }
                }
                Err(STATUS_OBJECT_NAME_NOT_FOUND) => {}
                Err(e) => return Err(e),
            }
            self.core.dav_mv(&old, &new, replace_if_exists)?;
            file_context.rename_to(&old, &new);
            Ok(())
        })
    }

    // ---- 安全描述符（固定占位） ----
    const GET_SECURITY_DEFINED: bool = true;

    fn get_security(&self, _file_context: FileCtx) -> Result<PSecurityDescriptor, NTSTATUS> {
        Ok(self.core.security_descriptor())
    }

    const SET_SECURITY_DEFINED: bool = true;

    fn set_security(
        &self,
        _file_context: FileCtx,
        _security_information: u32,
        _modification_descriptor: PSecurityDescriptor,
    ) -> Result<(), NTSTATUS> {
        Ok(())
    }

    // ---- 列目录 ----
    const READ_DIRECTORY_DEFINED: bool = true;

    fn read_directory(
        &self,
        file_context: FileCtx,
        marker: Option<&U16CStr>,
        mut add_dir_info: impl FnMut(DirInfo) -> bool,
    ) -> Result<(), NTSTATUS> {
        guard("read_directory", || {
            if !file_context.is_dir() {
                return Err(STATUS_NOT_A_DIRECTORY);
            }
            let path = file_context.current_path();
            let mut children = self.core.list(&path)?;
            children.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.name.cmp(&b.name))
            });

            let mut list: Vec<(String, FileInfo)> = Vec::new();
            let is_root = path == "/";
            if !is_root {
                let self_info = file_context.file_info();
                list.push((".".to_string(), self_info));
                list.push(("..".to_string(), dir_info_stub(parent_of(&path))));
            }
            for e in &children {
                let child_path = join_vpath(&path, &e.name);
                list.push((e.name.clone(), entry_to_info(e, &child_path)));
            }

            let start = match marker {
                Some(m) => {
                    let ms = u16_to_string(m);
                    list.iter()
                        .position(|(name, _)| *name == ms)
                        .map(|i| i + 1)
                        .unwrap_or(0)
                }
                None => 0,
            };

            for (name, info) in list.into_iter().skip(start) {
                let u = U16CString::from_str(&name).map_err(|_| STATUS_OBJECT_NAME_INVALID)?;
                let di = DirInfo::new(info, &u);
                if !add_dir_info(di) {
                    break;
                }
            }
            Ok(())
        })
    }

    // ---- 按名查找（大小写不敏感路径解析用） ----
    const GET_DIR_INFO_BY_NAME_DEFINED: bool = true;

    fn get_dir_info_by_name(
        &self,
        file_context: FileCtx,
        file_name: &U16CStr,
    ) -> Result<FileInfo, NTSTATUS> {
        guard("get_dir_info_by_name", || {
            if !file_context.is_dir() {
                return Err(STATUS_NOT_A_DIRECTORY);
            }
            let name = u16_to_string(file_name);
            if name.is_empty() || name.contains(['\\', '/']) {
                return Err(STATUS_OBJECT_NAME_INVALID);
            }
            let path = file_context.current_path();
            let children = self.core.list(&path)?;
            let want = name.to_lowercase();
            match children.into_iter().find(|e| e.name.to_lowercase() == want) {
                Some(e) => Ok(entry_to_info(&e, &join_vpath(&path, &e.name))),
                None => Err(STATUS_OBJECT_NAME_NOT_FOUND),
            }
        })
    }

    // ---- 删除前检查 ----
    const SET_DELETE_DEFINED: bool = true;

    fn set_delete(
        &self,
        file_context: FileCtx,
        file_name: &U16CStr,
        delete_file: bool,
    ) -> Result<(), NTSTATUS> {
        guard("set_delete", || {
            if !delete_file {
                return Ok(());
            }
            let vpath = to_vpath(file_name)?;
            if vpath == "/" {
                return Err(STATUS_ACCESS_DENIED);
            }
            if file_context.is_dir() {
                let children = self.core.list(&vpath)?;
                if !children.is_empty() {
                    return Err(STATUS_DIRECTORY_NOT_EMPTY);
                }
            }
            Ok(())
        })
    }

    // ---- 关闭（释放 Arc<FileHandle>） ----
    const CLOSE_DEFINED: bool = true;

    fn close(&self, _file_context: FileCtx) {}
}

// ---------------------------------------------------------------------------
// 挂载入口
// ---------------------------------------------------------------------------

/// 初始化 WinFsp、创建并启动文件系统（在调用线程启动 dispatcher 后立即返回）。
/// `mountpoint` 为盘符（如 `S:`）或目录挂载点（如 `C:\CloudLadder`，须已存在且为空）。
pub fn start_filesystem(core: Arc<FsCore>, mountpoint: &str) -> Result<FileSystem, String> {
    winfsp_wrs::init().map_err(|e| format!("加载 WinFsp 失败（请确认已安装 WinFsp）：{e}"))?;

    let mut vp = VolumeParams::default();
    vp.set_sector_size(4096)
        .set_sectors_per_allocation_unit(1)
        .set_max_component_length(255)
        .set_volume_creation_time(now_filetime())
        .set_volume_serial_number(0x434C_444C)
        .set_file_info_timeout(1000)
        .set_case_sensitive_search(false)
        .set_case_preserved_names(true)
        .set_unicode_on_disk(true)
        .set_persistent_acls(true)
        .set_post_cleanup_when_modified_only(true)
        .set_file_system_name(u16cstr!("CldFS"))
        .map_err(|_| "设置文件系统名称失败".to_string())?
        .set_prefix(u16cstr!(""))
        .map_err(|_| "设置卷前缀失败".to_string())?;

    let params = Params {
        volume_params: vp,
        ..Default::default()
    };
    let mountpoint_u16 =
        U16CString::from_str(mountpoint).map_err(|_| format!("挂载点格式无效：{mountpoint}"))?;
    let fs = FileSystem::start(params, Some(mountpoint_u16.as_ucstr()), ShareFs { core })
        .map_err(|st| {
            format!(
                "启动 WinFsp 文件系统失败（NTSTATUS=0x{:08X}；挂载点 {mountpoint} 可能已被占用或权限不足；目录挂载要求：父目录存在、挂载点目录由 WinFsp 创建（不能预先存在）、位于 NTFS 分区）",
                st as u32
            )
        })?;
    Ok(fs)
}
