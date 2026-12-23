//! RBAC 角色接口（`/admin/roles*`）：角色 CRUD、复制、成员全量替换。

use super::users::validate_perms;
use crate::api_common::{bad, internal, map_file_error, parse_json};
use crate::auth::refresh_auth;
use crate::server::Server;
use crate::store::PermInfo;
use anyhow::Result;
use hyper::body::Incoming;
use hyper::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};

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

/// `/admin/roles*` 路由：角色 CRUD、复制、成员全量替换。仅管理员可达（调用方已校验）。
pub(super) async fn handle_admin_roles(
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
                let items = server.store.blocking(|s| s.list_roles()).await.map_err(map_file_error)?;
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
                    .map_err(map_file_error)?;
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
                .map_err(map_file_error)?
            else {
                return Err((StatusCode::NOT_FOUND, "角色不存在".into()));
            };
            let members = server
                .store
                .blocking(move |s| s.role_members(id))
                .await
                .map_err(map_file_error)?;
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
                .map_err(map_file_error)?;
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
                .map_err(map_file_error)?;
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
                .map_err(map_file_error)?;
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
                .map_err(map_file_error)?;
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
