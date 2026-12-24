//! Store 领域方法：访问日志（`logs`）批量写入、分页查询与统计。

use super::*;

impl Store {
    // ---------- logs ----------
    /// 单条写入访问日志（仅单测使用；HTTP 请求走 `AccessLogQueue` 异步批量）。
    #[cfg(test)]
    pub fn add_log(&self, username: Option<&str>, method: &str, path: &str, status: u16, ip: &str) {
        let entry = LogEntry::new(username, method, path, status, ip, now_ts());
        let _ = self.add_logs_batch(std::slice::from_ref(&entry));
    }

    /// 批量插入访问日志（单事务；异步日志队列与单条写入共用），并增量修正已缓存的总数。
    pub fn add_logs_batch(&self, entries: &[LogEntry]) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        let mut conn = self.writer();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO logs(ts, username, method, path, status, ip) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for e in entries {
                stmt.execute(params![e.ts, e.username, e.method, e.path, e.status, e.ip])?;
            }
        }
        tx.commit()?;
        self.log_counts.note_insert(entries);
        Ok(entries.len())
    }

    /// 读取（或按 15s TTL 重算）某过滤条件下的日志总数。
    fn log_count_cached(&self, filters: &LogFilters) -> Result<i64> {
        let key = (filters.fu.clone(), filters.fm.clone());
        if let Some(count) = self.log_counts.get_cached(&key) {
            return Ok(count);
        }
        let conn = self.reader();
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM logs{}", filters.where_sql),
            rusqlite::params_from_iter(filters.vals.iter()),
            |r| r.get(0),
        )?;
        drop(conn);
        self.log_counts.put_cached(key, total);
        Ok(total)
    }

    /// 分页查询访问日志（页码模式，供内置 Web 表格使用）。过滤条件动态拼接让 SQLite 能命中
    /// `idx_logs_user_id(username, id DESC)` / `idx_logs_method_id(method, id DESC)`；
    /// 总数来自 `LogCountCache`（15s TTL，插入/裁剪时维护），不再每页 `COUNT(*)`。
    pub fn list_logs(&self, limit: i64, offset: i64, filter_user: Option<&str>, filter_method: Option<&str>) -> Result<(i64, Vec<LogRow>)> {
        let filters = log_filters(filter_user, filter_method);
        let total = self.log_count_cached(&filters)?;
        let conn = self.reader();
        let mut vals = filters.vals.clone();
        vals.push(limit.into());
        vals.push(offset.into());
        let mut stmt = conn.prepare(&format!(
            "SELECT id, ts, username, method, path, status, ip FROM logs{}
             ORDER BY id DESC LIMIT ? OFFSET ?",
            filters.where_sql
        ))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals.iter()), map_log_row)?
            .filter_map(|r| r.ok())
            .collect();
        Ok((total, rows))
    }

    /// 键集分页（按 `id DESC`，`before_id` 为上一页最后一条的 id）：条件走主键范围，
    /// 翻深层页不随页码变慢；返回 `(本页行, 下一页游标)`，游标为 `None` 表示没有更多。
    pub fn list_logs_before(
        &self,
        before_id: Option<i64>,
        limit: i64,
        filter_user: Option<&str>,
        filter_method: Option<&str>,
    ) -> Result<(Vec<LogRow>, Option<i64>)> {
        let filters = log_filters(filter_user, filter_method);
        let mut cond = filters.where_sql.clone();
        let mut vals = filters.vals.clone();
        if let Some(before) = before_id {
            if cond.is_empty() {
                cond.push_str(" WHERE ");
            } else {
                cond.push_str(" AND ");
            }
            cond.push_str("id < ?");
            vals.push(before.into());
        }
        let limit = limit.clamp(1, 500);
        vals.push((limit + 1).into());
        let conn = self.reader();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, ts, username, method, path, status, ip FROM logs{}
             ORDER BY id DESC LIMIT ?",
            cond
        ))?;
        let mut rows: Vec<LogRow> = stmt
            .query_map(rusqlite::params_from_iter(vals.iter()), map_log_row)?
            .filter_map(|r| r.ok())
            .collect();
        let next_before = if rows.len() > limit as usize {
            rows.truncate(limit as usize);
            rows.last().map(|r| r.id)
        } else {
            None
        };
        Ok((rows, next_before))
    }

    /// 清理 `ts < cutoff_ts` 的访问日志（按 `idx_logs_ts` 范围删除），返回删除行数。
    pub fn prune_logs_before(&self, cutoff_ts: i64) -> Result<usize> {
        let n = self
            .writer()
            .execute("DELETE FROM logs WHERE ts < ?1", params![cutoff_ts])?;
        if n > 0 {
            self.log_counts.clear();
        }
        Ok(n)
    }

    /// 当前过滤条件下的访问日志总数（带 15s 缓存）。
    pub fn log_total(&self, filter_user: Option<&str>, filter_method: Option<&str>) -> Result<i64> {
        self.log_count_cached(&log_filters(filter_user, filter_method))
    }

    pub fn log_stats(&self) -> (i64, i64, i64) {
        let logs = self
            .log_count_cached(&log_filters(None, None))
            .unwrap_or(0);
        let conn = self.reader();
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap_or(0);
        let day_start = now_ts() - 86400;
        let recent: i64 = conn
            .query_row("SELECT COUNT(*) FROM logs WHERE ts >= ?1", params![day_start], |r| r.get(0))
            .unwrap_or(0);
        (users, logs, recent)
    }
}

/// 访问日志过滤条件（动态 SQL 片段 + 绑定值，供分页/计数共用）。
#[derive(Clone)]
struct LogFilters {
    fu: String,
    fm: String,
    where_sql: String,
    vals: Vec<rusqlite::types::Value>,
}

fn log_filters(filter_user: Option<&str>, filter_method: Option<&str>) -> LogFilters {
    let fu = filter_user.unwrap_or("").trim().to_string();
    let fm = filter_method.unwrap_or("").trim().to_uppercase();
    let mut cond = String::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    if !fu.is_empty() {
        cond.push_str("username = ?");
        vals.push(fu.clone().into());
    }
    if !fm.is_empty() {
        if !cond.is_empty() {
            cond.push_str(" AND ");
        }
        cond.push_str("method = ?");
        vals.push(fm.clone().into());
    }
    let where_sql = if cond.is_empty() { String::new() } else { format!(" WHERE {cond}") };
    LogFilters { fu, fm, where_sql, vals }
}

fn map_log_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<LogRow> {
    Ok(LogRow {
        id: r.get(0)?,
        ts: r.get(1)?,
        username: r.get(2)?,
        method: r.get(3)?,
        path: r.get(4)?,
        status: r.get(5)?,
        ip: r.get(6)?,
    })
}


