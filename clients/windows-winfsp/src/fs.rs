//! 基于 WinFsp 的共享盘文件系统（M1）：
//! 用标准 WebDAV 对接 share-server，实现资源管理器可用的基本文件操作：
//! 列目录 / 读 / 写 / 建目录 / 改名 / 删除 / 卷信息。
//!
//! 说明（M1 取舍）：
//! - 文件内容在打开时整体载入内存，写入先落在内存缓冲，关闭（cleanup）时整文件 PUT 写回；
//! - 不做目录/元数据缓存、不做增量刷新、不实现 WinFsp 的 Flush（避免卷 Flush 传入空上下文的问题）；
//! - 所有网络调用在 WinFsp 回调线程内通过专用 tokio runtime 同步等待，HTTP 超时 120s。

use crate::config::Config;
use crate::log_line;
use crate::webdav::{DavClient, DavEntry};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use winfsp_wrs::{
    u16cstr, u16str, CleanupFlags, CreateFileInfo, CreateOptions, DirInfo, FileAccessRights,
    FileAttributes, FileInfo, FileSystem, FileSystemInterface, PSecurityDescriptor, Params,
    SecurityDescriptor, U16CStr, U16CString, VolumeInfo, VolumeParams, WriteMode, NTSTATUS,
    STATUS_ACCESS_DENIED, STATUS_DIRECTORY_NOT_EMPTY, STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY,
    STATUS_INVALID_PARAMETER, STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_INVALID,
    STATUS_OBJECT_NAME_NOT_FOUND, STATUS_NOT_A_DIRECTORY, STATUS_UNEXPECTED_IO_ERROR,
};

const ALLOC_UNIT: u64 = 4096;
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;
/// 卷信息占位容量（服务端暂无配额接口，M1 先返回固定值）。
const VOLUME_TOTAL: u64 = 1024 * 1024 * 1024 * 1024; // 1 TiB
const VOLUME_FREE: u64 = 512 * 1024 * 1024 * 1024; // 512 GiB

// ---------------------------------------------------------------------------
// 路径与时间工具
// ---------------------------------------------------------------------------

fn u16_to_string(s: &U16CStr) -> String {
    String::from_utf16_lossy(s.as_slice())
}

/// WinFsp 路径（`\dir\file.txt` / `\`）→ 服务端虚拟路径（`/dir/file.txt` / `/`）。
fn to_vpath(file_name: &U16CStr) -> Result<String, NTSTATUS> {
    let raw = u16_to_string(file_name);
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split(['\\', '/']) {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." || seg.contains('\0') {
            return Err(STATUS_OBJECT_NAME_INVALID);
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

fn join_vpath(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn parent_of(vpath: &str) -> &str {
    match vpath.rfind('/') {
        Some(0) => "/",
        Some(i) => &vpath[..i],
        None => "/",
    }
}

fn basename_of(vpath: &str) -> &str {
    vpath.rsplit('/').next().unwrap_or("")
}

fn now_filetime() -> u64 {
    systemtime_to_filetime(SystemTime::now())
}

fn systemtime_to_filetime(t: SystemTime) -> u64 {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    d.as_secs() * 10_000_000 + (d.subsec_nanos() as u64) / 100 + FILETIME_UNIX_EPOCH
}

fn align_up(size: u64) -> u64 {
    if size == 0 {
        0
    } else {
        size.div_ceil(ALLOC_UNIT) * ALLOC_UNIT
    }
}

/// 路径 → 64 位 FNV-1a 哈希，作为稳定的文件索引号。
fn path_index(vpath: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in vpath.to_lowercase().as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

fn entry_to_info(e: &DavEntry, vpath: &str) -> FileInfo {
    let ft = e.mtime.map(systemtime_to_filetime).unwrap_or_else(now_filetime);
    let size = if e.is_dir { 0 } else { e.size };
    let mut fi = FileInfo::default();
    fi.set_file_attributes(if e.is_dir {
        FileAttributes::DIRECTORY
    } else {
        FileAttributes::ARCHIVE
    })
    .set_time(ft)
    .set_file_size(size)
    .set_allocation_size(if e.is_dir { 0 } else { align_up(size) })
    .set_index_number(path_index(vpath))
    .set_hard_links(1);
    fi
}

fn dir_info_stub(vpath: &str) -> FileInfo {
    let mut fi = FileInfo::default();
    fi.set_file_attributes(FileAttributes::DIRECTORY)
        .set_time(now_filetime())
        .set_file_size(0)
        .set_allocation_size(0)
        .set_index_number(path_index(vpath))
        .set_hard_links(1);
    fi
}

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

// ---------------------------------------------------------------------------
// 核心：WebDAV 对接
// ---------------------------------------------------------------------------

pub struct FsCore {
    dav: DavClient,
    rt: tokio::runtime::Handle,
    security: SecurityDescriptor,
}

impl FsCore {
    pub fn new(rt: tokio::runtime::Handle, cfg: &Config) -> Result<Self, String> {
        let dav = DavClient::new(&cfg.normalized_server(), &cfg.username, &cfg.password())?;
        let security = SecurityDescriptor::from_wstr(u16cstr!(
            "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)"
        ))
        .map_err(|e| format!("初始化安全描述符失败：{e}"))?;
        Ok(Self { dav, rt, security })
    }

    fn block<F: Future>(&self, fut: F) -> F::Output {
        self.rt.block_on(fut)
    }

    fn stat(&self, vpath: &str) -> Result<DavEntry, NTSTATUS> {
        if vpath == "/" {
            return Ok(DavEntry {
                href_path: String::new(),
                name: String::new(),
                is_dir: true,
                size: 0,
                mtime: Some(SystemTime::now()),
            });
        }
        self.block(self.dav.stat(vpath))
    }

    /// 先按精确路径查找；404 时列父目录做大小写不敏感匹配（Windows 语义）。
    fn resolve(&self, vpath: &str) -> Result<(String, DavEntry), NTSTATUS> {
        match self.stat(vpath) {
            Ok(e) => Ok((vpath.to_string(), e)),
            Err(STATUS_OBJECT_NAME_NOT_FOUND) if vpath != "/" => {
                let parent = parent_of(vpath);
                let want = basename_of(vpath).to_lowercase();
                let children = self.block(self.dav.list(parent))?;
                match children
                    .into_iter()
                    .find(|e| e.name.to_lowercase() == want)
                {
                    Some(e) => {
                        let real = join_vpath(parent, &e.name);
                        Ok((real, e))
                    }
                    None => Err(STATUS_OBJECT_NAME_NOT_FOUND),
                }
            }
            Err(e) => Err(e),
        }
    }
}

// ---------------------------------------------------------------------------
// 文件上下文
// ---------------------------------------------------------------------------

struct Inner {
    /// 当前虚拟路径（改名后更新）
    path: String,
    info: FileInfo,
    /// 文件内容（目录为 None）；打开时整体载入，写入先改内存
    content: Option<Vec<u8>>,
    /// 内存内容相对服务端是否有未写回的修改
    dirty: bool,
}

pub struct FileHandle {
    core: Arc<FsCore>,
    is_dir: bool,
    inner: Mutex<Inner>,
}

impl FileHandle {
    fn current_path(&self) -> String {
        self.inner.lock().unwrap().path.clone()
    }
}

type FileCtx = Arc<FileHandle>;

// ---------------------------------------------------------------------------
// FileSystemInterface 实现
// ---------------------------------------------------------------------------

pub struct ShareFs {
    core: Arc<FsCore>,
}

impl FileSystemInterface for ShareFs {
    type FileContext = FileCtx;

    // ---- 卷信息 ----
    const GET_VOLUME_INFO_DEFINED: bool = true;

    fn get_volume_info(&self) -> Result<VolumeInfo, NTSTATUS> {
        guard("get_volume_info", || {
            Ok(VolumeInfo::new(VOLUME_TOTAL, VOLUME_FREE, u16str!("Share")).unwrap())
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
            Ok((attrs, self.core.security.as_ptr(), false))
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

            let (info, content) = if is_dir {
                self.core.block(self.core.dav.mkcol(&vpath))?;
                let entry = DavEntry {
                    href_path: vpath.clone(),
                    name: basename_of(&vpath).to_string(),
                    is_dir: true,
                    size: 0,
                    mtime: Some(SystemTime::now()),
                };
                (entry_to_info(&entry, &vpath), None)
            } else {
                let empty: Vec<u8> = Vec::new();
                self.core.block(self.core.dav.put(&vpath, &empty))?;
                let entry = DavEntry {
                    href_path: vpath.clone(),
                    name: basename_of(&vpath).to_string(),
                    is_dir: false,
                    size: 0,
                    mtime: Some(SystemTime::now()),
                };
                (entry_to_info(&entry, &vpath), Some(Vec::new()))
            };

            let handle = Arc::new(FileHandle {
                core: self.core.clone(),
                is_dir,
                inner: Mutex::new(Inner {
                    path: vpath,
                    info,
                    content,
                    dirty: false,
                }),
            });
            Ok((handle, info))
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
            let content = if entry.is_dir {
                None
            } else {
                Some(self.core.block(self.core.dav.get(&vpath))?)
            };
            let handle = Arc::new(FileHandle {
                core: self.core.clone(),
                is_dir: entry.is_dir,
                inner: Mutex::new(Inner {
                    path: vpath,
                    info,
                    content,
                    dirty: false,
                }),
            });
            Ok((handle, info))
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
            if file_context.is_dir {
                return Err(STATUS_FILE_IS_A_DIRECTORY);
            }
            let mut inner = file_context.inner.lock().unwrap();
            let mut attrs = file_attributes | FileAttributes::ARCHIVE;
            if !replace_file_attributes {
                attrs = attrs | inner.info.file_attributes();
            }
            inner.info.set_file_attributes(attrs);
            inner.content = Some(Vec::new());
            inner.dirty = true;
            let now = now_filetime();
            inner
                .info
                .set_file_size(0)
                .set_allocation_size(align_up(allocation_size))
                .set_last_access_time(now)
                .set_last_write_time(now)
                .set_change_time(now);
            Ok(inner.info)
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
            let mut inner = file_context.inner.lock().unwrap();
            let path = inner.path.clone();

            if deleting {
                if path == "/" {
                    return;
                }
                if file_context.is_dir {
                    // 仅允许删除空目录（服务端 DELETE 对目录是递归删除，不能误删）
                    match self.core.block(self.core.dav.list(&path)) {
                        Ok(children) if !children.is_empty() => return,
                        Ok(_) => {}
                        Err(e) => {
                            log_line(format!("检查待删目录失败 {path}：0x{:08X}", e as u32));
                            return;
                        }
                    }
                }
                match self.core.block(self.core.dav.delete(&path)) {
                    Ok(()) => {
                        inner.content = None;
                        inner.dirty = false;
                    }
                    Err(e) if e == STATUS_OBJECT_NAME_NOT_FOUND => {
                        inner.content = None;
                        inner.dirty = false;
                    }
                    Err(e) => {
                        log_line(format!("删除远端失败 {path}：0x{:08X}", e as u32));
                    }
                }
                return;
            }

            if inner.dirty {
                if let Some(data) = inner.content.clone() {
                    match self.core.block(self.core.dav.put(&path, &data)) {
                        Ok(()) => {
                            inner.dirty = false;
                        }
                        Err(e) => {
                            log_line(format!("写回远端失败 {path}：0x{:08X}", e as u32));
                        }
                    }
                }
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
            if file_context.is_dir {
                return Err(STATUS_INVALID_PARAMETER);
            }
            let inner = file_context.inner.lock().unwrap();
            let content = inner.content.as_ref().ok_or(STATUS_UNEXPECTED_IO_ERROR)?;
            if offset >= content.len() as u64 {
                return Err(STATUS_END_OF_FILE);
            }
            let start = offset as usize;
            let n = std::cmp::min(buffer.len(), content.len() - start);
            buffer[..n].copy_from_slice(&content[start..start + n]);
            Ok(n)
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
            if file_context.is_dir {
                return Err(STATUS_FILE_IS_A_DIRECTORY);
            }
            let mut inner = file_context.inner.lock().unwrap();
            let (written, new_size) = {
                let content = inner.content.as_mut().ok_or(STATUS_UNEXPECTED_IO_ERROR)?;
                let cur_len = content.len() as u64;
                let written = match mode {
                    WriteMode::Normal { offset } => write_at(content, offset, buffer),
                    WriteMode::WriteToEOF => write_at(content, cur_len, buffer),
                    WriteMode::ConstrainedIO { offset } => {
                        if offset >= cur_len || buffer.is_empty() {
                            0
                        } else {
                            let end = std::cmp::min(cur_len, offset.saturating_add(buffer.len() as u64));
                            let n = (end - offset) as usize;
                            content[offset as usize..offset as usize + n].copy_from_slice(&buffer[..n]);
                            n
                        }
                    }
                };
                (written, content.len() as u64)
            };
            if written > 0 {
                inner.dirty = true;
                let now = now_filetime();
                inner
                    .info
                    .set_file_size(new_size)
                    .set_allocation_size(align_up(new_size))
                    .set_last_write_time(now)
                    .set_change_time(now);
            }
            Ok((written, inner.info))
        })
    }

    // ---- 属性 ----
    const GET_FILE_INFO_DEFINED: bool = true;

    fn get_file_info(&self, file_context: FileCtx) -> Result<FileInfo, NTSTATUS> {
        guard("get_file_info", || {
            let inner = file_context.inner.lock().unwrap();
            Ok(inner.info)
        })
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
            let mut inner = file_context.inner.lock().unwrap();
            if !file_attributes.is(FileAttributes::INVALID) {
                let attrs = if file_context.is_dir {
                    file_attributes | FileAttributes::DIRECTORY
                } else {
                    file_attributes
                };
                inner.info.set_file_attributes(attrs);
            }
            if creation_time != 0 {
                inner.info.set_creation_time(creation_time);
            }
            if last_access_time != 0 {
                inner.info.set_last_access_time(last_access_time);
            }
            if last_write_time != 0 {
                inner.info.set_last_write_time(last_write_time);
            }
            if change_time != 0 {
                inner.info.set_change_time(change_time);
            }
            Ok(inner.info)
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
            if file_context.is_dir {
                return Err(STATUS_FILE_IS_A_DIRECTORY);
            }
            let mut inner = file_context.inner.lock().unwrap();
            let new_size_usize = new_size as usize;
            let (size_after, alloc_after) = {
                let content = inner.content.as_mut().ok_or(STATUS_UNEXPECTED_IO_ERROR)?;
                if set_allocation_size {
                    if new_size_usize < content.len() {
                        content.truncate(new_size_usize);
                    }
                    (content.len() as u64, align_up(new_size))
                } else {
                    if new_size_usize < content.len() {
                        content.truncate(new_size_usize);
                    } else {
                        content.resize(new_size_usize, 0);
                    }
                    (new_size, align_up(new_size))
                }
            };
            inner.dirty = true;
            let now = now_filetime();
            inner
                .info
                .set_file_size(size_after)
                .set_allocation_size(alloc_after)
                .set_last_write_time(now)
                .set_change_time(now);
            Ok(inner.info)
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
                    if file_context.is_dir {
                        return Err(STATUS_ACCESS_DENIED);
                    }
                }
                Err(STATUS_OBJECT_NAME_NOT_FOUND) => {}
                Err(e) => return Err(e),
            }
            self.core.block(self.core.dav.mv(&old, &new, replace_if_exists))?;
            {
                let mut inner = file_context.inner.lock().unwrap();
                if inner.path == old {
                    inner.path = new;
                }
                let now = now_filetime();
                inner
                    .info
                    .set_last_write_time(now)
                    .set_change_time(now);
            }
            Ok(())
        })
    }

    // ---- 安全描述符（固定占位） ----
    const GET_SECURITY_DEFINED: bool = true;

    fn get_security(&self, _file_context: FileCtx) -> Result<PSecurityDescriptor, NTSTATUS> {
        Ok(self.core.security.as_ptr())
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
            if !file_context.is_dir {
                return Err(STATUS_NOT_A_DIRECTORY);
            }
            let path = file_context.current_path();
            let mut children = self.core.block(self.core.dav.list(&path))?;
            children.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.name.cmp(&b.name))
            });

            let mut list: Vec<(String, FileInfo)> = Vec::new();
            let is_root = path == "/";
            if !is_root {
                let self_info = file_context.inner.lock().unwrap().info;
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
            if !file_context.is_dir {
                return Err(STATUS_NOT_A_DIRECTORY);
            }
            let name = u16_to_string(file_name);
            if name.is_empty() || name.contains(['\\', '/']) {
                return Err(STATUS_OBJECT_NAME_INVALID);
            }
            let path = file_context.current_path();
            let children = self.core.block(self.core.dav.list(&path))?;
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
            if file_context.is_dir {
                let children = self.core.block(self.core.dav.list(&vpath))?;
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

fn write_at(content: &mut Vec<u8>, offset: u64, buffer: &[u8]) -> usize {
    if buffer.is_empty() {
        return 0;
    }
    let offset = offset as usize;
    let end = offset.saturating_add(buffer.len());
    if end > content.len() {
        content.resize(end, 0);
    }
    content[offset..end].copy_from_slice(buffer);
    buffer.len()
}

// ---------------------------------------------------------------------------
// 挂载入口
// ---------------------------------------------------------------------------

/// 初始化 WinFsp、创建并启动文件系统（在调用线程启动 dispatcher 后立即返回）。
pub fn start_filesystem(core: Arc<FsCore>, drive: &str) -> Result<FileSystem, String> {
    winfsp_wrs::init().map_err(|e| format!("加载 WinFsp 失败（请确认已安装 WinFsp）：{e}"))?;

    let mut vp = VolumeParams::default();
    vp.set_sector_size(4096)
        .set_sectors_per_allocation_unit(1)
        .set_max_component_length(255)
        .set_volume_creation_time(now_filetime())
        .set_volume_serial_number(0x5348_4152)
        .set_file_info_timeout(1000)
        .set_case_sensitive_search(false)
        .set_case_preserved_names(true)
        .set_unicode_on_disk(true)
        .set_persistent_acls(true)
        .set_post_cleanup_when_modified_only(true)
        .set_file_system_name(u16cstr!("ShareFS"))
        .map_err(|_| "设置文件系统名称失败".to_string())?
        .set_prefix(u16cstr!(""))
        .map_err(|_| "设置卷前缀失败".to_string())?;

    let params = Params {
        volume_params: vp,
        ..Default::default()
    };
    let mountpoint =
        U16CString::from_str(drive).map_err(|_| format!("盘符格式无效：{drive}"))?;
    let fs = FileSystem::start(params, Some(mountpoint.as_ucstr()), ShareFs { core })
        .map_err(|st| {
            format!(
                "启动 WinFsp 文件系统失败（NTSTATUS=0x{:08X}，盘符 {drive} 可能已被占用或权限不足）",
                st as u32
            )
        })?;
    Ok(fs)
}
