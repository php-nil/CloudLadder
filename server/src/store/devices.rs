//! Store 领域方法：设备令牌（`devices`）创建、查询、吊销与活跃时间更新。

use super::*;

impl Store {
    // ---------- devices ----------
    pub fn create_device(&self, user_id: i64, name: &str) -> Result<(DeviceRow, String)> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let token = format!(
            "cld_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let token_hash = hash_device_token(&token);
        let now = now_ts();
        self.writer().execute(
            "INSERT INTO devices(id, user_id, name, token_hash, created_at, last_seen_at, revoked_at)
             VALUES(?1, ?2, ?3, ?4, ?5, NULL, NULL)",
            params![id, user_id, name, token_hash, now],
        )?;
        self.invalidate_auth_cache();
        Ok((
            DeviceRow {
                id,
                user_id,
                name: name.to_string(),
                created_at: now,
                last_seen_at: None,
                revoked_at: None,
            },
            token,
        ))
    }

    pub fn list_devices(&self, user_id: i64) -> Result<Vec<DeviceRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, name, created_at, last_seen_at, revoked_at
             FROM devices WHERE user_id = ?1 ORDER BY created_at DESC, id",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(DeviceRow {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    name: r.get(2)?,
                    created_at: r.get(3)?,
                    last_seen_at: r.get(4)?,
                    revoked_at: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn revoke_device(&self, user_id: Option<i64>, id: &str) -> Result<bool> {
        let n = self.writer().execute(
            "UPDATE devices SET revoked_at = ?1
             WHERE id = ?2 AND revoked_at IS NULL AND (?3 IS NULL OR user_id = ?3)",
            params![now_ts(), id, user_id],
        )?;
        if n > 0 {
            self.invalidate_auth_cache();
        }
        Ok(n > 0)
    }

    /// 用设备令牌解析用户（`username` 为 `Some` 时要求令牌归属该用户，用于 Basic 密码位）。
    /// `last_seen_at` 每 60 秒最多写一次，避免逐请求写放大。
    pub fn device_user_by_token(&self, token: &str, username: Option<&str>) -> Option<SessionUser> {
        let hash = hash_device_token(token);
        let conn = self.reader();
        let row: Option<(i64, String, i64, String)> = conn
            .query_row(
                "SELECT u.id, u.username, u.is_admin, d.id FROM devices d JOIN users u ON u.id = d.user_id
                 WHERE d.token_hash = ?1 AND d.revoked_at IS NULL AND (?2 IS NULL OR u.username = ?2)
                 LIMIT 1",
                params![hash, username],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .ok()
            .flatten();
        drop(conn);
        let (id, uname, is_admin, device_id) = row?;
        let now = now_ts();
        let _ = self.writer().execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2 AND (last_seen_at IS NULL OR last_seen_at <= ?3)",
            params![now, device_id, now - DEVICE_SEEN_STALE_SECS],
        );
        Some(SessionUser { id, username: uname, is_admin: is_admin != 0 })
    }

    /// 同步设备令牌解析（带短 TTL 内存缓存）。仅单测使用。
    #[cfg(test)]
    pub fn device_user_cached(&self, token: &str, username: Option<&str>) -> Option<SessionUser> {
        let key = (hash_device_token(token), username.map(|s| s.to_string()));
        if let Some(hit) = auth_cache_peek(&self.auth_cache.devices, &key) {
            self.metrics.device_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.device_cache_misses.fetch_add(1, Ordering::Relaxed);
        let user = self.device_user_by_token(token, username);
        auth_cache_put(&self.auth_cache.devices, key, user.clone(), user.is_some());
        user
    }

    /// 异步设备令牌解析：命中内存缓存直接返回；未命中才 `spawn_blocking` 查库。
    pub async fn resolve_device_token(
        &self,
        token: String,
        username: Option<String>,
    ) -> Option<SessionUser> {
        let key = (hash_device_token(&token), username.clone());
        if let Some(hit) = auth_cache_peek(&self.auth_cache.devices, &key) {
            self.metrics.device_cache_hits.fetch_add(1, Ordering::Relaxed);
            return hit;
        }
        self.metrics.device_cache_misses.fetch_add(1, Ordering::Relaxed);
        self.blocking(move |s| {
            let user = s.device_user_by_token(&token, username.as_deref());
            auth_cache_put(&s.auth_cache.devices, key, user.clone(), user.is_some());
            user
        })
        .await
    }
}

const DEVICE_SEEN_STALE_SECS: i64 = 60;

pub fn hash_device_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

