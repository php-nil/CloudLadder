//! 历史版本接口：按路径列出版本 / 回滚到指定版本。

use super::{as_object, json_i64, json_str, ApiResult};
use crate::api_common::{
    bad, can, internal, map_file_error, norm_rel, query_params, read_json_body, resolve_api_fs_path,
};
use crate::server::Server;
use crate::store::SessionUser;
use crate::utils::{fmt_size, fmt_time};
use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode};
use serde_json::{json, Value};

pub(super) async fn versions_list(
    server: &Server,
    user: &SessionUser,
    req: &Request<()>,
) -> ApiResult {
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

pub(super) async fn versions_restore(
    server: &Server,
    user: &SessionUser,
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
    server
        .files
        .restore_version(&dest, version, &user.username)
        .await
        .map_err(map_file_error)?;
    Ok(json!({ "path": format!("/{rel}"), "version": version }))
}
