//! 分块上传接口：会话创建/查询/中止、分片上传与合并完成。

use super::{as_object, json_i64, json_str, rel_of_vpath, ApiResult};
use crate::api_common::{
    bad, can, internal, map_file_error, norm_rel, read_json_body, resolve_api_fs_path,
};
use crate::server::Server;
use crate::store::{now_ts, SessionUser, UploadSessionRow};
use crate::utils::{fmt_size, fmt_time};
use hyper::body::Incoming;
use hyper::{Method, StatusCode};
use serde_json::{json, Value};

const UPLOAD_SESSION_TTL: i64 = 7 * 86400;
const DEFAULT_CHUNK_SIZE: i64 = 8 * 1024 * 1024;
const MIN_CHUNK_SIZE: i64 = 64 * 1024;
const MAX_CHUNK_SIZE: i64 = 64 * 1024 * 1024;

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

pub(super) async fn uploads_list(server: &Server, user: &SessionUser) -> ApiResult {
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

pub(super) async fn uploads_create(
    server: &Server,
    user: &SessionUser,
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
    user: &SessionUser,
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

pub(super) async fn uploads_get(server: &Server, user: &SessionUser, id: &str) -> ApiResult {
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

pub(super) async fn upload_chunk_put(
    server: &Server,
    body: &mut Option<Incoming>,
    user: &SessionUser,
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
    let mut hasher = sha2::Sha256::new();
    use sha2::Digest;
    let mut written: u64 = 0;
    let mut read_err: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        let data: bytes::Bytes = match chunk {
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
    Ok(json!({
        "idx": idx,
        "offset": offset,
        "size": expected_len,
        "sha256": sha,
        "received_bytes": received,
    }))
}

pub(super) async fn uploads_complete(
    server: &Server,
    user: &SessionUser,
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

pub(super) async fn uploads_abort(server: &Server, user: &SessionUser, id: &str) -> ApiResult {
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
