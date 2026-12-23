//! 回收站接口：列表 / 恢复 / 彻底删除 / 清空。

use super::{as_object, json_bool, rel_of_vpath, ApiResult};
use crate::api_common::{
    bad, can, internal, map_file_error, norm_rel, read_json_body, require_admin,
    resolve_api_fs_path,
};
use crate::server::Server;
use crate::store::{now_ts, RecycleRow, SessionUser};
use crate::utils::{fmt_size, fmt_time};
use hyper::body::Incoming;
use hyper::{Method, StatusCode};
use serde_json::{json, Value};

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

pub(super) async fn list_recycle(server: &Server, user: &SessionUser) -> ApiResult {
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

pub(super) async fn recycle_restore(
    server: &Server,
    user: &SessionUser,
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
    server
        .files
        .restore_recycle(id, &dest, &user.username, overwrite)
        .await
        .map_err(map_file_error)?;
    Ok(json!({ "path": row.orig_path }))
}

pub(super) async fn recycle_purge(
    server: &Server,
    user: &SessionUser,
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

pub(super) async fn recycle_empty(server: &Server, user: &SessionUser) -> ApiResult {
    require_admin(user)?;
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
