//! Store 领域方法：公开分享链接（`shares`）读写与下载计数。

use super::*;

impl Store {
    // ---------- shares ----------
    pub fn create_share(
        &self,
        token: &str,
        path: &str,
        perm: &str,
        password_hash: Option<&str>,
        expires_at: Option<i64>,
        max_downloads: Option<i64>,
        created_by: &str,
    ) -> Result<ShareRow> {
        let now = now_ts();
        self.writer().execute(
            "INSERT INTO shares(token, path, perm, password_hash, expires_at, max_downloads, downloads, created_by, created_at, revoked_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, NULL)",
            params![token, path, perm, password_hash, expires_at, max_downloads, created_by, now],
        )?;
        Ok(ShareRow {
            token: token.to_string(),
            path: path.to_string(),
            perm: perm.to_string(),
            password_hash: password_hash.map(|s| s.to_string()),
            expires_at,
            max_downloads,
            downloads: 0,
            created_by: created_by.to_string(),
            created_at: now,
            revoked_at: None,
        })
    }

    pub fn get_share(&self, token: &str) -> Result<Option<ShareRow>> {
        let conn = self.reader();
        let row = conn
            .query_row(
                "SELECT token, path, perm, password_hash, expires_at, max_downloads, downloads, created_by, created_at, revoked_at
                 FROM shares WHERE token = ?1",
                params![token],
                map_share_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_shares(&self, created_by: Option<&str>) -> Result<Vec<ShareRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT token, path, perm, password_hash, expires_at, max_downloads, downloads, created_by, created_at, revoked_at
             FROM shares WHERE (?1 = '' OR created_by = ?1) ORDER BY created_at DESC, token",
        )?;
        let rows = stmt
            .query_map(params![created_by.unwrap_or("")], map_share_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn revoke_share(&self, token: &str) -> Result<bool> {
        let n = self.writer().execute(
            "UPDATE shares SET revoked_at = ?1 WHERE token = ?2 AND revoked_at IS NULL",
            params![now_ts(), token],
        )?;
        Ok(n > 0)
    }

    /// 尝试消耗一次下载次数：仅在未撤销、未过期、未超过 max_downloads 时成功。
    pub fn consume_share_download(&self, token: &str) -> Result<bool> {
        let now = now_ts();
        let n = self.writer().execute(
            "UPDATE shares SET downloads = downloads + 1
             WHERE token = ?1 AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > ?2)
               AND (max_downloads IS NULL OR downloads < max_downloads)",
            params![token, now],
        )?;
        Ok(n > 0)
    }
}

fn map_share_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ShareRow> {
    Ok(ShareRow {
        token: r.get(0)?,
        path: r.get(1)?,
        perm: r.get(2)?,
        password_hash: r.get(3)?,
        expires_at: r.get(4)?,
        max_downloads: r.get(5)?,
        downloads: r.get(6)?,
        created_by: r.get(7)?,
        created_at: r.get(8)?,
        revoked_at: r.get(9)?,
    })
}


