//! 管理端只读接口：访问日志、运行指标、统计摘要与目录选择器。

use super::files::read_visible_entries;
use super::users::effective_perm_infos;
use crate::api_common::{bad, internal, norm_rel, query_params, resolve_api_fs_path};
use crate::server::Server;
use crate::store::SessionUser;
use crate::utils::fmt_time;
use anyhow::Result;
use hyper::{Request, StatusCode};
use serde_json::{json, Value};

fn log_item(l: &crate::store::LogRow) -> Value {
    json!({
        "id": l.id,
        "ts": l.ts,
        "time_text": fmt_time(l.ts),
        "username": l.username,
        "method": l.method,
        "path": l.path,
        "status": l.status,
        "ip": l.ip,
    })
}

pub(super) async fn admin_logs(
    server: &Server,
    req: &Request<()>,
) -> Result<Value, (StatusCode, String)> {
    let q = query_params(req);
    let page = q.get("page").and_then(|v| v.parse::<i64>().ok()).unwrap_or(1).max(1);
    let page_size = q
        .get("pageSize")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 200);
    let offset = (page - 1) * page_size;
    let fu = q.get("username").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let fm = q.get("method").map(|s| s.as_str()).filter(|s| !s.is_empty());
    // 键集模式：带 `before_id` 参数时按 `id < before_id` 取下一页（不传表示第一页），
    // 避免深层页 OFFSET 扫描；响应附 `next_before_id` 与 `has_more`。
    if q.contains_key("before_id") {
        let before_id = match q.get("before_id").map(|s| s.as_str()) {
            None | Some("") => None,
            Some(v) => Some(v.parse::<i64>().map_err(|_| bad("无效的 before_id".into()))?),
        };
        let (fu_o, fm_o) = (fu.map(|s| s.to_string()), fm.map(|s| s.to_string()));
        let (total, rows, next) = server
            .store
            .blocking(move |s| {
                let total = s.log_total(fu_o.as_deref(), fm_o.as_deref())?;
                let (rows, next) =
                    s.list_logs_before(before_id, page_size, fu_o.as_deref(), fm_o.as_deref())?;
                Ok::<_, anyhow::Error>((total, rows, next))
            })
            .await
            .map_err(internal)?;
        let items: Vec<Value> = rows.iter().map(log_item).collect();
        return Ok(json!({
            "items": items,
            "total": total,
            "pageSize": page_size,
            "next_before_id": next,
            "has_more": next.is_some(),
        }));
    }
    let (fu_o, fm_o) = (fu.map(|s| s.to_string()), fm.map(|s| s.to_string()));
    let (total, items) = server
        .store
        .blocking(move |s| {
            let (total, rows) = s.list_logs(page_size, offset, fu_o.as_deref(), fm_o.as_deref())?;
            Ok::<_, anyhow::Error>((total, rows))
        })
        .await
        .map_err(internal)?;
    let items: Vec<Value> = items.iter().map(log_item).collect();
    Ok(json!({ "items": items, "total": total, "page": page, "pageSize": page_size }))
}

pub(super) async fn admin_metrics(server: &Server) -> Result<Value, (StatusCode, String)> {
    let db = server.store.metrics_snapshot();
    let (basic_hits, basic_misses) = crate::auth_digest::basic_verify_cache_stats();
    let storage = server.store.storage_settings();
    Ok(json!({
        "db": db,
        "basic_hash_cache": {"hits": basic_hits, "misses": basic_misses},
        "access_log": server.access_logs.snapshot(),
        "pragma": {
            "synchronous": match storage.synchronous {
                crate::store::SynchronousMode::Full => "full",
                crate::store::SynchronousMode::Normal => "normal",
            },
            "cache_size_kib": storage.cache_size_kib,
            "temp_store": match storage.temp_store {
                crate::store::TempStoreMode::Memory => "memory",
                crate::store::TempStoreMode::File => "file",
            },
        },
    }))
}

pub(super) async fn admin_stats(
    server: &Server,
    user: &SessionUser,
) -> Result<Value, (StatusCode, String)> {
    let (users, logs, recent) = server
        .store
        .blocking(|s| s.log_stats())
        .await;
    let (admin_eff, perms) = effective_perm_infos(server, user.id).await;
    let perms_text = if user.is_admin || admin_eff {
        "全部目录（读写）".to_string()
    } else if perms.is_empty() {
        "未分配任何目录".to_string()
    } else {
        perms
            .iter()
            .map(|p| {
                format!(
                    "{}（{}）",
                    p.path,
                    if p.perm == "rw" { "读写" } else { "只读" }
                )
            })
            .collect::<Vec<_>>()
            .join("、")
    };
    Ok(json!({
        "users": users,
        "logs": logs,
        "recent_24h": recent,
        "username": user.username,
        "is_admin": user.is_admin,
        "perms": perms,
        "perms_text": perms_text,
    }))
}

/// `GET /admin/dirs?path=/`：目录选择器数据源，返回指定目录下一层子目录（懒加载），
/// 仅目录项并过滤临时文件与顶层保留名。
/// `recursive=1` 时递归返回整棵目录树（每个节点带 `children`），供 `tree-view` 一次取全树。
pub(super) async fn admin_dirs_json(
    server: &Server,
    req: &Request<()>,
) -> Result<Value, (StatusCode, String)> {
    let q = query_params(req);
    let raw = q.get("path").map(|s| s.as_str()).unwrap_or("/");
    let recursive = q
        .get("recursive")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let rel = norm_rel(raw).map_err(bad)?;
    let fs_dir = resolve_api_fs_path(server, &rel).await?;
    let meta = tokio::fs::symlink_metadata(&fs_dir)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "目录不存在".to_string()))?;
    if !meta.is_dir() {
        return Err(bad("不是目录".to_string()));
    }
    let at_root = rel.is_empty();
    let children: Vec<Value> = if recursive {
        dir_tree_children(&fs_dir, rel.clone()).await
    } else {
        let entries = read_visible_entries(&fs_dir, at_root)
            .await
            .map_err(|e| internal(e.into()))?;
        let mut children: Vec<Value> = Vec::new();
        for (name, path, m) in entries {
            if !m.is_dir() {
                continue;
            }
            let child_rel = if at_root { name.clone() } else { format!("{rel}/{name}") };
            let has_children = dir_has_subdirs(&path).await;
            children.push(json!({
                "path": format!("/{child_rel}"),
                "name": name,
                "has_children": has_children,
            }));
        }
        children.sort_by(|a, b| {
            let an = a["name"].as_str().unwrap_or("").to_lowercase();
            let bn = b["name"].as_str().unwrap_or("").to_lowercase();
            an.cmp(&bn)
        });
        children
    };
    let display_name = if at_root {
        "根目录（全部文件）".to_string()
    } else {
        rel.rsplit('/').next().unwrap_or("").to_string()
    };
    Ok(json!({
        "path": if at_root { "/".to_string() } else { format!("/{rel}") },
        "name": display_name,
        "has_children": !children.is_empty(),
        "children": children,
    }))
}

/// 递归构造目录树节点（仅目录项，过滤临时名；子目录按名称升序）。
fn dir_tree_children<'a>(
    dir_fs: &'a std::path::Path,
    rel: String,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<Value>> + Send + 'a>> {
    Box::pin(async move {
        let Ok(entries) = read_visible_entries(dir_fs, false).await else {
            return Vec::new();
        };
        let mut out: Vec<Value> = Vec::new();
        for (name, path, m) in entries {
            if !m.is_dir() {
                continue;
            }
            let child_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            let children = dir_tree_children(&path, child_rel.clone()).await;
            out.push(json!({
                "path": format!("/{child_rel}"),
                "name": name,
                "has_children": !children.is_empty(),
                "children": children,
            }));
        }
        out.sort_by(|a, b| {
            let an = a["name"].as_str().unwrap_or("").to_lowercase();
            let bn = b["name"].as_str().unwrap_or("").to_lowercase();
            an.cmp(&bn)
        });
        out
    })
}

/// 目录下一层是否存在（非临时名）子目录，供 `has_children` 标记展开箭头。
async fn dir_has_subdirs(path: &std::path::Path) -> bool {
    read_visible_entries(path, false)
        .await
        .map(|entries| entries.iter().any(|(_, _, m)| m.is_dir()))
        .unwrap_or(false)
}
