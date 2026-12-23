//! 公开共享链接管理接口：列表 / 创建 / 撤销。

use super::{as_object, json_i64, json_str, ApiResult};
use crate::api_common::{bad, can, internal, norm_rel, read_json_body, resolve_api_fs_path};
use crate::routes;
use crate::server::Server;
use crate::store::{hash_password, now_ts, SessionUser, ShareRow};
use crate::utils::fmt_time;
use hyper::body::Incoming;
use hyper::{Method, StatusCode};
use serde_json::{json, Value};

fn share_active(row: &ShareRow) -> bool {
    if row.revoked_at.is_some() {
        return false;
    }
    let now = now_ts();
    if row.expires_at.is_some_and(|t| t <= now) {
        return false;
    }
    if let Some(max) = row.max_downloads {
        if row.downloads >= max {
            return false;
        }
    }
    true
}

fn share_json(row: &ShareRow, path_prefix: &str) -> Value {
    let active = share_active(row);
    let status_text = if row.revoked_at.is_some() {
        "已撤销"
    } else if row.expires_at.is_some_and(|t| t <= now_ts()) {
        "已过期"
    } else if row.max_downloads.is_some_and(|m| row.downloads >= m) {
        "下载次数已用完"
    } else {
        "有效"
    };
    let expires_text = match row.expires_at {
        None => "永久有效".to_string(),
        Some(t) => format!("至 {}", fmt_time(t)),
    };
    let downloads_text = match row.max_downloads {
        None => format!("{} 次", row.downloads),
        Some(max) => format!("{}/{}", row.downloads, max),
    };
    let share_url = routes::public_url(
        path_prefix,
        &format!("/{}/{}/{}", routes::ROOT, routes::SEG_SHARE, row.token),
    );
    json!({
        "token": row.token,
        "url": share_url,
        "path": row.path,
        "perm": row.perm,
        "perm_text": if row.perm == "rw" { "读写" } else { "只读" },
        "has_password": row.password_hash.is_some(),
        "expires_at": row.expires_at,
        "expires_text": expires_text,
        "max_downloads": row.max_downloads,
        "downloads": row.downloads,
        "downloads_text": downloads_text,
        "created_by": row.created_by,
        "created_at": row.created_at,
        "created_text": fmt_time(row.created_at),
        "revoked_at": row.revoked_at,
        "active": active,
        "status_text": status_text,
    })
}

pub(super) async fn shares_list(server: &Server, user: &SessionUser) -> ApiResult {
    let created_by = if user.is_admin {
        None
    } else {
        Some(user.username.clone())
    };
    let rows = server
        .store
        .blocking(move |s| s.list_shares(created_by.as_deref()))
        .await
        .map_err(internal)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| share_json(r, &server.args.path_prefix))
        .collect();
    Ok(json!({ "items": items, "total": items.len() }))
}

pub(super) async fn shares_create(
    server: &Server,
    user: &SessionUser,
    body: &mut Option<Incoming>,
) -> ApiResult {
    let b = as_object(read_json_body(body).await.map_err(bad)?).map_err(bad)?;
    let raw_path = json_str(&b, "path").ok_or_else(|| bad("缺少共享路径 path".into()))?;
    let rel = norm_rel(&raw_path).map_err(bad)?;
    let perm = match json_str(&b, "perm").unwrap_or_else(|| "ro".into()).trim().to_lowercase().as_str() {
        "" | "ro" | "read" | "readonly" => "ro".to_string(),
        "rw" | "write" | "readwrite" => "rw".to_string(),
        other => return Err(bad(format!("未知权限: {other}（支持 ro / rw）"))),
    };
    let need_method = if perm == "rw" { Method::PUT } else { Method::GET };
    if !can(server, &user.username, &rel, &need_method).await {
        return Err((StatusCode::FORBIDDEN, "无权分享该路径".into()));
    }
    // 共享目标必须存在（根目录始终视为存在）
    if !rel.is_empty() {
        let target = resolve_api_fs_path(server, &rel).await?;
        if tokio::fs::symlink_metadata(&target).await.is_err() {
            return Err((StatusCode::NOT_FOUND, "共享目标不存在".into()));
        }
    }
    let password = json_str(&b, "password").filter(|s| !s.is_empty());
    let password_hash = match &password {
        Some(pw) => Some(hash_password(pw).map_err(internal)?),
        None => None,
    };
    let expires_in_days = json_i64(&b, "expires_in_days").map_err(bad)?.unwrap_or(0);
    if expires_in_days < 0 || expires_in_days > 3650 {
        return Err(bad("有效天数需在 0–3650 之间（0 表示永久）".into()));
    }
    let expires_at = if expires_in_days > 0 {
        Some(now_ts() + expires_in_days * 86400)
    } else {
        None
    };
    let max_downloads = json_i64(&b, "max_downloads").map_err(bad)?.filter(|n| *n > 0);
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let vpath = if rel.is_empty() { "/".to_string() } else { format!("/{rel}") };
    let row = {
        let (token, vpath, perm, by) = (token.clone(), vpath.clone(), perm.clone(), user.username.clone());
        server
            .store
            .blocking(move |s| {
                s.create_share(
                    &token,
                    &vpath,
                    &perm,
                    password_hash.as_deref(),
                    expires_at,
                    max_downloads,
                    &by,
                )
            })
            .await
            .map_err(internal)?
    };
    server
        .files
        .record_change(&vpath, "share", &user.username, &format!("perm={perm}"))
        .await;
    Ok(share_json(&row, &server.args.path_prefix))
}

pub(super) async fn shares_revoke(
    server: &Server,
    user: &SessionUser,
    token: &str,
) -> ApiResult {
    if token.is_empty() {
        return Err(bad("缺少 token".into()));
    }
    let token_owned = token.to_string();
    let row = server
        .store
        .blocking(move |s| s.get_share(&token_owned))
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "共享链接不存在".to_string()))?;
    if !(user.is_admin || row.created_by == user.username) {
        return Err((StatusCode::FORBIDDEN, "无权撤销该共享链接".into()));
    }
    let token_owned = token.to_string();
    server
        .store
        .blocking(move |s| s.revoke_share(&token_owned))
        .await
        .map_err(internal)?;
    server
        .files
        .record_change(&row.path, "unshare", &user.username, "")
        .await;
    Ok(Value::Null)
}
