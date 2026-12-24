//! Store 领域方法：变更日志（`changes`）写入、游标查询与裁剪水位。

use super::*;

impl Store {
    // ---------- changes ----------
    pub fn add_change(&self, path: &str, kind: &str, username: &str, detail: &str) {
        let _ = self.writer().execute(
            "INSERT INTO changes(ts, path, kind, username, detail) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![now_ts(), path, kind, username, detail],
        );
    }

    pub fn list_changes(&self, since: i64, limit: i64) -> Result<Vec<ChangeRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT seq, ts, path, kind, username, detail FROM changes WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![since, limit], |r| {
                Ok(ChangeRow {
                    seq: r.get(0)?,
                    ts: r.get(1)?,
                    path: r.get(2)?,
                    kind: r.get(3)?,
                    username: r.get(4)?,
                    detail: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 当前游标水位：`MAX(changes.seq)` 与已裁剪水位 `changes_purged_seq` 的较大值。
    /// 裁剪后表可能为空，水位不能回退——否则全量重扫后的游标会再次被判定为过期。
    pub fn latest_change_seq(&self) -> i64 {
        let conn = self.reader();
        let max_seq: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM changes", [], |r| r.get(0))
            .unwrap_or(0);
        let purged: i64 = conn
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'changes_purged_seq'",
                [],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0);
        max_seq.max(purged)
    }

    /// 已裁剪变更日志的最大 `seq`（0 表示从未裁剪）。游标小于该值的客户端错过了已删除的变更，
    /// 服务端据此返回“游标过期，需全量重扫”，避免静默漏同步。
    pub fn changes_purged_seq(&self) -> i64 {
        self.reader()
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'changes_purged_seq'",
                [],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    /// 清理 `ts < cutoff_ts` 的变更日志，并在同一事务内推进 `changes_purged_seq`（幂等）。
    pub fn prune_changes_before(&self, cutoff_ts: i64) -> Result<usize> {
        let conn = self.writer();
        let tx = conn.unchecked_transaction()?;
        let max_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM changes WHERE ts < ?1",
            params![cutoff_ts],
            |r| r.get(0),
        )?;
        let n = tx.execute("DELETE FROM changes WHERE ts < ?1", params![cutoff_ts])?;
        if max_seq > 0 {
            let current: i64 = tx
                .query_row(
                    "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'changes_purged_seq'",
                    [],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let next = current.max(max_seq);
            tx.execute(
                "INSERT INTO meta(key, value) VALUES('changes_purged_seq', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![next.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(n)
    }}

