//! M2 功能 API（`/.cld/api/*`）：回收站、历史版本、共享链接、分块上传、配额、设备凭据、变更日志。
//!
//! 由 `api::dispatch` 的兜底分支调用；鉴权沿用 `handle_api` 已解析的会话用户。
//! 路由按路径段匹配（`segments`），不再做字符串前缀/后缀拼装；各域实现见子模块。

mod changes;
mod devices;
mod quotas;
mod recycle;
mod shares;
mod uploads;
mod versions;

use crate::server::Server;
use crate::utils::fmt_time;
use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode};
use serde_json::{json, Value};

pub(super) type ApiResult = Result<Value, (StatusCode, String)>;

pub(crate) async fn dispatch(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    user: &crate::store::SessionUser,
    method: &Method,
    sub: &str,
) -> Option<ApiResult> {
    let segs: Vec<&str> = sub.split('/').filter(|s| !s.is_empty()).collect();
    let m = method.clone();
    let r = match (m, segs.as_slice()) {
        // ---------------- 回收站 ----------------
        (Method::GET, ["recycle"]) => recycle::list_recycle(server, user).await,
        (Method::POST, ["recycle", id, "restore"]) => {
            recycle::recycle_restore(server, user, id, body).await
        }
        (Method::DELETE, ["recycle", id]) => recycle::recycle_purge(server, user, id).await,
        (Method::DELETE, ["recycle"]) => recycle::recycle_empty(server, user).await,
        // ---------------- 历史版本 ----------------
        (Method::GET, ["files", "versions"]) => versions::versions_list(server, user, req).await,
        (Method::POST, ["files", "versions", "restore"]) => {
            versions::versions_restore(server, user, body).await
        }
        // ---------------- 共享链接 ----------------
        (Method::GET, ["shares"]) => shares::shares_list(server, user).await,
        (Method::POST, ["shares"]) => shares::shares_create(server, user, body).await,
        (Method::DELETE, ["shares", token]) => shares::shares_revoke(server, user, token).await,
        // ---------------- 分块上传 ----------------
        (Method::GET, ["uploads"]) => uploads::uploads_list(server, user).await,
        (Method::POST, ["uploads"]) => uploads::uploads_create(server, user, body).await,
        (Method::GET, ["uploads", id]) => uploads::uploads_get(server, user, id).await,
        (Method::DELETE, ["uploads", id]) => uploads::uploads_abort(server, user, id).await,
        (Method::PUT, ["uploads", id, "chunks", idx]) => {
            uploads::upload_chunk_put(server, body, user, id, idx).await
        }
        (Method::POST, ["uploads", id, "complete"]) => {
            uploads::uploads_complete(server, user, id, body).await
        }
        // ---------------- 配额 ----------------
        (Method::GET, ["admin", "quotas"]) => quotas::quotas_list(server, user).await,
        (Method::POST, ["admin", "quotas"]) => quotas::quotas_upsert(server, user, body).await,
        (Method::DELETE, ["admin", "quotas", id]) => quotas::quotas_delete(server, user, id).await,
        (Method::GET, ["me", "usage"]) => quotas::me_usage(server, user).await,
        // ---------------- 设备凭据 / 会话 ----------------
        (Method::GET, ["me", "devices"]) => devices::devices_list(server, user).await,
        (Method::POST, ["me", "devices"]) => devices::devices_create(server, user, body).await,
        (Method::DELETE, ["me", "devices", id]) => devices::devices_revoke(server, user, id).await,
        (Method::GET, ["me", "sessions"]) => devices::sessions_list(server, req, user).await,
        (Method::DELETE, ["me", "sessions"]) => devices::sessions_revoke_others(server, req, user).await,
        // ---------------- 变更日志 ----------------
        (Method::GET, ["changes"]) => changes::changes_list(server, req, user).await,
        _ => return None,
    };
    Some(r)
}

// ---------------- 通用小工具（各域共用） ----------------

pub(super) fn as_object(v: Value) -> Result<Value, String> {
    match v {
        Value::Null => Ok(json!({})),
        Value::Object(_) => Ok(v),
        _ => Err("参数错误：请求体需要 JSON 对象".to_string()),
    }
}

pub(super) fn json_i64(v: &Value, key: &str) -> Result<Option<i64>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("{key} 必须是整数")),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(None)
            } else {
                t.parse::<i64>()
                    .map(Some)
                    .map_err(|_| format!("{key} 必须是整数"))
            }
        }
        _ => Err(format!("{key} 必须是整数")),
    }
}

pub(super) fn json_str(v: &Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

pub(super) fn json_bool(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "yes" | "on"),
        _ => false,
    }
}

pub(super) fn rel_of_vpath(path: &str) -> &str {
    path.trim_matches('/')
}

pub(super) fn fmt_opt_time(ts: Option<i64>) -> String {
    ts.map(fmt_time).unwrap_or_default()
}
