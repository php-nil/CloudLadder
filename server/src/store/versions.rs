//! Store 领域方法：历史版本（`versions`）记录与裁剪。

use super::*;

impl Store {
    // ---------- versions ----------
    pub fn insert_version(
        &self,
        path: &str,
        blob_id: &str,
        size: i64,
        mtime: i64,
        sha256: &str,
        created_by: &str,
        note: &str,
    ) -> Result<VersionRow> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let version: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM versions WHERE path = ?1",
            params![path],
            |r| r.get(0),
        )?;
        let now = now_ts();
        tx.execute(
            "INSERT INTO versions(path, version, blob_id, size, mtime, sha256, created_by, created_at, note)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![path, version, blob_id, size, mtime, sha256, created_by, now, note],
        )?;
        let id = tx.last_insert_rowid();
        // 新格式（schema v5）：`blob_id` 直接是对象 sha256，同事务登记引用计数。
        if looks_like_sha256(blob_id) {
            Self::ref_add_tx(&tx, BLOB_REF_VERSION, &id.to_string(), blob_id, size, now)?;
        }
        tx.commit()?;
        Ok(VersionRow {
            id,
            path: path.to_string(),
            version,
            blob_id: blob_id.to_string(),
            size,
            mtime,
            sha256: sha256.to_string(),
            created_by: created_by.to_string(),
            created_at: now,
            note: note.to_string(),
        })
    }

    pub fn list_versions(&self, path: &str) -> Result<Vec<VersionRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, path, version, blob_id, size, mtime, COALESCE(sha256, ''), created_by, created_at, note
             FROM versions WHERE path = ?1 ORDER BY version DESC",
        )?;
        let rows = stmt
            .query_map(params![path], map_version_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_version(&self, path: &str, version: i64) -> Result<Option<VersionRow>> {
        let conn = self.reader();
        let row = conn
            .query_row(
                "SELECT id, path, version, blob_id, size, mtime, COALESCE(sha256, ''), created_by, created_at, note
                 FROM versions WHERE path = ?1 AND version = ?2",
                params![path, version],
                map_version_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn distinct_version_paths(&self) -> Result<Vec<String>> {
        let conn = self.reader();
        let mut stmt = conn.prepare("SELECT DISTINCT path FROM versions")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 按数量上限与过期时间裁剪某路径的版本，返回被删除的行（调用方负责删除对应 blob 文件）。
    pub fn prune_versions(
        &self,
        path: &str,
        max_keep: usize,
        cutoff_ts: Option<i64>,
    ) -> Result<Vec<VersionRow>> {
        let conn = self.writer();
        let mut stmt = conn.prepare(
            "SELECT id, path, version, blob_id, size, mtime, COALESCE(sha256, ''), created_by, created_at, note
             FROM versions WHERE path = ?1 ORDER BY version DESC",
        )?;
        let rows = stmt
            .query_map(params![path], map_version_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        let mut removed = Vec::new();
        let mut kept = 0usize;
        for row in rows {
            let expired = cutoff_ts.map(|c| row.created_at < c).unwrap_or(false);
            let over_limit = kept >= max_keep;
            if expired || over_limit {
                removed.push(row);
            } else {
                kept += 1;
            }
        }
        let now = now_ts();
        let tx = conn.unchecked_transaction()?;
        for r in &removed {
            Self::ref_release_tx(&tx, BLOB_REF_VERSION, &r.id.to_string(), now)?;
            tx.execute("DELETE FROM versions WHERE id = ?1", params![r.id])?;
        }
        tx.commit()?;
        Ok(removed)
    }

    /// 文件改名后把版本记录迁移到新路径（版本号整体偏移，保持递增且不冲突）。
    pub fn relabel_versions(&self, from: &str, to: &str) -> Result<usize> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let offset: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM versions WHERE path = ?1",
            params![to],
            |r| r.get(0),
        )?;
        let n = tx.execute(
            "UPDATE versions SET path = ?1, version = version + ?2 WHERE path = ?3",
            params![to, offset, from],
        )?;
        tx.commit()?;
        Ok(n)
    }
}


pub(super) fn map_version_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<VersionRow> {
    Ok(VersionRow {
        id: r.get(0)?,
        path: r.get(1)?,
        version: r.get(2)?,
        blob_id: r.get(3)?,
        size: r.get(4)?,
        mtime: r.get(5)?,
        sha256: r.get(6)?,
        created_by: r.get(7)?,
        created_at: r.get(8)?,
        note: r.get(9)?,
    })
}


