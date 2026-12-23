//! 用户管理与个人附加权限接口（`/admin/users*`）及有效权限展示辅助。

use crate::api_common::{bad, internal, map_file_error, parse_json};
use crate::auth::refresh_auth;
use crate::server::Server;
use crate::store::{normalize_perm, normalize_perm_path, PermInfo, SessionUser, UserInfo};
use crate::utils::fmt_time;
use anyhow::Result;
use hyper::body::Incoming;
use hyper::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};

async fn user_json(server: &Server, u: &UserInfo) -> Value {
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
        .map_err(map_file_error)?;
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

/// 权限列表归一化与路径去重（用户/角色接口共用）。
pub(super) fn validate_perms(perms: &[PermInfo]) -> Result<Vec<PermInfo>, String> {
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

/// 管理员数量（在 blocking 线程池统计，供删除用户前校验“至少保留一名管理员”）。
async fn admin_count(server: &Server) -> usize {
    server
        .store
        .blocking(|s| s.list_users())
        .await
        .map(|u| u.into_iter().filter(|x| x.is_admin).count())
        .unwrap_or(0)
}

/// 用户有效权限的 `PermInfo` 列表（管理员固定返回根目录读写，供旧展示字段复用）。
pub(super) async fn effective_perm_infos(server: &Server, user_id: i64) -> (bool, Vec<PermInfo>) {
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

pub(super) async fn list_users(server: &Server) -> Result<Value, (StatusCode, String)> {
    let users = server.store.blocking(|s| s.list_users()).await.map_err(internal)?;
    let mut items = Vec::with_capacity(users.len());
    for u in &users {
        items.push(user_json(server, u).await);
    }
    Ok(json!({ "items": items }))
}

pub(super) async fn create_user(
    server: &Server,
    body: &mut Option<Incoming>,
    actor: &str,
) -> Result<Value, (StatusCode, String)> {
    let b = parse_json::<UserBody>(body).await?;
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
        .map_err(map_file_error)?;
    refresh_auth(server).await.map_err(internal)?;
    log::info!("user created: id={} username={} by={}", u.id, u.username, actor);
    Ok(user_json(server, &u).await)
}

/// `/admin/users/<id>` 的 PUT/DELETE。
pub(super) async fn user_item(
    server: &Server,
    body: &mut Option<Incoming>,
    actor: &SessionUser,
    m: Method,
    rest: &str,
) -> Result<Value, (StatusCode, String)> {
    let id_str = rest.trim_start_matches("admin/users/").trim_end_matches('/');
    let id: i64 = id_str.parse().map_err(|_| bad("无效的用户 ID".to_string()))?;
    if m == Method::PUT {
        let b = parse_json::<UserBody>(body).await?;
        let Some(target) = server.store.blocking(move |s| s.get_user_by_id(id)).await else {
            return Err((StatusCode::NOT_FOUND, "用户不存在".into()));
        };
        let u = apply_user_update(server, target, b).await?;
        log::info!("user updated: id={} username={} by={}", u.id, u.username, actor.username);
        Ok(user_json(server, &u).await)
    } else if m == Method::DELETE {
        if id == actor.id {
            return Err((StatusCode::BAD_REQUEST, "不能删除当前登录的账号".into()));
        }
        if let Some(target) = server.store.blocking(move |s| s.get_user_by_id(id)).await {
            if target.is_admin && admin_count(server).await <= 1 {
                return Err((StatusCode::BAD_REQUEST, "至少保留一名管理员".into()));
            }
        }
        server.store.blocking(move |s| s.delete_user(id)).await.map_err(map_file_error)?;
        refresh_auth(server).await.map_err(internal)?;
        log::info!("user deleted: id={} by={}", id, actor.username);
        Ok(Value::Null)
    } else {
        Err((StatusCode::METHOD_NOT_ALLOWED, "方法不支持".into()))
    }
}
