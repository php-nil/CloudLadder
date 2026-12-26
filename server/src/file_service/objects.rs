//! 内容寻址对象库（CAS）：对象路径、写入去重、旧版本迁移与孤儿对象清扫。
//!
//! 对象文件布局为 `data-dir/objects/<sha 前 2 位>/<sha256>`；`objects`/`blob_refs`
//! 表维持引用计数，引用归零且过宽限期（`OBJECT_GRACE_SECS`）后由维护任务清理。

use super::*;
use crate::fs_path::TEMP_FILE_PREFIX;

impl FileService {
    /// 内容对象库根目录（schema v5，CAS）。
    pub fn objects_dir(&self) -> PathBuf {
        self.data_dir.join(crate::data_layout::OBJECTS_SUBDIR)
    }

    /// 对象路径：`objects/<sha 前 2 位>/<sha256>`。
    pub fn object_path(&self, sha256: &str) -> PathBuf {
        let prefix = sha256.get(..2).unwrap_or("xx");
        self.objects_dir().join(prefix).join(sha256)
    }

    /// 版本内容路径：新格式（64 位 sha256）走对象库，旧格式（`v_<uuid>`）走 `versions/`。
    pub(super) fn version_blob_path(&self, row: &VersionRow) -> PathBuf {
        if looks_like_sha256(&row.blob_id) {
            self.object_path(&row.blob_id)
        } else {
            self.versions_dir().join(&row.blob_id)
        }
    }

    /// 把 `src` 内容复制进对象库（目标对象已存在则跳过，天然去重）。
    pub(super) async fn store_object_copy(&self, src: &Path, sha256: &str) -> Result<()> {
        let obj = self.object_path(sha256);
        if fs::symlink_metadata(&obj).await.map(|m| m.is_file()).unwrap_or(false) {
            return Ok(());
        }
        let dir = obj.parent().ok_or_else(|| anyhow!("无效对象路径: {}", obj.display()))?;
        fs::create_dir_all(dir).await?;
        let tmp = dir.join(format!("{TEMP_FILE_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        fs::copy(src, &tmp)
            .await
            .with_context(|| format!("保存内容对象失败: {}", src.display()))?;
        match fs::rename(&tmp, &obj).await {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = fs::remove_file(&tmp).await;
                if fs::symlink_metadata(&obj).await.map(|m| m.is_file()).unwrap_or(false) {
                    Ok(())
                } else {
                    Err(e).with_context(|| format!("放置内容对象失败: {}", obj.display()))
                }
            }
        }
    }

    /// 清理被裁剪版本遗留的旧格式 `versions/v_<uuid>` blob；
    /// 对象库版本的引用释放已在 `Store::prune_versions` 事务内完成，文件由宽限期后的
    /// `sweep_objects_locked` 回收。
    pub(super) async fn remove_version_blobs(&self, rows: &[VersionRow]) {
        let vdir = self.versions_dir();
        for r in rows {
            if !looks_like_sha256(&r.blob_id) {
                let _ = fs::remove_file(vdir.join(&r.blob_id)).await;
            }
        }
    }

    /// 把旧格式版本行（`versions/v_<uuid>`）迁入对象库（CAS），幂等、可中断续跑。
    /// 先复制到对象库并登记引用，成功后再删除旧 blob——任一步中断后重跑都能收敛。
    pub(super) async fn migrate_legacy_versions_locked(&self) {
        let rows = match self.store.list_legacy_versions() {
            Ok(r) => r,
            Err(_) => return,
        };
        for row in rows {
            let legacy = self.versions_dir().join(&row.blob_id);
            let legacy_exists = fs::symlink_metadata(&legacy)
                .await
                .map(|m| m.is_file())
                .unwrap_or(false);
            let sha = if looks_like_sha256(&row.sha256) {
                row.sha256.clone()
            } else if legacy_exists {
                match sha256_file_async(&legacy).await {
                    Ok(s) => s,
                    Err(_) => continue,
                }
            } else {
                continue;
            };
            let obj_exists = fs::symlink_metadata(self.object_path(&sha))
                .await
                .map(|m| m.is_file())
                .unwrap_or(false);
            if !obj_exists {
                if !legacy_exists || self.store_object_copy(&legacy, &sha).await.is_err() {
                    continue;
                }
            }
            if self.store.adopt_version_object(row.id, &sha).is_err() {
                continue;
            }
            if legacy_exists {
                let _ = fs::remove_file(&legacy).await;
            }
        }
    }

    /// 清理对象库：零引用且过宽限期的对象（删行 + 删文件），以及无 DB 记录且过宽限期的孤儿文件。
    pub(super) async fn sweep_objects_locked(&self, cutoff_ts: i64) {
        if let Ok(shas) = self.store.sweep_unlinked_objects(cutoff_ts) {
            for sha in shas {
                let _ = fs::remove_file(self.object_path(&sha)).await;
            }
        }
        let known: HashSet<String> = match self.store.list_objects() {
            Ok(rows) => rows.into_iter().map(|o| o.sha256).collect(),
            Err(_) => return,
        };
        let mut stack = vec![self.objects_dir()];
        while let Some(dir) = stack.pop() {
            let Ok(mut rd) = fs::read_dir(&dir).await else { continue };
            while let Ok(Some(ent)) = rd.next_entry().await {
                let path = ent.path();
                let Ok(ft) = ent.file_type().await else { continue };
                if ft.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = ent.file_name().to_string_lossy().to_string();
                if known.contains(&name) {
                    continue;
                }
                let old_enough = ent
                    .metadata()
                    .await
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64 <= cutoff_ts)
                    .unwrap_or(false);
                if old_enough {
                    let _ = fs::remove_file(&path).await;
                }
            }
        }
    }
}
