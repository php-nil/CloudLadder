//! Store 领域方法：登录会话（`sessions`）创建、校验、删除与过期清理。

use super::*;

impl Store {
    // ---------- sessions ----------
    pub fn create_session(&self, user_id: i64, ttl_secs: i64) -> Result<String> {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let now = now_ts();
        self.writer().execute(
            "INSERT INTO sessions(token, user_id, expires_at, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![token, user_id, now + ttl_secs, now],
        )?;
        self.invalidate_auth_cache();
        Ok(token)
    }

    pub fn get_session(&self, token: &str) -> Option<SessionUser> {
        let conn = self.reader();
        let now = now_ts();
        let row: Option<(i64, String, i64, i64)> = conn
            .query_row(
                "SELECT u.id, u.username, u.is_admin, s.expires_at FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token = ?1",
                params![token],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (id, username, is_admin, expires_at) = row?;
        if expires_at < now {
            drop(conn);
            self.delete_session(token);
            return None;
        }
        Some(SessionUser { id, username, is_admin: is_admin != 0 })
    }

    /// 同步会话解析（带短 TTL 内存缓存：命中不查库；过期/无效结果也做 5s 负缓存）。仅单测使用。
    #[cfg(test)]
    pub fn get_session_cached(&self, token: &str) -> Option<SessionUser> {
        let key = token.to_string();
        if let Some(hit) = auth_cache_peek(&self.auth_cache.sessions, &key) {
            self.metrics.session_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.session_cache_misses.fetch_add(1, Ordering::Relaxed);
        let user = self.get_session(token);
        auth_cache_put(
            &self.auth_cache.sessions,
            key,
            user.clone(),
            user.is_some(),
        );
        user
    }

    /// 异步会话解析：命中内存缓存直接返回；未命中才 `spawn_blocking` 查库。
    pub async fn resolve_session(&self, token: String) -> Option<SessionUser> {
        if let Some(hit) = auth_cache_peek(&self.auth_cache.sessions, &token) {
            self.metrics.session_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.session_cache_misses.fetch_add(1, Ordering::Relaxed);
        self.blocking(move |s| {
            let user = s.get_session(&token);
            auth_cache_put(
                &s.auth_cache.sessions,
                token,
                user.clone(),
                user.is_some(),
            );
            user
        })
        .await
    }

    pub fn delete_session(&self, token: &str) {
        let _ = self.writer().execute("DELETE FROM sessions WHERE token = ?1", params![token]);
        self.invalidate_auth_cache();
    }

    // ---------- sessions (list/revoke) ----------
    pub fn list_sessions(&self, user_id: i64) -> Result<Vec<SessionRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT token, created_at, expires_at FROM sessions WHERE user_id = ?1 AND expires_at > ?2 ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![user_id, now_ts()], |r| {
                Ok(SessionRow { token: r.get(0)?, created_at: r.get(1)?, expires_at: r.get(2)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 注销该用户除 `keep_token` 之外的全部网页会话（`None` 表示全部注销）。
    pub fn delete_other_sessions(&self, user_id: i64, keep_token: Option<&str>) -> Result<usize> {
        let conn = self.writer();
        let n = match keep_token {
            Some(tok) => conn.execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND token <> ?2",
                params![user_id, tok],
            )?,
            None => conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?,
        };
        if n > 0 {
            self.invalidate_auth_cache();
        }
        Ok(n)
    }

    pub fn delete_expired_sessions(&self) -> Result<usize> {
        let n = self
            .writer()
            .execute("DELETE FROM sessions WHERE expires_at <= ?1", params![now_ts()])?;
        if n > 0 {
            self.invalidate_auth_cache();
        }
        Ok(n)
    }
}

