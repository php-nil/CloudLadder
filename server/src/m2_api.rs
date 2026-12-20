//! M2 功能 API（`/.cld/api/*`）：回收站、历史版本、共享链接、分块上传、配额、设备凭据、变更日志。
//!
//! 由 `api.rs::dispatch` 的兜底分支调用；鉴权沿用 `handle_api` 已解析的会话用户。
//! 路由按路径段匹配（`segments`），不再做字符串前缀/后缀拼装。

use crate::api_common::{
    bad, can, fmt_size, fmt_time, internal, map_file_error, norm_rel, query_params,
    read_json_body, resolve_api_fs_path,
};
use crate::file_service::RestoreConflict;
use crate::routes;
use crate::server::Server;
use crate::session::{bearer_token, cookie_token};
use crate::store::{
    hash_password, now_ts, ChangeRow, QuotaRow, RecycleRow, ShareRow, UploadSessionRow,
};
use anyhow::Result;
use bytes::Bytes;
use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const UPLOAD_SESSION_TTL: i64 = 7 * 86400;
const DEFAULT_CHUNK_SIZE: i64 = 8 * 1024 * 1024;
const MIN_CHUNK_SIZE: i64 = 64 * 1024;
const MAX_CHUNK_SIZE: i64 = 64 * 1024 * 1024;

type ApiResult = Result<Value, (StatusCode, String)>;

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
        (Method::GET, ["recycle"]) => list_recycle(server, user).await,
        (Method::POST, ["recycle", id, "restore"]) => recycle_restore(server, user, id, body).await,
        (Method::DELETE, ["recycle", id]) => recycle_purge(server, user, id).await,
        (Method::DELETE, ["recycle"]) => recycle_empty(server, user).await,
        // ---------------- 历史版本 ----------------
        (Method::GET, ["files", "versions"]) => versions_list(server, user, req).await,
        (Method::POST, ["files", "versions", "restore"]) => versions_restore(server, user, body).await,
        // ---------------- 共享链接 ----------------
        (Method::GET, ["shares"]) => shares_list(server, user).await,
        (Method::POST, ["shares"]) => shares_create(server, user, body).await,
        (Method::DELETE, ["shares", token]) => shares_revoke(server, user, token).await,
        // ---------------- 分块上传 ----------------
        (Method::GET, ["uploads"]) => uploads_list(server, user).await,
        (Method::POST, ["uploads"]) => uploads_create(server, user, body).await,
        (Method::GET, ["uploads", id]) => uploads_get(server, user, id).await,
        (Method::DELETE, ["uploads", id]) => uploads_abort(server, user, id).await,
        (Method::PUT, ["uploads", id, "chunks", idx]) => {
            upload_chunk_put(server, req, body, user, id, idx).await
        }
        (Method::POST, ["uploads", id, "complete"]) => uploads_complete(server, user, id, body).await,
        // ---------------- 配额 ----------------
        (Method::GET, ["admin", "quotas"]) => quotas_list(server, user).await,
        (Method::POST, ["admin", "quotas"]) => quotas_upsert(server, user, body).await,
        (Method::DELETE, ["admin", "quotas", id]) => quotas_delete(server, user, id).await,
        (Method::GET, ["me", "usage"]) => me_usage(server, user).await,
        // ---------------- 设备凭据 / 会话 ----------------
        (Method::GET, ["me", "devices"]) => devices_list(server, user).await,
        (Method::POST, ["me", "devices"]) => devices_create(server, user, body).await,
        (Method::DELETE, ["me", "devices", id]) => devices_revoke(server, user, id).await,
        (Method::GET, ["me", "sessions"]) => sessions_list(server, req, user).await,
        (Method::DELETE, ["me", "sessions"]) => sessions_revoke_others(server, req, user).await,
        // ---------------- 变更日志 ----------------
        (Method::GET, ["changes"]) => changes_list(server, req, user).await,
        _ => return None,
    };
    Some(r)
}

// ---------------- 通用小工具 ----------------

fn as_object(v: Value) -> Result<Value, String> {
    match v {
        Value::Null => Ok(json!({})),
        Value::Object(_) => Ok(v),
        _ => Err("参数错误：请求体需要 JSON 对象".to_string()),
    }
}

fn json_i64(v: &Value, key: &str) -> Result<Option<i64>, String> {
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

fn json_str(v: &Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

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

fn rel_of_vpath(path: &str) -> &str {
    path.trim_matches('/')
}

fn fmt_opt_time(ts: Option<i64>) -> String {
    ts.map(fmt_time).unwrap_or_default()
}

fn json_bool(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "yes" | "on"),
        _ => false,
    }
}

async fn require_admin(user: &crate::store::SessionUser) -> Result<(), (StatusCode, String)> {
    if !user.is_admin {
        return Err((StatusCode::FORBIDDEN, "需要管理员权限".to_string()));
    }
    Ok(())
}

// ---------------- 回收站 ----------------

fn recycle_json(row: &RecycleRow, can_restore: bool, can_purge: bool) -> Value {
    let now = now_ts();
    let expires_text = match row.expires_at {
        None => "永久保留".to_string(),
        Some(t) if t < now => "已过期（将被自动清理）".to_string(),
        Some(t) => format!("保留至 {}", fmt_time(t)),
    };
    json!({
        "id": row.id,
        "orig_path": row.orig_path,
        "kind": row.kind,
        "kind_text": if row.kind == "dir" { "目录" } else { "文件" },
        "size": row.size,
        "size_text": fmt_size(row.size.max(0) as u64),
        "deleted_by": row.deleted_by,
        "deleted_at": row.deleted_at,
        "deleted_text": fmt_time(row.deleted_at),
        "expires_at": row.expires_at,
        "expires_text": expires_text,
        "can_restore": can_restore,
        "can_purge": can_purge,
    })
}

async fn list_recycle(server: &Server, user: &crate::store::SessionUser) -> ApiResult {
    let rows = server
        .store
        .blocking(|s| s.list_recycle())
        .await
        .map_err(internal)?;
    let mut items = Vec::new();
    for row in rows {
        let can_write = can(server, &user.username, rel_of_vpath(&row.orig_path), &Method::PUT).await;
        let can_purge = user.is_admin || row.deleted_by == user.username;
        if !can_write && !can_purge {
            continue;
        }
        // 保留根目录不可恢复（不会出现在这里，防御性处理）
        let can_restore = can_write && row.orig_path != "/";
        items.push(recycle_json(&row, can_restore, can_purge));
    }
    Ok(json!({ "items": items, "total": items.len() }))
}

async fn recycle_restore(
    server: &Server,
    user: &crate::store::SessionUser,
    id: &str,
    body: &mut Option<Incoming>,
) -> ApiResult {
    if id.is_empty() {
        return Err(bad("缺少条目 id".into()));
    }
    let b = as_object(read_json_body(body).await.map_err(bad)?).map_err(bad)?;
    let id_owned = id.to_string();
    let row = server
        .store
        .blocking(move |s| s.get_recycle(&id_owned))
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "回收站条目不存在".to_string()))?;
    let rel = norm_rel(&row.orig_path).map_err(bad)?;
    if rel.is_empty() {
        return Err(bad("不能恢复到根目录".into()));
    }
    if !can(server, &user.username, &rel, &Method::PUT).await {
        return Err((StatusCode::FORBIDDEN, "无权恢复到原位置".into()));
    }
    let dest = resolve_api_fs_path(server, &rel).await?;
    let overwrite = json_bool(&b, "overwrite");
    match server
        .files
        .restore_recycle(id, &dest, &user.username, overwrite)
        .await
    {
        Ok(()) => Ok(json!({ "path": row.orig_path })),
        Err(e) if e.downcast_ref::<RestoreConflict>().is_some() => {
            Err((StatusCode::CONFLICT, e.to_string()))
        }
        Err(e) => Err(map_file_error(e)),
    }
}

async fn recycle_purge(
    server: &Server,
    user: &crate::store::SessionUser,
    id: &str,
) -> ApiResult {
    if id.is_empty() {
        return Err(bad("缺少条目 id".into()));
    }
    let id_owned = id.to_string();
    let row = server
        .store
        .blocking(move |s| s.get_recycle(&id_owned))
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "回收站条目不存在".to_string()))?;
    if !(user.is_admin || row.deleted_by == user.username) {
        return Err((StatusCode::FORBIDDEN, "无权彻底删除该条目".into()));
    }
    server.files.purge_recycle(id).await.map_err(internal)?;
    Ok(Value::Null)
}

async fn recycle_empty(server: &Server, user: &crate::store::SessionUser) -> ApiResult {
    require_admin(user).await?;
    let rows = server
        .store
        .blocking(|s| s.list_recycle())
        .await
        .map_err(internal)?;
    let mut removed = 0usize;
    for row in rows {
        if server.files.purge_recycle(&row.id).await.is_ok() {
            removed += 1;
        }
    }
    Ok(json!({ "removed": removed }))
}

// ---------------- 历史版本 ----------------

async fn versions_list(server: &Server, user: &crate::store::SessionUser, req: &Request<()>) -> ApiResult {
    let q = query_params(req);
    let raw = q.get("path").map(|s| s.as_str()).unwrap_or("");
    let rel = norm_rel(raw).map_err(bad)?;
    if rel.is_empty() {
        return Err(bad("缺少文件路径 path".into()));
    }
    if !can(server, &user.username, &rel, &Method::GET).await {
        return Err((StatusCode::FORBIDDEN, "无权查看该文件的版本".into()));
    }
    let vpath = format!("/{rel}");
    let vp = vpath.clone();
    let rows = server
        .store
        .blocking(move |s| s.list_versions(&vp))
        .await
        .map_err(internal)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|v| {
            json!({
                "version": v.version,
                "size": v.size,
                "size_text": fmt_size(v.size.max(0) as u64),
                "mtime": v.mtime,
                "mtime_text": if v.mtime > 0 { fmt_time(v.mtime) } else { String::new() },
                "sha256": v.sha256,
                "sha256_short": v.sha256.chars().take(12).collect::<String>(),
                "created_by": v.created_by,
                "created_at": v.created_at,
                "created_text": fmt_time(v.created_at),
                "note": v.note,
            })
        })
        .collect();
    Ok(json!({ "path": vpath, "items": items, "total": items.len() }))
}

async fn versions_restore(
    server: &Server,
    user: &crate::store::SessionUser,
    body: &mut Option<Incoming>,
) -> ApiResult {
    let b = as_object(read_json_body(body).await.map_err(bad)?).map_err(bad)?;
    let raw_path = json_str(&b, "path").ok_or_else(|| bad("缺少文件路径 path".into()))?;
    let version = json_i64(&b, "version")
        .map_err(bad)?
        .ok_or_else(|| bad("缺少版本号 version".into()))?;
    if version <= 0 {
        return Err(bad("版本号不合法".into()));
    }
    let rel = norm_rel(&raw_path).map_err(bad)?;
    if rel.is_empty() {
        return Err(bad("不能对根目录恢复版本".into()));
    }
    if !can(server, &user.username, &rel, &Method::PUT).await {
        return Err((StatusCode::FORBIDDEN, "无权修改该文件".into()));
    }
    let dest = resolve_api_fs_path(server, &rel).await?;
    match server
        .files
        .restore_version(&dest, version, &user.username)
        .await
    {
        Ok(()) => Ok(json!({ "path": format!("/{rel}"), "version": version })),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("历史版本不存在") {
                Err((StatusCode::NOT_FOUND, msg))
            } else {
                Err(map_file_error(e))
            }
        }
    }
}

// ---------------- 共享链接 ----------------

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

async fn shares_list(server: &Server, user: &crate::store::SessionUser) -> ApiResult {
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

async fn shares_create(
    server: &Server,
    user: &crate::store::SessionUser,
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

async fn shares_revoke(
    server: &Server,
    user: &crate::store::SessionUser,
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

// ---------------- 分块上传 ----------------

fn chunk_count(total_size: i64, chunk_size: i64) -> i64 {
    if total_size <= 0 {
        0
    } else {
        (total_size + chunk_size - 1) / chunk_size
    }
}

fn upload_session_json(s: &UploadSessionRow, uploaded: &[i64]) -> Value {
    let count = chunk_count(s.total_size, s.chunk_size);
    json!({
        "id": s.id,
        "path": s.path,
        "username": s.username,
        "total_size": s.total_size,
        "size_text": fmt_size(s.total_size.max(0) as u64),
        "chunk_size": s.chunk_size,
        "chunk_count": count,
        "received_bytes": s.received_bytes,
        "received_text": fmt_size(s.received_bytes.max(0) as u64),
        "state": s.state,
        "uploaded": uploaded,
        "uploaded_count": uploaded.len(),
        "created_text": fmt_time(s.created_at),
        "updated_text": fmt_time(s.updated_at),
        "expires_at": s.expires_at,
    })
}

async fn uploads_list(server: &Server, user: &crate::store::SessionUser) -> ApiResult {
    let uname = user.username.clone();
    let rows = server
        .store
        .blocking(move |s| {
            let sessions = s.list_upload_sessions(&uname, "open")?;
            let mut out = Vec::with_capacity(sessions.len());
            for sess in sessions {
                let chunks = s.list_upload_chunks(&sess.id).unwrap_or_default();
                out.push((sess, chunks));
            }
            Ok::<_, anyhow::Error>(out)
        })
        .await
        .map_err(internal)?;
    let mut items = Vec::new();
    for (s, chunks) in rows {
        let idxs: Vec<i64> = chunks.into_iter().map(|c| c.idx).collect();
        items.push(upload_session_json(&s, &idxs));
    }
    Ok(json!({ "items": items, "total": items.len() }))
}

async fn uploads_create(
    server: &Server,
    user: &crate::store::SessionUser,
    body: &mut Option<Incoming>,
) -> ApiResult {
    let b = as_object(read_json_body(body).await.map_err(bad)?).map_err(bad)?;
    let raw_path = json_str(&b, "path").ok_or_else(|| bad("缺少目标文件路径 path".into()))?;
    let rel = norm_rel(&raw_path).map_err(bad)?;
    if rel.is_empty() {
        return Err(bad("目标路径不能为空".into()));
    }
    if !can(server, &user.username, &rel, &Method::PUT).await {
        return Err((StatusCode::FORBIDDEN, "无权写入该路径".into()));
    }
    let dest = resolve_api_fs_path(server, &rel).await?;
    if tokio::fs::symlink_metadata(&dest)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        return Err(bad("目标是一个已存在的目录".into()));
    }
    let total_size = json_i64(&b, "total_size")
        .map_err(bad)?
        .ok_or_else(|| bad("缺少 total_size".into()))?;
    if total_size < 0 {
        return Err(bad("total_size 不能为负".into()));
    }
    let chunk_size = json_i64(&b, "chunk_size")
        .map_err(bad)?
        .unwrap_or(DEFAULT_CHUNK_SIZE)
        .clamp(MIN_CHUNK_SIZE, MAX_CHUNK_SIZE);
    let id = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let expires_at = Some(now_ts() + UPLOAD_SESSION_TTL);
    let vpath = format!("/{rel}");
    let (sess_id, uname) = (id.clone(), user.username.clone());
    let s = server
        .store
        .blocking(move |s| {
            s.create_upload_session(&sess_id, &vpath, &uname, total_size, chunk_size, expires_at)
        })
        .await
        .map_err(internal)?;
    tokio::fs::create_dir_all(server.files.uploads_dir().join(&id))
        .await
        .map_err(|e| internal(e.into()))?;
    Ok(upload_session_json(&s, &[]))
}

/// 校验上传会话存在、归属当前用户、状态与有效期。
async fn load_upload_session(
    server: &Server,
    user: &crate::store::SessionUser,
    id: &str,
) -> Result<UploadSessionRow, (StatusCode, String)> {
    let id_owned = id.to_string();
    let s = server
        .store
        .blocking(move |s| s.get_upload_session(&id_owned))
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "上传会话不存在".to_string()))?;
    if !(user.is_admin || s.username == user.username) {
        return Err((StatusCode::FORBIDDEN, "无权访问该上传会话".into()));
    }
    Ok(s)
}

async fn uploads_get(server: &Server, user: &crate::store::SessionUser, id: &str) -> ApiResult {
    let s = load_upload_session(server, user, id).await?;
    let sess_id = s.id.clone();
    let chunks = server
        .store
        .blocking(move |st| st.list_upload_chunks(&sess_id))
        .await
        .map_err(internal)?;
    let idxs: Vec<i64> = chunks.iter().map(|c| c.idx).collect();
    Ok(upload_session_json(&s, &idxs))
}

async fn upload_chunk_put(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    user: &crate::store::SessionUser,
    id: &str,
    idx_raw: &str,
) -> ApiResult {
    let idx: i64 = idx_raw.parse().map_err(|_| bad("分片序号不合法".into()))?;
    if idx < 0 {
        return Err(bad("分片序号不合法".into()));
    }
    let s = load_upload_session(server, user, id).await?;
    if s.state != "open" {
        return Err((StatusCode::CONFLICT, format!("上传会话已结束（{}）", s.state)));
    }
    if s.expires_at.is_some_and(|t| t < now_ts()) {
        return Err((StatusCode::GONE, "上传会话已过期".into()));
    }
    let rel = rel_of_vpath(&s.path);
    if !can(server, &user.username, rel, &Method::PUT).await {
        return Err((StatusCode::FORBIDDEN, "无权写入该路径".into()));
    }
    let count = chunk_count(s.total_size, s.chunk_size);
    if idx >= count {
        return Err(bad(format!("分片序号超出范围（共 {count} 片）")));
    }
    let offset = idx * s.chunk_size;
    let expected_len = (s.total_size - offset).min(s.chunk_size) as u64;
    let Some(incoming) = body.take() else {
        return Err(bad("缺少分片内容".into()));
    };
    let dir = server.files.uploads_dir().join(id);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| internal(e.into()))?;
    let tmp = dir.join(format!("{idx}.part.tmp"));
    let final_part = dir.join(format!("{idx}.part"));
    use futures_util::StreamExt;
    let mut stream = http_body_util::BodyDataStream::new(incoming);
    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| internal(e.into()))?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut read_err: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        let data: Bytes = match chunk {
            Ok(d) => d,
            Err(e) => {
                read_err = Some(format!("读取分片内容失败: {e}"));
                break;
            }
        };
        written += data.len() as u64;
        if written > expected_len {
            read_err = Some(format!(
                "分片过大：期望 {expected_len} 字节，已收到超过上限"
            ));
            break;
        }
        if let Err(e) = tokio::io::AsyncWriteExt::write_all(&mut file, &data).await {
            read_err = Some(format!("写入分片失败: {e}"));
            break;
        }
        hasher.update(&data);
    }
    drop(file);
    if let Some(msg) = read_err {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(bad(msg));
    }
    if written != expected_len {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(bad(format!(
            "分片大小不匹配：期望 {expected_len} 字节，实际收到 {written} 字节"
        )));
    }
    tokio::fs::rename(&tmp, &final_part)
        .await
        .map_err(|e| internal(e.into()))?;
    let sha = hex::encode(hasher.finalize());
    let sid = id.to_string();
    let (sha_c, sha_ret) = (sha.clone(), sha.clone());
    let received = server
        .store
        .blocking(move |s| s.upsert_upload_chunk(&sid, idx, offset, expected_len as i64, &sha_c))
        .await
        .map_err(internal)?;
    let sha = sha_ret;
    let _ = req;
    Ok(json!({
        "idx": idx,
        "offset": offset,
        "size": expected_len,
        "sha256": sha,
        "received_bytes": received,
    }))
}

async fn uploads_complete(
    server: &Server,
    user: &crate::store::SessionUser,
    id: &str,
    _body: &mut Option<Incoming>,
) -> ApiResult {
    let s = load_upload_session(server, user, id).await?;
    if s.state != "open" {
        return Err((StatusCode::CONFLICT, format!("上传会话已结束（{}）", s.state)));
    }
    if s.expires_at.is_some_and(|t| t < now_ts()) {
        return Err((StatusCode::GONE, "上传会话已过期".into()));
    }
    let rel = rel_of_vpath(&s.path);
    if !can(server, &user.username, rel, &Method::PUT).await {
        return Err((StatusCode::FORBIDDEN, "无权写入该路径".into()));
    }
    let count = chunk_count(s.total_size, s.chunk_size);
    let sid = id.to_string();
    let chunks = server
        .store
        .blocking(move |st| st.list_upload_chunks(&sid))
        .await
        .map_err(internal)?;
    let mut got = vec![false; count as usize];
    for c in &chunks {
        if c.idx < 0 || c.idx >= count {
            return Err(bad("分片记录异常".into()));
        }
        let expected_off = c.idx * s.chunk_size;
        let expected_len = (s.total_size - expected_off).min(s.chunk_size);
        if c.offset != expected_off || c.size != expected_len {
            return Err(bad(format!("分片 {} 元数据异常", c.idx)));
        }
        let part = server.files.uploads_dir().join(id).join(format!("{}.part", c.idx));
        let meta = tokio::fs::symlink_metadata(&part)
            .await
            .map_err(|_| bad(format!("分片 {} 内容文件缺失，请重新上传该分片", c.idx)))?;
        if meta.len() != expected_len as u64 {
            return Err(bad(format!(
                "分片 {} 大小不匹配，请重新上传该分片",
                c.idx
            )));
        }
        got[c.idx as usize] = true;
    }
    if let Some(missing) = got.iter().position(|v| !v) {
        return Err(bad(format!(
            "分片不完整：缺少第 {missing} 片（已上传 {}/{}）",
            chunks.len(),
            count
        )));
    }
    let dest = resolve_api_fs_path(server, rel).await?;
    let mut staged = server
        .files
        .begin_write(&dest, &user.username)
        .await
        .map_err(map_file_error)?;
    let dir = server.files.uploads_dir().join(id);
    for idx in 0..count {
        let part = dir.join(format!("{idx}.part"));
        let mut f = match tokio::fs::File::open(&part).await {
            Ok(f) => f,
            Err(e) => {
                staged.abort().await;
                return Err(internal(e.into()));
            }
        };
        if let Err(e) = staged.copy_from(&mut f).await {
            staged.abort().await;
            return Err(internal(e.into()));
        }
    }
    if let Err(e) = staged.finish().await {
        return Err(map_file_error(e));
    }
    let sid = id.to_string();
    let _ = server
        .store
        .blocking(move |st| st.set_upload_state(&sid, "completed"))
        .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    Ok(json!({
        "id": id,
        "path": s.path,
        "size": s.total_size,
        "size_text": fmt_size(s.total_size.max(0) as u64),
    }))
}

async fn uploads_abort(server: &Server, user: &crate::store::SessionUser, id: &str) -> ApiResult {
    let s = load_upload_session(server, user, id).await?;
    let _ = tokio::fs::remove_dir_all(server.files.uploads_dir().join(&s.id)).await;
    let sid = s.id.clone();
    server
        .store
        .blocking(move |st| st.delete_upload_session(&sid))
        .await
        .map_err(internal)?;
    Ok(Value::Null)
}

// ---------------- 配额 ----------------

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

async fn quotas_list(server: &Server, user: &crate::store::SessionUser) -> ApiResult {
    require_admin(user).await?;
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

async fn quotas_upsert(
    server: &Server,
    user: &crate::store::SessionUser,
    body: &mut Option<Incoming>,
) -> ApiResult {
    require_admin(user).await?;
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

async fn quotas_delete(
    server: &Server,
    user: &crate::store::SessionUser,
    id_raw: &str,
) -> ApiResult {
    require_admin(user).await?;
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

async fn me_usage(server: &Server, user: &crate::store::SessionUser) -> ApiResult {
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

// ---------------- 设备凭据 / 会话 ----------------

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

async fn devices_list(server: &Server, user: &crate::store::SessionUser) -> ApiResult {
    let uid = user.id;
    let rows = server
        .store
        .blocking(move |s| s.list_devices(uid))
        .await
        .map_err(internal)?;
    let items: Vec<Value> = rows.iter().map(device_json).collect();
    Ok(json!({ "items": items, "total": items.len() }))
}

async fn devices_create(
    server: &Server,
    user: &crate::store::SessionUser,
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

async fn devices_revoke(
    server: &Server,
    user: &crate::store::SessionUser,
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

async fn sessions_list(
    server: &Server,
    req: &Request<()>,
    user: &crate::store::SessionUser,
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

async fn sessions_revoke_others(
    server: &Server,
    req: &Request<()>,
    user: &crate::store::SessionUser,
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

// ---------------- 变更日志 ----------------

fn change_json(c: &ChangeRow) -> Value {
    json!({
        "seq": c.seq,
        "ts": c.ts,
        "time_text": fmt_time(c.ts),
        "path": c.path,
        "kind": c.kind,
        "username": c.username,
        "detail": c.detail,
    })
}

async fn changes_list(
    server: &Server,
    req: &Request<()>,
    user: &crate::store::SessionUser,
) -> ApiResult {
    let q = query_params(req);
    let since = q
        .get("cursor")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    let (purged, latest) = server
        .store
        .blocking(|s| (s.changes_purged_seq(), s.latest_change_seq()))
        .await;
    if since < purged {
        // 游标早于已裁剪的变更日志：增量结果不完整，要求客户端全量重扫。
        return Ok(json!({
            "items": [],
            "next_cursor": latest,
            "expired": true,
        }));
    }
    let mut cursor = since;
    let mut items: Vec<Value> = Vec::new();
    let mut scanned = 0i64;
    'outer: while cursor < latest && scanned < 5000 {
        let batch_cursor = cursor;
        let batch = server
            .store
            .blocking(move |s| s.list_changes(batch_cursor, 200))
            .await
            .map_err(internal)?;
        if batch.is_empty() {
            break;
        }
        for ch in batch {
            cursor = ch.seq;
            scanned += 1;
            let visible = if user.is_admin {
                true
            } else {
                can(server, &user.username, rel_of_vpath(&ch.path), &Method::GET).await
            };
            if visible {
                items.push(change_json(&ch));
                if items.len() >= limit as usize {
                    break 'outer;
                }
            }
            if cursor >= latest {
                break 'outer;
            }
        }
    }
    let next_cursor = if items.len() >= limit as usize {
        cursor
    } else {
        latest.max(cursor)
    };
    Ok(json!({
        "items": items,
        "next_cursor": next_cursor,
        "expired": false,
    }))
}
