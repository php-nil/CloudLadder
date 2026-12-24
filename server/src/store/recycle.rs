//! Store 领域方法：回收站条目（`recycle`）读写与清理。

use super::*;

impl Store {
    // ---------- recycle ----------
    pub fn insert_recycle(
        &self,
        id: &str,
        orig_path: &str,
        kind: &str,
        size: i64,
        blob_id: &str,
        deleted_by: &str,
        deleted_at: i64,
        expires_at: Option<i64>,
        meta: &str,
    ) -> Result<()> {
        self.writer().execute(
            "INSERT INTO recycle(id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, restored_at, meta)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)",
            params![id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, meta],
        )?;
        Ok(())
    }

    pub fn get_recycle(&self, id: &str) -> Result<Option<RecycleRow>> {
        let conn = self.reader();
        let row = conn
            .query_row(
                "SELECT id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, restored_at, meta
                 FROM recycle WHERE id = ?1",
                params![id],
                map_recycle_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_recycle(&self) -> Result<Vec<RecycleRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, orig_path, kind, size, blob_id, deleted_by, deleted_at, expires_at, restored_at, meta
             FROM recycle ORDER BY deleted_at DESC, rowid DESC",
        )?;
        let rows = stmt
            .query_map([], map_recycle_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn delete_recycle_row(&self, id: &str) -> Result<bool> {
        let n = self
            .writer()
            .execute("DELETE FROM recycle WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }
}

fn map_recycle_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RecycleRow> {
    Ok(RecycleRow {
        id: r.get(0)?,
        orig_path: r.get(1)?,
        kind: r.get(2)?,
        size: r.get(3)?,
        blob_id: r.get(4)?,
        deleted_by: r.get(5)?,
        deleted_at: r.get(6)?,
        expires_at: r.get(7)?,
        restored_at: r.get(8)?,
        meta: r.get(9)?,
    })
}


