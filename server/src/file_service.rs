//! M2 共享文件服务层。
//!
//! WebDAV（`dav.rs`）与 `/__api__/files/*`（`api.rs`）两条入口统一经本模块落盘：
//! - **原子写入**：先写同目录临时文件 `.cld-tmp-<uuid>`，完成后改名覆盖目标；
//!   写入失败只清理临时文件，不破坏原文件、不留下半截文件。临时文件不参与目录列举，
//!   请求路径也拒绝该保留前缀。
//! - **统一变更出口**：删除 / 重命名 / 建目录都走这里，后续 M2-#1 的回收站与历史版本
//!   只改本模块即可让两个入口同时生效。
//! - **路径解析与鉴权不在这里**：仍由入口（`server.rs` / `api.rs` / `auth.rs`）完成，
//!   这里只接收已授权的文件系统路径。
//!
//! M2 数据落在 `data-dir`（`data_layout.rs`）下的 `versions/`、`recycle/`、`uploads/`，
//! 与共享目录物理隔离；`store` 与 `retention` 为 M2-#1（版本/回收站）预留。

use crate::args::RetentionSettings;
use crate::store::Store;

use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use tokio::fs;
use tokio::io::{AsyncRead, AsyncWriteExt};

/// 原子写入临时文件前缀（保留名，拒绝通过 HTTP 路径直接访问）。
pub const TEMP_FILE_PREFIX: &str = ".cld-tmp-";

/// 是否为内部临时文件名（目录列举时隐藏，请求路径拒绝）。
pub fn is_temp_file_name(name: &str) -> bool {
    name.starts_with(TEMP_FILE_PREFIX)
}

#[derive(Clone)]
pub struct FileService {
    #[allow(dead_code)] // M2-#1 起版本/回收站元数据写入用
    store: Store,
    #[allow(dead_code)] // M2-#1 起回收站/版本内容落盘用
    data_dir: PathBuf,
    #[allow(dead_code)] // M2-#1 起按保留策略清理版本/回收站用
    retention: RetentionSettings,
}

impl FileService {
    pub fn new(store: Store, data_dir: PathBuf, retention: RetentionSettings) -> Self {
        Self { store, data_dir, retention }
    }

    /// M2 数据目录（回收站 / 版本 / 上传会话的落盘根）。
    #[allow(dead_code)]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// 回收站与历史版本保留策略。
    #[allow(dead_code)]
    pub fn retention(&self) -> &RetentionSettings {
        &self.retention
    }

    /// 创建目标文件的暂存写入器；`finish()` 原子改名到目标路径，`abort()` 放弃。
    /// 父目录不存在时自动创建（与原先 `ensure_path_parent` 行为一致）。
    pub async fn begin_write(&self, dest: &Path) -> Result<StagedWrite> {
        let parent = dest
            .parent()
            .ok_or_else(|| anyhow!("无效的目标路径: {}", dest.display()))?;
        if fs::symlink_metadata(parent).await.is_err() {
            fs::create_dir_all(parent).await?;
        }
        let tmp = parent.join(format!(
            "{TEMP_FILE_PREFIX}{}",
            uuid::Uuid::new_v4().simple()
        ));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .await
            .with_context(|| format!("创建临时文件失败: {}", tmp.display()))?;
        Ok(StagedWrite {
            tmp,
            dest: dest.to_path_buf(),
            file: Some(file),
        })
    }

    /// 删除文件或目录（统一删除出口；M2-#1 在此接入回收站）。
    pub async fn remove_entry(&self, path: &Path, is_dir: bool) -> Result<()> {
        if is_dir {
            fs::remove_dir_all(path).await?;
        } else {
            fs::remove_file(path).await?;
        }
        Ok(())
    }

    /// 重命名 / 移动（统一移动出口；后续版本与变更日志在此接入）。
    pub async fn rename_entry(&self, from: &Path, to: &Path) -> Result<()> {
        fs::rename(from, to).await?;
        Ok(())
    }

    /// 建目录（统一目录创建出口）。
    pub async fn create_dir(&self, path: &Path) -> Result<()> {
        fs::create_dir_all(path).await?;
        Ok(())
    }
}

/// 暂存写入器：内容先落到同目录 `.cld-tmp-<uuid>`，提交时改名覆盖目标。
/// 未提交即丢弃（含提前 `?` 返回）时由 `Drop` 兜底清理临时文件。
pub struct StagedWrite {
    tmp: PathBuf,
    dest: PathBuf,
    file: Option<fs::File>,
}

impl StagedWrite {
    /// 追加写入一段数据。
    pub async fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.write_all(buf).await,
            None => Err(std::io::Error::other("暂存文件已关闭")),
        }
    }

    /// 从异步读取器流式拷贝全部内容（WebDAV PUT 用）。
    pub async fn copy_from<R: AsyncRead + Unpin>(&mut self, reader: &mut R) -> std::io::Result<u64> {
        match self.file.as_mut() {
            Some(f) => tokio::io::copy(reader, f).await,
            None => Err(std::io::Error::other("暂存文件已关闭")),
        }
    }

    /// 提交：刷新并关闭句柄，原子改名到目标路径。
    pub async fn finish(mut self) -> Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush().await?;
            drop(file);
        }
        fs::rename(&self.tmp, &self.dest)
            .await
            .with_context(|| format!("写入目标失败: {}", self.dest.display()))?;
        // 已改名，Drop 不再清理任何文件。
        self.tmp = PathBuf::new();
        Ok(())
    }

    /// 放弃写入：关闭句柄并删除临时文件，目标路径保持原样。
    pub async fn abort(mut self) {
        self.file.take();
        if !self.tmp.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.tmp).await;
            self.tmp = PathBuf::new();
        }
    }
}

impl Drop for StagedWrite {
    fn drop(&mut self) {
        self.file.take();
        if !self.tmp.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn service() -> (FileService, PathBuf) {
        let dir = std::env::temp_dir().join(format!("cld-filesvc-{}", uuid::Uuid::new_v4()));
        let data = dir.join("cld-data");
        std::fs::create_dir_all(&data).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();
        let svc = FileService::new(store, data, RetentionSettings::default());
        (svc, dir)
    }

    fn leftover_temps(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| is_temp_file_name(n))
            .collect()
    }

    #[tokio::test]
    async fn staged_write_creates_and_overwrites_atomically() {
        let (svc, dir) = service();
        let share = dir.join("share");
        std::fs::create_dir_all(&share).unwrap();
        let dest = share.join("sub").join("a.txt");

        let mut w = svc.begin_write(&dest).await.unwrap();
        w.write_all(b"hello ").await.unwrap();
        w.write_all(b"world").await.unwrap();
        w.finish().await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello world");
        assert!(leftover_temps(dest.parent().unwrap()).is_empty());

        // 覆盖已存在文件
        let mut w = svc.begin_write(&dest).await.unwrap();
        w.write_all(b"new").await.unwrap();
        w.finish().await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(leftover_temps(dest.parent().unwrap()).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn abort_and_drop_leave_target_untouched() {
        let (svc, dir) = service();
        let share = dir.join("share");
        std::fs::create_dir_all(&share).unwrap();
        let dest = share.join("keep.txt");
        std::fs::write(&dest, b"original").unwrap();

        let mut w = svc.begin_write(&dest).await.unwrap();
        w.write_all(b"partial").await.unwrap();
        w.abort().await;
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
        assert!(leftover_temps(&share).is_empty());

        // 未提交直接丢弃（模拟提前 ? 返回）由 Drop 清理临时文件
        {
            let mut w = svc.begin_write(&dest).await.unwrap();
            w.write_all(b"partial").await.unwrap();
        }
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
        assert!(leftover_temps(&share).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn remove_and_rename_entry() {
        let (svc, dir) = service();
        let share = dir.join("share");
        std::fs::create_dir_all(share.join("d1")).unwrap();
        std::fs::write(share.join("d1").join("f.txt"), b"x").unwrap();

        // 目录重命名
        svc.rename_entry(&share.join("d1"), &share.join("d2")).await.unwrap();
        assert!(share.join("d2").join("f.txt").is_file());

        // 删除文件与目录
        svc.remove_entry(&share.join("d2").join("f.txt"), false).await.unwrap();
        assert!(!share.join("d2").join("f.txt").exists());
        svc.remove_entry(&share.join("d2"), true).await.unwrap();
        assert!(!share.join("d2").exists());

        // 建目录
        svc.create_dir(&share.join("n1").join("n2")).await.unwrap();
        assert!(share.join("n1").join("n2").is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
