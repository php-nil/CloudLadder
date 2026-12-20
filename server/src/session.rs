//! 登录会话与请求用户解析（Cookie / Bearer 会话 + Basic 账号校验）。
//!
//! API 入口与 WebDAV 路由共用同一套会话解析逻辑，不依赖具体路由。

use crate::server::{Response, Server};
use crate::store::{SessionUser, Store};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use hyper::header::{HeaderMap, HeaderValue, AUTHORIZATION, COOKIE, SET_COOKIE};
use hyper::Request;

pub const SESSION_COOKIE: &str = "cld_sid";
pub const SESSION_TTL: i64 = 7 * 24 * 3600;

pub fn cookie_token(headers: &HeaderMap<HeaderValue>) -> Option<String> {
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

pub fn bearer_token(headers: &HeaderMap<HeaderValue>) -> Option<String> {
    let a = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let a = a.trim();
    if a.len() > 7 && a[..7].eq_ignore_ascii_case("bearer ") {
        Some(a[7..].trim().to_string())
    } else {
        None
    }
}

/// 从 Cookie 或 `Authorization: Bearer` 解析会话用户（不含 Basic）。
/// Bearer 令牌既可以是网页登录会话，也可以是设备凭据令牌（M2-#5）。
/// 命中短 TTL 内存缓存时不查库；未命中在 blocking 线程池查库/校验。
pub async fn session_user_from_headers(store: &Store, headers: &HeaderMap<HeaderValue>) -> Option<SessionUser> {
    if let Some(bt) = bearer_token(headers) {
        if let Some(u) = store.resolve_session(bt.clone()).await {
            return Some(u);
        }
        // 显式 Bearer 校验失败时不再回退 Cookie，避免已吊销的令牌借浏览器会话通过。
        return store.resolve_device_token(bt, None).await;
    }
    let token = cookie_token(headers)?;
    store.resolve_session(token).await
}

async fn basic_user(server: &Server, req: &Request<()>) -> Option<SessionUser> {
    let a = req.headers().get(AUTHORIZATION)?.to_str().ok()?.trim();
    if a.len() < 6 || !a[..6].eq_ignore_ascii_case("basic ") {
        return None;
    }
    let raw = STANDARD.decode(a[6..].trim()).ok()?;
    let s = String::from_utf8(raw).ok()?;
    let (u, p) = s.split_once(':')?;
    // 密码位也接受设备凭据令牌（用户名保持为登录名），客户端无需保存真实密码。
    if let Some(user) = server
        .store
        .verify_password_async(u.to_string(), p.to_string())
        .await
    {
        return Some(user);
    }
    server
        .store
        .resolve_device_token(p.to_string(), Some(u.to_string()))
        .await
}

/// 仅解析 Basic 密码位为设备凭据令牌（用户名须与令牌归属一致）。
/// WebDAV 路由常规密码仍由 `AccessControl::guard` 校验，这里补上设备令牌这一路。
pub(crate) async fn device_basic_user(server: &Server, req: &Request<()>) -> Option<SessionUser> {
    let a = req.headers().get(AUTHORIZATION)?.to_str().ok()?.trim();
    if a.len() < 6 || !a[..6].eq_ignore_ascii_case("basic ") {
        return None;
    }
    let raw = STANDARD.decode(a[6..].trim()).ok()?;
    let s = String::from_utf8(raw).ok()?;
    let (u, p) = s.split_once(':')?;
    server
        .store
        .resolve_device_token(p.to_string(), Some(u.to_string()))
        .await
}

/// 当前登录用户：显式 Authorization（Bearer / Basic）优先，其次会话 Cookie。
///
/// 显式凭据存在但校验失败时不再回退 Cookie，避免浏览器会话掩盖脚本的凭据错误，
/// 也让 WebDAV（Basic 优先）与 `/.cld/api` 在同一请求下的身份保持一致。
pub async fn current_user(server: &Server, req: &Request<()>) -> Option<SessionUser> {
    if let Some(raw) = req.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let a = raw.trim();
        if a.len() > 7 && a[..7].eq_ignore_ascii_case("bearer ") {
            return session_user_from_headers(&server.store, req.headers()).await;
        }
        if a.len() >= 6 && a[..6].eq_ignore_ascii_case("basic ") {
            return basic_user(server, req).await;
        }
    }
    session_user_from_headers(&server.store, req.headers()).await
}

pub fn set_session_cookie(res: &mut Response, token: &str, max_age: i64) {
    let v = format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}");
    if let Ok(hv) = HeaderValue::from_str(&v) {
        res.headers_mut().append(SET_COOKIE, hv);
    }
}
