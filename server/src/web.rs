//! 内置 Web 前端静态资源（/__web__/*）。
//!
//! 静态文件全部通过 include_bytes!/include_str! 内嵌进 cld-server.exe，
//! 与 /__api__ 业务接口分离，便于后续替换或扩展前端资源。

use crate::http_utils::body_full;
use crate::server::Response;
use anyhow::Result;
use bytes::Bytes;
use headers::{ContentLength, HeaderMapExt};
use hyper::header::{HeaderValue, CONTENT_TYPE};
use hyper::StatusCode;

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

pub fn handle_web(path: &str, head_only: bool, res: &mut Response) -> Result<()> {
    let (bytes, ctype, cache): (&[u8], &str, &str) = match path {
        "" | "index.html" => (WEB_INDEX_HTML.as_bytes(), "text/html; charset=utf-8", "no-cache"),
        "app.js" => (WEB_APP_JS.as_bytes(), "application/javascript; charset=utf-8", "no-cache"),
        "budding.js" => (WEB_BUDDING_JS, "application/javascript; charset=utf-8", "public, max-age=86400"),
        "budding.css" => (WEB_BUDDING_CSS, "text/css; charset=utf-8", "public, max-age=86400"),
        "budding-icons.css" => (WEB_ICONS_CSS, "text/css; charset=utf-8", "public, max-age=86400"),
        "budding-icons.woff2" => (WEB_ICONS_WOFF2, "font/woff2", "public, max-age=86400"),
        "pages/login.json" => (WEB_PAGE_LOGIN.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        "pages/files.json" => (WEB_PAGE_FILES.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        "pages/admin-overview.json" => (WEB_PAGE_OVERVIEW.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        "pages/admin-users.json" => (WEB_PAGE_USERS.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        "pages/admin-logs.json" => (WEB_PAGE_LOGS.as_bytes(), "application/json; charset=utf-8", "no-cache"),
        _ => {
            res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
            *res.status_mut() = StatusCode::NOT_FOUND;
            *res.body_mut() = body_full("not found");
            return Ok(());
        }
    };
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(ctype));
    res.headers_mut().insert("cache-control", HeaderValue::from_static(cache));
    res.headers_mut().typed_insert(ContentLength(bytes.len() as u64));
    if !head_only {
        *res.body_mut() = body_full(Bytes::copy_from_slice(bytes));
    }
    Ok(())
}
