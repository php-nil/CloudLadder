//! Store 领域方法：分块上传会话与分片（`upload_sessions` / `upload_chunks`）。

use super::*;

impl Store {
    // ---------- upload sessions ----------
    pub fn create_upload_session(
        &self,
        id: &str,
        path: &str,
        username: &str,
        total_size: i64,
        chunk_size: i64,
        expires_at: Option<i64>,
    ) -> Result<UploadSessionRow> {
        let now = now_ts();
        self.writer().execute(
            "INSERT INTO upload_sessions(id, path, username, total_size, chunk_size, received_bytes, state, created_at, updated_at, expires_at)
             VALUES(?1, ?2, ?3, ?4, ?5, 0, 'open', ?6, ?6, ?7)",
            params![id, path, username, total_size, chunk_size, now, expires_at],
        )?;
        Ok(UploadSessionRow {
            id: id.to_string(),
            path: path.to_string(),
            username: username.to_string(),
            total_size,
            chunk_size,
            received_bytes: 0,
            state: "open".to_string(),
            created_at: now,
            updated_at: now,
            expires_at,
        })
    }

    pub fn get_upload_session(&self, id: &str) -> Result<Option<UploadSessionRow>> {
        let conn = self.reader();
        let row = conn
            .query_row(
                "SELECT id, path, username, total_size, chunk_size, received_bytes, state, created_at, updated_at, expires_at
                 FROM upload_sessions WHERE id = ?1",
                params![id],
                map_upload_session_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_upload_sessions(&self, username: &str, state: &str) -> Result<Vec<UploadSessionRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, path, username, total_size, chunk_size, received_bytes, state, created_at, updated_at, expires_at
             FROM upload_sessions WHERE username = ?1 AND (?2 = '' OR state = ?2)
             ORDER BY updated_at DESC",
        )?;
        let rows = stmt
            .query_map(params![username, state], map_upload_session_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_expired_upload_sessions(&self, now: i64) -> Result<Vec<UploadSessionRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, path, username, total_size, chunk_size, received_bytes, state, created_at, updated_at, expires_at
             FROM upload_sessions WHERE state = 'open' AND expires_at IS NOT NULL AND expires_at < ?1",
        )?;
        let rows = stmt
            .query_map(params![now], map_upload_session_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn upsert_upload_chunk(
        &self,
        session_id: &str,
        idx: i64,
        offset: i64,
        size: i64,
        sha256: &str,
    ) -> Result<i64> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let now = now_ts();
        tx.execute(
            "INSERT INTO upload_chunks(session_id, idx, offset, size, sha256, received_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(session_id, idx) DO UPDATE SET
                offset = excluded.offset, size = excluded.size,
                sha256 = excluded.sha256, received_at = excluded.received_at",
            params![session_id, idx, offset, size, sha256, now],
        )?;
        let received: i64 = tx.query_row(
            "SELECT COALESCE(SUM(size), 0) FROM upload_chunks WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE upload_sessions SET received_bytes = ?1, updated_at = ?2 WHERE id = ?3",
            params![received, now, session_id],
        )?;
        tx.commit()?;
        Ok(received)
    }

    pub fn list_upload_chunks(&self, session_id: &str) -> Result<Vec<UploadChunkRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT session_id, idx, offset, size, COALESCE(sha256, ''), received_at
             FROM upload_chunks WHERE session_id = ?1 ORDER BY idx",
        )?;
        let rows = stmt
            .query_map(params![session_id], |r| {
                Ok(UploadChunkRow {
                    session_id: r.get(0)?,
                    idx: r.get(1)?,
                    offset: r.get(2)?,
                    size: r.get(3)?,
                    sha256: r.get(4)?,
                    received_at: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn set_upload_state(&self, id: &str, state: &str) -> Result<()> {
        self.writer().execute(
            "UPDATE upload_sessions SET state = ?1, updated_at = ?2 WHERE id = ?3",
            params![state, now_ts(), id],
        )?;
        Ok(())
    }

    pub fn delete_upload_session(&self, id: &str) -> Result<bool> {
        let n = self
            .writer()
            .execute("DELETE FROM upload_sessions WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }
}

fn map_upload_session_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<UploadSessionRow> {
    Ok(UploadSessionRow {
        id: r.get(0)?,
        path: r.get(1)?,
        username: r.get(2)?,
        total_size: r.get(3)?,
        chunk_size: r.get(4)?,
        received_bytes: r.get(5)?,
        state: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        expires_at: r.get(9)?,
    })
}

