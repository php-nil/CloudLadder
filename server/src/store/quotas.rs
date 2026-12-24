//! Store 领域方法：容量配额（`quotas`）读写与用量统计。

use super::*;

impl Store {
    // ---------- quotas ----------
    pub fn list_quotas(&self) -> Result<Vec<QuotaRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, scope, target, limit_bytes, updated_at FROM quotas ORDER BY scope, target",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(QuotaRow {
                    id: r.get(0)?,
                    scope: r.get(1)?,
                    target: r.get(2)?,
                    limit_bytes: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn upsert_quota(&self, scope: &str, target: &str, limit_bytes: i64) -> Result<QuotaRow> {
        let conn = self.writer();
        let now = now_ts();
        conn.execute(
            "INSERT INTO quotas(scope, target, limit_bytes, updated_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(scope, target) DO UPDATE SET limit_bytes = excluded.limit_bytes, updated_at = excluded.updated_at",
            params![scope, target, limit_bytes, now],
        )?;
        let row = conn.query_row(
            "SELECT id, scope, target, limit_bytes, updated_at FROM quotas WHERE scope = ?1 AND target = ?2",
            params![scope, target],
            |r| {
                Ok(QuotaRow {
                    id: r.get(0)?,
                    scope: r.get(1)?,
                    target: r.get(2)?,
                    limit_bytes: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            },
        )?;
        Ok(row)
    }

    pub fn delete_quota(&self, id: i64) -> Result<bool> {
        let n = self.writer().execute("DELETE FROM quotas WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- file owners / usage ----------
    pub fn set_file_owner(&self, path: &str, owner: &str, size: i64) -> Result<()> {
        self.writer().execute(
            "INSERT INTO file_owners(path, owner, size, updated_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET owner = excluded.owner, size = excluded.size, updated_at = excluded.updated_at",
            params![path, owner, size, now_ts()],
        )?;
        Ok(())
    }

    pub fn get_file_owner(&self, path: &str) -> Result<Option<(String, i64)>> {
        let conn = self.reader();
        let row = conn
            .query_row(
                "SELECT owner, size FROM file_owners WHERE path = ?1",
                params![path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_file_owner_paths(&self) -> Result<Vec<String>> {
        let conn = self.reader();
        let mut stmt = conn.prepare("SELECT path FROM file_owners")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 删除单个文件（`is_dir=false`）或整个目录前缀（`is_dir=true`）的归属记录。
    pub fn remove_file_owner(&self, path: &str, is_dir: bool) -> Result<()> {
        let conn = self.writer();
        if is_dir && path != "/" {
            conn.execute(
                "DELETE FROM file_owners WHERE path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/'",
                params![path],
            )?;
        } else if path == "/" {
            conn.execute("DELETE FROM file_owners", [])?;
        } else {
            conn.execute("DELETE FROM file_owners WHERE path = ?1", params![path])?;
        }
        Ok(())
    }

    pub fn remove_file_owner_exact(&self, path: &str) -> Result<()> {
        self.writer()
            .execute("DELETE FROM file_owners WHERE path = ?1", params![path])?;
        Ok(())
    }

    /// 移动/改名后同步归属记录；目标位置已有记录时先清除。
    pub fn rename_file_owner(&self, from: &str, to: &str, is_dir: bool) -> Result<()> {
        let conn = self.writer();
        if is_dir && to != "/" {
            conn.execute(
                "DELETE FROM file_owners WHERE path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/'",
                params![to],
            )?;
        } else if to == "/" {
            conn.execute("DELETE FROM file_owners", [])?;
        } else {
            conn.execute("DELETE FROM file_owners WHERE path = ?1", params![to])?;
        }
        if is_dir && from != "/" {
            conn.execute(
                "UPDATE file_owners SET path = ?1 || substr(path, length(?2) + 1)
                 WHERE path = ?2 OR substr(path, 1, length(?2) + 1) = ?2 || '/'",
                params![to, from],
            )?;
        } else {
            conn.execute(
                "UPDATE file_owners SET path = ?1 WHERE path = ?2",
                params![to, from],
            )?;
        }
        Ok(())
    }

    pub fn file_owner_usage(&self, owner: &str) -> Result<i64> {
        let total: i64 = self.reader().query_row(
            "SELECT COALESCE(SUM(size), 0) FROM file_owners WHERE owner = ?1",
            params![owner],
            |r| r.get(0),
        )?;
        Ok(total)
    }

    /// 目录（前缀）下已跟踪文件的总大小；`/` 表示整个共享根。
    pub fn file_usage_under(&self, dir: &str) -> Result<i64> {
        let dir = dir.trim_end_matches('/');
        let conn = self.reader();
        if dir.is_empty() {
            let total = conn.query_row(
                "SELECT COALESCE(SUM(size), 0) FROM file_owners",
                [],
                |r| r.get(0),
            )?;
            return Ok(total);
        }
        // 走 `path` 主键索引范围扫描：前缀 `dir + '/'` 的路径恰好落在 [dir+"/", dir+"0") 内
        // （'/' 0x2f 的下一个字节是 '0' 0x30，默认 BINARY 排序），再并上精确路径 `dir` 本身。
        // 旧写法 `substr(path,1,...)` 无法命中索引，每次配额校验都会全表 SUM。
        let lower = format!("{dir}/");
        let upper = format!("{dir}0");
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(size), 0) FROM file_owners
             WHERE path = ?1 OR (path >= ?2 AND path < ?3)",
            params![dir, lower, upper],
            |r| r.get(0),
        )?;
        Ok(total)
    }

    pub fn total_tracked_usage(&self) -> Result<i64> {
        self.file_usage_under("/")
    }
}

