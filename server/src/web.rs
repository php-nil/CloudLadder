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

/// 静态资源表：新增页面/资源只需在此登记一行（文本资源在响应前替换 `{{CLD_BASE}}/{{CLD_ROOT}}`）。
enum AssetBody {
    Text(&'static str),
    Bytes(&'static [u8]),
}

struct AssetEntry {
    path: &'static str,
    body: AssetBody,
    ctype: &'static str,
    cache: &'static str,
}

impl AssetEntry {
    const fn text(path: &'static str, body: &'static str, ctype: &'static str) -> Self {
        Self { path, body: AssetBody::Text(body), ctype, cache: "no-cache" }
    }

    const fn bytes(path: &'static str, body: &'static [u8], ctype: &'static str, cache: &'static str) -> Self {
        Self { path, body: AssetBody::Bytes(body), ctype, cache }
    }
}

const WEB_TEXT: &str = "application/json; charset=utf-8";
const WEB_JS: &str = "application/javascript; charset=utf-8";
const WEB_CSS: &str = "text/css; charset=utf-8";

const ASSETS: &[AssetEntry] = &[
    AssetEntry::text("index.html", WEB_INDEX_HTML, "text/html; charset=utf-8"),
    AssetEntry::text("app.js", include_str!("../assets/web/app.js"), WEB_JS),
    AssetEntry::text("rbac.js", include_str!("../assets/web/rbac.js"), WEB_JS),
    AssetEntry::text("rbac.css", include_str!("../assets/web/rbac.css"), WEB_CSS),
    AssetEntry::bytes("budding.js", include_bytes!("../assets/web/budding.js"), WEB_JS, "no-cache"),
    AssetEntry::bytes("budding.css", include_bytes!("../assets/web/budding.css"), WEB_CSS, "no-cache"),
    AssetEntry::bytes("budding-icons.css", include_bytes!("../assets/web/budding-icons.css"), WEB_CSS, "no-cache"),
    AssetEntry::bytes("budding-icons.woff2", include_bytes!("../assets/web/budding-icons.woff2"), "font/woff2", "no-cache"),
    AssetEntry::bytes("favicon.ico", include_bytes!("../../assets/brand/app.ico"), "image/x-icon", "public, max-age=86400"),
    AssetEntry::bytes("logo.svg", include_bytes!("../../assets/brand/logo.svg"), "image/svg+xml", "public, max-age=86400"),
    AssetEntry::text("pages/login.json", include_str!("../assets/web/pages/login.json"), WEB_TEXT),
    AssetEntry::text("pages/files.json", include_str!("../assets/web/pages/files.json"), WEB_TEXT),
    AssetEntry::text("pages/admin-overview.json", include_str!("../assets/web/pages/admin-overview.json"), WEB_TEXT),
    AssetEntry::text("pages/admin-users.json", include_str!("../assets/web/pages/admin-users.json"), WEB_TEXT),
    AssetEntry::text("pages/roles.json", include_str!("../assets/web/pages/roles.json"), WEB_TEXT),
    AssetEntry::text("pages/admin-logs.json", include_str!("../assets/web/pages/admin-logs.json"), WEB_TEXT),
    AssetEntry::text("pages/recycle.json", include_str!("../assets/web/pages/recycle.json"), WEB_TEXT),
    AssetEntry::text("pages/shares.json", include_str!("../assets/web/pages/shares.json"), WEB_TEXT),
    AssetEntry::text("pages/devices.json", include_str!("../assets/web/pages/devices.json"), WEB_TEXT),
    AssetEntry::text("pages/quotas.json", include_str!("../assets/web/pages/quotas.json"), WEB_TEXT),
    AssetEntry::text("pages/changes.json", include_str!("../assets/web/pages/changes.json"), WEB_TEXT),
    AssetEntry::text("pages/versions.json", include_str!("../assets/web/pages/versions.json"), WEB_TEXT),
    AssetEntry::text("pages/upload.json", include_str!("../assets/web/pages/upload.json"), WEB_TEXT),
];

/// `/.cld/web/<path>` 静态资源分发。`path` 为相对子路径（无前导斜杠）。
pub fn handle_web(
    path: &str,
    head_only: bool,
    path_prefix: &str,
    res: &mut Response,
) -> Result<()> {
    let base = routes::base_url(path_prefix);
    let root = routes::root_url(path_prefix);
    if let Some(asset) = ASSETS.iter().find(|a| a.path == path) {
        match asset.body {
            AssetBody::Text(tpl) => {
                render_text(tpl, asset.ctype, asset.cache, &base, &root, head_only, res);
            }
            AssetBody::Bytes(bytes) => {
                write_bytes(bytes, asset.ctype, asset.cache, head_only, res);
            }
        }
    } else {
        res.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        *res.status_mut() = StatusCode::NOT_FOUND;
        *res.body_mut() = body_full("not found");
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
