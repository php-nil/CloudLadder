//! 管理/用户端 JSON API 与内置 Web 前端（budding 静态资源）
use crate::auth::AccessPaths;
use crate::http_utils::body_full;
use crate::server::{Response, Server, REQ_USER};
use crate::store::{normalize_perm, normalize_perm_path, PermInfo, SessionUser, Store};
use crate::utils::{encode_uri, join_within};
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use headers::{ContentLength, HeaderMapExt};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE, COOKIE, SET_COOKIE};
use hyper::{Method, Request, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;
use tokio::io::AsyncWriteExt;

// ---------------- 内置前端资源 ----------------
const WEB_INDEX_HTML: &str = include_str!("../assets/web/index.html");
const WEB_APP_JS: &str = include_str!("../assets/web/app.js");
const WEB_BUDDING_JS: &[u8] = include_bytes!("../assets/web/budding.js");
const WEB_BUDDING_CSS: &[u8] = include_bytes!("../assets/web/budding.css");
const WEB_ICONS_CSS: &[u8] = include_bytes!("../assets/web/budding-icons.css");
const WEB_ICONS_WOFF2: &[u8] = include_bytes!("../assets/web/budding-icons.woff2");
const WEB_PAGE_LOGIN: &str = include_str!("../assets/web/pages/login.json");
const WEB_PAGE_FILES: &str = include_str!("../assets/web/pages/files.json");
const WEB_PAGE_OVERVIEW: &str = include_str!("../assets/web/pages/admin-overview.json");
const WEB_PAGE_USERS: &str = include_str!("../assets/web/pages/admin-users.json");
const WEB_PAGE_LOGS: &str = include_str!("../assets/web/pages/admin-logs.json");

const SESSION_COOKIE: &str = "dufs_sid";
const SESSION_TTL: i64 = 7 * 24 * 3600;

pub fn handle_web(server: &Server, path: &str, head_only: bool, res: &mut Response) -> Result<()> {
    let _ = server;
    let (name, bytes, ctype, cache): (&str, &[u8], &str, &str) = match path {
        "" | "index.html" => ("index.html", WEB_INDEX_HTML.as_bytes(), "text/html; charset=utf-8", "no-cache"),
        "app.js" => ("app.js", WEB_APP_JS.as_bytes(), "application/javascript; charset=utf-8", "no-cache"),
        "budding.js" => ("budding.js", WEB_BUDDING_JS, "application/javascript; charset=utf-8", "public, max-age=86400"),
        "budding.css" => ("budding.css", WEB_BUDDING_CSS, "text/css; charset=utf-8", "public, max-age=86400"),
        "budding-icons.css" => ("budding-icons.css", WEB_ICONS_CSS, "text/css; charset=utf-8", "public, max-age=86400"),
        "budding-icons.woff2" => ("budding-icons.woff2", WEB_ICONS_WOFF2, "font/woff2", "public, max-age=86400"),
        "pages/login.json" => ("login.json", WEB_PAGE_LOGIN.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        "pages/files.json" => ("files.json", WEB_PAGE_FILES.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        "pages/admin-overview.json" => ("admin-overview.json", WEB_PAGE_OVERVIEW.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        "pages/admin-users.json" => ("admin-users.json", WEB_PAGE_USERS.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        "pages/admin-logs.json" => ("admin-logs.json", WEB_PAGE_LOGS.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        _ => {
            res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
            *res.status_mut() = StatusCode::NOT_FOUND;
            *res.body_mut() = body_full("not found");
            return Ok(());
        }
    };
    let _ = name;
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(ctype));
    res.headers_mut().insert("cache-control", HeaderValue::from_static(cache));
    res.headers_mut().typed_insert(ContentLength(bytes.len() as u64));
    if !head_only {
        *res.body_mut() = body_full(Bytes::copy_from_slice(bytes));
    }
    Ok(())
}

// ---------------- 会话 / 认证 ----------------

fn cookie_token(headers: &HeaderMap<HeaderValue>) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix(&format!("{SESSION_COOKIE}=")) {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn bearer_token(headers: &HeaderMap<HeaderValue>) -> Option<String> {
    let a = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let a = a.trim();
    if a.len() > 7 && a[..7].eq_ignore_ascii_case("bearer ") {
        Some(a[7..].trim().to_string())
    } else {
        None
    }
}

/// 从 Cookie 或 `Authorization: Bearer` 解析会话用户（不含 Basic）。
pub fn session_user_from_headers(store: &Store, headers: &HeaderMap<HeaderValue>) -> Option<SessionUser> {
    let token = bearer_token(headers).or_else(|| cookie_token(headers))?;
    store.get_session(&token)
}

fn basic_user(server: &Server, req: &Request<()>) -> Option<SessionUser> {
    let a = req.headers().get(AUTHORIZATION)?.to_str().ok()?.trim();
    if a.len() < 6 || !a[..6].eq_ignore_ascii_case("basic ") {
        return None;
    }
    let raw = STANDARD.decode(a[6..].trim()).ok()?;
    let s = String::from_utf8(raw).ok()?;
    let (u, p) = s.split_once(':')?;
    server.store.verify_password(u, p)
}

fn current_user(server: &Server, req: &Request<()>) -> Option<SessionUser> {
    session_user_from_headers(&server.store, req.headers()).or_else(|| basic_user(server, req))
}

fn set_session_cookie(res: &mut Response, token: &str, max_age: i64) {
    let v = format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}");
    if let Ok(hv) = HeaderValue::from_str(&v) {
        res.headers_mut().append(SET_COOKIE, hv);
    }
}

fn refresh_auth(server: &Server) -> Result<()> {
    let secret = server.store.get_meta("tokengen_secret").unwrap_or_default();
    let ac = crate::build_access_control(&server.store, &secret)?;
    server.args.auth.store(ac);
    Ok(())
}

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

fn query_params(req: &Request<()>) -> std::collections::HashMap<String, String> {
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

async fn read_json_body(req: &Request<()>, body: &mut Option<Incoming>) -> Result<Value, String> {
    let _ = req;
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
fn norm_rel(input: &str) -> Result<String, String> {
    let raw = input.trim();
    let trimmed = raw.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') || seg.contains('\0') {
            return Err("路径不合法".to_string());
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn safe_fs_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() {
        return Ok(root.to_path_buf());
    }
    let mut out = root.to_path_buf();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err("路径不合法".to_string());
        }
        out.push(seg);
    }
    let mut check = PathBuf::new();
    for c in out.components() {
        match c {
            Component::Normal(p) => check.push(p),
            Component::Prefix(p) => check.push(p.as_os_str()),
            Component::RootDir => check.push(Component::RootDir.as_os_str()),
            _ => return Err("路径不合法".to_string()),
        }
    }
    Ok(out)
}

fn url_for_rel(rel: &str) -> String {
    if rel.is_empty() {
        "/".to_string()
    } else {
        format!(
            "/{}",
            rel.split('/').map(|s| urlencoding::encode(s).to_string()).collect::<Vec<_>>().join("/")
        )
    }
}

async fn can(server: &Server, user: &str, rel: &str, method: &Method) -> bool {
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

fn fmt_time(ts: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn fmt_size(n: u64) -> String {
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
struct PermsPayload {
    #[serde(default)]
    perms: Vec<PermInfo>,
}

#[derive(Serialize, Deserialize)]
struct UserBody {
    username: Option<String>,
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
    relative_path: &str,
    res: &mut Response,
) -> Result<()> {
    let method = req.method().clone();
    let sub = relative_path
        .strip_prefix("__api__")
        .unwrap_or("")
        .trim_start_matches('/');

    // --- 无需登录 ---
    if sub == "login" && method == Method::POST {
        if let Err(msg) = api_login(server, req, body, res).await {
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
            let b: UserBody = read_json_body(req, body)
                .await
                .and_then(|v| serde_json::from_value(v).map_err(|e| format!("参数错误: {e}")))
                .map_err(bad)?;
            let username = b.username.unwrap_or_default();
            let password = b.password.unwrap_or_default();
            let is_admin = match b.role_mode.as_deref() {
                Some("admin") => true,
                Some("user") => false,
                _ => b.is_admin.unwrap_or(false),
            };
            let perms = match b.perms_text {
                Some(t) => parse_perms_text(&t).map_err(bad)?,
                None => validate_perms(&b.perms.unwrap_or_default()).map_err(bad)?,
            };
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
            let per_page = q
                .get("perPage")
                .or_else(|| q.get("per_page"))
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(20)
                .clamp(1, 200);
            let limit = q
                .get("limit")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(per_page)
                .clamp(1, 500);
            let offset = q
                .get("offset")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or((page - 1) * per_page)
                .max(0);
            let fu = q.get("username").map(|s| s.as_str()).filter(|s| !s.is_empty());
            let fm = q.get("method").map(|s| s.as_str()).filter(|s| !s.is_empty());
            let (total, items) = server.store.list_logs(limit, offset, fu, fm).map_err(internal)?;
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
            Ok(json!({ "total": total, "items": items, "limit": limit, "offset": offset }))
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
        (Method::PUT, "admin/users") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            #[derive(Deserialize, Default)]
            struct UpdateByName {
                username: Option<String>,
                password: Option<String>,
                is_admin: Option<bool>,
                role_mode: Option<String>,
                perms: Option<Vec<PermInfo>>,
                perms_text: Option<String>,
            }
            let b: UpdateByName = read_json_body(req, body)
                .await
                .and_then(|v| serde_json::from_value(v).map_err(|e| format!("参数错误: {e}")))
                .map_err(bad)?;
            let uname = b.username.unwrap_or_default().trim().to_string();
            let is_admin = match b.role_mode.as_deref() {
                Some("admin") => Some(true),
                Some("user") => Some(false),
                _ => b.is_admin,
            };
            let Some(target) = server.store.get_user(&uname) else {
                return Err((StatusCode::NOT_FOUND, "用户不存在".into()));
            };
            if let Some(admin) = is_admin {
                if target.is_admin && !admin && admin_count(server) <= 1 {
                    return Err((StatusCode::BAD_REQUEST, "至少保留一个管理员".into()));
                }
            }
            let perms = match (&b.perms_text, &b.perms) {
                (Some(t), _) => Some(parse_perms_text(t).map_err(bad)?),
                (None, Some(p)) => Some(validate_perms(p).map_err(bad)?),
                (None, None) => None,
            };
            let pw = b.password.as_deref().filter(|s| !s.is_empty());
            let u = server
                .store
                .update_user(target.id, pw, is_admin, perms.as_deref())
                .map_err(|e| bad(e.to_string()))?;
            refresh_auth(server).map_err(internal)?;
            Ok(user_json(&u))
        }
        (m, rest) if rest.starts_with("admin/users/") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            let id_str = rest.trim_start_matches("admin/users/").trim_end_matches('/');
            let id: i64 = id_str.parse().map_err(|_| bad("无效的用户 ID".to_string()))?;
            if m == Method::PUT {
                #[derive(Deserialize, Default)]
                struct UpdateBody {
                    password: Option<String>,
                    is_admin: Option<bool>,
                    perms: Option<Vec<PermInfo>>,
                }
                let b: UpdateBody = read_json_body(req, body)
                    .await
                    .and_then(|v| serde_json::from_value(v).map_err(|e| format!("参数错误: {e}")))
                    .map_err(bad)?;
                let Some(target) = server.store.get_user_by_id(id) else {
                    return Err((StatusCode::NOT_FOUND, "用户不存在".into()));
                };
                if let Some(admin) = b.is_admin {
                    if target.is_admin && !admin && admin_count(server) <= 1 {
                        return Err((StatusCode::BAD_REQUEST, "至少保留一个管理员".into()));
                    }
                }
                let perms = match b.perms {
                    Some(p) => Some(validate_perms(&p).map_err(bad)?),
                    None => None,
                };
                let pw = b.password.as_deref().filter(|s| !s.is_empty());
                let u = server
                    .store
                    .update_user(id, pw, b.is_admin, perms.as_deref())
                    .map_err(|e| bad(e.to_string()))?;
                refresh_auth(server).map_err(internal)?;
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
            let b: B = read_json_body(req, body)
                .await
                .and_then(|v| serde_json::from_value(v).map_err(|e| format!("参数错误: {e}")))
                .map_err(bad)?;
            let q = query_params(req);
            let rel = if let Some(name) = b.name {
                let parent = b
                    .parent
                    .or_else(|| q.get("parent").cloned())
                    .unwrap_or_else(|| "/".to_string());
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
            let fs_path = safe_fs_path(&server.args.serve_path, &rel).map_err(bad)?;
            match tokio::fs::create_dir(&fs_path).await {
                Ok(()) => Ok(json!({"path": format!("/{rel}")})),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    Err((StatusCode::CONFLICT, "目录或文件已存在".into()))
                }
                Err(e) => Err(internal(e.into())),
            }
        }
        (Method::POST, "files/delete") => {
            #[derive(Deserialize)]
            struct B {
                path: String,
            }
            let b: B = read_json_body(req, body)
                .await
                .and_then(|v| serde_json::from_value(v).map_err(|e| format!("参数错误: {e}")))
                .map_err(bad)?;
            let rel = norm_rel(&b.path).map_err(bad)?;
            if rel.is_empty() {
                return Err(bad("不能删除根目录".to_string()));
            }
            if !can(server, &user.username, &rel, &Method::DELETE).await {
                return Err((StatusCode::FORBIDDEN, "无删除权限".into()));
            }
            let fs_path = safe_fs_path(&server.args.serve_path, &rel).map_err(bad)?;
            let meta = tokio::fs::symlink_metadata(&fs_path)
                .await
                .map_err(|_| (StatusCode::NOT_FOUND, "文件或目录不存在".to_string()))?;
            if meta.is_dir() {
                tokio::fs::remove_dir_all(&fs_path)
                    .await
                    .map_err(|e| internal(e.into()))?;
            } else {
                tokio::fs::remove_file(&fs_path)
                    .await
                    .map_err(|e| internal(e.into()))?;
            }
            Ok(Value::Null)
        }
        (Method::POST, "files/rename") => {
            #[derive(Deserialize)]
            struct B {
                from: String,
                to: String,
            }
            let b: B = read_json_body(req, body)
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
            let from_fs = safe_fs_path(&server.args.serve_path, &from).map_err(bad)?;
            let to_fs = safe_fs_path(&server.args.serve_path, &to).map_err(bad)?;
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
            tokio::fs::rename(&from_fs, &to_fs)
                .await
                .map_err(|e| internal(e.into()))?;
            Ok(json!({"path": format!("/{to}")}))
        }
        (Method::POST, "files/upload") => {
            let q = query_params(req);
            let dir = q.get("path").map(|s| s.as_str()).unwrap_or("/");
            let rel = norm_rel(dir).map_err(bad)?;
            if !can(server, &user.username, &rel, &Method::PUT).await {
                return Err((StatusCode::FORBIDDEN, "无权上传到该目录".into()));
            }
            api_upload(server, req, body, &rel).await
        }
        _ => Err((StatusCode::NOT_FOUND, "接口不存在".into())),
    }
}

fn bad(msg: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, msg)
}

fn internal(err: anyhow::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

async fn api_login(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    res: &mut Response,
) -> Result<(), String> {
    let _ = req;
    let v: Value = read_json_body(req, body).await?;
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
    let dir_fs = safe_fs_path(&server.args.serve_path, rel).map_err(bad)?;
    let meta = tokio::fs::symlink_metadata(&dir_fs).await.map_err(|_| (StatusCode::NOT_FOUND, "目录不存在".to_string()))?;
    if !meta.is_dir() {
        return Err(bad("不是目录".to_string()));
    }
    let mut rd = tokio::fs::read_dir(&dir_fs).await.map_err(|e| internal(e.into()))?;
    let mut items: Vec<FileItem> = Vec::new();
    while let Some(ent) = rd.next_entry().await.map_err(|e| internal(e.into()))? {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.is_empty() {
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
            url: url_for_rel(&item_rel),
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

async fn api_upload(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    dir_rel: &str,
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
    let dir_fs = safe_fs_path(&server.args.serve_path, dir_rel).map_err(bad)?;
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
        let dest = dir_fs.join(&name);
        let mut file = tokio::fs::File::create(&dest)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("创建文件失败: {e}")))?;
        let mut field = field;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if let Err(e) = file.write_all(&chunk).await {
                        return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("写入失败: {e}")));
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(bad(format!("读取上传分片失败: {e}"))),
            }
        }
        file.flush().await.map_err(|e| internal(e.into()))?;
        uploaded.push(if dir_rel.is_empty() { format!("/{name}") } else { format!("/{dir_rel}/{name}") });
    }
    if uploaded.is_empty() {
        return Err(bad("没有收到文件".to_string()));
    }
    Ok(json!({"uploaded": uploaded}))
}

// 让 join_within / encode_uri / AccessPaths / PermsPayload 等引用不报警（保留给后续扩展）
#[allow(dead_code)]
fn _unused(root: &Path, name: &str) -> Option<PathBuf> {
    let _ = encode_uri(name);
    join_within(root, name)
}
#[allow(dead_code)]
fn _unused2(_: AccessPaths, _: PermsPayload) {}
