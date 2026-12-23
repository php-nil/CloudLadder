//! 设备凭据与登录会话管理接口（`/me/devices*`、`/me/sessions`）。

use super::{as_object, fmt_opt_time, json_str, ApiResult};
use crate::api_common::{bad, internal, read_json_body};
use crate::server::Server;
use crate::session::{bearer_token, cookie_token};
use crate::store::{now_ts, SessionUser};
use crate::utils::fmt_time;
use hyper::body::Incoming;
use hyper::{Request, StatusCode};
use serde_json::{json, Value};

fn device_json(d: &crate::store::DeviceRow) -> Value {
    let now = now_ts();
    let active = d.revoked_at.is_none();
    json!({
        "id": d.id,
        "name": d.name,
        "created_at": d.created_at,
        "created_text": fmt_time(d.created_at),
        "last_seen_at": d.last_seen_at,
        "last_seen_text": fmt_opt_time(d.last_seen_at),
        "revoked_at": d.revoked_at,
        "active": active,
        "expired": false,
        "now": now,
    })
}

pub(super) async fn devices_list(server: &Server, user: &SessionUser) -> ApiResult {
    let uid = user.id;
    let rows = server
        .store
        .blocking(move |s| s.list_devices(uid))
        .await
        .map_err(internal)?;
    let items: Vec<Value> = rows.iter().map(device_json).collect();
    Ok(json!({ "items": items, "total": items.len() }))
}

pub(super) async fn devices_create(
    server: &Server,
    user: &SessionUser,
    body: &mut Option<Incoming>,
) -> ApiResult {
    let b = as_object(read_json_body(body).await.map_err(bad)?).map_err(bad)?;
    let mut name = json_str(&b, "name").unwrap_or_default().trim().to_string();
    if name.is_empty() {
        name = "我的设备".to_string();
    }
    if name.chars().count() > 64 {
        name = name.chars().take(64).collect();
    }
    let uid = user.id;
    let (device, token) = server
        .store
        .blocking(move |s| s.create_device(uid, &name))
        .await
        .map_err(internal)?;
    Ok(json!({
        "device": device_json(&device),
        "token": token,
        "hint": "设备令牌只显示这一次，请立即保存。客户端可用它代替登录密码（用户名不变），也可作为 Bearer 令牌调用 API。",
    }))
}

pub(super) async fn devices_revoke(
    server: &Server,
    user: &SessionUser,
    id: &str,
) -> ApiResult {
    if id.is_empty() {
        return Err(bad("缺少设备 id".into()));
    }
    let (uid, did) = (user.id, id.to_string());
    let ok = server
        .store
        .blocking(move |s| s.revoke_device(Some(uid), &did))
        .await
        .map_err(internal)?;
    if !ok {
        return Err((StatusCode::NOT_FOUND, "设备不存在或已吊销".into()));
    }
    Ok(Value::Null)
}

fn current_request_token(req: &Request<()>) -> Option<String> {
    cookie_token(req.headers()).or_else(|| bearer_token(req.headers()))
}

pub(super) async fn sessions_list(
    server: &Server,
    req: &Request<()>,
    user: &SessionUser,
) -> ApiResult {
    let current = current_request_token(req);
    let uid = user.id;
    let rows = server
        .store
        .blocking(move |s| s.list_sessions(uid))
        .await
        .map_err(internal)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|s| {
            json!({
                "current": current.as_deref() == Some(s.token.as_str()),
                "created_at": s.created_at,
                "created_text": fmt_time(s.created_at),
                "expires_at": s.expires_at,
                "expires_text": fmt_time(s.expires_at),
            })
        })
        .collect();
    Ok(json!({ "items": items, "total": items.len() }))
}

pub(super) async fn sessions_revoke_others(
    server: &Server,
    req: &Request<()>,
    user: &SessionUser,
) -> ApiResult {
    let current = current_request_token(req);
    let uid = user.id;
    let n = server
        .store
        .blocking(move |s| s.delete_other_sessions(uid, current.as_deref()))
        .await
        .map_err(internal)?;
    Ok(json!({ "revoked": n }))
}
