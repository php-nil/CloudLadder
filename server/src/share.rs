//! 公开共享链接路由（`/.cld/share/<token>[/<subpath>]`）。
//!
//! 链接由登录用户通过 `/.cld/api/shares` 创建，`shares` 表记录目标虚拟路径、权限（ro/rw）、
//! 提取码（schrypt 哈希）、过期时间与下载次数上限：
//! - `GET/HEAD`：文件直接下载（经 `Server::handle_send_file`，支持 Range/条件请求）；
//!   目录返回一个自带的极简 HTML 目录页。
//! - `PUT` / `MKCOL` / `DELETE`：仅 `rw` 共享可用，走 `FileService`（原子写入、版本、回收站、配额、变更日志）。
//! - 提取码优先取请求头 `X-Share-Password`，其次查询参数 `pwd`（浏览器表单首次提交），
//!   验证成功后下发短期 `HttpOnly` Cookie，目录页导航不再在 URL 中传播 `pwd`。

use crate::file_service::{is_temp_file_name, QuotaExceeded};
use crate::fs_path::{
    guard_root_contained, is_valid_request_component, resolve_fs_path, FsPathResolution,
};
use crate::http_utils::{body_full, IncomingStream};
use crate::routes;
use crate::server::{Response, Server};
use crate::store::{verify_password_hash, ShareRow};

use anyhow::Result;
use futures_util::TryStreamExt;
use headers::{ContentLength, HeaderMapExt};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderValue, CONTENT_TYPE, COOKIE, SET_COOKIE};
use hyper::{Method, Request, StatusCode};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use tokio_util::io::StreamReader;

pub(crate) async fn handle_share(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    sub: &str,
    res: &mut Response,
) -> Result<()> {
    let method = req.method().clone();
    let sub = sub.trim_matches('/');
    let (token, subpath) = match sub.split_once('/') {
        Some((t, p)) => (t, p.trim_matches('/')),
        None => (sub, ""),
    };
    if token.is_empty()
        || token.len() > 128
        || !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return plain(res, StatusCode::NOT_FOUND, "分享链接不存在");
    }
    let Some(share) = server.store.get_share(token)? else {
        return plain(res, StatusCode::NOT_FOUND, "分享链接不存在");
    };
    if let Err((status, msg)) = check_share_state(&share) {
        return plain(res, status, msg);
    }

    let prefix = server.args.path_prefix.as_str();
    let share_base = routes::public_url(
        prefix,
        &format!("/{}/{}/{}", routes::ROOT, routes::SEG_SHARE, token),
    );
    let query: HashMap<String, String> =
        form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes())
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
    // 提取码：请求头优先，其次查询参数（浏览器表单首次提交）；Cookie 只存派生凭据，不存明文
    let header_pwd = req
        .headers()
        .get("x-share-password")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());
    let query_pwd = query.get("pwd").cloned().filter(|s| !s.is_empty());
    let supplied_pwd = header_pwd.or(query_pwd).unwrap_or_default();
    let cookie_name = format!("cld_share_{}", token_prefix(token));
    if let Some(hash) = &share.password_hash {
        let expected_cookie = share_cookie_expected(hash, token);
        let ok = if !supplied_pwd.is_empty() {
            verify_password_hash(&supplied_pwd, hash)
        } else {
            share_cookie_value(req.headers(), &cookie_name)
                .is_some_and(|v| v == expected_cookie)
        };
        if !ok {
            if method == Method::GET || method == Method::HEAD {
                let msg = if supplied_pwd.is_empty() {
                    "此分享已设置提取码，请输入后继续访问。"
                } else {
                    "提取码错误，请重试。"
                };
                let html = password_page(msg, &share_base);
                res.headers_mut()
                    .insert(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
                res.headers_mut()
                    .typed_insert(ContentLength(html.len() as u64));
                *res.status_mut() = StatusCode::UNAUTHORIZED;
                *res.body_mut() = body_full(html);
                return Ok(());
            }
            return plain(res, StatusCode::UNAUTHORIZED, "需要提取码或提取码错误");
        }
        // 本次是通过提取码验证通过的：下发短期 Cookie，后续目录导航无需再带 pwd
        if !supplied_pwd.is_empty() {
            let cookie = format!(
                "{cookie_name}={expected_cookie}; Path={share_base}; HttpOnly; SameSite=Lax; Max-Age=3600"
            );
            if let Ok(hv) = HeaderValue::from_str(&cookie) {
                res.headers_mut().append(SET_COOKIE, hv);
            }
        }
    }

    // 解析共享根目标
    let share_rel = share.path.trim_start_matches('/').to_string();
    let root_fs = resolve_share_path(server, &share_rel).await;
    let root_fs = match root_fs {
        Ok(p) => p,
        Err((status, msg)) => return plain(res, status, &msg),
    };
    let root_meta = match tokio::fs::symlink_metadata(&root_fs).await {
        Ok(m) => m,
        Err(_) => return plain(res, StatusCode::NOT_FOUND, "分享的内容已不存在"),
    };
    let root_is_dir = root_meta.is_dir();

    // 解析候选路径
    let target_fs = if subpath.is_empty() {
        root_fs.clone()
    } else {
        if !root_is_dir {
            return plain(res, StatusCode::NOT_FOUND, "分享的是一个文件，不能访问子路径");
        }
        // 逐段校验并拼接（resolve_path 已做过 URI 解码与保留前缀拒绝）
        if share_rel.is_empty() {
            if let Some(first) = subpath.split('/').next() {
                if !first.is_empty() && routes::is_reserved_root(first) {
                    return plain(res, StatusCode::FORBIDDEN, "路径使用了保留名");
                }
            }
        }
        for seg in subpath.split('/') {
            if seg.is_empty()
                || seg == "."
                || seg == ".."
                || seg.contains('\\')
                || seg.contains('\0')
                || is_temp_file_name(seg)
                || !is_valid_request_component(seg)
            {
                return plain(res, StatusCode::BAD_REQUEST, "路径不合法");
            }
        }
        let rel = if share_rel.is_empty() {
            subpath.to_string()
        } else {
            format!("{share_rel}/{subpath}")
        };
        match resolve_share_path(server, &rel).await {
            Ok(p) => p,
            Err((status, msg)) => return plain(res, status, &msg),
        }
    };
    // 防符号链接越出共享目录本身
    if !root_is_dir || !subpath.is_empty() {
        if !(root_is_dir && subpath.is_empty()) && !path_within(&root_fs, &target_fs).await {
            return plain(res, StatusCode::FORBIDDEN, "路径越出共享范围");
        }
    }
    if guard_root_contained(&server.args.serve_path, server.args.external_symlinks, &target_fs).await {
        return plain(res, StatusCode::FORBIDDEN, "路径越出共享目录");
    }

    match method {
        Method::GET | Method::HEAD => {
            let head_only = method == Method::HEAD;
            let meta = tokio::fs::symlink_metadata(&target_fs).await.ok();
            let Some(meta) = meta else {
                return plain(res, StatusCode::NOT_FOUND, "文件或目录不存在");
            };
            if meta.is_dir() {
                if !root_is_dir {
                    return plain(res, StatusCode::NOT_FOUND, "文件或目录不存在");
                }
                let html = dir_listing(server, &target_fs, token, subpath).await;
                res.headers_mut()
                    .insert(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
                res.headers_mut()
                    .typed_insert(ContentLength(html.len() as u64));
                if !head_only {
                    *res.body_mut() = body_full(html);
                }
                return Ok(());
            }
            // 文件下载：计数（HEAD 不消耗次数，仅检查）
            if !head_only {
                let ok = server.store.consume_share_download(token)?;
                if !ok {
                    return plain(res, StatusCode::GONE, "分享链接已失效或下载次数已用完");
                }
            }
            server
                .handle_send_file(&target_fs, req.headers(), head_only, res)
                .await?;
            Ok(())
        }
        Method::PUT => {
            if share.perm != "rw" {
                return plain(res, StatusCode::FORBIDDEN, "此分享为只读，不能上传");
            }
            if root_is_dir && subpath.is_empty() {
                return plain(res, StatusCode::METHOD_NOT_ALLOWED, "请指定要上传的文件路径");
            }
            if !root_is_dir && !subpath.is_empty() {
                return plain(res, StatusCode::NOT_FOUND, "分享的是一个文件");
            }
            let Some(incoming) = body.take() else {
                return plain(res, StatusCode::BAD_REQUEST, "缺少请求体");
            };
            let mut staged = match server.files.begin_write(&target_fs, &share.created_by).await {
                Ok(s) => s,
                Err(e) => return plain(res, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            };
            staged.set_change("put", &format!("via share {}", token_prefix(token)));
            let stream = IncomingStream::new(incoming);
            let mut reader = StreamReader::new(stream.map_err(io::Error::other));
            if let Err(e) = staged.copy_from(&mut reader).await {
                staged.abort().await;
                return plain(res, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
            }
            match staged.finish().await {
                Ok(()) => {
                    *res.status_mut() = StatusCode::CREATED;
                    Ok(())
                }
                Err(e) if e.downcast_ref::<QuotaExceeded>().is_some() => {
                    plain(res, StatusCode::INSUFFICIENT_STORAGE, &e.to_string())
                }
                Err(e) => plain(res, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }
        m if m.as_str() == "MKCOL" => {
            if share.perm != "rw" {
                return plain(res, StatusCode::FORBIDDEN, "此分享为只读，不能创建目录");
            }
            if !root_is_dir || subpath.is_empty() {
                return plain(res, StatusCode::METHOD_NOT_ALLOWED, "不能在此路径创建目录");
            }
            if tokio::fs::symlink_metadata(&target_fs).await.is_ok() {
                return plain(res, StatusCode::METHOD_NOT_ALLOWED, "目录或文件已存在");
            }
            match server
                .files
                .create_dir(&target_fs, &share.created_by)
                .await
            {
                Ok(()) => {
                    *res.status_mut() = StatusCode::CREATED;
                    Ok(())
                }
                Err(e) => plain(res, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }
        Method::DELETE => {
            if share.perm != "rw" {
                return plain(res, StatusCode::FORBIDDEN, "此分享为只读，不能删除");
            }
            if root_is_dir && subpath.is_empty() {
                return plain(res, StatusCode::METHOD_NOT_ALLOWED, "不能删除共享根目录");
            }
            let meta = match tokio::fs::symlink_metadata(&target_fs).await {
                Ok(m) => m,
                Err(_) => return plain(res, StatusCode::NOT_FOUND, "文件或目录不存在"),
            };
            match server
                .files
                .remove_entry(&target_fs, meta.is_dir(), &share.created_by)
                .await
            {
                Ok(()) => {
                    *res.status_mut() = StatusCode::NO_CONTENT;
                    Ok(())
                }
                Err(e) => plain(res, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }
        _ => plain(res, StatusCode::METHOD_NOT_ALLOWED, "不支持的请求方法"),
    }
}

fn check_share_state(share: &ShareRow) -> Result<(), (StatusCode, &'static str)> {
    if share.revoked_at.is_some() {
        return Err((StatusCode::NOT_FOUND, "分享链接不存在"));
    }
    if share.expires_at.is_some_and(|t| t <= crate::store::now_ts()) {
        return Err((StatusCode::GONE, "分享链接已过期"));
    }
    if let Some(max) = share.max_downloads {
        if share.downloads >= max {
            return Err((StatusCode::GONE, "分享链接下载次数已用完"));
        }
    }
    Ok(())
}

fn token_prefix(token: &str) -> &str {
    token.get(..token.len().min(8)).unwrap_or(token)
}

/// 提取码 Cookie 的派生值：不把明文提取码写进 Cookie。
fn share_cookie_expected(password_hash: &str, token: &str) -> String {
    let mut h = Sha256::new();
    h.update(password_hash.as_bytes());
    h.update(b"|");
    h.update(token.as_bytes());
    hex::encode(h.finalize())
}

fn share_cookie_value(headers: &HeaderMap<HeaderValue>, name: &str) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix(&format!("{name}=")) {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

async fn resolve_share_path(server: &Server, rel: &str) -> Result<PathBuf, (StatusCode, String)> {
    if rel.is_empty() {
        return Ok(server.args.serve_path.clone());
    }
    match resolve_fs_path(&server.args.serve_path, rel).await {
        FsPathResolution::Found(p) => Ok(p),
        FsPathResolution::Alias => Err((StatusCode::FORBIDDEN, "路径包含别名".to_string())),
        FsPathResolution::Invalid => Err((StatusCode::BAD_REQUEST, "路径不合法".to_string())),
    }
}

/// 规范化最近已存在祖先判断 `candidate` 是否位于 `root` 目录内。
async fn path_within(root: &Path, candidate: &Path) -> bool {
    let Ok(root_canon) = tokio::fs::canonicalize(root).await else {
        return false;
    };
    let mut cur = candidate.to_path_buf();
    loop {
        if let Ok(c) = tokio::fs::canonicalize(&cur).await {
            return c.starts_with(&root_canon);
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p.to_path_buf(),
            _ => return false,
        }
    }
}

fn plain(res: &mut Response, status: StatusCode, msg: &str) -> Result<()> {
    let body = format!("{msg}\n");
    res.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res.headers_mut().typed_insert(ContentLength(body.len() as u64));
    *res.status_mut() = status;
    *res.body_mut() = body_full(body);
    Ok(())
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn html_page(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{title}</title>
<style>
body{{font-family:system-ui,-apple-system,"Segoe UI","Microsoft YaHei",sans-serif;margin:0;background:#f5f6f8;color:#222}}
.wrap{{max-width:920px;margin:32px auto;background:#fff;border-radius:10px;padding:24px;box-shadow:0 1px 4px rgba(0,0,0,.08)}}
h1{{font-size:18px;margin:0 0 16px}} table{{width:100%;border-collapse:collapse;font-size:14px}}
th,td{{text-align:left;padding:8px 10px;border-bottom:1px solid #eee}} th{{color:#666;font-weight:500}}
a{{color:#1565c0;text-decoration:none}} a:hover{{text-decoration:underline}} .muted{{color:#888;font-size:12px}}
input[type=password],input[type=text]{{padding:8px 10px;border:1px solid #ccc;border-radius:6px;width:260px;font-size:14px}}
button{{padding:8px 16px;border:0;border-radius:6px;background:#1565c0;color:#fff;font-size:14px;cursor:pointer}}
</style></head><body><div class="wrap">{body}</div></body></html>"#,
        title = html_escape(title),
        body = body
    )
}

fn password_page(message: &str, action: &str) -> String {
    let body = format!(
        r#"<h1>需要提取码</h1><p class="muted">{msg}</p>
<form method="get" action="{action}" style="margin-top:16px;display:flex;gap:8px;align-items:center">
<input type="password" name="pwd" placeholder="请输入提取码" autofocus required>
<button type="submit">访问</button></form>"#,
        msg = html_escape(message),
        action = html_escape(action)
    );
    html_page("需要提取码 · 云梯共享", &body)
}

async fn dir_listing(
    server: &Server,
    dir: &Path,
    token: &str,
    subpath: &str,
) -> String {
    let mut rows: Vec<(String, bool, u64, i64)> = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(ent)) = rd.next_entry().await {
            let name = ent.file_name().to_string_lossy().to_string();
            if name.is_empty() || is_temp_file_name(&name) {
                continue;
            }
            let Ok(meta) = tokio::fs::symlink_metadata(ent.path()).await else {
                continue;
            };
            if !meta.is_file() && !meta.is_dir() {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            rows.push((name, meta.is_dir(), meta.len(), mtime));
        }
    }
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    let prefix = server.args.path_prefix.as_str();
    let share_root = routes::public_url(
        prefix,
        &format!("/{}/{}/{}", routes::ROOT, routes::SEG_SHARE, token),
    );
    let base = if subpath.is_empty() {
        share_root.clone()
    } else {
        let enc: Vec<String> = subpath
            .split('/')
            .map(|s| urlencoding::encode(s).to_string())
            .collect();
        format!("{share_root}/{}", enc.join("/"))
    };
    let rows_empty = rows.is_empty();
    let mut html = String::new();
    html.push_str(&format!(
        "<h1>共享目录：{}</h1>",
        html_escape(&format!("/{subpath}"))
    ));
    html.push_str(&format!(
        "<p class=\"muted\">{} 项 · 只读/读写共享由链接决定</p>",
        rows.len()
    ));
    if !subpath.is_empty() {
        let parent = match subpath.rsplit_once('/') {
            Some((p, _)) => {
                let enc: Vec<String> = p
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .map(|s| urlencoding::encode(s).to_string())
                    .collect();
                format!("{share_root}/{}", enc.join("/"))
            }
            None => share_root.clone(),
        };
        html.push_str(&format!(
            "<p><a href=\"{parent}\">← 返回上级</a></p>"
        ));
    }
    html.push_str("<table><thead><tr><th>名称</th><th>大小</th><th>修改时间</th></tr></thead><tbody>");
    for (name, is_dir, size, mtime) in rows {
        let href = format!("{base}/{}", urlencoding::encode(&name));
        let label = if is_dir {
            format!("{}/", html_escape(&name))
        } else {
            html_escape(&name)
        };
        let size_text = if is_dir {
            "—".to_string()
        } else {
            crate::api::fmt_size(size)
        };
        let time_text = if mtime > 0 {
            crate::api::fmt_time(mtime)
        } else {
            String::new()
        };
        html.push_str(&format!(
            "<tr><td><a href=\"{href}\">{label}</a></td><td>{size_text}</td><td class=\"muted\">{time_text}</td></tr>"
        ));
    }
    if rows_empty {
        html.push_str("<tr><td colspan=\"3\" class=\"muted\">空目录</td></tr>");
    }
    html.push_str("</tbody></table>");
    html.push_str("<p class=\"muted\" style=\"margin-top:16px\">通云梯 · 共享链接</p>");
    html_page(&format!("共享：/{subpath}"), &html)
}
