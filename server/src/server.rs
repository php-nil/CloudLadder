#![allow(clippy::too_many_arguments)]

use crate::auth::{www_authenticate, AccessPaths, AccessPerm};
use crate::dav::{
    check_preconditions_for_meta, parse_upload_offset, set_webdav_headers, status_not_found,
};
use crate::error::DufsErrorCode;
use crate::file_service::{is_temp_file_name, FileService};
use crate::fs_path::FsPathResolution;
use crate::http_utils::{body_full, drain_or_close_body};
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
const HEALTH_CHECK_PATH: &str = "__dufs__/health";

pub struct Server {
    pub(crate) args: Args,
    pub(crate) store: Store,
    /// M2 共享文件服务层：WebDAV 与 `/__api__/files/*` 的统一落盘入口。
    pub(crate) files: FileService,
    single_file_req_paths: Vec<String>,
    pub(crate) running: Arc<AtomicBool>,
}

impl Server {
    pub fn init(args: Args, running: Arc<AtomicBool>, store: Store) -> Result<Self> {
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
        let files = FileService::new(store.clone(), data_dir, args.retention.clone());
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
            let mut skip_log = log_path.starts_with("/__web__") || log_path == "/favicon.ico";
            if log_path == "/" && log_method == Method::GET {
                // 浏览器访问根路径自动跳转 Web 前端，不算业务操作
                skip_log = true;
            }
            if log_path.starts_with("/__api__") {
                // Web 前端自身的管理/列表 GET 请求不记日志，只记录会改变状态的操作
                let m = log_method.as_str();
                let mutating = matches!(m, "POST" | "PUT" | "DELETE" | "PATCH");
                if !mutating || log_path == "/__api__/logout" {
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

        // 内置 Web 前端（budding）与管理 API
        if relative_path == "__web__" {
            crate::web::handle_web("", method == Method::HEAD, &mut res)?;
            return Ok(res);
        }
        if relative_path.starts_with("__web__/") {
            crate::web::handle_web(&relative_path["__web__/".len()..], method == Method::HEAD, &mut res)?;
            return Ok(res);
        }
        if relative_path == "__api__" || relative_path.starts_with("__api__/") {
            crate::api::handle_api(&self, &req, body, &relative_path, &mut res).await?;
            return Ok(res);
        }

        // 浏览器访问根目录时直接进入 Web 前端；WebDAV/API 请求不受影响
        if (method == Method::GET || method == Method::HEAD)
            && relative_path.is_empty()
            && req.uri().query().unwrap_or("").is_empty()
            && headers
                .get(hyper::header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("text/html"))
        {
            res.headers_mut()
                .insert(hyper::header::LOCATION, HeaderValue::from_static("/__web__/"));
            *res.status_mut() = StatusCode::FOUND;
            return Ok(res);
        }

        if (method == Method::GET || method == Method::HEAD)
            && self
                .handle_internal(&relative_path, method == Method::HEAD, &mut res)
                .await?
        {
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

        let head_only = method == Method::HEAD || method == Method::OPTIONS;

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
                        let target = if relative_path.is_empty() {
                            "/__web__/".to_string()
                        } else {
                            format!("/__web__/#/?path=/{}", encode_uri(&relative_path))
                        };
                        res.headers_mut().insert(
                            hyper::header::LOCATION,
                            HeaderValue::try_from(target)?,
                        );
                        *res.status_mut() = StatusCode::FOUND;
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

    async fn handle_internal(
        &self,
        req_path: &str,
        head_only: bool,
        res: &mut Response,
    ) -> Result<bool> {
        if req_path == HEALTH_CHECK_PATH {
            res.headers_mut()
                .typed_insert(ContentType::from(mime_guess::mime::APPLICATION_JSON));
            let body = r#"{"status":"OK"}"#;
            res.headers_mut()
                .typed_insert(ContentLength(body.len() as u64));
            if !head_only {
                *res.body_mut() = body_full(body);
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(crate) fn auth_reject(&self, res: &mut Response, stale: bool) -> Result<()> {
        set_webdav_headers(res);

        www_authenticate(res, &self.args, stale)?;
        *res.status_mut() = StatusCode::UNAUTHORIZED;
        Ok(())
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

fn add_cors(res: &mut Response) {
    // A wildcard origin cannot be combined with credentialed requests, so the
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
