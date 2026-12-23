//! 启动与周期维护：目录初始化、旧版本迁移、保留策略裁剪、过期会话/上传清理、日志治理与对象清扫。

use super::*;

impl FileService {
    /// 启动维护（一次性）：迁移旧版本 blob 到对象库、对账引用，再执行一轮周期维护。
    pub async fn startup_maintenance(&self) {
        let _g = self.lock.lock().await;
        let _ = fs::create_dir_all(self.versions_dir()).await;
        let _ = fs::create_dir_all(self.recycle_dir()).await;
        let _ = fs::create_dir_all(self.uploads_dir()).await;
        let _ = fs::create_dir_all(self.objects_dir()).await;

        // 历史版本：旧 `versions/v_<uuid>` blob 迁入对象库；按 versions 表重建引用计数
        self.migrate_legacy_versions_locked().await;
        let _ = self.store.reconcile_blob_refs();

        self.maintenance_pass_locked().await;
    }

    /// 周期维护（常驻后台任务按 `PERIODIC_MAINTENANCE_SECS` 调用；与启动维护共用同一实现）：
    /// 按保留策略裁剪历史版本/回收站、清理过期上传会话与登录会话、按保留天数裁剪访问日志与
    /// 变更日志，并清理过宽限期的零引用对象与无主对象文件（崩溃残留）。
    pub async fn periodic_maintenance(&self) {
        let _g = self.lock.lock().await;
        self.maintenance_pass_locked().await;
    }

    async fn maintenance_pass_locked(&self) {
        // 历史版本：逐个路径按数量与天数裁剪
        if let Ok(paths) = self.store.distinct_version_paths() {
            let max = self.retention.version_max_per_file as usize;
            let cutoff = retention_cutoff(self.retention.version_retain_days);
            for p in paths {
                if let Ok(removed) = self.store.prune_versions(&p, max, cutoff) {
                    self.remove_version_blobs(&removed).await;
                }
            }
        }
        // 回收站
        let _ = self.prune_recycle_inner_locked().await;
        // 上传会话：过期会话连同分片目录一起删除；孤立目录也清理
        let now = now_ts();
        if let Ok(expired) = self.store.list_expired_upload_sessions(now) {
            for s in expired {
                let _ = fs::remove_dir_all(self.uploads_dir().join(&s.id)).await;
                let _ = self.store.delete_upload_session(&s.id);
            }
        }
        if let Ok(mut rd) = fs::read_dir(self.uploads_dir()).await {
            while let Ok(Some(ent)) = rd.next_entry().await {
                let name = ent.file_name().to_string_lossy().to_string();
                let keep = matches!(
                    self.store.get_upload_session(&name),
                    Ok(Some(s)) if s.state == "open"
                );
                if !keep {
                    let _ = fs::remove_dir_all(ent.path()).await;
                }
            }
        }
        let _ = self.store.delete_expired_sessions();
        // 访问日志 / 变更日志：按保留天数裁剪（0 = 永久保留；变更裁剪会推进游标失效水位）
        if self.retention.log_retain_days > 0 {
            let cutoff = now - self.retention.log_retain_days as i64 * 86400;
            let _ = self.store.prune_logs_before(cutoff);
        }
        if self.retention.change_retain_days > 0 {
            let cutoff = now - self.retention.change_retain_days as i64 * 86400;
            let _ = self.store.prune_changes_before(cutoff);
        }
        // 对象库：清理过宽限期的零引用对象与无主对象文件（崩溃残留）
        self.sweep_objects_locked(now_ts() - OBJECT_GRACE_SECS).await;
        // 让 SQLite 按近期查询模式更新统计信息（PRAGMA optimize，开销很小）
        self.store.optimize();
    }
}
