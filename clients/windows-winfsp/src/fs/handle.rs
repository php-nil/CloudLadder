//! 文件句柄：每个打开的文件/目录的本地状态与块级读写/写回操作（WinFsp 类型仅限 FileInfo/属性）。

use super::block::FileContent;
use super::convert::{align_up, now_filetime};
use super::core::FsCore;
use std::sync::{Arc, Mutex};
use winfsp_wrs::{
    FileAttributes, FileInfo, WriteMode, NTSTATUS, STATUS_UNEXPECTED_IO_ERROR,
};

struct Inner {
    /// 当前虚拟路径（改名后更新）
    path: String,
    info: FileInfo,
    /// 文件内容工作副本（目录为 None）
    content: Option<FileContent>,
}

pub struct FileHandle {
    is_dir: bool,
    inner: Mutex<Inner>,
}

pub(super) type FileCtx = Arc<FileHandle>;

impl FileHandle {
    pub(super) fn directory(path: String, info: FileInfo) -> Self {
        Self {
            is_dir: true,
            inner: Mutex::new(Inner { path, info, content: None }),
        }
    }

    pub(super) fn file(path: String, info: FileInfo, content: FileContent) -> Self {
        Self {
            is_dir: false,
            inner: Mutex::new(Inner {
                path,
                info,
                content: Some(content),
            }),
        }
    }

    pub(super) fn is_dir(&self) -> bool {
        self.is_dir
    }

    pub(super) fn current_path(&self) -> String {
        self.inner.lock().unwrap().path.clone()
    }

    pub(super) fn file_info(&self) -> FileInfo {
        self.inner.lock().unwrap().info
    }

    /// 读取（按块懒加载；目录与 EOF 语义由回调层处理）。
    pub(super) fn read(
        &self,
        core: &FsCore,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, NTSTATUS> {
        let mut inner = self.inner.lock().unwrap();
        let path = inner.path.clone();
        let content = inner.content.as_mut().ok_or(STATUS_UNEXPECTED_IO_ERROR)?;
        let mut fetch = |idx: u64, remote_len: usize| core.fetch_block(&path, idx, remote_len);
        content.read_at(offset, buffer, &mut fetch)
    }

    /// 写入（Normal / WriteToEOF / ConstrainedIO）。
    pub(super) fn write(
        &self,
        core: &FsCore,
        buffer: &[u8],
        mode: WriteMode,
    ) -> Result<(usize, FileInfo), NTSTATUS> {
        let mut inner = self.inner.lock().unwrap();
        let path = inner.path.clone();
        let (written, new_len) = {
            let content = inner.content.as_mut().ok_or(STATUS_UNEXPECTED_IO_ERROR)?;
            let mut fetch = |idx: u64, remote_len: usize| core.fetch_block(&path, idx, remote_len);
            let cur_len = content.len();
            let written = match mode {
                WriteMode::Normal { offset } => content.write_at(offset, buffer, &mut fetch)?,
                WriteMode::WriteToEOF => content.write_at(cur_len, buffer, &mut fetch)?,
                WriteMode::ConstrainedIO { offset } => {
                    if offset >= cur_len || buffer.is_empty() {
                        0
                    } else {
                        let n = (cur_len - offset).min(buffer.len() as u64) as usize;
                        content.write_at(offset, &buffer[..n], &mut fetch)?
                    }
                }
            };
            (written, content.len())
        };
        if written > 0 {
            let now = now_filetime();
            inner
                .info
                .set_file_size(new_len)
                .set_allocation_size(align_up(new_len))
                .set_last_write_time(now)
                .set_change_time(now);
        }
        Ok((written, inner.info))
    }

    /// 覆盖写前截断为空并重置工作副本。
    pub(super) fn overwrite(
        &self,
        file_attributes: FileAttributes,
        replace_file_attributes: bool,
        allocation_size: u64,
    ) -> Result<FileInfo, NTSTATUS> {
        let mut inner = self.inner.lock().unwrap();
        let mut attrs = file_attributes | FileAttributes::ARCHIVE;
        if !replace_file_attributes {
            attrs = attrs | inner.info.file_attributes();
        }
        inner.info.set_file_attributes(attrs);
        inner
            .content
            .as_mut()
            .ok_or(STATUS_UNEXPECTED_IO_ERROR)?
            .reset_empty();
        let now = now_filetime();
        inner
            .info
            .set_file_size(0)
            .set_allocation_size(align_up(allocation_size))
            .set_last_access_time(now)
            .set_last_write_time(now)
            .set_change_time(now);
        Ok(inner.info)
    }

    pub(super) fn set_basic_info(
        &self,
        file_attributes: FileAttributes,
        creation_time: u64,
        last_access_time: u64,
        last_write_time: u64,
        change_time: u64,
    ) -> Result<FileInfo, NTSTATUS> {
        let mut inner = self.inner.lock().unwrap();
        if !file_attributes.is(FileAttributes::INVALID) {
            let attrs = if self.is_dir {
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
    }

    /// 调整大小/分配大小；仅当逻辑长度实际变化时标记为待写回。
    pub(super) fn set_file_size(
        &self,
        new_size: u64,
        set_allocation_size: bool,
    ) -> Result<FileInfo, NTSTATUS> {
        let mut inner = self.inner.lock().unwrap();
        let (size_after, alloc_after) = {
            let content = inner.content.as_mut().ok_or(STATUS_UNEXPECTED_IO_ERROR)?;
            if set_allocation_size {
                if new_size < content.len() {
                    content.resize(new_size)?;
                }
                (content.len(), align_up(new_size))
            } else {
                content.resize(new_size)?;
                (content.len(), align_up(new_size))
            }
        };
        let now = now_filetime();
        inner
            .info
            .set_file_size(size_after)
            .set_allocation_size(alloc_after)
            .set_last_write_time(now)
            .set_change_time(now);
        Ok(inner.info)
    }

    /// 改名成功后同步句柄路径并刷新时间。
    pub(super) fn rename_to(&self, old: &str, new: &str) {
        let mut inner = self.inner.lock().unwrap();
        if inner.path == old {
            inner.path = new.to_string();
        }
        let now = now_filetime();
        inner
            .info
            .set_last_write_time(now)
            .set_change_time(now);
    }

    /// 脏内容写回服务端；无修改时直接返回。
    pub(super) fn flush(&self, core: &FsCore) -> Result<(), NTSTATUS> {
        let mut inner = self.inner.lock().unwrap();
        let path = inner.path.clone();
        let Some(content) = inner.content.as_mut() else {
            return Ok(());
        };
        if !content.is_dirty() {
            return Ok(());
        }
        core.upload_content(&path, content)?;
        content.commit();
        Ok(())
    }

    /// 删除成功后丢弃本地工作副本。
    pub(super) fn discard_content(&self) {
        self.inner.lock().unwrap().content = None;
    }
}
