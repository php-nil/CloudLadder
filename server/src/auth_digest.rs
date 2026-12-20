//! HTTP 认证方案原语（dufs 继承层）：Basic/Digest 校验、Digest nonce、
//! WWW-Authenticate 挑战头与令牌签名密钥（TokengenSecret）。
//!
//! 本模块只做"凭证是否有效"的纯函数判定，不含权限树与账号模型
//! （见 `auth.rs` 的 `AccessControl` / `AccessPaths` / `AuthHandle`）。

#[cfg(test)]
use crate::args::DEFAULT_DIGEST_AUTH_TIMEOUT;
use crate::{
    args::Args,
    server::Response,
    utils::unix_now,
};

use anyhow::{bail, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::SigningKey;
use headers::HeaderValue;
use hyper::header::WWW_AUTHENTICATE;
use lazy_static::lazy_static;
use md5::Context;
use sha2::{Digest, Sha256};
use sha_crypt::PasswordVerifier;
use std::{
    collections::HashMap,
    fmt,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const REALM: &str = "DUFS";
/// Upper bound on the number of tracked `(nonce, user)` replay counters. Only
/// authenticated clients can add entries, and expired entries are pruned, but
/// the cap keeps a long-running server's memory use predictable.
const MAX_NONCE_COUNTS: usize = 10_000;

/// Basic 密码校验（sha512-crypt）结果缓存：WebDAV Basic 每请求验证成本高，
/// 按 (用户名, 输入密码摘要, 存储密码哈希) 缓存 60s。key 含存储哈希本身，
/// 改密后旧条目自然失配（无需显式失效）；新 password_hash 由 `refresh_auth` 重建。
const BASIC_CACHE_TTL: Duration = Duration::from_secs(60);
const BASIC_CACHE_MAX: usize = 1024;
lazy_static! {
    static ref BASIC_VERIFY_CACHE: Mutex<HashMap<(String, String, String), (Instant, bool)>> =
        Mutex::new(HashMap::new());
}
static BASIC_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static BASIC_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

/// Basic 哈希校验缓存命中/未命中计数（供 `/api/admin/metrics`）。
pub fn basic_verify_cache_stats() -> (u64, u64) {
    (
        BASIC_CACHE_HITS.load(Ordering::Relaxed),
        BASIC_CACHE_MISSES.load(Ordering::Relaxed),
    )
}

lazy_static! {
    static ref NONCESTARTHASH: Context = {
        let mut h = Context::new();
        h.consume(Uuid::new_v4().as_bytes());
        h.consume(std::process::id().to_be_bytes());
        h
    };
    /// Highest `nc` seen for each `(nonce, user)` pair, together with the unix
    /// time at which the entry can be dropped. Digest replay protection relies
    /// on this table: a nonce may be used many times (with increasing counts),
    /// but the same count must never be accepted twice.
    static ref NONCE_COUNTS: Mutex<HashMap<(String, String), (u32, u64)>> =
        Mutex::new(HashMap::new());
}

pub fn www_authenticate(res: &mut Response, args: &Args, stale: bool) -> Result<()> {
    if args.auth.use_hashed_password() {
        let basic = HeaderValue::from_str(&format!("Basic realm=\"{REALM}\""))?;
        res.headers_mut().insert(WWW_AUTHENTICATE, basic);
    } else {
        let nonce = create_nonce()?;
        let stale = if stale { ", stale=true" } else { "" };
        let digest = HeaderValue::from_str(&format!(
            "Digest realm=\"{REALM}\", nonce=\"{nonce}\", qop=\"auth\"{stale}"
        ))?;
        let basic = HeaderValue::from_str(&format!("Basic realm=\"{REALM}\""))?;
        res.headers_mut().append(WWW_AUTHENTICATE, digest);
        res.headers_mut().append(WWW_AUTHENTICATE, basic);
    }
    Ok(())
}

pub fn get_auth_user(authorization: &HeaderValue) -> Option<String> {
    if let Some(value) = strip_prefix(authorization.as_bytes(), b"Basic ") {
        let value: Vec<u8> = STANDARD.decode(value).ok()?;
        let parts: Vec<&str> = std::str::from_utf8(&value).ok()?.split(':').collect();
        Some(parts[0].to_string())
    } else if let Some(value) = strip_prefix(authorization.as_bytes(), b"Digest ") {
        let digest_map = to_headermap(value).ok()?;
        let username = digest_map.get(b"username".as_ref())?;
        std::str::from_utf8(username).map(|v| v.to_string()).ok()
    } else {
        None
    }
}

/// Result of checking an `Authorization` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthResult {
    /// Credentials are valid for this request.
    Valid,
    /// Credentials are valid, but the Digest nonce has expired. The client
    /// should retry with a fresh nonce without re-prompting the user.
    Stale,
    /// Credentials are missing, malformed, forged, or replayed.
    Invalid,
}

#[cfg(test)]
pub fn check_auth(
    authorization: &HeaderValue,
    method: &str,
    request_target: &str,
    auth_user: &str,
    auth_pass: &str,
) -> AuthResult {
    check_auth_with_timeout(
        authorization,
        method,
        request_target,
        auth_user,
        auth_pass,
        DEFAULT_DIGEST_AUTH_TIMEOUT,
    )
}

pub fn check_auth_with_timeout(
    authorization: &HeaderValue,
    method: &str,
    request_target: &str,
    auth_user: &str,
    auth_pass: &str,
    digest_auth_timeout: Duration,
) -> AuthResult {
    if let Some(value) = strip_prefix(authorization.as_bytes(), b"Basic ") {
        let Some(value) = STANDARD.decode(value).ok() else {
            return AuthResult::Invalid;
        };
        let Some((user, pass)) = std::str::from_utf8(&value)
            .ok()
            .and_then(|v| v.split_once(':'))
        else {
            return AuthResult::Invalid;
        };

        if user != auth_user {
            return AuthResult::Invalid;
        }

        if auth_pass.starts_with("$6$") {
            let pass_digest = hex::encode(Sha256::digest(pass.as_bytes()));
            let key = (user.to_string(), pass_digest, auth_pass.to_string());
            let now = Instant::now();
            {
                let mut cache = BASIC_VERIFY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((exp, ok)) = cache.get(&key) {
                    if *exp > now {
                        BASIC_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                        return if *ok { AuthResult::Valid } else { AuthResult::Invalid };
                    }
                    cache.remove(&key);
                }
            }
            BASIC_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
            let ok = sha_crypt::ShaCrypt::SHA512
                .verify_password(pass.as_bytes(), auth_pass)
                .is_ok();
            {
                let mut cache = BASIC_VERIFY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                if cache.len() >= BASIC_CACHE_MAX {
                    cache.clear();
                }
                cache.insert(key, (now + BASIC_CACHE_TTL, ok));
            }
            if ok {
                return AuthResult::Valid;
            }
        } else if pass == auth_pass {
            return AuthResult::Valid;
        }

        AuthResult::Invalid
    } else if let Some(value) = strip_prefix(authorization.as_bytes(), b"Digest ") {
        check_digest_auth(
            value,
            method,
            request_target,
            auth_user,
            auth_pass,
            digest_auth_timeout,
        )
        .unwrap_or(AuthResult::Invalid)
    } else {
        AuthResult::Invalid
    }
}

/// Verify a Digest `Authorization` header. Returns `None` for malformed input;
/// `check_auth` maps that to [`AuthResult::Invalid`].
fn check_digest_auth(
    value: &[u8],
    method: &str,
    request_target: &str,
    auth_user: &str,
    auth_pass: &str,
    digest_auth_timeout: Duration,
) -> Option<AuthResult> {
    let digest_map = to_headermap(value).ok()?;
    let username = digest_map
        .get(b"username".as_ref())
        .and_then(|b| std::str::from_utf8(b).ok())?;
    let nonce = digest_map.get(b"nonce".as_ref())?;
    let user_response = digest_map.get(b"response".as_ref())?;
    let uri = digest_map.get(b"uri".as_ref())?;

    // RFC 7616 §3.4.6: the `uri` directive must designate the resource
    // actually being requested. Without this check a captured header would
    // authenticate a request for any other path that uses the same method.
    if std::str::from_utf8(uri).ok()? != request_target {
        return Some(AuthResult::Invalid);
    }
    if auth_user != username {
        return Some(AuthResult::Invalid);
    }

    // `Ok(false)` means the nonce is authentic but expired. The response is
    // still verified below so an expired nonce can be answered with
    // `stale=true` instead of forcing the client to prompt the user again.
    let nonce_valid = match validate_nonce(nonce, digest_auth_timeout) {
        Ok(v) => v,
        Err(_) => return Some(AuthResult::Invalid),
    };

    let mut h = Context::new();
    h.consume(format!("{auth_user}:{REALM}:{auth_pass}").as_bytes());
    let auth_pass = format!("{:x}", h.finalize());

    let mut ha = Context::new();
    ha.consume(method);
    ha.consume(b":");
    ha.consume(uri);
    let ha = format!("{:x}", ha.finalize());

    let qop = *digest_map.get(b"qop".as_ref())?;
    if qop != b"auth" && qop != b"auth-int" {
        return Some(AuthResult::Invalid);
    }
    // `nc` and `cnonce` are mandatory for qop=auth (RFC 7616 §3.4.1) and are
    // what let the server detect replays below.
    let nc = digest_map.get(b"nc".as_ref())?;
    let cnonce = digest_map.get(b"cnonce".as_ref())?;

    let mut c = Context::new();
    c.consume(&auth_pass);
    c.consume(b":");
    c.consume(nonce);
    c.consume(b":");
    c.consume(nc);
    c.consume(b":");
    c.consume(cnonce);
    c.consume(b":");
    c.consume(qop);
    c.consume(b":");
    c.consume(&*ha);
    let correct_response = format!("{:x}", c.finalize());

    if correct_response.as_bytes() != *user_response {
        return Some(AuthResult::Invalid);
    }

    if !nonce_valid {
        // The digest is valid but the nonce is too old. A compliant client
        // retries with the fresh nonce and does not re-prompt the user. Do not
        // record `nc` for a dead nonce.
        return Some(AuthResult::Stale);
    }

    // Only record the nonce count once the response has been verified, so
    // unauthenticated clients cannot grow the table.
    if !record_nonce_count(
        std::str::from_utf8(nonce).ok()?,
        auth_user,
        nc,
        digest_auth_timeout,
    ) {
        return Some(AuthResult::Invalid);
    }
    Some(AuthResult::Valid)
}

/// Remember the highest `nc` seen for `(nonce, user)` and reject values that
/// were already used. Digest `nc` is an 8-digit hexadecimal counter that must
/// strictly increase for a given nonce; seeing the same value twice means the
/// Authorization header was replayed (RFC 7616 §3.2.2). Returns `false` for
/// malformed or replayed counts.
fn record_nonce_count(nonce: &str, user: &str, nc: &[u8], digest_auth_timeout: Duration) -> bool {
    if nc.len() != 8 || !nc.iter().all(u8::is_ascii_hexdigit) {
        return false;
    }
    let Ok(nc) = std::str::from_utf8(nc) else {
        return false;
    };
    let Ok(nc) = u32::from_str_radix(nc, 16) else {
        return false;
    };

    let now = unix_now().as_secs();
    let expires = now.saturating_add(digest_auth_timeout.as_secs().max(1));
    let mut nonce_counts = NONCE_COUNTS.lock().unwrap();
    if nonce_counts.len() >= MAX_NONCE_COUNTS {
        nonce_counts.retain(|_, (_, expires)| *expires > now);
        // `retain` cannot make room if every tracked nonce is still fresh;
        // dropping all state is preferable to unbounded memory growth.
        if nonce_counts.len() >= MAX_NONCE_COUNTS {
            nonce_counts.clear();
        }
    }
    let key = (nonce.to_string(), user.to_string());
    match nonce_counts.get_mut(&key) {
        Some((count, _)) => {
            if nc <= *count {
                return false;
            }
            *count = nc;
            true
        }
        None => {
            nonce_counts.insert(key, (nc, expires));
            true
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TokengenSecret([u8; 32]);

impl fmt::Debug for TokengenSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokengenSecret(..)")
    }
}

impl TokengenSecret {
    pub(crate) fn random() -> Self {
        let mut bytes = [0u8; 32];
        bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        Self(bytes)
    }

    pub(crate) fn from_str(secret: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"dufs-tokengen-secret-v1\0");
        hasher.update(secret.as_bytes());
        Self(hasher.finalize().into())
    }
}

pub(crate) fn derive_secret_key(secret: &TokengenSecret, user: &str, pass: &str) -> SigningKey {
    let mut hasher = Sha256::new();
    hasher.update(b"dufs-tokengen-key-v1\0");
    hasher.update(secret.0);
    hasher.update((user.len() as u64).to_be_bytes());
    hasher.update(user.as_bytes());
    hasher.update((pass.len() as u64).to_be_bytes());
    hasher.update(pass.as_bytes());
    SigningKey::from_bytes(&hasher.finalize().into())
}

/// Layout of a digest nonce: 8 hex digits of time, 16 hex digits of randomness
/// and 26 hex digits of HMAC. The random part keeps every challenge unique,
/// which matters because replay counters are tracked per nonce while clients
/// restart `nc` at 1 for each new challenge.
const NONCE_TIME_LEN: usize = 8;
const NONCE_RANDOM_LEN: usize = 16;
const NONCE_HASH_LEN: usize = 26;
const NONCE_HASH_OFFSET: usize = NONCE_TIME_LEN + NONCE_RANDOM_LEN;
const NONCE_LEN: usize = NONCE_HASH_OFFSET + NONCE_HASH_LEN;

/// Check if a nonce is still valid.
/// Return an error if it was never valid
fn validate_nonce(nonce: &[u8], digest_auth_timeout: Duration) -> Result<bool> {
    if nonce.len() != NONCE_LEN || !nonce.iter().all(u8::is_ascii_hexdigit) {
        bail!("invalid nonce");
    }
    //parse hex
    let n = std::str::from_utf8(nonce)?;
    //get time and randomness
    if let (Ok(secs_nonce), Ok(random)) = (
        u32::from_str_radix(&n[..NONCE_TIME_LEN], 16),
        u64::from_str_radix(&n[NONCE_TIME_LEN..NONCE_HASH_OFFSET], 16),
    ) {
        //check time
        let now = unix_now();
        let secs_now = now.as_secs() as u32;

        if let Some(dur) = secs_now.checked_sub(secs_nonce) {
            //check hash
            let mut h = NONCESTARTHASH.clone();
            h.consume(secs_nonce.to_be_bytes());
            h.consume(random.to_be_bytes());
            let h = format!("{:x}", h.finalize());
            if h[..NONCE_HASH_LEN] == n[NONCE_HASH_OFFSET..] {
                return Ok(Duration::from_secs(dur as u64) < digest_auth_timeout);
            }
        }
    }
    bail!("invalid nonce");
}

fn strip_prefix<'a>(search: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    let l = prefix.len();
    if search.len() < l {
        return None;
    }
    if &search[..l] == prefix {
        Some(&search[l..])
    } else {
        None
    }
}

fn to_headermap(header: &[u8]) -> Result<HashMap<&[u8], &[u8]>, ()> {
    let mut sep = Vec::new();
    let mut assign = Vec::new();
    let mut i: usize = 0;
    let mut esc = false;
    for c in header {
        match (c, esc) {
            (b'=', false) => assign.push(i),
            (b',', false) => sep.push(i),
            (b'"', false) => esc = true,
            (b'"', true) => esc = false,
            _ => {}
        }
        i += 1;
    }
    sep.push(i);

    i = 0;
    let mut ret = HashMap::new();
    for (&k, &a) in sep.iter().zip(assign.iter()) {
        while header.get(i) == Some(&b' ') {
            i += 1;
        }
        if a <= i || k <= 1 + a || k > header.len() {
            //keys and values must contain one char
            return Err(());
        }
        let key = &header[i..a];
        let val = if header[1 + a] == b'"' && header[k - 1] == b'"' {
            //escaped
            if 2 + a > k - 1 {
                return Err(());
            }
            &header[2 + a..k - 1]
        } else {
            //not escaped
            &header[1 + a..k]
        };
        i = 1 + k;
        ret.insert(key, val);
    }
    Ok(ret)
}

fn create_nonce() -> Result<String> {
    let secs = unix_now().as_secs() as u32;
    let mut random_bytes = [0u8; 8];
    random_bytes.copy_from_slice(&Uuid::new_v4().as_bytes()[..8]);
    let random = u64::from_be_bytes(random_bytes);
    let mut h = NONCESTARTHASH.clone();
    h.consume(secs.to_be_bytes());
    h.consume(random.to_be_bytes());

    let n = format!("{:08x}{:016x}{:032x}", secs, random, h.finalize());
    Ok(n[..NONCE_LEN].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_headermap() {
        let map = to_headermap(br#"username="user", realm="DUFS", nonce="abc""#).unwrap();
        assert_eq!(map.get(b"username".as_ref()), Some(&b"user".as_ref()));
        assert_eq!(map.get(b"realm".as_ref()), Some(&b"DUFS".as_ref()));
        assert_eq!(map.get(b"nonce".as_ref()), Some(&b"abc".as_ref()));
    }

    #[test]
    fn test_to_headermap_malformed_no_panic() {
        for header in [
            &b"a=\""[..],
            b"a==,",
            b"a=",
            b"=,",
            b"a=\"b",
            b"a=\"\"",
            b"a=\"b\",",
            b"a=\"b\" , c",
            b" , =, \"",
            b"",
            b",",
            b"\"",
        ] {
            // must not panic; the caller treats Err as invalid credentials
            let _ = to_headermap(header);
        }
    }

    #[test]
    fn test_validate_nonce_no_panic() {
        // a multi-byte UTF-8 char straddling the byte-8 boundary must not panic
        let mut nonce = b"0000000".to_vec();
        nonce.extend_from_slice("é".as_bytes());
        nonce.extend_from_slice(&[b'A'; NONCE_LEN - 9]);
        assert_eq!(nonce.len(), NONCE_LEN);
        assert!(validate_nonce(&nonce, DEFAULT_DIGEST_AUTH_TIMEOUT).is_err());

        assert!(validate_nonce(b"short", DEFAULT_DIGEST_AUTH_TIMEOUT).is_err());
        assert!(validate_nonce(&[0xff; NONCE_LEN], DEFAULT_DIGEST_AUTH_TIMEOUT).is_err());

        // a freshly created nonce still validates
        let nonce = create_nonce().unwrap();
        assert!(matches!(
            validate_nonce(nonce.as_bytes(), DEFAULT_DIGEST_AUTH_TIMEOUT),
            Ok(true)
        ));

        // nonces minted back to back must differ, even within the same second
        assert_ne!(nonce, create_nonce().unwrap());
    }

    #[test]
    fn test_validate_nonce_custom_timeout() {
        let nonce = nonce_with_offset(120);
        assert!(!validate_nonce(nonce.as_bytes(), Duration::from_secs(60)).unwrap());
        assert!(validate_nonce(nonce.as_bytes(), Duration::from_secs(300)).unwrap());

        let user = "custom-timeout";
        let auth = digest_authorization(user, "pass", &nonce, "/file.txt", "00000001");
        assert_eq!(
            check_auth_with_timeout(
                &auth,
                "GET",
                "/file.txt",
                user,
                "pass",
                Duration::from_secs(60)
            ),
            AuthResult::Stale
        );
        let valid_nonce = nonce_with_offset(121);
        let auth = digest_authorization(user, "pass", &valid_nonce, "/file.txt", "00000001");
        assert_eq!(
            check_auth_with_timeout(
                &auth,
                "GET",
                "/file.txt",
                user,
                "pass",
                Duration::from_secs(300)
            ),
            AuthResult::Valid
        );
    }

    /// Mint a valid nonce whose timestamp is `offset` seconds in the past.
    /// Tests use distinct offsets so they do not share replay state.
    fn nonce_with_offset(offset: u32) -> String {
        let secs = (unix_now().as_secs() as u32).saturating_sub(offset);
        let random = offset as u64 + 1;
        let mut h = NONCESTARTHASH.clone();
        h.consume(secs.to_be_bytes());
        h.consume(random.to_be_bytes());
        let n = format!("{:08x}{:016x}{:032x}", secs, random, h.finalize());
        n[..NONCE_LEN].to_string()
    }

    fn digest_authorization(
        user: &str,
        pass: &str,
        nonce: &str,
        uri: &str,
        nc: &str,
    ) -> HeaderValue {
        let mut ha1 = Context::new();
        ha1.consume(format!("{user}:{REALM}:{pass}").as_bytes());
        let ha1 = format!("{:x}", ha1.finalize());
        let mut ha2 = Context::new();
        ha2.consume(b"GET:");
        ha2.consume(uri.as_bytes());
        let ha2 = format!("{:x}", ha2.finalize());
        let cnonce = "0123456789abcdef";
        let mut resp = Context::new();
        resp.consume(ha1.as_bytes());
        resp.consume(b":");
        resp.consume(nonce.as_bytes());
        resp.consume(b":");
        resp.consume(nc.as_bytes());
        resp.consume(b":");
        resp.consume(cnonce.as_bytes());
        resp.consume(b":auth:");
        resp.consume(ha2.as_bytes());
        let response = format!("{:x}", resp.finalize());
        HeaderValue::from_str(&format!(
            "Digest username=\"{user}\", realm=\"{REALM}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{response}\", qop=auth, nc={nc}, cnonce=\"{cnonce}\""
        ))
        .unwrap()
    }

    #[test]
    fn test_digest_binds_uri_to_request_target() {
        let user = "uri-user";
        let nonce = nonce_with_offset(10);
        let auth = digest_authorization(user, "pass", &nonce, "/public/hello.txt", "00000001");
        assert_eq!(
            check_auth(&auth, "GET", "/public/hello.txt", user, "pass"),
            AuthResult::Valid
        );
        // the same header must not authenticate a different resource
        assert_eq!(
            check_auth(&auth, "GET", "/private/secret.txt", user, "pass"),
            AuthResult::Invalid
        );
    }

    #[test]
    fn test_digest_binds_query_to_request_target() {
        let user = "query-user";
        let nonce = nonce_with_offset(20);
        let auth = digest_authorization(user, "pass", &nonce, "/dir/?simple", "00000001");
        assert_eq!(
            check_auth(&auth, "GET", "/dir/?simple", user, "pass"),
            AuthResult::Valid
        );
        // query flags such as ?zip must be covered by the digest too
        assert_eq!(
            check_auth(&auth, "GET", "/dir/?zip", user, "pass"),
            AuthResult::Invalid
        );
    }

    #[test]
    fn test_digest_replay_is_rejected() {
        let user = "replay-user";
        let nonce = nonce_with_offset(30);
        let auth = digest_authorization(user, "pass", &nonce, "/file.txt", "00000001");
        assert_eq!(
            check_auth(&auth, "GET", "/file.txt", user, "pass"),
            AuthResult::Valid
        );
        // replaying the exact same header must fail
        assert_eq!(
            check_auth(&auth, "GET", "/file.txt", user, "pass"),
            AuthResult::Invalid
        );
        // a higher nonce count is accepted
        let next = digest_authorization(user, "pass", &nonce, "/file.txt", "00000002");
        assert_eq!(
            check_auth(&next, "GET", "/file.txt", user, "pass"),
            AuthResult::Valid
        );
        // and going backwards is a replay
        let older = digest_authorization(user, "pass", &nonce, "/file.txt", "00000001");
        assert_eq!(
            check_auth(&older, "GET", "/file.txt", user, "pass"),
            AuthResult::Invalid
        );
        // malformed / non-8-digit counts are rejected
        let malformed = digest_authorization(user, "pass", &nonce, "/file.txt", "000003");
        assert_eq!(
            check_auth(&malformed, "GET", "/file.txt", user, "pass"),
            AuthResult::Invalid
        );
    }

    #[test]
    fn test_digest_nonce_count_is_per_user() {
        let nonce = nonce_with_offset(40);
        let alice = digest_authorization("alice", "pass", &nonce, "/file.txt", "00000001");
        let bob = digest_authorization("bob", "pass", &nonce, "/file.txt", "00000001");
        assert_eq!(
            check_auth(&alice, "GET", "/file.txt", "alice", "pass"),
            AuthResult::Valid
        );
        assert_eq!(
            check_auth(&bob, "GET", "/file.txt", "bob", "pass"),
            AuthResult::Valid
        );
    }

    #[test]
    fn test_digest_expired_nonce_is_stale() {
        let user = "stale-user";
        let nonce = nonce_with_offset(DEFAULT_DIGEST_AUTH_TIMEOUT.as_secs() as u32 + 60);
        let auth = digest_authorization(user, "pass", &nonce, "/file.txt", "00000001");
        assert_eq!(
            check_auth(&auth, "GET", "/file.txt", user, "pass"),
            AuthResult::Stale
        );

        // Only a valid digest gets the stale hint.
        let wrong_pass = digest_authorization(user, "wrong", &nonce, "/file.txt", "00000001");
        assert_eq!(
            check_auth(&wrong_pass, "GET", "/file.txt", user, "pass"),
            AuthResult::Invalid
        );
        let wrong_uri = digest_authorization(user, "pass", &nonce, "/other.txt", "00000001");
        assert_eq!(
            check_auth(&wrong_uri, "GET", "/file.txt", user, "pass"),
            AuthResult::Invalid
        );

        // A forged nonce must never be reported as stale.
        let mut tampered = nonce.into_bytes();
        let last = tampered.last_mut().unwrap();
        *last = if *last == b'0' { b'1' } else { b'0' };
        let tampered = std::str::from_utf8(&tampered).unwrap().to_string();
        let forged = digest_authorization(user, "pass", &tampered, "/file.txt", "00000001");
        assert_eq!(
            check_auth(&forged, "GET", "/file.txt", user, "pass"),
            AuthResult::Invalid
        );
    }

    #[test]
    fn test_www_authenticate_stale_flag() {
        let args = Args::default();

        let mut res = Response::default();
        www_authenticate(&mut res, &args, true).unwrap();
        let challenges: Vec<&str> = res
            .headers()
            .get_all(WWW_AUTHENTICATE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        assert!(challenges.iter().any(|v| v.contains("stale=true")));

        let mut res = Response::default();
        www_authenticate(&mut res, &args, false).unwrap();
        let challenges: Vec<&str> = res
            .headers()
            .get_all(WWW_AUTHENTICATE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        assert!(challenges.iter().all(|v| !v.contains("stale=true")));
    }
}
