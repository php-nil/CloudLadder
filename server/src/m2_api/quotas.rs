//! 配额管理（用户/目录上限）与个人用量汇总接口。

use super::{as_object, json_i64, json_str, rel_of_vpath, ApiResult};
use crate::api_common::{bad, can, internal, norm_rel, read_json_body, require_admin};
use crate::server::Server;
use crate::store::{QuotaRow, SessionUser};
use crate::utils::{fmt_size, fmt_time};
use hyper::body::Incoming;
use hyper::{Method, StatusCode};
use serde_json::{json, Value};

fn parse_size_bytes(input: &str) -> Result<i64, String> {
    let value = input.trim();
    if value.is_empty() {
        return Err("容量不能为空".to_string());
    }
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return Err(format!("无效的容量 `{value}`，示例：1g / 500m / 1024"));
    }
    let num: u64 = value[..i]
        .parse()
        .map_err(|_| format!("无效的容量 `{value}`"))?;
    let unit = value[i..].to_ascii_lowercase();
    let factor: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024 * 1024 * 1024 * 1024,
        _ => return Err(format!("无效的容量单位 `{unit}`（支持 b/k/m/g/t）")),
    };
    let total = num
        .checked_mul(factor)
        .ok_or_else(|| format!("容量过大 `{value}`"))?;
    i64::try_from(total).map_err(|_| format!("容量过大 `{value}`"))
}

fn quota_json(q: &QuotaRow, used: i64) -> Value {
    let pct = if q.limit_bytes > 0 {
        ((used as f64 / q.limit_bytes as f64) * 100.0).round() as i64
    } else {
        0
    };
    json!({
        "id": q.id,
        "scope": q.scope,
        "scope_text": if q.scope == "user" { "用户" } else { "目录" },
        "target": q.target,
        "limit_bytes": q.limit_bytes,
        "limit_text": fmt_size(q.limit_bytes.max(0) as u64),
        "used_bytes": used,
        "used_text": fmt_size(used.max(0) as u64),
        "percent": pct,
        "updated_at": q.updated_at,
        "updated_text": fmt_time(q.updated_at),
    })
}

async fn quota_used(server: &Server, q: &QuotaRow) -> i64 {
    let (scope, target) = (q.scope.clone(), q.target.clone());
    server
        .store
        .blocking(move |s| {
            if scope == "user" {
                s.file_owner_usage(&target).unwrap_or(0)
            } else {
                s.file_usage_under(&target).unwrap_or(0)
            }
        })
        .await
}

pub(super) async fn quotas_list(server: &Server, user: &SessionUser) -> ApiResult {
    require_admin(user)?;
    let quotas = server
        .store
        .blocking(|s| s.list_quotas())
        .await
        .map_err(internal)?;
    let mut items: Vec<Value> = Vec::with_capacity(quotas.len());
    for q in &quotas {
        items.push(quota_json(q, quota_used(server, q).await));
    }
    let total = server
        .store
        .blocking(|s| s.total_tracked_usage())
        .await
        .unwrap_or(0);
    Ok(json!({
        "items": items,
        "total_tracked_bytes": total,
        "total_tracked_text": fmt_size(total.max(0) as u64),
    }))
}

pub(super) async fn quotas_upsert(
    server: &Server,
    user: &SessionUser,
    body: &mut Option<Incoming>,
) -> ApiResult {
    require_admin(user)?;
    let b = as_object(read_json_body(body).await.map_err(bad)?).map_err(bad)?;
    let scope = json_str(&b, "scope").unwrap_or_else(|| "path".into()).trim().to_lowercase();
    if scope != "path" && scope != "user" {
        return Err(bad("scope 只能是 path 或 user".into()));
    }
    let raw_target = json_str(&b, "target").ok_or_else(|| bad("缺少 target".into()))?;
    let target = if scope == "path" {
        let rel = norm_rel(&raw_target).map_err(bad)?;
        if rel.is_empty() {
            "/".to_string()
        } else {
            format!("/{rel}")
        }
    } else {
        let t = raw_target.trim().to_string();
        if t.is_empty() {
            return Err(bad("缺少用户 target".into()));
        }
        let t_check = t.clone();
        let exists = server
            .store
            .blocking(move |s| s.get_user(&t_check).is_some())
            .await;
        if !exists {
            return Err(bad(format!("用户不存在: {t}")));
        }
        t
    };
    let limit_bytes = match json_i64(&b, "limit_bytes").map_err(bad)? {
        Some(n) => n,
        None => {
            let s = json_str(&b, "limit").ok_or_else(|| bad("缺少 limit（如 1g）或 limit_bytes".into()))?;
            parse_size_bytes(&s).map_err(bad)?
        }
    };
    if limit_bytes <= 0 {
        return Err(bad("配额上限必须大于 0".into()));
    }
    let (scope_c, target_c) = (scope.clone(), target.clone());
    let q = server
        .store
        .blocking(move |s| s.upsert_quota(&scope_c, &target_c, limit_bytes))
        .await
        .map_err(internal)?;
    Ok(quota_json(&q, quota_used(server, &q).await))
}

pub(super) async fn quotas_delete(
    server: &Server,
    user: &SessionUser,
    id_raw: &str,
) -> ApiResult {
    require_admin(user)?;
    let id: i64 = id_raw.parse().map_err(|_| bad("无效的配额 ID".into()))?;
    let removed = server
        .store
        .blocking(move |s| s.delete_quota(id))
        .await
        .map_err(internal)?;
    if !removed {
        return Err((StatusCode::NOT_FOUND, "配额不存在".into()));
    }
    Ok(Value::Null)
}

pub(super) async fn me_usage(server: &Server, user: &SessionUser) -> ApiResult {
    let uname = user.username.clone();
    let (total, owned, quotas) = server
        .store
        .blocking(move |s| {
            Ok::<_, anyhow::Error>((
                s.total_tracked_usage().unwrap_or(0),
                s.file_owner_usage(&uname).unwrap_or(0),
                s.list_quotas()?,
            ))
        })
        .await
        .map_err(internal)?;
    let mut applicable = Vec::new();
    for q in quotas {
        let relevant = if q.scope == "user" {
            q.target == user.username
        } else if user.is_admin {
            true
        } else {
            can(server, &user.username, rel_of_vpath(&q.target), &Method::PUT).await
        };
        if relevant {
            let used = quota_used(server, &q).await;
            applicable.push(quota_json(&q, used));
        }
    }
    Ok(json!({
        "username": user.username,
        "total_bytes": total,
        "total_text": fmt_size(total.max(0) as u64),
        "owned_bytes": owned,
        "owned_text": fmt_size(owned.max(0) as u64),
        "quotas": applicable,
    }))
}
