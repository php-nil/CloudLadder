#![allow(clippy::too_many_arguments)]

use crate::auth::{www_authenticate, AccessPaths, AccessPerm};
use crate::dav::{
    check_preconditions_for_meta, parse_upload_offset, set_webdav_headers, status_not_found,
};
use crate::error::DufsErrorCode;
use crate::file_service::{is_temp_file_name, FileService};
use crate::fs_path::FsPathResolution;
use crate::http_utils::{body_full, drain_or_close_body};
use crate::routes;
use crate::store::Store;
use crate::utils::{
    contains_ntfs_stream_syntax, decode_uri, encode_uri, get_file_name, is_valid_new_component,
    uses_windows_short_name,
};
use crate::Args;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use headers::{AccessControlAllowOrigin, ContentLength, ContentType, HeaderMap, HeaderMapExt};
use http_body_util::combinators::BoxBody;
use hyper::{
    body::Incoming,
    header::{HeaderValue, AUTHORIZATION, CONNECTION, EXPECT},
    Method, StatusCode, Uri,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::fs;

tokio::task_local! {
    /// 当前请求已认证的用户名，由 handle() 写入、call() 读取后记录操作日志。
    pub static REQ_USER: std::cell::RefCell<Option<String>>;
}

pub type Request = hyper::Request<Incoming>;
pub(crate) type HeadRequest = hyper::Request<()>;
pub type Response = hyper::Response<BoxBody<Bytes, anyhow::Error>>;

pub(crate) const BUF_SIZE: usize = 65536;

pub struct Server {
    pub(crate) args: Args,
    pub(crate) store: Store,
    /// M2 共享文件服务层：WebDAV 与 `/.cld/api/files/*` 的统一落盘入口。
    pub(crate) files: FileService,
    single_file_req_paths: Vec<String>,
    pub(crate) running: Arc<AtomicBool>,
}

impl Server {
    pub fn init(args: Args, running: Arc<AtomicBool>, store: Store) -> Result<Self> {
        reject_reserved_root(&args)?;
        let single_file_req_paths = if args.path_is_file {
            vec![
                args.uri_prefix.to_string(),
                args.uri_prefix
                    .strip_suffix('/')
                    .unwrap_or(&args.uri_prefix)
                    .to_string(),
                encode_uri(&format!(
                    "{}{}",
                    args.uri_prefix,
                    get_file_name(&args.serve_path)
                )),
            ]
        } else {
            vec![]
        };
        let data_dir = args
            .data_dir
            .clone()
            .unwrap_or_else(|| crate::data_layout::effective_data_dir(&args));
        let serve_root = if args.path_is_file {
            args.serve_path
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_default()
        } else {
            args.serve_path.clone()
        };
        let files = FileService::new(store.clone(), data_dir, args.retention.clone(), serve_root);
        // 启动时把存量文件补进配额归属索引（owner 为空串，大小按实际校正）。
        files.index_existing_files();
        Ok(Self {
            args,
            store,
            files,
            running,
            single_file_req_paths,
        })
    }

    pub async fn call(
        self: Arc<Self>,
        req: Request,
        addr: Option<SocketAddr>,
    ) -> Result<Response, hyper::Error> {
        let uri = req.uri().clone();
        let log_method = req.method().clone();
        let log_path = uri.path().to_string();
        let log_ip = addr.map(|a| a.ip().to_string()).unwrap_or_default();
        let req_version = req.version();
        let expect_continue = req
            .headers()
            .get(EXPECT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("100-continue"));
        let enable_cors = self.args.enable_cors;
        let mut http_log_data = self.args.http_logger.data(&req);
        if let Some(addr) = addr {
            http_log_data.insert("remote_addr".to_string(), addr.ip().to_string());
        }

        let (parts, body) = req.into_parts();
        let head_req = hyper::Request::from_parts(parts, ());
        let mut body = Some(body);

        let (mut res, log_user) = {
            let scoped = REQ_USER
                .scope(std::cell::RefCell::new(None::<String>), async {
                    let result = self.clone().handle(head_req, &mut body).await;
                    let user = REQ_USER.with(|c| c.borrow().clone());
                    (result, user)
                })
                .await;
            let (result, user) = scoped;
            let res = match result {
                Ok(res) => {
                    http_log_data.insert("status".to_string(), res.status().as_u16().to_string());
                    self.args.http_logger.log(&http_log_data, None);
                    res
                }
                Err(err) => {
                    let mut res = Response::default();
                    let status = StatusCode::INTERNAL_SERVER_ERROR;
                    *res.status_mut() = status;
                    if body.is_none() && req_version == hyper::Version::HTTP_11 {
                        res.headers_mut()
                            .insert(CONNECTION, HeaderValue::from_static("close"));
                    }
                    http_log_data.insert("status".to_string(), status.as_u16().to_string());
                    self.args
                        .http_logger
                        .log(&http_log_data, Some(err.to_string()));
                    res
                }
            };
            (res, user)
        };

        {
            let rel_log = routes::strip_path_prefix(&self.args.path_prefix, &log_path)
                .unwrap_or(log_path.as_str());
            let web_prefix = format!("/{}/{}", routes::ROOT, routes::SEG_WEB);
            let api_prefix = format!("/{}/{}", routes::ROOT, routes::SEG_API);
            let mut skip_log = rel_log == web_prefix
                || rel_log.starts_with(&format!("{web_prefix}/"))
                || rel_log == "/favicon.ico";
            if (rel_log == "/" || rel_log.is_empty()) && log_method == Method::GET {
                // 浏览器访问根路径返回内置 Web，不算业务操作
                skip_log = true;
            }
            if rel_log == api_prefix || rel_log.starts_with(&format!("{api_prefix}/")) {
                // Web 前端自身的管理/列表 GET 请求不记日志，只记录会改变状态的操作
                let m = log_method.as_str();
                let mutating = matches!(m, "POST" | "PUT" | "DELETE" | "PATCH");
                if !mutating || rel_log == format!("{api_prefix}/logout") {
                    skip_log = true;
                }
            }
            if !skip_log {
                self.store.add_log(
                    log_user.as_deref(),
                    log_method.as_str(),
                    &log_path,
                    res.status().as_u16(),
                    &log_ip,
                );
            }
        }

        if let Some(remaining) = body {
            drain_or_close_body(remaining, req_version, expect_continue, &mut res).await;
        }

        if enable_cors {
            add_cors(&mut res);
        }
        Ok(res)
    }

    pub async fn handle(
        self: Arc<Self>,
        req: HeadRequest,
        body: &mut Option<Incoming>,
    ) -> Result<Response> {
        let mut res = Response::default();

        let req_path = req.uri().path();
        let headers = req.headers();
        let method = req.method().clone();

        // 保留命名空间的多余尾斜杠统一 308 去斜杠（`/.cld`、`/.cld/web/` 等特例仍 302 到根）
        if let Some(location) = self.trailing_slash_redirect(req_path, req.uri().query()) {
            res.headers_mut()
                .insert(hyper::header::LOCATION, HeaderValue::try_from(location)?);
            *res.status_mut() = StatusCode::PERMANENT_REDIRECT;
            return Ok(res);
        }

        let relative_path = match self.resolve_path(req_path) {
            Some(v) => v,
            None => {
                DufsErrorCode::InvalidPath.respond(&mut res);
                return Ok(res);
            }
        };
        if uses_windows_short_name(&self.args.serve_path, &relative_path).await {
            DufsErrorCode::InvalidPath.respond(&mut res);
            return Ok(res);
        }

        // 服务端保留命名空间：`/.cld/{web,api,share,ext,health}`
        if let Some((seg, sub)) = routes::split_reserved(&relative_path) {
            self.handle_reserved(seg, sub, &req, body, &mut res).await?;
            return Ok(res);
        }
        // 顶层保留名的大小写 / 尾点空格变体不得落入用户文件空间
        if routes::is_reserved_rel(&relative_path) {
            DufsErrorCode::InvalidPath.respond(&mut res);
            return Ok(res);
        }

        let head_only = method == Method::HEAD || method == Method::OPTIONS;

        // 浏览器访问根目录时直接返回内置 Web（200）；WebDAV/API 请求不受影响
        if (method == Method::GET || method == Method::HEAD)
            && relative_path.is_empty()
            && req.uri().query().unwrap_or("").is_empty()
            && wants_html(headers)
        {
            let base = routes::base_url(&self.args.path_prefix);
            let root = routes::root_url(&self.args.path_prefix);
            crate::web::handle_index(&base, &root, method == Method::HEAD, &mut res)?;
            return Ok(res);
        }

        // `/favicon.ico` 为保留路径：浏览器请求跳到内置图标，不落入用户文件空间
        if (method == Method::GET || method == Method::HEAD) && relative_path == "favicon.ico" {
            let target = routes::public_url(
                &self.args.path_prefix,
                &format!("/{}/{}/favicon.ico", routes::ROOT, routes::SEG_WEB),
            );
            res.headers_mut()
                .insert(hyper::header::LOCATION, HeaderValue::try_from(target)?);
            *res.status_mut() = StatusCode::FOUND;
            return Ok(res);
        }

        let user_agent = headers
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_lowercase())
            .unwrap_or_default();

        let is_microsoft_webdav = user_agent.starts_with("microsoft-webdav-miniredir/");

        if is_microsoft_webdav && req.version() == hyper::Version::HTTP_11 {
            // microsoft webdav requires this（仅 HTTP/1.1；HTTP/2 禁止 Connection 头）
            res.headers_mut()
                .insert(CONNECTION, HeaderValue::from_static("close"));
        }

        let authorization = headers.get(AUTHORIZATION);
        let request_target = req.uri().to_string();

        let query = req.uri().query().unwrap_or_default();
        let query_params: HashMap<String, String> = form_urlencoded::parse(query.as_bytes())
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();

        let session_user = if query_params.contains_key("token") {
            None
        } else if let Some(a) = authorization {
            let a = a.to_str().unwrap_or("").trim_start().to_ascii_lowercase();
            if a.starts_with("basic ") || a.starts_with("digest ") {
                None
            } else {
                crate::session::session_user_from_headers(&self.store, headers)
            }
        } else {
            crate::session::session_user_from_headers(&self.store, headers)
        };

        let (user, access_paths, via_token, stale) = if let Some(suser) = session_user {
            let ap = self
                .args
                .auth
                .access_for_user(
                    &suser.username,
                    &relative_path,
                    &method,
                    &self.args.serve_path,
                )
                .await;
            (Some(suser.username), ap, false, false)
        } else if let Some(buser) = crate::session::device_basic_user(self.as_ref(), &req) {
            let ap = self
                .args
                .auth
                .access_for_user(
                    &buser.username,
                    &relative_path,
                    &method,
                    &self.args.serve_path,
                )
                .await;
            (Some(buser.username), ap, false, false)
        } else {
            self.args
                .auth
                .guard(
                    &relative_path,
                    &method,
                    &request_target,
                    authorization,
                    query_params.get("token"),
                    is_microsoft_webdav,
                    &self.args.serve_path,
                    self.args.set.digest_auth_timeout,
                )
                .await
        };

        if let Some(u) = &user {
            let _ = REQ_USER.try_with(|c| *c.borrow_mut() = Some(u.clone()));
        }

        let (user, access_paths) = match (user, access_paths) {
            (None, None) => {
                self.auth_reject(&mut res, stale)?;
                return Ok(res);
            }
            (Some(_), None) => {
                DufsErrorCode::Forbidden.respond(&mut res);
                return Ok(res);
            }
            (x, Some(y)) => (x, y),
        };

        if method.as_str() == "CHECKAUTH" {
            match user.clone() {
                Some(user) => {
                    *res.body_mut() = body_full(user);
                }
                None => {
                    if has_query_flag(&query_params, "login") || !access_paths.perm().readwrite() {
                        self.auth_reject(&mut res, false)?
                    } else {
                        *res.body_mut() = body_full("");
                    }
                }
            }
            return Ok(res);
        } else if method.as_str() == "LOGOUT" {
            self.auth_reject(&mut res, false)?;
            return Ok(res);
        }

        if has_query_flag(&query_params, "tokengen") {
            // A share token must not be able to mint another token, otherwise a
            // short-lived link could be renewed forever regardless of expiry.
            if via_token {
                self.auth_reject(&mut res, false)?;
                return Ok(res);
            }
            self.handle_tokengen(&relative_path, user, head_only, &mut res)
                .await?;
            return Ok(res);
        }

        if self.args.path_is_file {
            if self
                .single_file_req_paths
                .iter()
                .any(|v| v.as_str() == req_path)
            {
                let file_name = get_file_name(&self.args.serve_path);
                let root = self
                    .args
                    .serve_path
                    .parent()
                    .unwrap_or_else(|| Path::new(""));
                if !self
                    .args
                    .auth
                    .can_access_file(user.as_deref(), file_name, &method, root)
                    .await
                {
                    DufsErrorCode::Forbidden.respond(&mut res);
                    return Ok(res);
                }
                self.handle_send_file(&self.args.serve_path, headers, head_only, &mut res)
                    .await?;
            } else {
                status_not_found(&mut res);
            }
            return Ok(res);
        }
        let path = match self.resolve_fs_path(&relative_path).await {
            FsPathResolution::Found(path) => path,
            FsPathResolution::Alias => {
                DufsErrorCode::Forbidden.respond(&mut res);
                return Ok(res);
            }
            FsPathResolution::Invalid => {
                DufsErrorCode::InvalidPath.respond(&mut res);
                return Ok(res);
            }
        };
        let path = path.as_path();

        let meta = fs::metadata(path).await.ok();
        let (is_miss, is_dir, is_file, size) = match &meta {
            Some(meta) => (false, meta.is_dir(), meta.is_file(), meta.len()),
            None => (true, false, false, 0),
        };

        let allow_upload = self.args.allow_upload;
        let allow_delete = self.args.allow_delete;
        let allow_archive = self.args.allow_archive;

        if self.guard_root_contained(path).await {
            status_not_found(&mut res);
            return Ok(res);
        }

        match method {
            Method::GET | Method::HEAD => {
                if is_dir {
                    if has_query_flag(&query_params, "zip") {
                        if !allow_archive {
                            DufsErrorCode::ArchiveDisabled.respond(&mut res);
                            return Ok(res);
                        }
                        self.handle_zip_dir(path, head_only, user.clone(), access_paths, &mut res)
                            .await?;
                    } else if wants_html(headers) {
                        if relative_path.is_empty() {
                            // 根目录带其它查询参数：直接返回内置 Web（不再 302 到自身）
                            let base = routes::base_url(&self.args.path_prefix);
                            let root = routes::root_url(&self.args.path_prefix);
                            crate::web::handle_index(&base, &root, head_only, &mut res)?;
                        } else {
                            let target = format!(
                                "{}#/?path=/{}",
                                routes::root_url(&self.args.path_prefix),
                                encode_uri(&relative_path)
                            );
                            res.headers_mut().insert(
                                hyper::header::LOCATION,
                                HeaderValue::try_from(target)?,
                            );
                            *res.status_mut() = StatusCode::FOUND;
                        }
                    } else {
                        status_not_found(&mut res);
                    }
                } else if is_file {
                    if access_paths.perm().indexonly() {
                        DufsErrorCode::Forbidden.respond(&mut res);
                    } else if has_query_flag(&query_params, "hash") {
                        if self.args.allow_hash {
                            self.handle_hash_file(path, head_only, &mut res).await?;
                        } else {
                            DufsErrorCode::HashDisabled.respond(&mut res);
                        }
                    } else {
                        self.handle_send_file(path, headers, head_only, &mut res)
                            .await?;
                    }
                } else {
                    status_not_found(&mut res);
                }
            }
            Method::OPTIONS => {
                set_webdav_headers(&mut res);
            }
            Method::PUT => {
                if is_dir {
                    DufsErrorCode::IsADirectory.respond(&mut res);
                } else if !allow_upload {
                    DufsErrorCode::UploadDisabled.respond(&mut res);
                } else if !allow_delete && size > 0 {
                    DufsErrorCode::DeleteDisabled.respond(&mut res);
                } else if check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                    let body = body
                        .take()
                        .ok_or_else(|| anyhow!("request body already consumed"))?;
                    self.handle_upload(path, None, size, body, &mut res).await?;
                }
            }
            Method::PATCH => {
                if is_miss {
                    status_not_found(&mut res);
                } else if !allow_upload {
                    DufsErrorCode::UploadDisabled.respond(&mut res);
                } else {
                    let offset = match parse_upload_offset(headers, size) {
                        Ok(v) => v,
                        Err(err) => {
                            DufsErrorCode::InvalidUploadOffset
                                .respond_with(&mut res, &err.to_string());
                            return Ok(res);
                        }
                    };
                    match offset {
                        Some(offset) => {
                            if offset < size && !allow_delete {
                                DufsErrorCode::DeleteDisabled.respond(&mut res);
                                return Ok(res);
                            }
                            if !check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                                return Ok(res);
                            }
                            let body = body
                                .take()
                                .ok_or_else(|| anyhow!("request body already consumed"))?;
                            self.handle_upload(path, Some(offset), size, body, &mut res)
                                .await?;
                        }
                        None => {
                            DufsErrorCode::MissingUploadOffset.respond(&mut res);
                        }
                    }
                }
            }
            Method::DELETE => {
                if !allow_delete {
                    DufsErrorCode::DeleteDisabled.respond(&mut res);
                } else if !is_miss {
                    if is_dir && Self::has_restricted_descendant(&access_paths) {
                        DufsErrorCode::ReadonlyDescendant.respond(&mut res);
                    } else if check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                        self.handle_delete(path, is_dir, &mut res).await?
                    }
                } else {
                    status_not_found(&mut res);
                }
            }
            method => match method.as_str() {
                "PROPFIND" => {
                    if is_dir {
                        let access_paths =
                            if access_paths.perm().indexonly() && authorization.is_none() {
                                // see https://github.com/sigoden/dufs/issues/229
                                AccessPaths::new(AccessPerm::ReadOnly)
                            } else {
                                access_paths
                            };
                        if !check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                            return Ok(res);
                        }
                        self.handle_propfind_dir(
                            path,
                            headers,
                            user.clone(),
                            access_paths,
                            &mut res,
                        )
                        .await?;
                    } else if is_file {
                        if access_paths.perm().indexonly() {
                            DufsErrorCode::Forbidden.respond(&mut res);
                            return Ok(res);
                        }
                        if !check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                            return Ok(res);
                        }
                        self.handle_propfind_file(path, &mut res).await?;
                    } else {
                        status_not_found(&mut res);
                    }
                }
                "PROPPATCH" => {
                    if is_file {
                        if check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                            self.handle_proppatch(req_path, &mut res).await?;
                        }
                    } else {
                        status_not_found(&mut res);
                    }
                }
                "MKCOL" => {
                    if !allow_upload {
                        DufsErrorCode::UploadDisabled.respond(&mut res);
                    } else if !is_miss {
                        DufsErrorCode::AlreadyExists.respond(&mut res);
                    } else if check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                        self.handle_mkcol(path, &mut res).await?;
                    }
                }
                "COPY" => {
                    if !allow_upload {
                        DufsErrorCode::UploadDisabled.respond(&mut res);
                    } else if is_miss {
                        status_not_found(&mut res);
                    } else if check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                        self.handle_copy(path, &req, &mut res).await?
                    }
                }
                "MOVE" => {
                    if !allow_upload {
                        DufsErrorCode::UploadDisabled.respond(&mut res);
                    } else if !allow_delete {
                        DufsErrorCode::DeleteDisabled.respond(&mut res);
                    } else if is_miss {
                        status_not_found(&mut res);
                    } else if is_dir && Self::has_restricted_descendant(&access_paths) {
                        DufsErrorCode::ReadonlyDescendant.respond(&mut res);
                    } else if check_preconditions_for_meta(headers, meta.as_ref(), &mut res) {
                        self.handle_move(path, &req, &mut res).await?
                    }
                }
                "LOCK" => {
                    // Fake lock
                    if is_file {
                        let has_auth = authorization.is_some();
                        self.handle_lock(req_path, has_auth, &mut res).await?;
                    } else {
                        status_not_found(&mut res);
                    }
                }
                "UNLOCK" => {
                    // Fake unlock
                    if is_miss {
                        status_not_found(&mut res);
                    }
                }
                _ => {
                    DufsErrorCode::MethodNotAllowed.respond(&mut res);
                }
            },
        }
        Ok(res)
    }

    /// Whether a recursive write on the guarded path would also affect a path
    /// with a stricter rule.
    ///
    /// Recursive operations must be rejected then: `remove_dir_all` and
    /// `rename` act on the whole subtree, so they would remove or relocate a
    /// child that a direct request to that child is not allowed to touch.
    fn has_restricted_descendant(access_paths: &AccessPaths) -> bool {
        access_paths.has_stricter_descendant(AccessPerm::ReadWrite)
    }

    /// 保留命名空间 `/.cld/{web,api,share,ext,health}` 分发（在鉴权之前；
    /// 需要登录的 `api` / `share` 在各自入口内校验身份）。
    async fn handle_reserved(
        &self,
        seg: &str,
        sub: &str,
        req: &HeadRequest,
        body: &mut Option<Incoming>,
        res: &mut Response,
    ) -> Result<()> {
        let method = req.method().clone();
        let head_only = method == Method::HEAD;
        let root = routes::root_url(&self.args.path_prefix);
        match seg {
            // `/.cld` 自身：浏览器跳到根
            "" => {
                if method == Method::GET || method == Method::HEAD {
                    redirect(res, &root)?;
                } else {
                    json_error(res, StatusCode::NOT_FOUND, "not found");
                }
            }
            routes::SEG_WEB => {
                if sub.is_empty() {
                    if method == Method::GET || method == Method::HEAD {
                        redirect(res, &root)?;
                    } else {
                        json_error(res, StatusCode::NOT_FOUND, "not found");
                    }
                } else {
                    crate::web::handle_web(sub, head_only, &self.args.path_prefix, res)?;
                }
            }
            routes::SEG_API => {
                crate::api::handle_api(self, req, body, sub, res).await?;
            }
            routes::SEG_SHARE => {
                crate::share::handle_share(self, req, body, sub, res).await?;
            }
            routes::SEG_HEALTH => {
                if sub.is_empty() && (method == Method::GET || method == Method::HEAD) {
                    res.headers_mut()
                        .typed_insert(ContentType::from(mime_guess::mime::APPLICATION_JSON));
                    let body = r#"{"status":"OK"}"#;
                    res.headers_mut()
                        .typed_insert(ContentLength(body.len() as u64));
                    if !head_only {
                        *res.body_mut() = body_full(body);
                    }
                } else {
                    json_error(res, StatusCode::NOT_FOUND, "not found");
                }
            }
            // 预留扩展控制面：本轮只占位，不实现业务
            routes::SEG_EXT => {
                json_error(res, StatusCode::NOT_FOUND, "扩展接口未实现");
            }
            _ => json_error(res, StatusCode::NOT_FOUND, "not found"),
        }
        Ok(())
    }

    /// 保留命名空间下多余尾斜杠的 308 归一（保留 query）。
    /// 用户文件空间（WebDAV 目录常带尾斜杠）不受影响；`/.cld`、`/.cld/web/` 交给分发返回 302。
    fn trailing_slash_redirect(&self, raw_path: &str, query: Option<&str>) -> Option<String> {
        let rel = routes::strip_path_prefix(&self.args.path_prefix, raw_path)?;
        if rel.len() <= 1 || !rel.ends_with('/') {
            return None;
        }
        if !rel.starts_with(&format!("/{}/", routes::ROOT)) {
            return None;
        }
        let trimmed = rel.trim_end_matches('/');
        if trimmed == format!("/{}", routes::ROOT)
            || trimmed == format!("/{}/{}", routes::ROOT, routes::SEG_WEB)
        {
            return None;
        }
        let mut location = routes::public_url(&self.args.path_prefix, trimmed);
        if let Some(q) = query {
            if !q.is_empty() {
                location.push('?');
                location.push_str(q);
            }
        }
        Some(location)
    }

    pub(crate) fn auth_reject(&self, res: &mut Response, stale: bool) -> Result<()> {
        set_webdav_headers(res);

        www_authenticate(res, &self.args, stale)?;
        *res.status_mut() = StatusCode::UNAUTHORIZED;
        Ok(())
    }

    /// 当前请求的操作用户名（用于版本/回收站/归属/变更日志的 actor）。
    pub(crate) fn actor(&self) -> String {
        REQ_USER
            .try_with(|c| c.borrow().clone())
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub(crate) async fn guard_root_contained(&self, path: &Path) -> bool {
        crate::fs_path::guard_root_contained(
            &self.args.serve_path,
            self.args.external_symlinks,
            path,
        )
        .await
    }

    pub(crate) async fn is_root_contained(&self, path: &Path) -> bool {
        crate::fs_path::is_root_contained(&self.args.serve_path, path).await
    }

    pub(crate) async fn extract_dest(&self, req: &HeadRequest, res: &mut Response) -> Option<PathBuf> {
        let headers = req.headers();
        let dest_path = match self
            .extract_destination_header(headers)
            .and_then(|dest| self.resolve_path(&dest))
        {
            Some(dest) => dest,
            None => {
                DufsErrorCode::InvalidDestination.respond(res);
                return None;
            }
        };
        if uses_windows_short_name(&self.args.serve_path, &dest_path).await {
            DufsErrorCode::InvalidDestination.respond(res);
            return None;
        }
        // COPY/MOVE 的 Destination 不经过 handle() 分发，这里单独拦住顶层保留名
        if routes::is_reserved_rel(&dest_path) {
            DufsErrorCode::InvalidDestination.respond(res);
            return None;
        }

        let authorization = headers.get(AUTHORIZATION);
        let request_target = req.uri().to_string();
        let guard = self
            .args
            .auth
            .guard(
                &dest_path,
                req.method(),
                &request_target,
                authorization,
                None,
                false,
                &self.args.serve_path,
                self.args.set.digest_auth_timeout,
            )
            .await;

        match guard {
            (_, Some(access_paths), _, _)
                if req.method().as_str() == "MOVE"
                    && Self::has_restricted_descendant(&access_paths) =>
            {
                DufsErrorCode::ReadonlyDescendant.respond(res);
                return None;
            }
            (_, Some(_), _, _) => {}
            _ => {
                DufsErrorCode::Forbidden.respond(res);
                return None;
            }
        };

        let dest = match self.resolve_fs_path(&dest_path).await {
            FsPathResolution::Found(dest) => dest,
            FsPathResolution::Alias => {
                DufsErrorCode::Forbidden.respond(res);
                return None;
            }
            FsPathResolution::Invalid => {
                DufsErrorCode::InvalidDestination.respond(res);
                return None;
            }
        };

        Some(dest)
    }

    fn extract_destination_header(&self, headers: &HeaderMap<HeaderValue>) -> Option<String> {
        let dest = headers.get("Destination")?.to_str().ok()?;
        let uri: Uri = dest.parse().ok()?;
        Some(uri.path().to_string())
    }

    fn resolve_path(&self, path: &str) -> Option<String> {
        let path = path.trim_matches('/');
        let mut parts = vec![];
        if !path.is_empty() {
            for raw in path.split('/') {
                if raw.is_empty() {
                    continue;
                }
                let segment = decode_uri(raw)?;
                if segment.is_empty()
                    || segment == "."
                    || segment == ".."
                    || segment.contains(['/', '\0'])
                {
                    return None;
                }
                // 原子写入的暂存文件为保留名，不允许通过请求路径访问或创建。
                if is_temp_file_name(&segment) {
                    return None;
                }
                if cfg!(windows) && (segment.contains('\\') || !is_valid_new_component(&segment)) {
                    return None;
                }
                if contains_ntfs_stream_syntax(&segment) {
                    return None;
                }
                parts.push(segment.into_owned());
            }
        }
        let new_path = parts.join("/");
        let path_prefix = self.args.path_prefix.as_str();
        if path_prefix.is_empty() {
            return Some(new_path);
        }
        if new_path == path_prefix {
            return Some(String::new());
        }
        new_path
            .strip_prefix(&format!("{path_prefix}/"))
            .map(|v| v.trim_matches('/').to_string())
    }

    /// 委托共享解析模块：逐段精确匹配目录项（Windows 大小写不敏感回退），拒绝别名与非法新分量。
    async fn resolve_fs_path(&self, relative: &str) -> FsPathResolution {
        crate::fs_path::resolve_fs_path(&self.args.serve_path, relative).await
    }

}

fn redirect(res: &mut Response, location: &str) -> Result<()> {
    res.headers_mut()
        .insert(hyper::header::LOCATION, HeaderValue::try_from(location)?);
    *res.status_mut() = StatusCode::FOUND;
    Ok(())
}

fn json_error(res: &mut Response, status: StatusCode, msg: &str) {
    let data = serde_json::to_vec(&serde_json::json!({
        "code": status.as_u16(),
        "msg": msg,
        "data": null
    }))
    .unwrap_or_else(|_| b"{\"code\":500,\"msg\":\"serialize error\",\"data\":null}".to_vec());
    res.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res.headers_mut().typed_insert(ContentLength(data.len() as u64));
    *res.status_mut() = status;
    *res.body_mut() = body_full(Bytes::from(data));
}

/// 启动自检：共享根下不允许已存在顶层保留名 `.cld`（含大小写与 Windows 尾点/空格变体）。
/// 保留根是虚拟路由，磁盘上存在同名项意味着用户数据会被路由吞掉，拒绝启动并提示改名。
fn reject_reserved_root(args: &Args) -> Result<()> {
    if args.path_is_file {
        return Ok(());
    }
    let root = &args.serve_path;
    let Ok(rd) = std::fs::read_dir(root) else {
        return Ok(());
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        if routes::is_reserved_root(name) {
            let suggested = format!("{name}_old");
            return Err(anyhow!(
                "共享目录 {} 下已存在保留名 `{name}`（{}）。顶层 `{}` 是服务端路由保留路径，无法通过 HTTP 访问；请把它改名（例如 `{suggested}`）后再启动。",
                root.display(),
                ent.path().display(),
                routes::ROOT
            ));
        }
    }
    Ok(())
}

fn add_cors(res: &mut Response) {    // A wildcard origin cannot be combined with credentialed requests, so the
    // credentials header is deliberately omitted. dufs authenticates with
    // Basic/Digest rather than cookies, and CORS stays as permissive as
    // possible for every other request.
    res.headers_mut()
        .typed_insert(AccessControlAllowOrigin::ANY);
    res.headers_mut().insert(
        "Access-Control-Allow-Methods",
        HeaderValue::from_static("*"),
    );
    res.headers_mut().insert(
        "Access-Control-Allow-Headers",
        HeaderValue::from_static("Authorization,*"),
    );
    res.headers_mut().insert(
        "Access-Control-Expose-Headers",
        HeaderValue::from_static("*"),
    );
}

fn wants_html(headers: &HeaderMap<HeaderValue>) -> bool {
    headers
        .get(hyper::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/html"))
}

fn has_query_flag(query_params: &HashMap<String, String>, name: &str) -> bool {
    query_params
        .get(name)
        .map(|v| v.is_empty())
        .unwrap_or_default()
}
