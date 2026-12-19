//! 管理/用户端 JSON API（`/.cld/api/*`）。
//! 会话解析见 `crate::session`，内置 Web 前端静态资源见 `crate::web`。
use crate::auth::refresh_auth;
use crate::fs_path::{
    guard_root_contained, is_valid_request_component, resolve_fs_path, uses_short_name_alias,
    FsPathResolution,
};
use crate::http_utils::body_full;
use crate::server::{Response, Server, REQ_USER};
use crate::session::{current_user, set_session_cookie, cookie_token, bearer_token, SESSION_TTL};
use crate::store::{normalize_perm, normalize_perm_path, PermInfo, SessionUser, UserInfo};
use anyhow::Result;
use bytes::Bytes;
use headers::{ContentLength, HeaderMapExt};
use hyper::body::Incoming;
use hyper::header::{HeaderValue, CONTENT_TYPE};
use hyper::{Method, Request, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

// ---------------- 响应工具 ----------------

fn send_json(res: &mut Response, status: StatusCode, body: &Value) {
    let data = serde_json::to_vec(body).unwrap_or_else(|_| b"{\"code\":500,\"msg\":\"serialize error\",\"data\":null}".to_vec());
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
    res.headers_mut().typed_insert(ContentLength(data.len() as u64));
    *res.status_mut() = status;
    *res.body_mut() = body_full(Bytes::from(data));
}

fn ok(res: &mut Response, data: Value) {
    send_json(res, StatusCode::OK, &json!({"code": 0, "msg": "ok", "data": data}));
}

fn fail(res: &mut Response, status: StatusCode, msg: impl Into<String>) {
    send_json(
        res,
        status,
        &json!({"code": status.as_u16(), "msg": msg.into(), "data": null}),
    );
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

#[derive(Serialize)]
struct FileItem {
    name: String,
    path: String,
    is_dir: bool,
    size: u64,
    mtime: i64,
    can_write: bool,
    can_delete: bool,
    url: String,
    ext: String,
    size_text: String,
    mtime_text: String,
}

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

fn user_json(u: &crate::store::UserInfo) -> Value {
    json!({
        "id": u.id,
        "username": u.username,
        "is_admin": u.is_admin,
        "role_mode": if u.is_admin { "admin" } else { "user" },
        "role_text": if u.is_admin { "管理员" } else { "普通用户" },
        "perms_text": u.perms.iter().map(|p| format!("{}:{}", p.path, p.perm)).collect::<Vec<_>>().join("\n"),
        "created_text": fmt_time(u.created_at),
        "perms": u.perms,
    })
}

#[derive(Deserialize, Default)]
struct UserBody {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    is_admin: Option<bool>,
    #[serde(default)]
    role_mode: Option<String>,
    #[serde(default)]
    perms: Option<Vec<PermInfo>>,
    #[serde(default)]
    perms_text: Option<String>,
}

/// 角色字段二选一：`role_mode`（admin/user）优先于旧字段 `is_admin`。
fn resolve_role(role_mode: Option<&str>, is_admin: Option<bool>) -> Option<bool> {
    match role_mode {
        Some("admin") => Some(true),
        Some("user") => Some(false),
        _ => is_admin,
    }
}

/// 权限文本 `perms_text` 优先于结构化 `perms`；两者都缺省表示不传。
fn resolve_update_perms(
    perms_text: Option<&str>,
    perms: Option<&Vec<PermInfo>>,
) -> Result<Option<Vec<PermInfo>>, String> {
    match (perms_text, perms) {
        (Some(t), _) => Ok(Some(parse_perms_text(t)?)),
        (None, Some(p)) => Ok(Some(validate_perms(p)?)),
        (None, None) => Ok(None),
    }
}

async fn parse_user_body(body: &mut Option<Incoming>) -> Result<UserBody, (StatusCode, String)> {
    read_json_body(body)
        .await
        .and_then(|v| serde_json::from_value::<UserBody>(v).map_err(|e| format!("参数错误: {e}")))
        .map_err(bad)
}

/// 更新用户公共流程（按用户名 / 按 id 两个入口共用）：至少保留一个管理员、权限解析、改密与热更新鉴权。
fn apply_user_update(
    server: &Server,
    target: UserInfo,
    b: UserBody,
) -> Result<UserInfo, (StatusCode, String)> {
    let is_admin = resolve_role(b.role_mode.as_deref(), b.is_admin);
    if let Some(admin) = is_admin {
        if target.is_admin && !admin && admin_count(server) <= 1 {
            return Err((StatusCode::BAD_REQUEST, "至少保留一个管理员".into()));
        }
    }
    let perms = resolve_update_perms(b.perms_text.as_deref(), b.perms.as_ref()).map_err(bad)?;
    let pw = b.password.as_deref().filter(|s| !s.is_empty());
    let u = server
        .store
        .update_user(target.id, pw, is_admin, perms.as_deref())
        .map_err(|e| bad(e.to_string()))?;
    refresh_auth(server).map_err(internal)?;
    Ok(u)
}

fn parse_perms_text(text: &str) -> Result<Vec<PermInfo>, String> {
    let mut raw: Vec<PermInfo> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (path, perm) = match line.rsplit_once(':') {
            Some((p, pm)) if !p.is_empty() => (p.to_string(), pm.to_string()),
            _ => (line.to_string(), "ro".to_string()),
        };
        raw.push(PermInfo { path, perm });
    }
    validate_perms(&raw)
}

fn validate_perms(perms: &[PermInfo]) -> Result<Vec<PermInfo>, String> {
    let mut out: Vec<PermInfo> = Vec::new();
    for p in perms {
        let path = normalize_perm_path(&p.path).map_err(|e| e.to_string())?;
        let perm = normalize_perm(&p.perm).map_err(|e| e.to_string())?;
        if out.iter().any(|x| x.path == path) {
            return Err(format!("权限路径重复: {path}"));
        }
        out.push(PermInfo { path, perm });
    }
    Ok(out)
}

// ---------------- API 入口 ----------------

pub async fn handle_api(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    sub: &str,
    res: &mut Response,
) -> Result<()> {
    let method = req.method().clone();
    let sub = sub.trim_matches('/');

    // --- 无需登录 ---
    if sub == "login" && method == Method::POST {
        if let Err(msg) = api_login(server, body, res).await {
            fail(res, StatusCode::BAD_REQUEST, msg);
        }
        return Ok(());
    }
    if sub == "logout" && method == Method::POST {
        if let Some(tok) = cookie_token(req.headers()).or_else(|| bearer_token(req.headers())) {
            server.store.delete_session(&tok);
        }
        set_session_cookie(res, "", 0);
        ok(res, Value::Null);
        return Ok(());
    }

    let Some(user) = current_user(server, req) else {
        fail(res, StatusCode::UNAUTHORIZED, "未登录或会话已过期");
        return Ok(());
    };
    let _ = REQ_USER.try_with(|c| *c.borrow_mut() = Some(user.username.clone()));

    match dispatch(server, req, body, &user, &method, sub).await {
        Ok(data) => ok(res, data),
        Err((status, msg)) => fail(res, status, msg),
    }
    Ok(())
}

fn admin_count(server: &Server) -> usize {
    server
        .store
        .list_users()
        .map(|u| u.into_iter().filter(|x| x.is_admin).count())
        .unwrap_or(0)
}

async fn dispatch(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    user: &SessionUser,
    method: &Method,
    sub: &str,
) -> Result<Value, (StatusCode, String)> {
    match (method.clone(), sub) {
        (Method::GET, "me") => Ok(json!({
            "username": user.username,
            "is_admin": user.is_admin,
            "perms": server.store.get_user(&user.username).map(|u| u.perms).unwrap_or_default(),
        })),
        (Method::GET, "admin/users") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            server
                .store
                .list_users()
                .map(|u| json!({"items": u.iter().map(user_json).collect::<Vec<_>>()}))
                .map_err(internal)
        }
        (Method::POST, "admin/users") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            let b = parse_user_body(body).await?;
            let username = b.username.clone().unwrap_or_default();
            let password = b.password.clone().unwrap_or_default();
            let is_admin = resolve_role(b.role_mode.as_deref(), b.is_admin).unwrap_or(false);
            let perms = resolve_update_perms(b.perms_text.as_deref(), b.perms.as_ref())
                .map_err(bad)?
                .unwrap_or_default();
            let u = server
                .store
                .create_user(&username, &password, is_admin, &perms)
                .map_err(|e| bad(e.to_string()))?;
            refresh_auth(server).map_err(internal)?;
            Ok(user_json(&u))
        }
        (Method::GET, "admin/logs") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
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
            let (total, items) = server.store.list_logs(page_size, offset, fu, fm).map_err(internal)?;
            let items: Vec<Value> = items
                .iter()
                .map(|l| {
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
                })
                .collect();
            Ok(json!({ "items": items, "total": total, "page": page, "pageSize": page_size }))
        }
        (Method::GET, "admin/stats") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            let (users, logs, recent) = server.store.log_stats();
            let perms = server
                .store
                .get_user(&user.username)
                .map(|u| u.perms)
                .unwrap_or_default();
            let perms_text = if user.is_admin {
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
        (m, rest) if rest.starts_with("admin/users/") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            let id_str = rest.trim_start_matches("admin/users/").trim_end_matches('/');
            let id: i64 = id_str.parse().map_err(|_| bad("无效的用户 ID".to_string()))?;
            if m == Method::PUT {
                let b = parse_user_body(body).await?;
                let Some(target) = server.store.get_user_by_id(id) else {
                    return Err((StatusCode::NOT_FOUND, "用户不存在".into()));
                };
                let u = apply_user_update(server, target, b)?;
                Ok(json!({"id": u.id, "username": u.username, "is_admin": u.is_admin, "perms": u.perms}))
            } else if m == Method::DELETE {
                if id == user.id {
                    return Err((StatusCode::BAD_REQUEST, "不能删除当前登录的账号".into()));
                }
                let Some(target) = server.store.get_user_by_id(id) else {
                    return Err((StatusCode::NOT_FOUND, "用户不存在".into()));
                };
                if target.is_admin && admin_count(server) <= 1 {
                    return Err((StatusCode::BAD_REQUEST, "至少保留一个管理员".into()));
                }
                server.store.delete_user(id).map_err(|e| bad(e.to_string()))?;
                refresh_auth(server).map_err(internal)?;
                Ok(Value::Null)
            } else {
                Err((StatusCode::METHOD_NOT_ALLOWED, "方法不支持".into()))
            }
        }
        (Method::GET, "files") => {
            let q = query_params(req);
            let dir = q.get("path").map(|s| s.as_str()).unwrap_or("/");
            let rel = norm_rel(dir).map_err(bad)?;
            if !can(server, &user.username, &rel, &Method::GET).await {
                return Err((StatusCode::FORBIDDEN, "无权访问该目录".into()));
            }
            api_list_files(server, &user.username, &rel).await
        }
        (Method::POST, "files/mkdir") => {
            #[derive(Deserialize)]
            struct B {
                path: Option<String>,
                name: Option<String>,
                parent: Option<String>,
            }
            let b: B = read_json_body(body)
                .await
                .and_then(|v| serde_json::from_value(v).map_err(|e| format!("参数错误: {e}")))
                .map_err(bad)?;
            let rel = if let Some(name) = b.name {
                let parent = b.parent.unwrap_or_else(|| "/".to_string());
                let prel = norm_rel(&parent).map_err(bad)?;
                let nrel = norm_rel(&name).map_err(bad)?;
                if nrel.is_empty() || nrel.contains('/') {
                    return Err(bad("目录名不合法".to_string()));
                }
                if prel.is_empty() {
                    nrel
                } else {
                    format!("{prel}/{nrel}")
                }
            } else {
                norm_rel(b.path.as_deref().unwrap_or("/")).map_err(bad)?
            };
            if rel.is_empty() {
                return Err(bad("目录名不能为空".to_string()));
            }
            if !can(server, &user.username, &rel, &Method::PUT).await {
                return Err((StatusCode::FORBIDDEN, "无权在该位置创建目录".into()));
            }
            let fs_path = resolve_api_fs_path(server, &rel).await?;
            if tokio::fs::symlink_metadata(&fs_path).await.is_ok() {
                return Err((StatusCode::CONFLICT, "目录或文件已存在".into()));
            }
            // 统一走 FileService::create_dir，确保写入/变更日志（供增量同步等客户端消费）。
            server
                .files
                .create_dir(&fs_path, &user.username)
                .await
                .map_err(map_file_error)?;
            Ok(json!({"path": format!("/{rel}")}))
        }
        (Method::DELETE, "files") => {
            let q = query_params(req);
            let raw_path = q
                .get("path")
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| bad("缺少文件路径 path".to_string()))?;
            let rel = norm_rel(raw_path).map_err(bad)?;
            if rel.is_empty() {
                return Err(bad("不能删除根目录".to_string()));
            }
            if !can(server, &user.username, &rel, &Method::DELETE).await {
                return Err((StatusCode::FORBIDDEN, "无删除权限".into()));
            }
            let fs_path = resolve_api_fs_path(server, &rel).await?;
            let meta = tokio::fs::symlink_metadata(&fs_path)
                .await
                .map_err(|_| (StatusCode::NOT_FOUND, "文件或目录不存在".to_string()))?;
            server
                .files
                .remove_entry(&fs_path, meta.is_dir(), &user.username)
                .await
                .map_err(internal)?;
            Ok(Value::Null)
        }
        (Method::POST, "files/move") => {
            #[derive(Deserialize)]
            struct B {
                from: String,
                to: String,
            }
            let b: B = read_json_body(body)
                .await
                .and_then(|v| serde_json::from_value(v).map_err(|e| format!("参数错误: {e}")))
                .map_err(bad)?;
            let from = norm_rel(&b.from).map_err(bad)?;
            let to = norm_rel(&b.to).map_err(bad)?;
            if from.is_empty() || to.is_empty() {
                return Err(bad("路径不能为空".to_string()));
            }
            if !can(server, &user.username, &from, &Method::PUT).await
                || !can(server, &user.username, &to, &Method::PUT).await
            {
                return Err((StatusCode::FORBIDDEN, "无重命名权限".into()));
            }
            let from_fs = resolve_api_fs_path(server, &from).await?;
            let to_fs = resolve_api_fs_path(server, &to).await?;
            if tokio::fs::symlink_metadata(&from_fs).await.is_err() {
                return Err((StatusCode::NOT_FOUND, "源文件不存在".into()));
            }
            if tokio::fs::symlink_metadata(&to_fs).await.is_ok() {
                return Err((StatusCode::CONFLICT, "目标已存在".into()));
            }
            if let Some(parent) = to_fs.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| internal(e.into()))?;
            }
            server
                .files
                .rename_entry(&from_fs, &to_fs, &user.username)
                .await
                .map_err(internal)?;
            Ok(json!({"path": format!("/{to}")}))
        }
        (Method::POST, "files/upload") => {
            let q = query_params(req);
            let dir = q.get("path").map(|s| s.as_str()).unwrap_or("/");
            let rel = norm_rel(dir).map_err(bad)?;
            if !can(server, &user.username, &rel, &Method::PUT).await {
                return Err((StatusCode::FORBIDDEN, "无权上传到该目录".into()));
            }
            api_upload(server, req, body, &rel, &user.username).await
        }
        _ => {
            if let Some(r) = crate::m2_api::dispatch(server, req, body, user, method, sub).await {
                return r;
            }
            Err((StatusCode::NOT_FOUND, "接口不存在".into()))
        }
    }
}

pub(crate) fn bad(msg: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, msg)
}

pub(crate) fn internal(err: anyhow::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

async fn api_login(
    server: &Server,
    body: &mut Option<Incoming>,
    res: &mut Response,
) -> Result<(), String> {
    let v: Value = read_json_body(body).await?;
    let username = v.get("username").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let password = v.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let Some(user) = server.store.verify_password(&username, &password) else {
        return Err("用户名或密码错误".to_string());
    };
    let token = server
        .store
        .create_session(user.id, SESSION_TTL)
        .map_err(|e| e.to_string())?;
    set_session_cookie(res, &token, SESSION_TTL);
    let perms = server
        .store
        .get_user(&user.username)
        .map(|u| u.perms)
        .unwrap_or_default();
    send_json(
        res,
        StatusCode::OK,
        &json!({"code": 0, "msg": "ok", "data": {"username": user.username, "is_admin": user.is_admin, "perms": perms}}),
    );
    Ok(())
}

async fn api_list_files(server: &Server, username: &str, rel: &str) -> Result<Value, (StatusCode, String)> {
    let dir_fs = resolve_api_fs_path(server, rel).await?;
    let meta = tokio::fs::symlink_metadata(&dir_fs).await.map_err(|_| (StatusCode::NOT_FOUND, "目录不存在".to_string()))?;
    if !meta.is_dir() {
        return Err(bad("不是目录".to_string()));
    }
    let mut rd = tokio::fs::read_dir(&dir_fs).await.map_err(|e| internal(e.into()))?;
    let mut items: Vec<FileItem> = Vec::new();
    while let Some(ent) = rd.next_entry().await.map_err(|e| internal(e.into()))? {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.is_empty() || crate::file_service::is_temp_file_name(&name) {
            continue;
        }
        // 顶层保留名（正常磁盘上不存在，防御：运行期被外部写入也不可见）
        if rel.is_empty() && crate::routes::is_hidden_root_entry(&name) {
            continue;
        }
        let item_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let Ok(m) = tokio::fs::symlink_metadata(ent.path()).await else { continue };
        let is_dir = m.is_dir();
        if !can(server, username, &item_rel, &Method::GET).await {
            continue;
        }
        let can_write = can(server, username, &item_rel, &Method::PUT).await;
        let can_delete = can(server, username, &item_rel, &Method::DELETE).await;
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let ext = if is_dir {
            String::new()
        } else {
            name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
        };
        items.push(FileItem {
            name,
            path: format!("/{item_rel}"),
            is_dir,
            size: if is_dir { 0 } else { m.len() },
            mtime,
            can_write,
            can_delete,
            url: url_for_rel(&server.args.path_prefix, &item_rel),
            ext,
            size_text: if is_dir { "—".to_string() } else { fmt_size(m.len()) },
            mtime_text: fmt_time(mtime),
        });
    }
    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let parent = match rel.rsplit_once('/') {
        Some((p, _)) => format!("/{p}"),
        None => "/".to_string(),
    };
    let can_write_dir = can(server, username, rel, &Method::PUT).await;
    Ok(json!({
        "path": if rel.is_empty() { "/".to_string() } else { format!("/{rel}") },
        "parent": parent,
        "can_write": can_write_dir,
        "items": items,
    }))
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

async fn api_upload(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    dir_rel: &str,
    actor: &str,
) -> Result<Value, (StatusCode, String)> {
    let ctype = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let boundary = multer::parse_boundary(&ctype).map_err(|_| bad("需要 multipart/form-data 上传".to_string()))?;
    let Some(incoming) = body.take() else {
        return Err(bad("缺少请求体".to_string()));
    };
    let stream = http_body_util::BodyDataStream::new(incoming);
    let mut multipart = multer::Multipart::new(stream, boundary);
    resolve_api_fs_path(server, dir_rel).await?;
    let mut uploaded: Vec<String> = Vec::new();
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return Err(bad(format!("解析上传内容失败: {e}"))),
        };
        let Some(raw_name) = field.file_name().map(|s| s.to_string()) else {
            continue;
        };
        // 只取文件名部分，拒绝路径穿越
        let name = raw_name.rsplit(['/', '\\']).next().unwrap_or("").trim().to_string();
        if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
            continue;
        }
        let item_rel = if dir_rel.is_empty() { name.clone() } else { format!("{dir_rel}/{name}") };
        let dest = resolve_api_fs_path(server, &item_rel).await?;
        let actual_name = dest
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(name.as_str())
            .to_string();
        let mut staged = server
            .files
            .begin_write(&dest, actor)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("创建文件失败: {e}")))?;
        let mut field = field;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if let Err(e) = staged.write_all(&chunk).await {
                        staged.abort().await;
                        return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("写入失败: {e}")));
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    staged.abort().await;
                    return Err(bad(format!("读取上传分片失败: {e}")));
                }
            }
        }
        staged.finish().await.map_err(map_file_error)?;
        uploaded.push(if dir_rel.is_empty() { format!("/{actual_name}") } else { format!("/{dir_rel}/{actual_name}") });
    }
    if uploaded.is_empty() {
        return Err(bad("没有收到文件".to_string()));
    }
    Ok(json!({"uploaded": uploaded}))
}
