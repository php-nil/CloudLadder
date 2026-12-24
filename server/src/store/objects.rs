//! Store 领域方法：内容对象库元数据（`objects` / `blob_refs`）与引用计数。

use super::*;
use super::versions::map_version_row;

impl Store {
    // ---------- 内容对象库（CAS，schema v5） ----------
    // 对象文件本体位于 `data-dir/objects/<sha 前 2 位>/<sha256>`；这里只维护元数据与引用计数。

    /// 同一事务内加一条引用（对象不存在则建行；同一 `(kind, ref_id)` 重复加只记一次）。
    pub(super) fn ref_add_tx(
        tx: &Connection,
        kind: &str,
        ref_id: &str,
        sha256: &str,
        size: i64,
        now: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO objects(sha256, size, refcount, created_at) VALUES(?1, ?2, 0, ?3)
             ON CONFLICT(sha256) DO UPDATE SET size = excluded.size",
            params![sha256, size, now],
        )?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO blob_refs(kind, ref_id, sha256) VALUES(?1, ?2, ?3)",
            params![kind, ref_id, sha256],
        )?;
        if inserted > 0 {
            tx.execute(
                "UPDATE objects SET refcount = refcount + 1, unlinked_at = NULL WHERE sha256 = ?1",
                params![sha256],
            )?;
        }
        Ok(())
    }

    /// 同一事务内移除一条引用；计数归零时记录 `unlinked_at`（延迟清理宽限期起点）。
    pub(super) fn ref_release_tx(tx: &Connection, kind: &str, ref_id: &str, now: i64) -> Result<Option<String>> {
        let sha: Option<String> = tx
            .query_row(
                "SELECT sha256 FROM blob_refs WHERE kind = ?1 AND ref_id = ?2",
                params![kind, ref_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(sha) = sha else { return Ok(None) };
        tx.execute(
            "DELETE FROM blob_refs WHERE kind = ?1 AND ref_id = ?2",
            params![kind, ref_id],
        )?;
        tx.execute(
            "UPDATE objects SET refcount = MAX(refcount - 1, 0),
                    unlinked_at = CASE WHEN refcount <= 1 THEN ?2 ELSE unlinked_at END
             WHERE sha256 = ?1",
            params![sha, now],
        )?;
        Ok(Some(sha))
    }

    /// 迁移用：把旧格式版本行（`blob_id = v_<uuid>`）改为引用对象库的 `sha256`。
    /// 幂等：重复调用不会重复计数（引用主键唯一）。
    pub fn adopt_version_object(&self, version_id: i64, sha256: &str) -> Result<()> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let size: i64 = tx.query_row(
            "SELECT size FROM versions WHERE id = ?1",
            params![version_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE versions SET blob_id = ?1, sha256 = ?2 WHERE id = ?3",
            params![sha256, sha256, version_id],
        )?;
        Self::ref_add_tx(&tx, BLOB_REF_VERSION, &version_id.to_string(), sha256, size, now_ts())?;
        tx.commit()?;
        Ok(())
    }

    /// 尚未迁移到对象库的旧版本行（`blob_id` 不是 64 位 sha256）。
    pub fn list_legacy_versions(&self) -> Result<Vec<VersionRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, path, version, blob_id, size, mtime, COALESCE(sha256, ''), created_by, created_at, note
             FROM versions ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], map_version_row)?
            .filter_map(|r| r.ok())
            .filter(|r: &VersionRow| !looks_like_sha256(&r.blob_id))
            .collect();
        Ok(rows)
    }

    #[cfg(test)]
    pub fn get_object(&self, sha256: &str) -> Result<Option<ObjectRow>> {
        let conn = self.reader();
        let row = conn
            .query_row(
                "SELECT sha256, size, refcount, created_at, unlinked_at FROM objects WHERE sha256 = ?1",
                params![sha256],
                map_object_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_objects(&self) -> Result<Vec<ObjectRow>> {
        let conn = self.reader();
        let mut stmt = conn
            .prepare("SELECT sha256, size, refcount, created_at, unlinked_at FROM objects ORDER BY sha256")?;
        let rows = stmt
            .query_map([], map_object_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 删除从未被引用（或已归零）的对象行（版本写入失败回滚时用）；返回是否删除。
    pub fn drop_object_if_unreferenced(&self, sha256: &str) -> Result<bool> {
        let conn = self.writer();
        let n = conn.execute(
            "DELETE FROM objects WHERE sha256 = ?1 AND refcount <= 0",
            params![sha256],
        )?;
        Ok(n > 0)
    }

    /// 删除引用归零且已过宽限期的对象行，返回其 sha256（调用方负责删除对象文件）。
    pub fn sweep_unlinked_objects(&self, cutoff_ts: i64) -> Result<Vec<String>> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let shas: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT sha256 FROM objects
                 WHERE refcount <= 0 AND unlinked_at IS NOT NULL AND unlinked_at <= ?1",
            )?;
            let rows = stmt
                .query_map(params![cutoff_ts], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for sha in &shas {
            tx.execute("DELETE FROM objects WHERE sha256 = ?1", params![sha])?;
            tx.execute("DELETE FROM blob_refs WHERE sha256 = ?1", params![sha])?;
        }
        tx.commit()?;
        Ok(shas)
    }

    /// 以 `versions` 为事实源重建 `blob_refs` 与 `objects.refcount`（启动对账，幂等）。
    /// 为缺少元数据行的对象补行；归零对象保留原 `unlinked_at`，新归零的记当前时间。
    pub fn reconcile_blob_refs(&self) -> Result<()> {
        let conn = self.writer();
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM blob_refs", [])?;
        tx.execute(
            "INSERT INTO blob_refs(kind, ref_id, sha256)
             SELECT 'version', CAST(id AS TEXT), blob_id FROM versions
             WHERE length(blob_id) = 64 AND blob_id NOT GLOB '*[^0-9a-f]*'",
            [],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO objects(sha256, size, refcount, created_at)
             SELECT blob_id, MAX(size), 0, ?1 FROM versions
             WHERE length(blob_id) = 64 AND blob_id NOT GLOB '*[^0-9a-f]*'
             GROUP BY blob_id",
            params![now],
        )?;
        tx.execute(
            "UPDATE objects SET size = COALESCE(
                 (SELECT MAX(v.size) FROM versions v WHERE v.blob_id = objects.sha256), size)",
            [],
        )?;
        tx.execute(
            "UPDATE objects SET refcount = (SELECT COUNT(*) FROM blob_refs r WHERE r.sha256 = objects.sha256)",
            [],
        )?;
        tx.execute("UPDATE objects SET unlinked_at = NULL WHERE refcount > 0", [])?;
        tx.execute(
            "UPDATE objects SET unlinked_at = ?1 WHERE refcount <= 0 AND unlinked_at IS NULL",
            params![now],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn map_object_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ObjectRow> {
    Ok(ObjectRow {
        sha256: r.get(0)?,
        size: r.get(1)?,
        refcount: r.get(2)?,
        created_at: r.get(3)?,
        unlinked_at: r.get(4)?,
    })
}


