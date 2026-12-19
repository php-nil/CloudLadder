//! 登录会话与请求用户解析（Cookie / Bearer 会话 + Basic 账号校验）。
//!
//! API 入口与 WebDAV 路由共用同一套会话解析逻辑，不依赖具体路由。

use crate::server::{Response, Server};
use crate::store::{SessionUser, Store};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use hyper::header::{HeaderMap, HeaderValue, AUTHORIZATION, COOKIE, SET_COOKIE};
use hyper::Request;

pub const SESSION_COOKIE: &str = "dufs_sid";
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

/// 当前登录用户：优先会话（Cookie / Bearer），否则 Basic。
pub fn current_user(server: &Server, req: &Request<()>) -> Option<SessionUser> {
    session_user_from_headers(&server.store, req.headers()).or_else(|| basic_user(server, req))
}

pub fn set_session_cookie(res: &mut Response, token: &str, max_age: i64) {
    let v = format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}");
    if let Ok(hv) = HeaderValue::from_str(&v) {
        res.headers_mut().append(SET_COOKIE, hv);
    }
}
