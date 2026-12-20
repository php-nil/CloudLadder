//! 管理/用户端 JSON API（`/.cld/api/*`）。
//! 会话解析见 `crate::session`，内置 Web 前端静态资源见 `crate::web`；
//! 与 `m2_api.rs` 共用的响应/解析/路径/格式化辅助见 `crate::api_common`。
use crate::api_common::{
    bad, can, fail, fmt_size, fmt_time, internal, map_file_error, norm_rel, ok, query_params,
    read_json_body, resolve_api_fs_path, send_json, url_for_rel,
};
use crate::auth::refresh_auth;
use crate::server::{Response, Server, REQ_USER};
use crate::session::{current_user, set_session_cookie, cookie_token, bearer_token, SESSION_TTL};
use crate::store::{normalize_perm, normalize_perm_path, PermInfo, SessionUser, UserInfo};
use anyhow::Result;
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::{Method, Request, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::UNIX_EPOCH;

// ---------------- 用户管理辅助 ----------------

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

async fn user_json(server: &Server, u: &crate::store::UserInfo) -> Value {
    let id = u.id;
    let (roles, eff) = server
        .store
        .blocking(move |s| {
            (
                s.user_roles(id).unwrap_or_default(),
                s.effective_perms(id).unwrap_or_default(),
            )
        })
        .await;
    json!({
        "id": u.id,
        "username": u.username,
        "is_admin": u.is_admin,
        "role_mode": if u.is_admin { "admin" } else { "user" },
        "role_text": if u.is_admin { "管理员" } else { "普通用户" },
        // 兼容旧字段：`perms` / `perms_text` 现在表示「个人附加权限」（不再承担角色授权）
        "perms_text": u.perms.iter().map(|p| format!("{}:{}", p.path, p.perm)).collect::<Vec<_>>().join("\n"),
        "created_text": fmt_time(u.created_at),
        "perms": u.perms,
        "roles": roles,
        "effective_perms": eff.rules,
        "effective_admin": eff.admin,
    })
}

fn role_json(role: &crate::store::RoleInfo) -> Value {
    serde_json::to_value(role).unwrap_or(Value::Null)
}

#[derive(Deserialize, Default)]
struct RoleBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    permissions: Option<Vec<PermInfo>>,
}

#[derive(Deserialize, Default)]
struct CopyRoleBody {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize, Default)]
struct MembersBody {
    #[serde(default)]
    user_ids: Vec<i64>,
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
    role_ids: Option<Vec<i64>>,
    #[serde(default)]
    perms: Option<Vec<PermInfo>>,
    #[serde(default)]
    perms_text: Option<String>,
}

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

/// Store 业务错误 → API 状态码：不存在 → 404，重名/冲突 → 409，其余校验失败 → 400。
fn store_err(e: anyhow::Error) -> (StatusCode, String) {
    let msg = e.to_string();
    if msg.contains("不存在") {
        (StatusCode::NOT_FOUND, msg)
    } else if msg.contains("已存在") || msg.contains("已被占用") {
        (StatusCode::CONFLICT, msg)
    } else {
        (StatusCode::BAD_REQUEST, msg)
    }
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

/// 更新用户公共流程（按用户名 / 按 id 两个入口共用）：角色、个人附加权限、改密与热更新鉴权。
/// 优先级：`role_ids` > `role_mode`/`is_admin`；管理员/零角色保护由 Store 在同一事务前校验。
async fn apply_user_update(
    server: &Server,
    target: UserInfo,
    b: UserBody,
) -> Result<UserInfo, (StatusCode, String)> {
    let perms = resolve_update_perms(b.perms_text.as_deref(), b.perms.as_ref()).map_err(bad)?;
    let role_ids = b.role_ids.clone();
    // 显式传 role_ids 时忽略旧字段；否则把 role_mode/is_admin 翻译为 admin 角色增删。
    let is_admin = if role_ids.is_some() {
        None
    } else {
        resolve_role(b.role_mode.as_deref(), b.is_admin)
    };
    let pw = b.password.as_deref().filter(|s| !s.is_empty()).map(|s| s.to_string());
    let target_id = target.id;
    let u = server
        .store
        .blocking(move |s| {
            s.update_user_with_roles(target_id, pw.as_deref(), is_admin, perms.as_deref(), role_ids.as_deref())
        })
        .await
        .map_err(store_err)?;
    refresh_auth(server).await.map_err(internal)?;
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
            server.store.blocking(move |s| s.delete_session(&tok)).await;
        }
        set_session_cookie(res, "", 0);
        ok(res, Value::Null);
        return Ok(());
    }

    let Some(user) = current_user(server, req).await else {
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

/// 管理员数量（在 blocking 线程池统计，供删除用户前校验“至少保留一名管理员”）。
async fn admin_count(server: &Server) -> usize {
    server
        .store
        .blocking(|s| s.list_users())
        .await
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
    if sub == "admin/roles" || sub.starts_with("admin/roles/") {
        if !user.is_admin {
            return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
        }
        return handle_admin_roles(server, body, method, sub, &user.username).await;
    }
    match (method.clone(), sub) {
        (Method::GET, "me") => {
            let (admin_eff, perms) = effective_perm_infos(server, user.id).await;
            let uid = user.id;
            let roles = server
                .store
                .blocking(move |s| s.user_roles(uid))
                .await
                .unwrap_or_default();
            Ok(json!({
                "id": user.id,
                "username": user.username,
                "is_admin": user.is_admin || admin_eff,
                "role_mode": if user.is_admin { "admin" } else { "user" },
                "perms": perms,
                "roles": roles,
            }))
        }
        (Method::GET, "admin/users") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            let users = server.store.blocking(|s| s.list_users()).await.map_err(internal)?;
            let mut items = Vec::with_capacity(users.len());
            for u in &users {
                items.push(user_json(server, u).await);
            }
            Ok(json!({ "items": items }))
        }
        (Method::POST, "admin/users") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            let b = parse_user_body(body).await?;
            let username = b.username.clone().unwrap_or_default();
            let password = b.password.clone().unwrap_or_default();
            let perms = resolve_update_perms(b.perms_text.as_deref(), b.perms.as_ref())
                .map_err(bad)?
                .unwrap_or_default();
            let role_ids = b.role_ids.clone();
            let is_admin = resolve_role(b.role_mode.as_deref(), b.is_admin).unwrap_or(false);
            let u = server
                .store
                .blocking(move |s| {
                    if let Some(ids) = role_ids.as_deref() {
                        s.create_user_with_roles(&username, &password, Some(ids), false, &perms)
                    } else {
                        s.create_user_with_roles(&username, &password, None, is_admin, &perms)
                    }
                })
                .await
                .map_err(store_err)?;
            refresh_auth(server).await.map_err(internal)?;
            log::info!("user created: id={} username={} by={}", u.id, u.username, user.username);
            Ok(user_json(server, &u).await)
        }
        (Method::GET, "admin/dirs") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            admin_dirs_json(server, req).await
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
        (Method::GET, "admin/metrics") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            let db = server.store.metrics_snapshot();
            let (basic_hits, basic_misses) = crate::auth_digest::basic_verify_cache_stats();
            let storage = server.store.storage_settings();
            Ok(json!({
                "db": db,
                "basic_hash_cache": {"hits": basic_hits, "misses": basic_misses},
                "access_log": server.access_logs.snapshot(),
                "pragma": {
                    "synchronous": match storage.synchronous {
                        crate::args::SynchronousMode::Full => "full",
                        crate::args::SynchronousMode::Normal => "normal",
                    },
                    "cache_size_kib": storage.cache_size_kib,
                    "temp_store": match storage.temp_store {
                        crate::args::TempStoreMode::Memory => "memory",
                        crate::args::TempStoreMode::File => "file",
                    },
                },
            }))
        }
        (Method::GET, "admin/stats") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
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
        (m, rest) if rest.starts_with("admin/users/") => {
            if !user.is_admin {
                return Err((StatusCode::FORBIDDEN, "需要管理员权限".into()));
            }
            let id_str = rest.trim_start_matches("admin/users/").trim_end_matches('/');
            let id: i64 = id_str.parse().map_err(|_| bad("无效的用户 ID".to_string()))?;
            if m == Method::PUT {
                let b = parse_user_body(body).await?;
                let Some(target) = server.store.blocking(move |s| s.get_user_by_id(id)).await else {
                    return Err((StatusCode::NOT_FOUND, "用户不存在".into()));
                };
                let u = apply_user_update(server, target, b).await?;
                log::info!("user updated: id={} username={} by={}", u.id, u.username, user.username);
                Ok(user_json(server, &u).await)
            } else if m == Method::DELETE {
                if id == user.id {
                    return Err((StatusCode::BAD_REQUEST, "不能删除当前登录的账号".into()));
                }
                if let Some(target) = server.store.blocking(move |s| s.get_user_by_id(id)).await {
                    if target.is_admin && admin_count(server).await <= 1 {
                        return Err((StatusCode::BAD_REQUEST, "至少保留一名管理员".into()));
                    }
                }
                server.store.blocking(move |s| s.delete_user(id)).await.map_err(store_err)?;
                refresh_auth(server).await.map_err(internal)?;
                log::info!("user deleted: id={} by={}", id, user.username);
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

/// 用户有效权限的 `PermInfo` 列表（管理员固定返回根目录读写，供旧展示字段复用）。
async fn effective_perm_infos(server: &Server, user_id: i64) -> (bool, Vec<PermInfo>) {
    let eff = server
        .store
        .blocking(move |s| s.effective_perms(user_id))
        .await
        .unwrap_or_default();
    if eff.admin {
        (
            true,
            vec![PermInfo { path: "/".to_string(), perm: "rw".to_string() }],
        )
    } else {
        (
            false,
            eff.rules
                .into_iter()
                .map(|r| PermInfo { path: r.path, perm: r.perm })
                .collect(),
        )
    }
}

/// `/admin/roles*` 路由：角色 CRUD、复制、成员全量替换。仅管理员可达（调用方已校验）。
async fn handle_admin_roles(
    server: &Server,
    body: &mut Option<Incoming>,
    method: &Method,
    sub: &str,
    actor: &str,
) -> Result<Value, (StatusCode, String)> {
    let rest = sub.trim_start_matches("admin/roles").trim_matches('/');
    if rest.is_empty() {
        return match *method {
            Method::GET => {
                let items = server.store.blocking(|s| s.list_roles()).await.map_err(store_err)?;
                Ok(json!({ "items": items }))
            }
            Method::POST => {
                let b = parse_json::<RoleBody>(body).await?;
                let name = b.name.unwrap_or_default();
                let description = b.description.unwrap_or_default();
                let perms = match b.permissions {
                    Some(p) => validate_perms(&p).map_err(bad)?,
                    None => Vec::new(),
                };
                let role = server
                    .store
                    .blocking(move |s| s.create_role(&name, &description, &perms))
                    .await
                    .map_err(store_err)?;
                refresh_auth(server).await.map_err(internal)?;
                log::info!(
                    "role created: id={} name={} perms={} by={}",
                    role.id,
                    role.name,
                    role.permissions.len(),
                    actor
                );
                Ok(role_json(&role))
            }
            _ => Err((StatusCode::METHOD_NOT_ALLOWED, "方法不支持".into())),
        };
    }
    let (id_part, tail) = match rest.split_once('/') {
        Some((a, b)) => (a, b.trim_matches('/')),
        None => (rest, ""),
    };
    let id: i64 = id_part
        .parse()
        .map_err(|_| bad("无效的角色 ID".to_string()))?;
    match (method.clone(), tail) {
        (Method::GET, "") => {
            let Some(role) = server
                .store
                .blocking(move |s| s.get_role(id))
                .await
                .map_err(store_err)?
            else {
                return Err((StatusCode::NOT_FOUND, "角色不存在".into()));
            };
            let members = server
                .store
                .blocking(move |s| s.role_members(id))
                .await
                .map_err(store_err)?;
            let mut v = role_json(&role);
            if let Some(obj) = v.as_object_mut() {
                obj.insert(
                    "members".to_string(),
                    serde_json::to_value(members).unwrap_or(Value::Null),
                );
            }
            Ok(v)
        }
        (Method::PUT, "") => {
            let b = parse_json::<RoleBody>(body).await?;
            let perms = match b.permissions {
                Some(p) => Some(validate_perms(&p).map_err(bad)?),
                None => None,
            };
            let role = server
                .store
                .blocking(move |s| s.update_role(id, b.name.as_deref(), b.description.as_deref(), perms.as_deref()))
                .await
                .map_err(store_err)?;
            refresh_auth(server).await.map_err(internal)?;
            log::info!(
                "role updated: id={} name={} perms={} by={}",
                role.id,
                role.name,
                role.permissions.len(),
                actor
            );
            Ok(role_json(&role))
        }
        (Method::DELETE, "") => {
            let moved = server
                .store
                .blocking(move |s| s.delete_role(id))
                .await
                .map_err(store_err)?;
            refresh_auth(server).await.map_err(internal)?;
            log::info!(
                "role deleted: id={} moved_to_member={} by={}",
                id,
                moved.len(),
                actor
            );
            Ok(json!({ "moved_to_member": moved }))
        }
        (Method::PUT, "members") => {
            let b = parse_json::<MembersBody>(body).await?;
            let user_ids = b.user_ids.clone();
            server
                .store
                .blocking(move |s| s.set_role_members(id, &user_ids))
                .await
                .map_err(store_err)?;
            refresh_auth(server).await.map_err(internal)?;
            log::info!(
                "role members updated: role_id={} count={} by={}",
                id,
                b.user_ids.len(),
                actor
            );
            Ok(Value::Null)
        }
        (Method::POST, "copy") => {
            let b = parse_json::<CopyRoleBody>(body).await?;
            let role = server
                .store
                .blocking(move |s| s.copy_role(id, b.name.as_deref()))
                .await
                .map_err(store_err)?;
            refresh_auth(server).await.map_err(internal)?;
            log::info!(
                "role copied: from={} to={} name={} by={}",
                id,
                role.id,
                role.name,
                actor
            );
            Ok(role_json(&role))
        }
        _ => Err((StatusCode::METHOD_NOT_ALLOWED, "方法不支持".into())),
    }
}

async fn parse_json<T: serde::de::DeserializeOwned + Default>(
    body: &mut Option<Incoming>,
) -> Result<T, (StatusCode, String)> {
    read_json_body(body)
        .await
        .and_then(|v| serde_json::from_value::<T>(v).map_err(|e| format!("参数错误: {e}")))
        .map_err(bad)
}

/// `GET /admin/dirs?path=/`：目录选择器数据源，返回指定目录下一层子目录（懒加载），
/// 仅目录项并过滤临时文件与顶层保留名。
async fn admin_dirs_json(server: &Server, req: &Request<()>) -> Result<Value, (StatusCode, String)> {
    let q = query_params(req);
    let raw = q.get("path").map(|s| s.as_str()).unwrap_or("/");
    let rel = norm_rel(raw).map_err(bad)?;
    let fs_dir = resolve_api_fs_path(server, &rel).await?;
    let meta = tokio::fs::symlink_metadata(&fs_dir)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "目录不存在".to_string()))?;
    if !meta.is_dir() {
        return Err(bad("不是目录".to_string()));
    }
    let at_root = rel.is_empty();
    let mut children: Vec<Value> = Vec::new();
    let mut rd = tokio::fs::read_dir(&fs_dir)
        .await
        .map_err(|e| internal(e.into()))?;
    while let Some(ent) = rd.next_entry().await.map_err(|e| internal(e.into()))? {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.is_empty() || crate::file_service::is_temp_file_name(&name) {
            continue;
        }
        if at_root && crate::routes::is_hidden_root_entry(&name) {
            continue;
        }
        let Ok(m) = tokio::fs::symlink_metadata(ent.path()).await else {
            continue;
        };
        if !m.is_dir() {
            continue;
        }
        let child_rel = if at_root { name.clone() } else { format!("{rel}/{name}") };
        let has_children = dir_has_subdirs(&ent.path()).await;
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

/// 目录下一层是否存在（非临时名）子目录，供 `has_children` 标记展开箭头。
async fn dir_has_subdirs(path: &std::path::Path) -> bool {
    let Ok(mut rd) = tokio::fs::read_dir(path).await else {
        return false;
    };
    while let Ok(Some(ent)) = rd.next_entry().await {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.is_empty() || crate::file_service::is_temp_file_name(&name) {
            continue;
        }
        if let Ok(m) = tokio::fs::symlink_metadata(ent.path()).await {
            if m.is_dir() {
                return true;
            }
        }
    }
    false
}

async fn api_login(    server: &Server,
    body: &mut Option<Incoming>,
    res: &mut Response,
) -> Result<(), String> {
    let v: Value = read_json_body(body).await?;
    let username = v.get("username").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let password = v.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let Some(user) = server
        .store
        .verify_password_async(username.clone(), password.clone())
        .await
    else {
        return Err("用户名或密码错误".to_string());
    };
    let user_id = user.id;
    let token = server
        .store
        .blocking(move |s| s.create_session(user_id, SESSION_TTL))
        .await
        .map_err(|e| e.to_string())?;
    set_session_cookie(res, &token, SESSION_TTL);
    let (admin_eff, perms) = effective_perm_infos(server, user.id).await;
    let roles = server
        .store
        .blocking(move |s| s.user_roles(user_id))
        .await
        .unwrap_or_default();
    send_json(
        res,
        StatusCode::OK,
        &json!({"code": 0, "msg": "ok", "data": {
            "id": user.id,
            "username": user.username,
            "is_admin": user.is_admin || admin_eff,
            "perms": perms,
            "roles": roles,
        }}),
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
