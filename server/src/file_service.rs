//! M2 共享文件服务层。
//!
//! WebDAV（`dav.rs`）与 `/.cld/api/files/*`（`api.rs`）两条入口统一经本模块落盘：
//! - **原子写入**：先写同目录临时文件 `.cld-tmp-<uuid>`，完成后改名覆盖目标；
//!   写入失败只清理临时文件，不破坏原文件、不留下半截文件。临时文件不参与目录列举，
//!   请求路径也拒绝该保留前缀。
//! - **历史版本**：覆盖写入前把旧内容存入内容对象库 `data-dir/objects/<sha 前 2 位>/<sha256>`
//!   （相同内容只存一份，`objects`/`blob_refs` 引用计数，schema v5；旧 `data-dir/versions/`
//!   的 `v_<uuid>` blob 在启动维护时迁移为对象引用），并写 `versions` 行，
//!   按 `[retention]`（每文件数量、保留天数）自动裁剪，引用归零的对象过宽限期后清理。
//! - **回收站**：删除改为把文件/目录移入 `data-dir/recycle/` 并写 `recycle` 行，
//!   支持恢复与彻底删除，按 `[retention]`（保留天数、容量上限）自动清理。
//! - **配额**：写入落盘前按 `quotas`（用户 / 目录）校验，超限返回 [`QuotaExceeded`]；
//!   用量来自 `file_owners`（文件路径、归属用户、大小），启动时扫描共享目录补齐存量。
//! - **变更日志**：写入 / 删除 / 建目录 / 移动 / 恢复都写入 `changes`，供增量刷新查询。
//!
//! 路径解析与鉴权仍由入口（`server.rs` / `api.rs` / `auth.rs`）完成，这里只接收已授权的
//! 文件系统路径；`serve_root` 仅用于把物理路径反推为虚拟路径（`/a/b`）。

use crate::args::RetentionSettings;
use crate::store::{looks_like_sha256, now_ts, RecycleRow, Store, VersionRow};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::fs;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// 原子写入临时文件前缀（保留名，拒绝通过 HTTP 路径直接访问）。
pub const TEMP_FILE_PREFIX: &str = ".cld-tmp-";

/// 零引用内容对象的清理宽限期（秒）：避免正在恢复/读取的对象被并发裁剪立即删除。
pub const OBJECT_GRACE_SECS: i64 = 24 * 3600;
/// 常驻周期维护间隔（秒）：版本/回收站/上传/会话清理、日志与变更保留治理、对象库清扫。
pub const PERIODIC_MAINTENANCE_SECS: u64 = 3600;

/// 是否为内部临时文件名（目录列举时隐藏，请求路径拒绝）。
pub fn is_temp_file_name(name: &str) -> bool {
    name.starts_with(TEMP_FILE_PREFIX)
}

/// 超出配额时返回的错误；HTTP 入口据此响应 507 Insufficient Storage。
#[derive(Debug)]
pub struct QuotaExceeded {
    pub message: String,
}

impl fmt::Display for QuotaExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for QuotaExceeded {}

/// 写入目标使用了顶层保留名（`/.cld` 及其规范化变体）。
#[derive(Debug)]
pub struct ReservedPath;

impl fmt::Display for ReservedPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("路径使用了保留名")
    }
}
impl std::error::Error for ReservedPath {}

/// 恢复回收站条目时原位置已存在同名文件/目录。
#[derive(Debug)]
pub struct RestoreConflict(pub String);

impl fmt::Display for RestoreConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for RestoreConflict {}

#[derive(Clone)]
pub struct FileService {
    store: Store,
    data_dir: PathBuf,
    retention: RetentionSettings,
    serve_root: PathBuf,
    /// 串行化版本/回收站/配额/归属元数据的“检查 + 写入”，避免并发写同一路径时版本号或配额竞争。
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl FileService {
    pub fn new(
        store: Store,
        data_dir: PathBuf,
        retention: RetentionSettings,
        serve_root: PathBuf,
    ) -> Self {
        Self {
            store,
            data_dir,
            retention,
            serve_root,
            lock: Arc::new(tokio::sync::Mutex::new(())),
        }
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

    pub fn versions_dir(&self) -> PathBuf {
        self.data_dir.join("versions")
    }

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
    fn version_blob_path(&self, row: &VersionRow) -> PathBuf {
        if looks_like_sha256(&row.blob_id) {
            self.object_path(&row.blob_id)
        } else {
            self.versions_dir().join(&row.blob_id)
        }
    }

    /// 把 `src` 内容复制进对象库（目标对象已存在则跳过，天然去重）。
    async fn store_object_copy(&self, src: &Path, sha256: &str) -> Result<()> {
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

    pub fn recycle_dir(&self) -> PathBuf {
        self.data_dir.join("recycle")
    }

    pub fn uploads_dir(&self) -> PathBuf {
        self.data_dir.join("uploads")
    }

    fn virt_rel(&self, path: &Path) -> Option<String> {
        let rel = path.strip_prefix(&self.serve_root).ok()?;
        let mut parts = Vec::new();
        for c in rel.components() {
            match c {
                Component::Normal(s) => parts.push(s.to_string_lossy().to_string()),
                Component::CurDir => {}
                _ => return None,
            }
        }
        Some(parts.join("/"))
    }

    fn virt_of(&self, path: &Path) -> Option<String> {
        self.virt_rel(path).map(|rel| virt_path(&rel))
    }

    /// 统一写入出口的保留名兜底：目标路径顶层段不得为 `.cld`（含大小写/尾点空格变体）。
    /// 各入口（WebDAV/API/分享）解析层已拦截，这里再兜一层防止绕过。
    fn ensure_writable_target(&self, path: &Path) -> Result<()> {
        if let Some(rel) = self.virt_rel(path) {
            if crate::routes::is_reserved_rel(&rel) {
                return Err(ReservedPath.into());
            }
        }
        Ok(())
    }

    /// 提供给其它模块记录变更日志（例如共享链接创建/撤销等非文件系统操作）。
    pub async fn record_change(&self, path: &str, kind: &str, actor: &str, detail: &str) {
        let (path, kind, actor, detail) = (
            path.to_string(),
            kind.to_string(),
            actor.to_string(),
            detail.to_string(),
        );
        self.store
            .blocking(move |s| s.add_change(&path, &kind, &actor, &detail))
            .await;
    }

    /// 扫描共享目录，把存量文件补进 `file_owners`（已有归属保留，只校正大小），
    /// 并清理磁盘上已不存在的归属记录。启动时同步执行。
    pub fn index_existing_files(&self) {
        if !self.serve_root.is_dir() {
            return;
        }
        let mut existing: HashSet<String> = HashSet::new();
        let walker = walkdir::WalkDir::new(&self.serve_root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0
                    || !is_temp_file_name(&e.file_name().to_string_lossy())
            });
        for entry in walker.filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(rel) = self.virt_rel(entry.path()) else {
                continue;
            };
            let vpath = virt_path(&rel);
            existing.insert(vpath.clone());
            let size = entry.metadata().map(|m| m.len() as i64).unwrap_or(0);
            match self.store.get_file_owner(&vpath) {
                Ok(Some((_, old_size))) if old_size == size => continue,
                Ok(Some((owner, _))) => {
                    let _ = self.store.set_file_owner(&vpath, &owner, size);
                }
                _ => {
                    let _ = self.store.set_file_owner(&vpath, "", size);
                }
            }
        }
        if let Ok(paths) = self.store.list_file_owner_paths() {
            for p in paths {
                if !existing.contains(&p) {
                    let _ = self.store.remove_file_owner_exact(&p);
                }
            }
        }
    }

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

    /// 把旧格式版本行（`versions/v_<uuid>`）迁入对象库（CAS），幂等、可中断续跑。
    /// 先复制到对象库并登记引用，成功后再删除旧 blob——任一步中断后重跑都能收敛。
    async fn migrate_legacy_versions_locked(&self) {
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
    async fn sweep_objects_locked(&self, cutoff_ts: i64) {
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

    /// 创建目标文件的暂存写入器；`finish()` 原子改名到目标路径，`abort()` 放弃。
    /// 父目录不存在时自动创建（与原先 `ensure_path_parent` 行为一致）。
    pub async fn begin_write(&self, dest: &Path, actor: &str) -> Result<StagedWrite> {
        self.ensure_writable_target(dest)?;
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
            svc: self.clone(),
            actor: actor.to_string(),
            tmp,
            dest: dest.to_path_buf(),
            file: Some(file),
            change_kind: "put",
            change_detail: String::new(),
        })
    }

    /// 覆盖写入前把现有文件快照为历史版本（调用方已持有 `lock`）。
    async fn snapshot_existing_locked(&self, dest: &Path, actor: &str) -> Result<()> {
        if self.retention.version_max_per_file == 0 {
            return Ok(());
        }
        if self.virt_rel(dest).is_none() {
            return Ok(());
        }
        let meta = match fs::symlink_metadata(dest).await {
            Ok(m) if m.is_file() => m,
            _ => return Ok(()),
        };
        let vpath = self.virt_of(dest).expect("checked above");
        // 内容寻址对象库（schema v5）：先算 sha256；对象已存在则零拷贝复用，否则复制入对象库。
        let sha = sha256_file_async(dest).await?;
        self.store_object_copy(dest, &sha).await?;
        let size = meta.len() as i64;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        // 旧内容的作者优先取文件归属记录的 owner（上次写入者）；无记录时记为本次操作者。
        let author = self
            .store
            .get_file_owner(&vpath)
            .ok()
            .flatten()
            .map(|(o, _)| o)
            .filter(|o| !o.is_empty())
            .unwrap_or_else(|| actor.to_string());
        if let Err(e) = self.store.insert_version(
            &vpath,
            &sha,
            size,
            mtime,
            &sha,
            &author,
            "覆盖前自动快照",
        ) {
            // 版本登记失败：只有在该对象确实无任何引用时才回收对象行与文件。
            if let Ok(true) = self.store.drop_object_if_unreferenced(&sha) {
                let _ = fs::remove_file(self.object_path(&sha)).await;
            }
            return Err(e);
        }
        let max = self.retention.version_max_per_file as usize;
        let cutoff = retention_cutoff(self.retention.version_retain_days);
        if let Ok(removed) = self.store.prune_versions(&vpath, max, cutoff) {
            self.remove_version_blobs(&removed).await;
        }
        Ok(())
    }

    /// 清理被裁剪版本遗留的旧格式 `versions/v_<uuid>` blob；
    /// 对象库版本的引用释放已在 `Store::prune_versions` 事务内完成，文件由宽限期后的
    /// `sweep_objects_locked` 回收。
    async fn remove_version_blobs(&self, rows: &[VersionRow]) {
        let vdir = self.versions_dir();
        for r in rows {
            if !looks_like_sha256(&r.blob_id) {
                let _ = fs::remove_file(vdir.join(&r.blob_id)).await;
            }
        }
    }

    /// 配额校验（调用方已持有 `lock`）；超限返回 [`QuotaExceeded`]。
    fn check_quota_locked(&self, rel: &str, actor: &str, new_size: i64) -> Result<()> {
        let quotas = self.store.list_quotas()?;
        if quotas.is_empty() {
            return Ok(());
        }
        let vpath = virt_path(rel);
        let old = self.store.get_file_owner(&vpath).ok().flatten();
        let old_tracked = old.as_ref().map(|(_, s)| *s).unwrap_or(0);
        for q in quotas {
            let usage: i64;
            let base: i64;
            match q.scope.as_str() {
                "user" => {
                    if q.target != actor {
                        continue;
                    }
                    usage = self.store.file_owner_usage(actor)?;
                    let subtract = if old.as_ref().is_some_and(|(o, _)| o == actor) {
                        old_tracked
                    } else {
                        0
                    };
                    base = usage - subtract;
                }
                "path" => {
                    if !path_under(&vpath, &q.target) {
                        continue;
                    }
                    usage = self.store.file_usage_under(&q.target)?;
                    base = usage - old_tracked;
                }
                _ => continue,
            }
            if base + new_size > q.limit_bytes {
                let label = if q.scope == "user" {
                    format!("用户 {}", q.target)
                } else {
                    format!("目录 {}", q.target)
                };
                return Err(QuotaExceeded {
                    message: format!(
                        "超出配额限制：{label} 上限 {}，已用 {}，本次写入 {}",
                        fmt_bytes(q.limit_bytes),
                        fmt_bytes(usage.max(0)),
                        fmt_bytes(new_size)
                    ),
                }
                .into());
            }
        }
        Ok(())
    }

    /// 记录写入后的归属（调用方已持有 `lock`）。
    fn set_owner_locked(&self, rel: &str, actor: &str, size: i64) {
        let _ = self
            .store
            .set_file_owner(&virt_path(rel), actor, size);
    }

    /// 复制文件内容到目标路径（走原子写入、版本快照、配额与变更日志）。
    pub async fn copy_file(&self, src: &Path, dest: &Path, actor: &str) -> Result<()> {
        let mut reader = fs::File::open(src).await?;
        let mut staged = self.begin_write(dest, actor).await?;
        if let Err(e) = staged.copy_from(&mut reader).await {
            staged.abort().await;
            return Err(e.into());
        }
        staged.finish().await
    }

    /// 删除文件或目录：移入回收站并写 `recycle` 行（按保留策略清理）。
    pub async fn remove_entry(&self, path: &Path, is_dir: bool, actor: &str) -> Result<()> {
        let _g = self.lock.lock().await;
        let Some(rel) = self.virt_rel(path) else {
            if is_dir {
                fs::remove_dir_all(path).await?;
            } else {
                fs::remove_file(path).await?;
            }
            return Ok(());
        };
        if rel.is_empty() {
            bail!("不能删除根目录");
        }
        let meta = fs::symlink_metadata(path).await?;
        let size = if is_dir {
            dir_size(path).await? as i64
        } else {
            meta.len() as i64
        };
        let vpath = virt_path(&rel);
        let id = uuid::Uuid::new_v4().simple().to_string();
        let recycle_root = self.recycle_dir();
        fs::create_dir_all(&recycle_root).await?;
        let payload = recycle_root.join(&id);
        move_path(path, &payload).await?;
        let now = now_ts();
        let expires_at = if self.retention.trash_retain_days > 0 {
            Some(now + self.retention.trash_retain_days as i64 * 86400)
        } else {
            None
        };
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let meta_json = serde_json::json!({ "name": name }).to_string();
        if let Err(e) = self.store.insert_recycle(
            &id,
            &vpath,
            if is_dir { "dir" } else { "file" },
            size,
            &id,
            actor,
            now,
            expires_at,
            &meta_json,
        ) {
            // 回滚：把内容移回原位置，避免文件丢失且无回收站记录。
            let _ = move_path(&payload, path).await;
            return Err(e);
        }
        let _ = self.store.remove_file_owner(&vpath, is_dir);
        self.store.add_change(&vpath, "delete", actor, "");
        self.prune_recycle_inner_locked().await?;
        Ok(())
    }

    /// 重命名 / 移动：覆盖目标前先为其留版本；同步版本与归属记录。
    pub async fn rename_entry(&self, from: &Path, to: &Path, actor: &str) -> Result<()> {
        self.ensure_writable_target(to)?;
        let _g = self.lock.lock().await;
        let from_rel = self.virt_rel(from);
        let to_rel = self.virt_rel(to);
        if let Some(tr) = &to_rel {
            if let Ok(m) = fs::symlink_metadata(to).await {
                if m.is_file() && to != from {
                    let tr_for_snapshot = tr.clone();
                    // 目标被覆盖前的旧内容保留为版本（路径使用目标虚拟路径）。
                    self.snapshot_existing_locked(to, actor).await?;
                    let _ = tr_for_snapshot;
                }
            }
        }
        fs::rename(from, to).await?;
        if let (Some(fr), Some(tr)) = (from_rel, to_rel) {
            let from_v = virt_path(&fr);
            let to_v = virt_path(&tr);
            let is_dir = fs::symlink_metadata(to).await.map(|m| m.is_dir()).unwrap_or(false);
            if !is_dir {
                let _ = self.store.relabel_versions(&from_v, &to_v);
            }
            let _ = self.store.rename_file_owner(&from_v, &to_v, is_dir);
            let detail = serde_json::json!({ "from": from_v, "to": to_v }).to_string();
            self.store.add_change(&to_v, "move", actor, &detail);
        }
        Ok(())
    }

    /// 建目录（统一目录创建出口）。
    pub async fn create_dir(&self, path: &Path, actor: &str) -> Result<()> {
        self.ensure_writable_target(path)?;
        fs::create_dir_all(path).await?;
        if let Some(rel) = self.virt_rel(path) {
            if !rel.is_empty() {
                self.store
                    .add_change(&virt_path(&rel), "mkdir", actor, "");
            }
        }
        Ok(())
    }

    /// 回滚到指定历史版本：先把当前内容快照为新版本，再原子替换为目标版本内容。
    pub async fn restore_version(&self, dest: &Path, version: i64, actor: &str) -> Result<()> {
        let Some(vpath) = self.virt_of(dest) else {
            bail!("目标路径不在共享目录内");
        };
        let row = self
            .store
            .get_version(&vpath, version)?
            .ok_or_else(|| anyhow!("历史版本不存在: {vpath} v{version}"))?;
        let blob = self.version_blob_path(&row);
        if !blob.is_file() {
            bail!("历史版本内容文件缺失: v{version}");
        }
        if fs::symlink_metadata(dest)
            .await
            .map(|m| m.is_dir())
            .unwrap_or(false)
        {
            bail!("目标是目录，不能恢复版本");
        }
        let mut staged = self.begin_write(dest, actor).await?;
        let mut blob_file = fs::File::open(&blob).await?;
        if let Err(e) = staged.copy_from(&mut blob_file).await {
            staged.abort().await;
            return Err(e.into());
        }
        staged.change_kind = "restore";
        staged.change_detail = format!("version {version}");
        staged.finish().await?;
        Ok(())
    }

    /// 从回收站恢复到 `dest`（接口层负责解析原路径与权限）。
    /// `overwrite=false` 且目标存在（或目录合并）时返回 [`RestoreConflict`]。
    pub async fn restore_recycle(
        &self,
        id: &str,
        dest: &Path,
        actor: &str,
        overwrite: bool,
    ) -> Result<()> {
        self.ensure_writable_target(dest)?;
        let _g = self.lock.lock().await;
        let row: RecycleRow = self
            .store
            .get_recycle(id)?
            .ok_or_else(|| anyhow!("回收站条目不存在"))?;
        let payload = self.recycle_dir().join(&row.blob_id);
        if fs::symlink_metadata(&payload).await.is_err() {
            bail!("回收站内容文件缺失");
        }
        let payload_meta = fs::symlink_metadata(&payload).await?;
        let payload_is_dir = payload_meta.is_dir();
        let Some(dest_rel) = self.virt_rel(dest) else {
            bail!("恢复目标不在共享目录内");
        };
        if dest_rel.is_empty() {
            bail!("不能恢复到根目录");
        }
        let dest_meta = fs::symlink_metadata(dest).await.ok();
        if let Some(dm) = &dest_meta {
            if !overwrite {
                return Err(RestoreConflict(format!(
                    "原位置已存在同名{}：{}",
                    if dm.is_dir() { "目录" } else { "文件" },
                    row.orig_path
                ))
                .into());
            }
            if dm.is_dir() || payload_is_dir {
                return Err(RestoreConflict(
                    "原位置已存在同名目录或要恢复的是目录，不能覆盖恢复".to_string(),
                )
                .into());
            }
            // 覆盖恢复：旧目标内容作为历史版本保留
            self.snapshot_existing_locked(dest, actor).await?;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).await?;
        }
        if payload_is_dir {
            move_path(&payload, dest).await?;
        } else if dest_meta.is_some() {
            // 覆盖已有文件：直接复制覆盖，再删除回收站内容
            fs::copy(&payload, dest).await?;
            fs::remove_file(&payload).await?;
        } else {
            move_path(&payload, dest).await?;
        }
        if let Err(e) = self.store.delete_recycle_row(id) {
            let _ = e;
        }
        if payload_is_dir {
            // 恢复的目录内容归属记到恢复操作者
            self.index_tree_owner(dest, actor, &dest_rel).await;
        } else {
            let size = fs::symlink_metadata(dest).await.map(|m| m.len() as i64).unwrap_or(0);
            self.set_owner_locked(&dest_rel, actor, size);
        }
        self.store.add_change(&virt_path(&dest_rel), "restore", actor, "from recycle");
        Ok(())
    }

    async fn index_tree_owner(&self, dest: &Path, actor: &str, dest_rel: &str) {
        let root = dest.to_path_buf();
        let mut stack = vec![(root, dest_rel.to_string())];
        while let Some((dir, rel)) = stack.pop() {
            let Ok(mut rd) = fs::read_dir(&dir).await else {
                continue;
            };
            while let Ok(Some(ent)) = rd.next_entry().await {
                let name = ent.file_name().to_string_lossy().to_string();
                if is_temp_file_name(&name) {
                    continue;
                }
                let child_rel = format!("{rel}/{name}");
                let Ok(meta) = ent.metadata().await else { continue };
                if meta.is_dir() {
                    stack.push((ent.path(), child_rel));
                } else if meta.is_file() {
                    let _ = self.store.set_file_owner(
                        &virt_path(&child_rel),
                        actor,
                        meta.len() as i64,
                    );
                }
            }
        }
    }

    /// 彻底删除回收站条目（不可恢复）。
    pub async fn purge_recycle(&self, id: &str) -> Result<()> {
        let _g = self.lock.lock().await;
        let Some(row) = self.store.get_recycle(id)? else {
            return Err(anyhow!("回收站条目不存在"));
        };
        let payload = self.recycle_dir().join(&row.blob_id);
        remove_path_any(&payload).await;
        self.store.delete_recycle_row(id)?;
        Ok(())
    }

    /// 按保留策略清理回收站（过期 + 超出容量上限时从最旧开始删除）。
    /// 调用方必须已持有 `lock`。
    async fn prune_recycle_inner_locked(&self) -> Result<()> {
        let rows = self.store.list_recycle()?;
        if rows.is_empty() {
            return Ok(());
        }
        let now = now_ts();
        let max_bytes = self.retention.trash_max_bytes as i64;
        // rows 为“新→旧”：已过期的删除；容量上限内尽量保留最新条目，放不下的旧条目删除。
        let mut remove_ids: Vec<(String, String)> = Vec::new();
        let mut kept_bytes: i64 = 0;
        for row in &rows {
            let expired = row.expires_at.is_some_and(|t| t < now);
            if expired {
                remove_ids.push((row.id.clone(), row.blob_id.clone()));
                continue;
            }
            let size = row.size.max(0);
            if max_bytes > 0 && kept_bytes + size > max_bytes {
                remove_ids.push((row.id.clone(), row.blob_id.clone()));
                continue;
            }
            kept_bytes += size;
        }
        let root = self.recycle_dir();
        for (id, blob_id) in remove_ids {
            remove_path_any(&root.join(&blob_id)).await;
            let _ = self.store.delete_recycle_row(&id);
        }
        Ok(())
    }
}

/// 暂存写入器：内容先落到同目录 `.cld-tmp-<uuid>`，提交时改名覆盖目标。
/// 提交前会：配额校验 → 为旧目标拍版本快照 → 原子改名 → 更新归属与变更日志。
/// 未提交即丢弃（含提前 `?` 返回）时由 `Drop` 兜底清理临时文件。
pub struct StagedWrite {
    svc: FileService,
    actor: String,
    tmp: PathBuf,
    dest: PathBuf,
    file: Option<fs::File>,
    change_kind: &'static str,
    change_detail: String,
}

impl StagedWrite {
    /// 自定义提交时写入 `changes` 的 kind 与 detail（默认 `put` / 空）。
    pub fn set_change(&mut self, kind: &'static str, detail: &str) {
        self.change_kind = kind;
        self.change_detail = detail.to_string();
    }

    /// 追加写入一段数据。
    pub async fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.write_all(buf).await,
            None => Err(std::io::Error::other("暂存文件已关闭")),
        }
    }

    /// 从异步读取器流式拷贝全部内容（WebDAV PUT / 版本恢复 / 分块合并用）。
    pub async fn copy_from<R: AsyncRead + Unpin>(&mut self, reader: &mut R) -> std::io::Result<u64> {
        match self.file.as_mut() {
            Some(f) => tokio::io::copy(reader, f).await,
            None => Err(std::io::Error::other("暂存文件已关闭")),
        }
    }

    /// 提交：刷新并关闭句柄，配额校验、旧版本快照后原子改名到目标路径。
    pub async fn finish(mut self) -> Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush().await?;
            drop(file);
        }
        let size = fs::metadata(&self.tmp).await?.len() as i64;
        {
            let _g = self.svc.lock.lock().await;
            if let Some(rel) = self.svc.virt_rel(&self.dest) {
                // 配额校验含多次用量查询，放到 blocking 线程池执行，避免占用 tokio worker。
                let (store_q, svc_q, rel_q, actor_q) = (
                    self.svc.store.clone(),
                    self.svc.clone(),
                    rel.clone(),
                    self.actor.clone(),
                );
                if let Err(e) = store_q
                    .blocking(move |_| svc_q.check_quota_locked(&rel_q, &actor_q, size))
                    .await
                {
                    let _ = fs::remove_file(&self.tmp).await;
                    self.tmp = PathBuf::new();
                    return Err(e);
                }
                // 覆盖已有文件前保留旧内容为历史版本
                if fs::symlink_metadata(&self.dest)
                    .await
                    .map(|m| m.is_file())
                    .unwrap_or(false)
                {
                    self.svc.snapshot_existing_locked(&self.dest, &self.actor).await?;
                }
                fs::rename(&self.tmp, &self.dest)
                    .await
                    .with_context(|| format!("写入目标失败: {}", self.dest.display()))?;
                self.tmp = PathBuf::new();
                self.svc.set_owner_locked(&rel, &self.actor, size);
                self.svc.store.add_change(
                    &virt_path(&rel),
                    self.change_kind,
                    &self.actor,
                    &self.change_detail,
                );
            } else {
                fs::rename(&self.tmp, &self.dest)
                    .await
                    .with_context(|| format!("写入目标失败: {}", self.dest.display()))?;
                self.tmp = PathBuf::new();
            }
        }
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

/// 虚拟路径（以 `/` 开头，根为 `/`）。
pub fn virt_path(rel_no_slash: &str) -> String {
    let trimmed = rel_no_slash.trim_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        format!("/{trimmed}")
    }
}

/// `path` 是否位于配额目录 `dir` 之下（`dir=/` 覆盖全部）。
fn path_under(path: &str, dir: &str) -> bool {
    if dir == "/" || dir.is_empty() {
        return true;
    }
    let d = dir.trim_end_matches('/');
    path == d || path.starts_with(&format!("{d}/"))
}

fn retention_cutoff(days: u32) -> Option<i64> {
    if days == 0 {
        None
    } else {
        Some(now_ts() - days as i64 * 86400)
    }
}

fn fmt_bytes(n: i64) -> String {
    let n = n.max(0) as f64;
    if n < 1024.0 {
        format!("{} B", n as i64)
    } else if n < 1024.0 * 1024.0 {
        format!("{:.1} KB", n / 1024.0)
    } else if n < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", n / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", n / 1024.0 / 1024.0 / 1024.0)
    }
}

async fn sha256_file_async(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 递归统计目录下所有普通文件大小（不含临时文件）。
async fn dir_size(path: &Path) -> Result<u64> {
    let mut total: u64 = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut rd = fs::read_dir(&dir).await?;
        while let Some(ent) = rd.next_entry().await? {
            let name = ent.file_name().to_string_lossy().to_string();
            if is_temp_file_name(&name) {
                continue;
            }
            let meta = fs::symlink_metadata(ent.path()).await?;
            if meta.is_dir() {
                stack.push(ent.path());
            } else if meta.is_file() || meta.file_type().is_symlink() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// 移动文件或目录；同卷用 rename，跨卷（data-dir 与共享目录不同盘）回退为复制后删除。
async fn move_path(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).await.ok();
    }
    match fs::rename(src, dst).await {
        Ok(()) => return Ok(()),
        Err(err) => {
            let meta = fs::symlink_metadata(src).await?;
            if meta.is_dir() {
                copy_dir_all(src, dst).await?;
                fs::remove_dir_all(src).await?;
            } else {
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent).await?;
                }
                fs::copy(src, dst).await?;
                fs::remove_file(src).await?;
            }
            let _ = err;
            Ok(())
        }
    }
}

async fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    fs::create_dir_all(dst).await?;
    while let Some((s, d)) = stack.pop() {
        fs::create_dir_all(&d).await?;
        let mut rd = fs::read_dir(&s).await?;
        while let Some(ent) = rd.next_entry().await? {
            let name = ent.file_name().to_string_lossy().to_string();
            if is_temp_file_name(&name) {
                continue;
            }
            let sp = ent.path();
            let dp = d.join(&name);
            let meta = fs::symlink_metadata(&sp).await?;
            if meta.is_dir() {
                fs::create_dir_all(&dp).await?;
                stack.push((sp, dp));
            } else {
                fs::copy(&sp, &dp).await?;
            }
        }
    }
    Ok(())
}

/// 删除文件或目录（存在才删，忽略“不存在”错误）。
async fn remove_path_any(path: &Path) {
    match fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() => {
            let _ = fs::remove_dir_all(path).await;
        }
        Ok(_) => {
            let _ = fs::remove_file(path).await;
        }
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{PermInfo, Store};

    fn service_with_retention(retention: RetentionSettings) -> (FileService, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("cld-filesvc-{}", uuid::Uuid::new_v4()));
        let data = dir.join("cld-data");
        let share = dir.join("share");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&share).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();
        let svc = FileService::new(store, data, retention, share.clone());
        (svc, dir, share)
    }

    fn service() -> (FileService, PathBuf, PathBuf) {
        service_with_retention(RetentionSettings::default())
    }

    async fn write_file(svc: &FileService, dest: &Path, data: &[u8], actor: &str) {
        let mut w = svc.begin_write(dest, actor).await.unwrap();
        w.write_all(data).await.unwrap();
        w.finish().await.unwrap();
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
        let (svc, dir, share) = service();
        let dest = share.join("sub").join("a.txt");

        write_file(&svc, &dest, b"hello world", "alice").await;
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello world");
        assert!(leftover_temps(dest.parent().unwrap()).is_empty());

        // 覆盖已存在文件
        write_file(&svc, &dest, b"new", "alice").await;
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(leftover_temps(dest.parent().unwrap()).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn abort_and_drop_leave_target_untouched() {
        let (svc, dir, share) = service();
        let dest = share.join("keep.txt");
        std::fs::write(&dest, b"original").unwrap();

        let mut w = svc.begin_write(&dest, "alice").await.unwrap();
        w.write_all(b"partial").await.unwrap();
        w.abort().await;
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
        assert!(leftover_temps(&share).is_empty());

        // 未提交直接丢弃（模拟提前 ? 返回）由 Drop 清理临时文件
        {
            let mut w = svc.begin_write(&dest, "alice").await.unwrap();
            w.write_all(b"partial").await.unwrap();
        }
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
        assert!(leftover_temps(&share).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn remove_and_rename_entry() {
        let (svc, dir, share) = service();
        std::fs::create_dir_all(share.join("d1")).unwrap();
        std::fs::write(share.join("d1").join("f.txt"), b"x").unwrap();

        // 目录重命名
        svc.rename_entry(&share.join("d1"), &share.join("d2"), "alice").await.unwrap();
        assert!(share.join("d2").join("f.txt").is_file());

        // 删除文件与目录（进入回收站）
        svc.remove_entry(&share.join("d2").join("f.txt"), false, "alice").await.unwrap();
        assert!(!share.join("d2").join("f.txt").exists());
        svc.remove_entry(&share.join("d2"), true, "alice").await.unwrap();
        assert!(!share.join("d2").exists());

        // 建目录
        svc.create_dir(&share.join("n1").join("n2"), "alice").await.unwrap();
        assert!(share.join("n1").join("n2").is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn overwrite_creates_version_and_restore_rolls_back() {
        let (svc, dir, share) = service();
        let dest = share.join("doc.txt");
        write_file(&svc, &dest, b"v1-content", "alice").await;
        write_file(&svc, &dest, b"v2-content", "bob").await;
        write_file(&svc, &dest, b"v3-content", "alice").await;

        let vpath = "/doc.txt";
        let versions = svc.store.list_versions(vpath).unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].version, 2);
        assert_eq!(versions[0].created_by, "bob");
        assert_eq!(versions[0].size, 10);
        assert_eq!(versions[1].version, 1);
        assert_eq!(versions[1].created_by, "alice");

        // 恢复 v1：当前 v3 先成为新版本，然后文件内容变为 v1
        svc.restore_version(&dest, 1, "alice").await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"v1-content");
        let versions = svc.store.list_versions(vpath).unwrap();
        assert_eq!(versions.len(), 3);
        assert_eq!(versions[0].version, 3, "回滚前内容被快照");
        assert_eq!(versions[0].created_by, "alice");
        assert!(versions.iter().any(|v| v.note.contains("restore") || v.version == 3));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn version_retention_limits_count() {
        let mut r = RetentionSettings::default();
        r.version_max_per_file = 2;
        let (svc, dir, share) = service_with_retention(r);
        let dest = share.join("a.txt");
        for i in 0..5 {
            write_file(&svc, &dest, format!("content-{i}").as_bytes(), "alice").await;
        }
        let versions = svc.store.list_versions("/a.txt").unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].version, 4);
        assert_eq!(versions[1].version, 3);
        // 被裁剪版本释放引用后：仍在宽限期内的对象保留，过宽限期后被清理，只剩两个对象文件
        let blobs_before = count_object_files(&svc.objects_dir());
        assert_eq!(blobs_before, 4, "裁剪释放引用的旧对象在宽限期内不删文件");
        svc.sweep_objects_locked(now_ts() + 10).await;
        assert_eq!(count_object_files(&svc.objects_dir()), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn count_object_files(root: &Path) -> usize {
        walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .count()
    }

    #[tokio::test]
    async fn identical_contents_share_one_object() {
        let (svc, dir, share) = service();
        let a = share.join("a.txt");
        let b = share.join("b.txt");
        write_file(&svc, &a, b"same-content", "alice").await;
        // 覆盖 a：快照 "same-content" 入对象库
        write_file(&svc, &a, b"other-a", "alice").await;
        // 再覆盖 a：快照 "other-a"，对象库现有 2 个对象
        write_file(&svc, &a, b"third-a", "alice").await;
        // 覆盖 b：旧内容同为 "same-content"，应复用同一对象（不新增对象文件）
        write_file(&svc, &b, b"same-content", "bob").await;
        write_file(&svc, &b, b"other-b", "bob").await;
        assert_eq!(count_object_files(&svc.objects_dir()), 2);

        let sha_same = {
            let va = svc.store.list_versions("/a.txt").unwrap();
            va.iter().find(|v| v.sha256 == hex::encode(sha2::Sha256::digest(b"same-content"))).unwrap().sha256.clone()
        };
        assert_eq!(svc.store.get_object(&sha_same).unwrap().unwrap().refcount, 2);

        // 两处版本都能正确恢复
        let v_a = svc.store.list_versions("/a.txt").unwrap();
        let v1 = v_a.iter().find(|v| v.sha256 == sha_same).unwrap().version;
        svc.restore_version(&a, v1, "alice").await.unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), b"same-content");
        let v_b = svc.store.list_versions("/b.txt").unwrap();
        let v1b = v_b.iter().find(|v| v.sha256 == sha_same).unwrap().version;
        svc.restore_version(&b, v1b, "bob").await.unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"same-content");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn legacy_version_blobs_migrate_to_objects() {
        let (svc, dir, share) = service();
        // 模拟旧版本行：blob 位于 data-dir/versions/v_legacy，sha256 为空
        std::fs::create_dir_all(svc.versions_dir()).unwrap();
        std::fs::write(svc.versions_dir().join("v_legacy"), b"legacy-content").unwrap();
        let row = svc
            .store
            .insert_version("/old.txt", "v_legacy", 14, 0, "", "alice", "旧版")
            .unwrap();
        assert!(svc.versions_dir().join("v_legacy").is_file());
        assert!(svc.store.get_object(&row.sha256).unwrap().is_none());

        svc.startup_maintenance().await;

        assert!(!svc.versions_dir().join("v_legacy").exists(), "旧 blob 迁移后删除");
        let rows = svc.store.list_versions("/old.txt").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].blob_id.len(), 64);
        assert!(looks_like_sha256(&rows[0].blob_id));
        assert!(svc.object_path(&rows[0].blob_id).is_file());
        assert_eq!(svc.store.get_object(&rows[0].blob_id).unwrap().unwrap().refcount, 1);

        // 迁移后仍可恢复
        write_file(&svc, &share.join("old.txt"), b"new", "bob").await;
        svc.restore_version(&share.join("old.txt"), 1, "bob").await.unwrap();
        assert_eq!(std::fs::read(share.join("old.txt")).unwrap(), b"legacy-content");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconcile_and_sweep_repair_orphans() {
        let (svc, dir, share) = service();
        let a = share.join("a.txt");
        write_file(&svc, &a, b"v1", "alice").await;
        write_file(&svc, &a, b"v2", "alice").await;
        let sha_v1 = hex::encode(Sha256::digest(b"v1"));
        // 对账幂等：引用计数保持为 1，归零对象不受影响
        svc.store.reconcile_blob_refs().unwrap();
        svc.store.reconcile_blob_refs().unwrap();
        assert_eq!(svc.store.get_object(&sha_v1).unwrap().unwrap().refcount, 1);

        // 孤儿对象文件（无 DB 记录）超过宽限期后被清理
        let orphan_dir = svc.objects_dir().join("ff");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        let orphan = orphan_dir.join("f".repeat(64));
        std::fs::write(&orphan, b"orphan").unwrap();
        svc.sweep_objects_locked(now_ts() + 10).await;
        assert!(!orphan.exists());
        // 被引用的对象文件保留
        assert!(svc.object_path(&sha_v1).is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delete_moves_to_recycle_and_restore_brings_back() {
        let (svc, dir, share) = service();
        let dest = share.join("dir").join("a.txt");
        write_file(&svc, &dest, b"payload", "alice").await;

        svc.remove_entry(&dest, false, "alice").await.unwrap();
        assert!(!dest.exists());
        let rows = svc.store.list_recycle().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].orig_path, "/dir/a.txt");
        assert_eq!(rows[0].size, 7);
        assert_eq!(rows[0].deleted_by, "alice");
        assert_eq!(svc.store.get_file_owner("/dir/a.txt").unwrap(), None);
        assert!(svc.recycle_dir().join(&rows[0].blob_id).is_file());

        // 原位置被新文件占用时，默认恢复报冲突
        write_file(&svc, &dest, b"new-file", "bob").await;
        let err = svc
            .restore_recycle(&rows[0].id, &dest, "alice", false)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<RestoreConflict>().is_some(), "{err}");
        // 覆盖恢复：旧目标成为历史版本，原内容回来
        svc.restore_recycle(&rows[0].id, &dest, "alice", true).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"payload");
        assert_eq!(svc.store.list_recycle().unwrap().len(), 0);
        assert_eq!(svc.store.get_file_owner("/dir/a.txt").unwrap().unwrap().1, 7);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn directory_delete_and_restore() {
        let (svc, dir, share) = service();
        let d = share.join("docs");
        write_file(&svc, &d.join("a.txt"), b"aaa", "alice").await;
        write_file(&svc, &d.join("sub").join("b.txt"), b"bb", "alice").await;

        svc.remove_entry(&d, true, "alice").await.unwrap();
        assert!(!d.exists());
        let rows = svc.store.list_recycle().unwrap();
        assert_eq!(rows[0].kind, "dir");
        assert_eq!(rows[0].size, 5);

        svc.restore_recycle(&rows[0].id, &d, "alice", false).await.unwrap();
        assert_eq!(std::fs::read(d.join("a.txt")).unwrap(), b"aaa");
        assert_eq!(std::fs::read(d.join("sub").join("b.txt")).unwrap(), b"bb");
        assert_eq!(
            svc.store.get_file_owner("/docs/sub/b.txt").unwrap().unwrap().1,
            2
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn recycle_retention_max_bytes_prunes_oldest() {
        let mut r = RetentionSettings::default();
        r.trash_max_bytes = 10;
        let (svc, dir, share) = service_with_retention(r);
        let a = share.join("a.txt");
        let b = share.join("b.txt");
        write_file(&svc, &a, b"0123456789", "alice").await; // 10 bytes
        svc.remove_entry(&a, false, "alice").await.unwrap();
        assert_eq!(svc.store.list_recycle().unwrap().len(), 1);

        write_file(&svc, &b, b"abcdefghij", "alice").await; // 10 bytes，再删后总 20 > 10
        svc.remove_entry(&b, false, "alice").await.unwrap();
        let rows = svc.store.list_recycle().unwrap();
        // 最旧的 a 被清理，只保留 b
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].orig_path, "/b.txt");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn quota_path_and_user_are_enforced() {
        let (svc, dir, share) = service();
        let store = &svc.store;
        store
            .upsert_quota("path", "/q", 10)
            .unwrap();
        let dest = share.join("q").join("a.txt");

        write_file(&svc, &dest, b"12345678", "alice").await; // 8 <= 10
        let mut w = svc.begin_write(&dest, "alice").await.unwrap();
        w.write_all(b"12345").await.unwrap(); // 覆盖为 5，仍允许（8 -> 5）
        w.finish().await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"12345");

        // 超过目录配额：拒绝且不破坏现有文件
        let mut w = svc.begin_write(&dest, "alice").await.unwrap();
        w.write_all(b"0123456789abc").await.unwrap();
        let err = w.finish().await.unwrap_err();
        assert!(err.downcast_ref::<QuotaExceeded>().is_some(), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"12345");

        // 目录外不受限
        write_file(&svc, &share.join("other.txt"), b"0123456789abcdef", "alice").await;

        // 用户配额
        store.upsert_quota("user", "bob", 4).unwrap();
        let bob_file = share.join("bob.txt");
        write_file(&svc, &bob_file, b"1234", "bob").await;
        let mut w = svc.begin_write(&bob_file, "bob").await.unwrap();
        w.write_all(b"12345").await.unwrap();
        let err = w.finish().await.unwrap_err();
        assert!(err.downcast_ref::<QuotaExceeded>().is_some(), "{err}");
        assert_eq!(std::fs::read(&bob_file).unwrap(), b"1234");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn owners_versions_and_changes_track_rename() {
        let (svc, dir, share) = service();
        let src = share.join("a.txt");
        write_file(&svc, &src, b"hello", "alice").await;
        write_file(&svc, &src, b"hello2", "alice").await;

        let dst = share.join("b.txt");
        svc.rename_entry(&src, &dst, "alice").await.unwrap();
        assert_eq!(svc.store.list_versions("/a.txt").unwrap().len(), 0);
        let v = svc.store.list_versions("/b.txt").unwrap();
        assert_eq!(v.len(), 1, "版本随文件迁移");
        assert_eq!(svc.store.get_file_owner("/a.txt").unwrap(), None);
        assert_eq!(svc.store.get_file_owner("/b.txt").unwrap().unwrap().1, 6);
        assert_eq!(svc.store.file_owner_usage("alice").unwrap(), 6);

        let changes = svc.store.list_changes(0, 100).unwrap();
        let kinds: Vec<_> = changes.iter().map(|c| c.kind.as_str()).collect();
        assert!(kinds.contains(&"put"));
        assert!(kinds.contains(&"move"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn index_existing_files_registers_untracked_files() {
        let (svc, dir, share) = service();
        std::fs::write(share.join("old.txt"), b"12345").unwrap();
        std::fs::create_dir_all(share.join("sub")).unwrap();
        std::fs::write(share.join("sub").join("x.txt"), b"12").unwrap();
        // 测试用库里没有用户的归属，模拟存量文件
        svc.index_existing_files();
        assert_eq!(svc.store.get_file_owner("/old.txt").unwrap().unwrap().1, 5);
        assert_eq!(svc.store.file_usage_under("/sub").unwrap(), 2);
        assert_eq!(svc.store.total_tracked_usage().unwrap(), 7);
        // 删除文件后再扫描会清理归属记录
        std::fs::remove_file(share.join("old.txt")).unwrap();
        svc.index_existing_files();
        assert_eq!(svc.store.get_file_owner("/old.txt").unwrap(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn create_user_smoke() {
        let (svc, dir, _share) = service();
        let u = svc
            .store
            .create_user("alice", "pass1234", false, &[PermInfo { path: "/".into(), perm: "ro".into() }])
            .unwrap();
        assert_eq!(u.username, "alice");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn periodic_maintenance_prunes_old_logs_and_changes() {
        let (svc, dir, _share) = service();
        svc.startup_maintenance().await;
        svc.store.add_log(Some("alice"), "GET", "/old-log", 200, "10.0.0.1");
        svc.store.add_change("/old.txt", "put", "alice", "");
        let old = crate::store::now_ts() - 120 * 86400;
        {
            let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
            conn.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
            conn.execute("UPDATE logs SET ts = ?1", rusqlite::params![old]).unwrap();
            conn.execute("UPDATE changes SET ts = ?1", rusqlite::params![old]).unwrap();
        }

        svc.periodic_maintenance().await;
        assert_eq!(svc.store.list_logs(10, 0, None, None).unwrap().0, 0, "超过默认 90 天保留期的访问日志被清理");
        assert!(svc.store.list_changes(0, 10).unwrap().is_empty(), "过期变更日志被清理");
        assert!(svc.store.changes_purged_seq() > 0, "裁剪推进游标失效水位");

        // 未过期的日志/变更不受影响
        svc.store.add_log(Some("bob"), "PUT", "/new.txt", 201, "10.0.0.2");
        svc.store.add_change("/new.txt", "put", "bob", "");
        svc.periodic_maintenance().await;
        assert_eq!(svc.store.list_logs(10, 0, None, None).unwrap().0, 1);
        assert_eq!(svc.store.list_changes(0, 10).unwrap().len(), 1);

        // 保留天数设为 0 = 永久保留：不清理
        drop(svc);
        let store = Store::open(&dir.join("test.db")).unwrap();
        let mut retention = RetentionSettings::default();
        retention.log_retain_days = 0;
        retention.change_retain_days = 0;
        let svc2 = FileService::new(store, dir.join("cld-data"), retention, dir.join("share"));
        let old = crate::store::now_ts() - 1000 * 86400;
        {
            let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
            conn.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
            conn.execute("UPDATE logs SET ts = ?1", rusqlite::params![old]).unwrap();
            conn.execute("UPDATE changes SET ts = ?1", rusqlite::params![old]).unwrap();
        }
        svc2.periodic_maintenance().await;
        assert_eq!(svc2.store.list_logs(10, 0, None, None).unwrap().0, 1);
        assert_eq!(svc2.store.list_changes(0, 10).unwrap().len(), 1);
        drop(svc2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
