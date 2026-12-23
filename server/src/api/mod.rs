//! 管理/用户端 JSON API（`/.cld/api/*`）入口与路由分发。
//!
//! 会话解析见 `crate::session`，内置 Web 前端静态资源见 `crate::web`；
//! 与 `m2_api` 共用的响应/解析/路径辅助见 `crate::api_common`。
//! 按域拆分：`users`（用户/个人权限）、`roles`（RBAC 角色）、`files`（目录与上传）、
//! `admin`（访问日志/指标/统计/目录树）。

mod admin;
mod files;
mod roles;
mod users;

use crate::api_common::{fail, ok, read_json_body, require_admin, send_json};
use crate::server::{Response, Server};
use crate::session::{bearer_token, cookie_token, current_user, set_session_cookie, SESSION_TTL};
use crate::store::SessionUser;

use anyhow::Result;
use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode};
use serde_json::{json, Value};

/// 处理 `/.cld/api/*`，返回访问日志用户名（登录/登出/未认证为 None）。
pub async fn handle_api(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    sub: &str,
    res: &mut Response,
) -> Result<Option<String>> {
    let method = req.method().clone();
    let sub = sub.trim_matches('/');

    // --- 无需登录 ---
    if sub == "login" && method == Method::POST {
        if let Err(msg) = api_login(server, body, res).await {
            fail(res, StatusCode::BAD_REQUEST, msg);
        }
        return Ok(None);
    }
    if sub == "logout" && method == Method::POST {
        if let Some(tok) = cookie_token(req.headers()).or_else(|| bearer_token(req.headers())) {
            server.store.blocking(move |s| s.delete_session(&tok)).await;
        }
        set_session_cookie(res, "", 0);
        ok(res, Value::Null);
        return Ok(None);
    }

    let Some(user) = current_user(server, req).await else {
        fail(res, StatusCode::UNAUTHORIZED, "未登录或会话已过期");
        return Ok(None);
    };

    match dispatch(server, req, body, &user, &method, sub).await {
        Ok(data) => ok(res, data),
        Err((status, msg)) => fail(res, status, msg),
    }
    Ok(Some(user.username))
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
        require_admin(user)?;
        return roles::handle_admin_roles(server, body, method, sub, &user.username).await;
    }
    match (method.clone(), sub) {
        (Method::GET, "me") => me_json(server, user).await,
        (Method::GET, "admin/users") => {
            require_admin(user)?;
            users::list_users(server).await
        }
        (Method::POST, "admin/users") => {
            require_admin(user)?;
            users::create_user(server, body, &user.username).await
        }
        (Method::GET, "admin/dirs") => {
            require_admin(user)?;
            admin::admin_dirs_json(server, req).await
        }
        (Method::GET, "admin/logs") => {
            require_admin(user)?;
            admin::admin_logs(server, req).await
        }
        (Method::GET, "admin/metrics") => {
            require_admin(user)?;
            admin::admin_metrics(server).await
        }
        (Method::GET, "admin/stats") => {
            require_admin(user)?;
            admin::admin_stats(server, user).await
        }
        (m, rest) if rest.starts_with("admin/users/") => {
            require_admin(user)?;
            users::user_item(server, body, user, m, rest).await
        }
        (Method::GET, "files") => files::list_files_route(server, req, &user.username).await,
        (Method::POST, "files/mkdir") => files::mkdir_route(server, body, &user.username).await,
        (Method::DELETE, "files") => files::delete_route(server, req, &user.username).await,
        (Method::POST, "files/move") => files::move_route(server, body, &user.username).await,
        (Method::POST, "files/upload") => {
            files::upload_route(server, req, body, &user.username).await
        }
        _ => {
            if let Some(r) = crate::m2_api::dispatch(server, req, body, user, method, sub).await {
                return r;
            }
            Err((StatusCode::NOT_FOUND, "接口不存在".into()))
        }
    }
}

async fn me_json(server: &Server, user: &SessionUser) -> Result<Value, (StatusCode, String)> {
    let (admin_eff, perms) = users::effective_perm_infos(server, user.id).await;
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

async fn api_login(
    server: &Server,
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
    let (admin_eff, perms) = users::effective_perm_infos(server, user.id).await;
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
