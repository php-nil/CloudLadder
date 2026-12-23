//! 增量变更日志接口（`/changes`）：按游标分页返回可见变更。

use super::{rel_of_vpath, ApiResult};
use crate::api_common::{can, internal, query_params};
use crate::server::Server;
use crate::store::{ChangeRow, SessionUser};
use crate::utils::fmt_time;
use hyper::{Method, Request};
use serde_json::{json, Value};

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

pub(super) async fn changes_list(
    server: &Server,
    req: &Request<()>,
    user: &SessionUser,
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
