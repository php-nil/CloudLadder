//! 文件系统核心：WebDAV 对接、元数据/块缓存协调与写回上传（无 WinFsp 回调逻辑）。

use super::block::{FileContent, BLOCK_SIZE};
use super::convert::join_vpath;
use crate::cache::{BlockCache, MetaCache};
use crate::config::Config;
use crate::log_line;
use crate::vpath::{basename_of, parent_of};
use crate::webdav::{DavClient, DavEntry};
use std::future::Future;
use std::sync::Mutex;
use std::time::SystemTime;
use winfsp_wrs::{
    u16cstr, PSecurityDescriptor, SecurityDescriptor, NTSTATUS, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_UNEXPECTED_IO_ERROR,
};

/// 大文件分块上传分片大小（须为服务端允许的 64 KiB–64 MiB 且为块大小整数倍）。
pub(super) const UPLOAD_CHUNK_SIZE: u64 = 8 * 1024 * 1024;
/// 超过该大小走 `/.cld/api/uploads` 分块会话，否则单次原子 `PUT`。
const CHUNKED_UPLOAD_THRESHOLD: u64 = UPLOAD_CHUNK_SIZE;

pub struct FsCore {
    dav: DavClient,
    rt: tokio::runtime::Handle,
    security: SecurityDescriptor,
    /// PROPFIND 结果 TTL 缓存（stat/list）
    meta: Mutex<MetaCache>,
    /// Range GET 分块结果 LRU 缓存
    content: Mutex<BlockCache>,
}

impl FsCore {
    pub fn new(rt: tokio::runtime::Handle, cfg: &Config) -> Result<Self, String> {
        let dav = DavClient::new(&cfg.normalized_server(), &cfg.username, &cfg.password())?;
        let security = SecurityDescriptor::from_wstr(u16cstr!(
            "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)"
        ))
        .map_err(|e| format!("初始化安全描述符失败：{e}"))?;
        Ok(Self {
            dav,
            rt,
            security,
            meta: Mutex::new(MetaCache::new(
                crate::cache::META_TTL,
                crate::cache::META_TTL,
            )),
            content: Mutex::new(BlockCache::new(
                crate::cache::CONTENT_TTL,
                crate::cache::CONTENT_TOTAL_MAX,
            )),
        })
    }

    pub(super) fn security_descriptor(&self) -> PSecurityDescriptor {
        self.security.as_ptr()
    }

    fn block<F: Future>(&self, fut: F) -> F::Output {
        self.rt.block_on(fut)
    }

    fn invalidate_path(&self, vpath: &str) {
        self.meta.lock().unwrap().invalidate(vpath);
        self.content.lock().unwrap().invalidate(vpath);
    }

    /// stat（带 TTL 缓存）。缓存失效策略见 `cache.rs` 模块注释。
    pub(super) fn stat(&self, vpath: &str) -> Result<DavEntry, NTSTATUS> {
        if vpath == "/" {
            return Ok(DavEntry {
                name: String::new(),
                is_dir: true,
                size: 0,
                mtime: Some(SystemTime::now()),
            });
        }
        if let Some(e) = self.meta.lock().unwrap().stat_get(vpath) {
            return Ok(e);
        }
        let e = self.block(self.dav.stat(vpath))?;
        self.meta.lock().unwrap().stat_put(vpath, e.clone());
        Ok(e)
    }

    /// 列目录（带 TTL 缓存）。
    pub(super) fn list(&self, dir_vpath: &str) -> Result<Vec<DavEntry>, NTSTATUS> {
        if let Some(v) = self.meta.lock().unwrap().list_get(dir_vpath) {
            return Ok(v);
        }
        let v = self.block(self.dav.list(dir_vpath))?;
        self.meta.lock().unwrap().list_put(dir_vpath, v.clone());
        Ok(v)
    }

    // ---- 变更包装（成功后失效相关缓存条目） ----

    pub(super) fn dav_put(&self, vpath: &str, data: &[u8]) -> Result<(), NTSTATUS> {
        let r = self.block(self.dav.put(vpath, data));
        if r.is_ok() {
            self.invalidate_path(vpath);
        }
        r
    }

    pub(super) fn dav_mkcol(&self, vpath: &str) -> Result<(), NTSTATUS> {
        let r = self.block(self.dav.mkcol(vpath));
        if r.is_ok() {
            self.meta.lock().unwrap().invalidate(vpath);
        }
        r
    }

    pub(super) fn dav_delete(&self, vpath: &str) -> Result<(), NTSTATUS> {
        let r = self.block(self.dav.delete(vpath));
        if r.is_ok() {
            self.invalidate_path(vpath);
        }
        r
    }

    pub(super) fn dav_mv(&self, from: &str, to: &str, overwrite: bool) -> Result<(), NTSTATUS> {
        let r = self.block(self.dav.mv(from, to, overwrite));
        if r.is_ok() {
            self.invalidate_path(from);
            self.invalidate_path(to);
        }
        r
    }

    /// 读取远端文件的单个块（优先命中共享块缓存，未命中走 HTTP Range GET）。
    pub(super) fn fetch_block(
        &self,
        vpath: &str,
        idx: u64,
        remote_len: usize,
    ) -> Result<Vec<u8>, NTSTATUS> {
        if remote_len == 0 {
            return Ok(Vec::new());
        }
        if let Some(data) = self.content.lock().unwrap().get(vpath, idx) {
            if data.len() >= remote_len {
                return Ok(data[..remote_len].to_vec());
            }
        }
        let start = idx.saturating_mul(BLOCK_SIZE);
        let end = start + remote_len as u64 - 1;
        let data = self.block(self.dav.get_range(vpath, start, end))?;
        if data.len() < remote_len {
            return Err(STATUS_UNEXPECTED_IO_ERROR);
        }
        let data = if data.len() > remote_len {
            data[..remote_len].to_vec()
        } else {
            data
        };
        self.content
            .lock()
            .unwrap()
            .put(vpath, idx, data.clone());
        Ok(data)
    }

    /// 把句柄的块级工作副本写回服务端：
    /// - ≤ 8 MiB：组装后单次 `PUT`（服务端原子替换）；
    /// - > 8 MiB：`/.cld/api/uploads` 分块上传（每片最多 8 MiB），完成后服务端原子合并。
    pub(super) fn upload_content(
        &self,
        vpath: &str,
        content: &mut FileContent,
    ) -> Result<(), NTSTATUS> {
        let total = content.len();
        let mut fetch = |idx: u64, remote_len: usize| self.fetch_block(vpath, idx, remote_len);
        if total <= CHUNKED_UPLOAD_THRESHOLD {
            let mut buf = vec![0u8; total as usize];
            content.read_exact_at(0, &mut buf, &mut fetch)?;
            return self.dav_put(vpath, &buf);
        }

        let (id, chunk_size) =
            self.block(self.dav.upload_create(vpath, total, UPLOAD_CHUNK_SIZE))?;
        let chunk_size = chunk_size.max(1);
        let count = (total + chunk_size - 1) / chunk_size;
        for idx in 0..count {
            let offset = idx * chunk_size;
            let len = (total - offset).min(chunk_size) as usize;
            let mut buf = vec![0u8; len];
            if let Err(e) = content.read_exact_at(offset, &mut buf, &mut fetch) {
                self.block(self.dav.upload_abort(&id));
                return Err(e);
            }
            if let Err(e) = self.block(self.dav.upload_chunk(&id, idx, &buf)) {
                log_line(format!(
                    "分块上传失败 {vpath} 分片 {idx}/{count}：0x{:08X}",
                    e as u32
                ));
                self.block(self.dav.upload_abort(&id));
                return Err(e);
            }
        }
        if let Err(e) = self.block(self.dav.upload_complete(&id)) {
            log_line(format!("合并分块失败 {vpath}：0x{:08X}", e as u32));
            self.block(self.dav.upload_abort(&id));
            return Err(e);
        }
        self.invalidate_path(vpath);
        Ok(())
    }

    /// 先按精确路径查找；404 时列父目录做大小写不敏感匹配（Windows 语义）。
    pub(super) fn resolve(&self, vpath: &str) -> Result<(String, DavEntry), NTSTATUS> {
        match self.stat(vpath) {
            Ok(e) => Ok((vpath.to_string(), e)),
            Err(STATUS_OBJECT_NAME_NOT_FOUND) if vpath != "/" => {
                let parent = parent_of(vpath);
                let want = basename_of(vpath).to_lowercase();
                let children = self.list(parent)?;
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
