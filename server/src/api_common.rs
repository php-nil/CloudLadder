//! `/.cld/api` JSON 接口的共享辅助函数。
//!
//! 由 `api.rs`（管理/用户/文件接口）与 `m2_api.rs`（M2 功能接口）共用，
//! `share.rs` 也复用其中的格式化辅助；避免两个 dispatch 模块互相引用。

use crate::fs_path::{
    guard_root_contained, is_valid_request_component, resolve_fs_path, uses_short_name_alias,
    FsPathResolution,
};
use crate::http_utils::body_full;
use crate::server::{Response, Server};
use bytes::Bytes;
use headers::{ContentLength, HeaderMapExt};
use hyper::body::Incoming;
use hyper::header::{HeaderValue, CONTENT_TYPE};
use hyper::{Method, Request, StatusCode};
use serde_json::{json, Value};
use std::path::PathBuf;

// ---------------- 响应与解析 ----------------

pub(crate) fn send_json(res: &mut Response, status: StatusCode, body: &Value) {
    let data = serde_json::to_vec(body).unwrap_or_else(|_| b"{\"code\":500,\"msg\":\"serialize error\",\"data\":null}".to_vec());
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
    res.headers_mut().typed_insert(ContentLength(data.len() as u64));
    *res.status_mut() = status;
    *res.body_mut() = body_full(Bytes::from(data));
}

pub(crate) fn ok(res: &mut Response, data: Value) {
    send_json(res, StatusCode::OK, &json!({"code": 0, "msg": "ok", "data": data}));
}

pub(crate) fn fail(res: &mut Response, status: StatusCode, msg: impl Into<String>) {
    send_json(
        res,
        status,
        &json!({"code": status.as_u16(), "msg": msg.into(), "data": null}),
    );
}

pub(crate) fn bad(msg: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, msg)
}

pub(crate) fn internal(err: anyhow::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

pub(crate) fn query_params(req: &Request<()>) -> std::collections::HashMap<String, String> {
    req.uri()
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (urlencoding::decode(k).map(|s| s.to_string()).unwrap_or_else(|_| k.to_string()),
             urlencoding::decode(v).map(|s| s.to_string()).unwrap_or_else(|_| v.to_string()))
        })
        .collect()
}

pub(crate) async fn read_json_body(body: &mut Option<Incoming>) -> Result<Value, String> {
    let Some(incoming) = body.take() else {
        return Ok(Value::Null);
    };
    use http_body_util::BodyExt;
    let collected = incoming.collect().await.map_err(|e| format!("读取请求体失败: {e}"))?;
    let bytes = collected.to_bytes();
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("请求体不是合法 JSON: {e}"))
}

// ---------------- 路径与权限 ----------------

/// 把用户传入的 "/a/b" 规范化为相对路径 "a/b"（根为 ""）
pub(crate) fn norm_rel(input: &str) -> Result<String, String> {
    let raw = input.trim();
    let trimmed = raw.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.contains('\\')
            || seg.contains('\0')
            || crate::file_service::is_temp_file_name(seg)
        {
            return Err("路径不合法".to_string());
        }
        // 顶层保留名（含大小写与 Windows 尾点/空格变体）不可通过用户路径写入
        if parts.is_empty() && crate::routes::is_reserved_root(seg) {
            return Err("路径使用了保留名".to_string());
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

/// 与 WebDAV 入口共用的文件路径解析：拒绝 8.3 短名 / NTFS 流等别名、
/// 逐段匹配真实目录项（Windows 下大小写不敏感保留真实项名），并做符号链接越界防护。
pub(crate) async fn resolve_api_fs_path(server: &Server, rel: &str) -> Result<PathBuf, (StatusCode, String)> {
    let root = &server.args.serve_path;
    if crate::routes::is_reserved_rel(rel) {
        return Err(bad("路径使用了保留名".to_string()));
    }
    if uses_short_name_alias(root, rel).await {
        return Err(bad("路径不合法".to_string()));
    }
    if !rel.is_empty() && rel.split('/').any(|seg| !is_valid_request_component(seg)) {
        return Err(bad("路径不合法".to_string()));
    }
    let path = match resolve_fs_path(root, rel).await {
        FsPathResolution::Found(path) => path,
        FsPathResolution::Alias => {
            return Err((StatusCode::FORBIDDEN, "路径包含别名或非法分量".into()))
        }
        FsPathResolution::Invalid => return Err(bad("路径不合法".to_string())),
    };
    if guard_root_contained(root, server.args.external_symlinks, &path).await {
        return Err((StatusCode::FORBIDDEN, "路径越出共享目录".into()));
    }
    Ok(path)
}

pub(crate) fn url_for_rel(path_prefix: &str, rel: &str) -> String {
    if rel.is_empty() {
        crate::routes::root_url(path_prefix)
    } else {
        let encoded = rel
            .split('/')
            .map(|s| urlencoding::encode(s).to_string())
            .collect::<Vec<_>>()
            .join("/");
        crate::routes::public_url(path_prefix, &format!("/{encoded}"))
    }
}

pub(crate) async fn can(server: &Server, user: &str, rel: &str, method: &Method) -> bool {
    server
        .args
        .auth
        .can_access(Some(user), rel, method, &server.args.serve_path)
        .await
}

/// 把文件服务层错误映射为 API 错误：配额超限 -> 507，保留名 -> 400，其余 -> 500。
pub(crate) fn map_file_error(err: anyhow::Error) -> (StatusCode, String) {
    if err.downcast_ref::<crate::file_service::QuotaExceeded>().is_some() {
        (StatusCode::INSUFFICIENT_STORAGE, err.to_string())
    } else if err.downcast_ref::<crate::file_service::ReservedPath>().is_some() {
        bad(err.to_string())
    } else {
        internal(err)
    }
}

// ---------------- 展示格式化 ----------------

pub(crate) fn fmt_time(ts: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

pub(crate) fn fmt_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", n as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}
