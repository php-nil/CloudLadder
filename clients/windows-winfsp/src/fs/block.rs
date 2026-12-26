//! 块级文件工作副本（M3 流式/块级缓存）：
//! - 文件按固定 `BLOCK_SIZE` 分块，读取时按需通过 Range GET 拉取远端块，不再整文件载入内存；
//! - 写入只把被修改的块标记为脏并落到本地 spool 临时文件（`%LOCALAPPDATA%\cld\tmp`），
//!   未修改块在写回时再回读；内存占用与块大小/上传分片成正比，与文件总大小无关；
//! - 写回成功后调用 [`FileContent::commit`] 清理 spool 并更新远端基准大小；
//! - 截断（shrink）会同步下调 `base_len`，保证之后再扩展出的区域按零填充，而不会回读到远端旧数据。

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use winfsp_wrs::{
    NTSTATUS, STATUS_END_OF_FILE, STATUS_INVALID_PARAMETER, STATUS_UNEXPECTED_IO_ERROR,
};

/// 块大小（1 MiB，同时整除服务端默认 8 MiB 上传分片）。
pub(super) const BLOCK_SIZE: u64 = 1024 * 1024;

static SPOOL_SEQ: AtomicU64 = AtomicU64::new(0);

fn io_err(_: std::io::Error) -> NTSTATUS {
    STATUS_UNEXPECTED_IO_ERROR
}

/// 单个句柄的本地写暂存文件；Drop 时先关闭句柄再删除（Windows 不允许删除仍打开的文件）。
struct Spool {
    file: Option<File>,
    path: PathBuf,
}

impl Spool {
    fn create(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let seq = SPOOL_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("write-{}-{seq}.spool", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            file: Some(file),
            path,
        })
    }

    fn file(&mut self) -> &mut File {
        self.file.as_mut().expect("spool file open")
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        let file = self.file();
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(data)
    }

    /// 读取区间；暂存文件未覆盖到的部分按 0 填充（稀疏写入的空洞语义）。
    fn read_fill(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let file = self.file();
        file.seek(SeekFrom::Start(offset))?;
        let mut filled = 0;
        while filled < buf.len() {
            let n = file.read(&mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled < buf.len() {
            buf[filled..].fill(0);
        }
        Ok(())
    }

    fn len(&self) -> u64 {
        self.file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        self.file().set_len(len)
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        // 先释放文件句柄，否则 Windows 上 remove_file 会失败并遗留临时文件
        self.file.take();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 拉取远端块：`(块号, 期望长度) -> 远端块字节`。
type FetchBlock<'a> = &'a mut dyn FnMut(u64, usize) -> Result<Vec<u8>, NTSTATUS>;

pub(super) struct FileContent {
    /// 远端基准大小（打开时或上次成功写回后）
    base_len: u64,
    /// 当前逻辑大小
    len: u64,
    /// 是否存在未写回的修改
    dirty: bool,
    /// 已修改、尚未写回的块号集合
    dirty_blocks: BTreeSet<u64>,
    /// 脏数据暂存文件（仅在首次写入时创建）
    spool: Option<Spool>,
    spool_dir: PathBuf,
}

impl FileContent {
    pub(super) fn new(len: u64) -> Self {
        Self::with_spool_dir(len, crate::config::data_dir().join("tmp"))
    }

    fn with_spool_dir(len: u64, spool_dir: PathBuf) -> Self {
        Self {
            base_len: len,
            len,
            dirty: false,
            dirty_blocks: BTreeSet::new(),
            spool: None,
            spool_dir,
        }
    }

    pub(super) fn len(&self) -> u64 {
        self.len
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    fn ensure_spool(&mut self) -> Result<&mut Spool, NTSTATUS> {
        if self.spool.is_none() {
            self.spool = Some(Spool::create(&self.spool_dir).map_err(io_err)?);
        }
        Ok(self.spool.as_mut().expect("spool created"))
    }

    /// 把 `[offset, offset + out.len())` 读出并填满 `out`（调用方保证不越过逻辑长度）。
    fn copy_out(
        &mut self,
        offset: u64,
        out: &mut [u8],
        fetch: FetchBlock<'_>,
    ) -> Result<(), NTSTATUS> {
        let end = offset + out.len() as u64;
        let mut pos = offset;
        let mut filled = 0usize;
        while pos < end {
            let idx = pos / BLOCK_SIZE;
            let block_start = idx * BLOCK_SIZE;
            let seg_end = end.min(block_start + BLOCK_SIZE);
            let seg_len = (seg_end - pos) as usize;
            if self.dirty_blocks.contains(&idx) {
                let spool = self.spool.as_mut().ok_or(STATUS_UNEXPECTED_IO_ERROR)?;
                spool
                    .read_fill(pos, &mut out[filled..filled + seg_len])
                    .map_err(io_err)?;
            } else {
                let remote_valid = self
                    .base_len
                    .saturating_sub(block_start)
                    .min(BLOCK_SIZE) as usize;
                let within = (pos - block_start) as usize;
                if within >= remote_valid {
                    out[filled..filled + seg_len].fill(0);
                } else {
                    let copy = seg_len.min(remote_valid - within);
                    let data = fetch(idx, remote_valid)?;
                    if data.len() < remote_valid {
                        return Err(STATUS_UNEXPECTED_IO_ERROR);
                    }
                    out[filled..filled + copy]
                        .copy_from_slice(&data[within..within + copy]);
                    if copy < seg_len {
                        out[filled + copy..filled + seg_len].fill(0);
                    }
                }
            }
            filled += seg_len;
            pos = seg_end;
        }
        Ok(())
    }

    /// WinFsp `read` 语义：越过/等于当前长度返回 `STATUS_END_OF_FILE`。
    pub(super) fn read_at(
        &mut self,
        offset: u64,
        out: &mut [u8],
        fetch: FetchBlock<'_>,
    ) -> Result<usize, NTSTATUS> {
        if offset >= self.len {
            return Err(STATUS_END_OF_FILE);
        }
        if out.is_empty() {
            return Ok(0);
        }
        let n = (self.len - offset).min(out.len() as u64) as usize;
        self.copy_out(offset, &mut out[..n], fetch)?;
        Ok(n)
    }

    /// 写回/组装分片时按已知区间读取，要求区间完整位于逻辑长度内。
    pub(super) fn read_exact_at(
        &mut self,
        offset: u64,
        out: &mut [u8],
        fetch: FetchBlock<'_>,
    ) -> Result<(), NTSTATUS> {
        let end = offset
            .checked_add(out.len() as u64)
            .ok_or(STATUS_INVALID_PARAMETER)?;
        if end > self.len {
            return Err(STATUS_INVALID_PARAMETER);
        }
        self.copy_out(offset, out, fetch)
    }

    /// 写入一段字节（必要时扩展逻辑长度）；仅被部分覆盖的旧块会先回读远端旧内容。
    pub(super) fn write_at(
        &mut self,
        offset: u64,
        data: &[u8],
        fetch: FetchBlock<'_>,
    ) -> Result<usize, NTSTATUS> {
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(STATUS_INVALID_PARAMETER)?;
        if end > self.len {
            self.len = end;
        }
        let mut pos = offset;
        let mut src = 0usize;
        while pos < end {
            let idx = pos / BLOCK_SIZE;
            let block_start = idx * BLOCK_SIZE;
            let seg_end = end.min(block_start + BLOCK_SIZE);
            let seg_len = (seg_end - pos) as usize;
            if !self.dirty_blocks.contains(&idx) {
                let old_valid = self
                    .base_len
                    .saturating_sub(block_start)
                    .min(BLOCK_SIZE) as usize;
                let w_start = (pos - block_start) as usize;
                let w_end = w_start + seg_len;
                if old_valid > 0 && (w_start > 0 || w_end < old_valid) {
                    let old = fetch(idx, old_valid)?;
                    if old.len() < old_valid {
                        return Err(STATUS_UNEXPECTED_IO_ERROR);
                    }
                    self.ensure_spool()?
                        .write_at(block_start, &old[..old_valid])
                        .map_err(io_err)?;
                }
                self.dirty_blocks.insert(idx);
            }
            self.ensure_spool()?
                .write_at(pos, &data[src..src + seg_len])
                .map_err(io_err)?;
            pos = seg_end;
            src += seg_len;
        }
        self.dirty = true;
        Ok(data.len())
    }

    /// 调整逻辑大小（`set_file_size`）：缩小时同步下调远端基准并裁剪脏块；
    /// 扩展出的区域按零填充。
    pub(super) fn resize(&mut self, new_len: u64) -> Result<(), NTSTATUS> {
        if new_len == self.len {
            return Ok(());
        }
        if new_len < self.len {
            self.base_len = self.base_len.min(new_len);
            self.dirty_blocks
                .retain(|&idx| idx * BLOCK_SIZE < new_len);
            if let Some(spool) = self.spool.as_mut() {
                if spool.len() > new_len {
                    spool.truncate(new_len).map_err(io_err)?;
                }
            }
        }
        self.len = new_len;
        self.dirty = true;
        Ok(())
    }

    /// 覆盖写前清空（`overwrite`）：丢弃全部块与暂存内容，标记待写回空文件。
    pub(super) fn reset_empty(&mut self) {
        self.base_len = 0;
        self.len = 0;
        self.dirty = true;
        self.dirty_blocks.clear();
        self.spool = None;
    }

    /// 写回成功后提交：远端基准更新为当前长度并释放暂存文件。
    pub(super) fn commit(&mut self) {
        self.base_len = self.len;
        self.dirty = false;
        self.dirty_blocks.clear();
        self.spool = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "cld-block-test-{}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> PathBuf {
            self.0.clone()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn remote_pattern(idx: u64, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((idx as usize * 31 + i) % 251) as u8)
            .collect()
    }

    #[test]
    fn read_fetches_only_needed_blocks() {
        use std::cell::RefCell;
        let dir = TempDir::new("read");
        let size = 2 * BLOCK_SIZE + 50;
        let mut c = FileContent::with_spool_dir(size, dir.path());
        let calls = RefCell::new(Vec::new());
        {
            let mut fetch = |idx: u64, len: usize| {
                calls.borrow_mut().push((idx, len));
                Ok(remote_pattern(idx, len))
            };
            let mut buf = [0u8; 16];
            let n = c.read_at(BLOCK_SIZE + 10, &mut buf, &mut fetch).unwrap();
            assert_eq!(n, 16);
            assert_eq!(*calls.borrow(), vec![(1, BLOCK_SIZE as usize)]);
            let full = remote_pattern(1, BLOCK_SIZE as usize);
            assert_eq!(&buf[..], &full[10..26]);

            // 读取越过文件末尾时截断到 EOF
            let mut tail = [0u8; 64];
            assert_eq!(c.read_at(size - 10, &mut tail, &mut fetch).unwrap(), 10);
            let last = remote_pattern(2, 50);
            assert_eq!(&tail[..10], &last[40..50]);
            assert_eq!(c.read_at(size, &mut tail, &mut fetch), Err(STATUS_END_OF_FILE));
        }
    }

    #[test]
    fn partial_write_preserves_remote_prefix_and_suffix() {
        use std::cell::RefCell;
        let dir = TempDir::new("partial");
        let size = 2 * BLOCK_SIZE + 50;
        let mut c = FileContent::with_spool_dir(size, dir.path());
        let calls = RefCell::new(Vec::new());
        {
            let mut fetch = |idx: u64, len: usize| {
                calls.borrow_mut().push(idx);
                Ok(remote_pattern(idx, len))
            };
            c.write_at(100, b"hello", &mut fetch).unwrap();
            assert_eq!(*calls.borrow(), vec![0]);
            assert!(c.is_dirty());
            assert!(c.dirty_blocks.contains(&0));

            let orig = remote_pattern(0, BLOCK_SIZE as usize);
            let mut buf = [0u8; 20];
            c.read_at(95, &mut buf, &mut fetch).unwrap();
            assert_eq!(&buf[..5], &orig[95..100]);
            assert_eq!(&buf[5..10], b"hello");
            assert_eq!(&buf[10..], &orig[105..115]);
        }
    }

    #[test]
    fn full_block_write_skips_remote_read() {
        use std::cell::RefCell;
        let dir = TempDir::new("full");
        let mut c = FileContent::with_spool_dir(2 * BLOCK_SIZE, dir.path());
        let calls = RefCell::new(Vec::new());
        {
            let mut fetch = |idx: u64, len: usize| {
                calls.borrow_mut().push(idx);
                Ok(remote_pattern(idx, len))
            };
            let data = vec![7u8; BLOCK_SIZE as usize];
            c.write_at(0, &data, &mut fetch).unwrap();
            assert!(calls.borrow().is_empty());

            let mut buf = [0u8; 4];
            c.read_at(BLOCK_SIZE - 4, &mut buf, &mut fetch).unwrap();
            assert_eq!(buf, [7, 7, 7, 7]);
            // 块 1 仍未修改，读取时才回源（保持块 1 原样）
            let mut b1 = [0u8; 4];
            c.read_at(BLOCK_SIZE, &mut b1, &mut fetch).unwrap();
            assert_eq!(*calls.borrow(), vec![1]);
            let orig = remote_pattern(1, BLOCK_SIZE as usize);
            assert_eq!(&b1[..], &orig[..4]);
        }
    }

    #[test]
    fn extend_zeros_and_shrink_then_grow() {
        let dir = TempDir::new("resize");
        let mut c = FileContent::with_spool_dir(100, dir.path());
        let orig = remote_pattern(0, 100);
        let mut fetch = |idx: u64, len: usize| Ok(remote_pattern(idx, len));

        // 扩展区域读取为 0，且不触发远端拉取
        c.resize(3000).unwrap();
        let mut buf = vec![0xFFu8; 20];
        c.read_at(1500, &mut buf, &mut fetch).unwrap();
        assert!(buf.iter().all(|b| *b == 0));

        // 原 0..100 内容保持可读
        let mut b0 = vec![0u8; 100];
        c.read_at(0, &mut b0, &mut fetch).unwrap();
        assert_eq!(b0, orig);
        assert_eq!(c.base_len, 100);

        // 截断后再扩展：不能回读到远端旧数据，而是 0
        c.resize(50).unwrap();
        assert_eq!(c.base_len, 50);
        c.resize(200).unwrap();
        let mut bz = vec![0xFFu8; 100];
        c.read_at(50, &mut bz, &mut fetch).unwrap();
        assert!(bz.iter().all(|b| *b == 0));
    }

    #[test]
    fn overwrite_resets_and_sparse_write_zero_fills() {
        let dir = TempDir::new("overwrite");
        let mut c = FileContent::with_spool_dir(4096, dir.path());
        let mut fetch = |idx: u64, len: usize| Ok(remote_pattern(idx, len));
        c.write_at(0, b"old", &mut fetch).unwrap();
        assert!(c.is_dirty());
        c.reset_empty();
        assert_eq!(c.len(), 0);
        assert!(c.is_dirty());
        assert!(c.dirty_blocks.is_empty());

        c.write_at(10, b"x", &mut fetch).unwrap();
        assert_eq!(c.len(), 11);
        let mut buf = vec![0xFFu8; 11];
        c.read_at(0, &mut buf, &mut fetch).unwrap();
        assert_eq!(&buf[..10], &[0u8; 10]);
        assert_eq!(buf[10], b'x');
    }

    #[test]
    fn read_exact_at_bounds_and_commit_cleanup() {
        let dir = TempDir::new("commit");
        {
            let mut c = FileContent::with_spool_dir(10, dir.path());
            let mut fetch = |_: u64, len: usize| Ok(vec![0u8; len]);
            c.write_at(0, b"abc", &mut fetch).unwrap();
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
            let mut out = [0u8; 10];
            c.read_exact_at(0, &mut out, &mut fetch).unwrap();
            assert_eq!(&out[..3], b"abc");
            assert_eq!(&out[3..], &[0u8; 7]);
            assert_eq!(c.read_exact_at(5, &mut [0u8; 6], &mut fetch), Err(STATUS_INVALID_PARAMETER));

            c.commit();
            assert!(!c.is_dirty());
            assert!(c.dirty_blocks.is_empty());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
