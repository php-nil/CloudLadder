//! 内置 Web 前端静态资源（`/.cld/web/*`）。
//!
//! 静态文件全部通过 include_bytes!/include_str! 内嵌进 cld-server.exe，
//! 与 `/.cld/api` 业务接口分离，便于后续替换或扩展前端资源。
//! 文本资源（HTML/JSON）在响应前替换 `{{CLD_BASE}}` / `{{CLD_ROOT}}` 占位符，
//! 以便在 `--path-prefix` 子路径部署下仍生成正确的绝对地址。

use crate::http_utils::body_full;
use crate::routes;
use crate::server::Response;
use anyhow::Result;
use bytes::Bytes;
use headers::{ContentLength, HeaderMapExt};
use hyper::header::{HeaderValue, CONTENT_TYPE};
use hyper::StatusCode;

const WEB_INDEX_HTML: &str = include_str!("../assets/web/index.html");
const WEB_APP_JS: &str = include_str!("../assets/web/app.js");
const WEB_RBAC_JS: &str = include_str!("../assets/web/rbac.js");
const WEB_RBAC_CSS: &str = include_str!("../assets/web/rbac.css");
const WEB_BUDDING_JS: &[u8] = include_bytes!("../assets/web/budding.js");
const WEB_BUDDING_CSS: &[u8] = include_bytes!("../assets/web/budding.css");
const WEB_ICONS_CSS: &[u8] = include_bytes!("../assets/web/budding-icons.css");
const WEB_ICONS_WOFF2: &[u8] = include_bytes!("../assets/web/budding-icons.woff2");
const WEB_FAVICON_ICO: &[u8] = include_bytes!("../../assets/brand/app.ico");
const WEB_PAGE_LOGIN: &str = include_str!("../assets/web/pages/login.json");
const WEB_PAGE_FILES: &str = include_str!("../assets/web/pages/files.json");
const WEB_PAGE_OVERVIEW: &str = include_str!("../assets/web/pages/admin-overview.json");
const WEB_PAGE_USERS: &str = include_str!("../assets/web/pages/admin-users.json");
const WEB_PAGE_ROLES: &str = include_str!("../assets/web/pages/roles.json");
const WEB_PAGE_LOGS: &str = include_str!("../assets/web/pages/admin-logs.json");
const WEB_PAGE_RECYCLE: &str = include_str!("../assets/web/pages/recycle.json");
const WEB_PAGE_SHARES: &str = include_str!("../assets/web/pages/shares.json");
const WEB_PAGE_DEVICES: &str = include_str!("../assets/web/pages/devices.json");
const WEB_PAGE_QUOTAS: &str = include_str!("../assets/web/pages/quotas.json");
const WEB_PAGE_CHANGES: &str = include_str!("../assets/web/pages/changes.json");
const WEB_VERSIONS_HTML: &str = include_str!("../assets/web/versions.html");
const WEB_UPLOAD_HTML: &str = include_str!("../assets/web/upload.html");

/// 根路径 `/` 的浏览器入口：直接返回内置 Web 首页（200，不再 302）。
pub fn handle_index(
    base: &str,
    root: &str,
    head_only: bool,
    res: &mut Response,
) -> Result<()> {
    render_text(
        WEB_INDEX_HTML,
        "text/html; charset=utf-8",
        "no-cache",
        base,
        root,
        head_only,
        res,
    );
    Ok(())
}

/// `/.cld/web/<path>` 静态资源分发。`path` 为相对子路径（无前导斜杠）。
pub fn handle_web(
    path: &str,
    head_only: bool,
    path_prefix: &str,
    res: &mut Response,
) -> Result<()> {
    let base = routes::base_url(path_prefix);
    let root = routes::root_url(path_prefix);
    let text = |tpl: &str, ctype: &'static str, cache: &'static str, res: &mut Response| {
        render_text(tpl, ctype, cache, &base, &root, head_only, res);
    };
    match path {
        "index.html" => text(WEB_INDEX_HTML, "text/html; charset=utf-8", "no-cache", res),
        "app.js" => write_bytes(
            WEB_APP_JS.as_bytes(),
            "application/javascript; charset=utf-8",
            "no-cache",
            head_only,
            res,
        ),
        "rbac.js" => write_bytes(
            WEB_RBAC_JS.as_bytes(),
            "application/javascript; charset=utf-8",
            "no-cache",
            head_only,
            res,
        ),
        "rbac.css" => write_bytes(
            WEB_RBAC_CSS.as_bytes(),
            "text/css; charset=utf-8",
            "no-cache",
            head_only,
            res,
        ),
        "budding.js" => write_bytes(
            WEB_BUDDING_JS,
            "application/javascript; charset=utf-8",
            "public, max-age=86400",
            head_only,
            res,
        ),
        "budding.css" => write_bytes(
            WEB_BUDDING_CSS,
            "text/css; charset=utf-8",
            "public, max-age=86400",
            head_only,
            res,
        ),
        "budding-icons.css" => write_bytes(
            WEB_ICONS_CSS,
            "text/css; charset=utf-8",
            "public, max-age=86400",
            head_only,
            res,
        ),
        "budding-icons.woff2" => write_bytes(
            WEB_ICONS_WOFF2,
            "font/woff2",
            "public, max-age=86400",
            head_only,
            res,
        ),
        "favicon.ico" => write_bytes(
            WEB_FAVICON_ICO,
            "image/x-icon",
            "public, max-age=86400",
            head_only,
            res,
        ),
        "pages/login.json" => text(WEB_PAGE_LOGIN, "application/json; charset=utf-8", "no-cache", res),
        "pages/files.json" => text(WEB_PAGE_FILES, "application/json; charset=utf-8", "no-cache", res),
        "pages/admin-overview.json" => text(WEB_PAGE_OVERVIEW, "application/json; charset=utf-8", "no-cache", res),
        "pages/admin-users.json" => text(WEB_PAGE_USERS, "application/json; charset=utf-8", "no-cache", res),
        "pages/roles.json" => text(WEB_PAGE_ROLES, "application/json; charset=utf-8", "no-cache", res),
        "pages/admin-logs.json" => text(WEB_PAGE_LOGS, "application/json; charset=utf-8", "no-cache", res),
        "pages/recycle.json" => text(WEB_PAGE_RECYCLE, "application/json; charset=utf-8", "no-cache", res),
        "pages/shares.json" => text(WEB_PAGE_SHARES, "application/json; charset=utf-8", "no-cache", res),
        "pages/devices.json" => text(WEB_PAGE_DEVICES, "application/json; charset=utf-8", "no-cache", res),
        "pages/quotas.json" => text(WEB_PAGE_QUOTAS, "application/json; charset=utf-8", "no-cache", res),
        "pages/changes.json" => text(WEB_PAGE_CHANGES, "application/json; charset=utf-8", "no-cache", res),
        "versions.html" => text(WEB_VERSIONS_HTML, "text/html; charset=utf-8", "no-cache", res),
        "upload.html" => text(WEB_UPLOAD_HTML, "text/html; charset=utf-8", "no-cache", res),
        _ => {
            res.headers_mut().insert(
                CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            *res.status_mut() = StatusCode::NOT_FOUND;
            *res.body_mut() = body_full("not found");
        }
    }
    Ok(())
}

fn render_text(
    template: &str,
    ctype: &'static str,
    cache: &'static str,
    base: &str,
    root: &str,
    head_only: bool,
    res: &mut Response,
) {
    let rendered = template
        .replace("{{CLD_BASE}}", base)
        .replace("{{CLD_ROOT}}", root);
    write_bytes(rendered.as_bytes(), ctype, cache, head_only, res);
}

fn write_bytes(bytes: &[u8], ctype: &'static str, cache: &'static str, head_only: bool, res: &mut Response) {
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(ctype));
    res.headers_mut().insert("cache-control", HeaderValue::from_static(cache));
    res.headers_mut().typed_insert(ContentLength(bytes.len() as u64));
    if !head_only {
        *res.body_mut() = body_full(Bytes::copy_from_slice(bytes));
    }
}
