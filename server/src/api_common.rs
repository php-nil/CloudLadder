//! `/.cld/api` JSON 接口的共享辅助函数。
//!
//! 由 `api.rs`（管理/用户/文件接口）与 `m2_api.rs`（M2 功能接口）共用，
//! 避免两个 dispatch 模块互相引用；展示格式化统一在 `utils`。

use crate::fs_path::{
    guard_root_contained, is_valid_request_component, resolve_fs_path, uses_short_name_alias,
    FsPathResolution,
};
use crate::http_utils::json_reply;
use crate::server::{Response, Server};
use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode};
use serde_json::{json, Value};
use std::path::PathBuf;

// ---------------- 响应与解析 ----------------

pub(crate) fn send_json(res: &mut Response, status: StatusCode, body: &Value) {
    json_reply(res, status, body);
}

pub(crate) fn ok(res: &mut Response, data: Value) {
    send_json(res, StatusCode::OK, &json!({"code": 0, "msg": "ok", "data": data}));
}

pub(crate) fn fail(res: &mut Response, status: StatusCode, msg: impl Into<String>) {
    crate::http_utils::json_error(res, status, &msg.into());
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

/// 读取并反序列化 JSON 请求体（空体按缺失字段报错）。
pub(crate) async fn parse_json<T: serde::de::DeserializeOwned>(
    body: &mut Option<Incoming>,
) -> Result<T, (StatusCode, String)> {
    read_json_body(body)
        .await
        .and_then(|v| serde_json::from_value::<T>(v).map_err(|e| format!("参数错误: {e}")))
        .map_err(bad)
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

/// 把文件服务层 / Store 业务错误映射为 API 错误：
/// 配额超限 -> 507，保留名 -> 400，恢复冲突 -> 409，`StoreError` 按变体映射，其余 -> 500。
pub(crate) fn map_file_error(err: anyhow::Error) -> (StatusCode, String) {
    if err.downcast_ref::<crate::file_service::QuotaExceeded>().is_some() {
        return (StatusCode::INSUFFICIENT_STORAGE, err.to_string());
    }
    if err.downcast_ref::<crate::file_service::ReservedPath>().is_some() {
        return bad(err.to_string());
    }
    if err.downcast_ref::<crate::file_service::RestoreConflict>().is_some() {
        return (StatusCode::CONFLICT, err.to_string());
    }
    if let Some(kind) = err.downcast_ref::<crate::store::StoreError>() {
        let msg = err.to_string();
        return match kind {
            crate::store::StoreError::NotFound(_) => (StatusCode::NOT_FOUND, msg),
            crate::store::StoreError::Conflict(_) => (StatusCode::CONFLICT, msg),
            crate::store::StoreError::Invalid(_) => bad(msg),
            crate::store::StoreError::Internal(_) => internal(anyhow::anyhow!(msg)),
        };
    }
    internal(err)
}

/// 管理端接口统一守卫：非管理员一律 403。
pub(crate) fn require_admin(user: &crate::store::SessionUser) -> Result<(), (StatusCode, String)> {
    if !user.is_admin {
        return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
    }
    Ok(())
}


