#![allow(clippy::too_many_arguments)]

use crate::auth::AccessPaths;
use crate::error::DufsErrorCode;
use crate::http_utils::{body_full, IncomingStream, LengthLimitedStream};
use crate::listing::etag_from_metadata;
use crate::server::{HeadRequest, Response, Server, BUF_SIZE};
use crate::utils::{encode_uri, parse_range, to_last_modified, try_get_file_name};

use anyhow::{anyhow, Result};
use bytes::Bytes;
use chrono::Utc;
use futures_util::{pin_mut, TryStreamExt};
use headers::{
    AcceptRanges, CacheControl, ContentLength, ContentType, ETag, HeaderMap, HeaderMapExt,
    IfMatch, IfModifiedSince, IfNoneMatch, IfRange, IfUnmodifiedSince, LastModified, Range,
};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{
    header::{
        HeaderValue, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE,
    },
    StatusCode,
};
use sha2::{Digest, Sha256};
use std::fs::Metadata;
use std::io::SeekFrom;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::{fs, io};
use tokio_util::io::{ReaderStream, StreamReader};
use uuid::Uuid;
use walkdir::WalkDir;

impl Server {
    pub(crate) async fn handle_upload(
        &self,
        path: &Path,
        upload_offset: Option<u64>,
        size: u64,
        body: Incoming,
        res: &mut Response,
    ) -> Result<()> {
        ensure_path_parent(path).await?;
        let (mut file, status) = match upload_offset {
            None => {
                let file = if self.args.allow_delete {
                    fs::File::create(path).await
                } else {
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .await
                };
                match file {
                    Ok(file) => (file, StatusCode::CREATED),
                    Err(err)
                        if !self.args.allow_delete
                            && err.kind() == io::ErrorKind::AlreadyExists =>
                    {
                        DufsErrorCode::DeleteDisabled.respond(res);
                        return Ok(());
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            Some(offset) if offset == size => (
                fs::OpenOptions::new().append(true).open(path).await?,
                StatusCode::NO_CONTENT,
            ),
            Some(offset) => {
                let mut file = fs::OpenOptions::new().write(true).open(path).await?;
                file.seek(SeekFrom::Start(offset)).await?;
                (file, StatusCode::NO_CONTENT)
            }
        };
        let stream = IncomingStream::new(body);

        let body_with_io_error = stream.map_err(io::Error::other);
        let body_reader = StreamReader::new(body_with_io_error);

        pin_mut!(body_reader);

        let ret = io::copy(&mut body_reader, &mut file).await;
        let size = fs::metadata(path)
            .await
            .map(|v| v.len())
            .unwrap_or_default();
        if ret.is_err() {
            if upload_offset.is_none() && size < self.args.set.resumable_upload_min_size {
                let _ = tokio::fs::remove_file(&path).await;
            }
            ret?;
        }

        *res.status_mut() = status;

        Ok(())
    }

    pub(crate) async fn handle_delete(&self, path: &Path, is_dir: bool, res: &mut Response) -> Result<()> {
        match is_dir {
            true => fs::remove_dir_all(path).await?,
            false => fs::remove_file(path).await?,
        }

        status_no_content(res);
        Ok(())
    }

    pub(crate) async fn handle_send_file(
        &self,
        path: &Path,
        headers: &HeaderMap<HeaderValue>,
        head_only: bool,
        res: &mut Response,
    ) -> Result<()> {
        let (file, meta) = tokio::join!(fs::File::open(path), fs::metadata(path),);
        let (mut file, meta) = (file?, meta?);
        let size = meta.len();
        let mut use_range = true;
        let cache_headers = extract_cache_headers(&meta);
        if !check_preconditions(headers, cache_headers.as_ref(), true, res) {
            return Ok(());
        }
        if let Some((etag, last_modified)) = cache_headers {
            res.headers_mut()
                .typed_insert(CacheControl::new().with_no_cache());
            res.headers_mut().typed_insert(last_modified);
            res.headers_mut().typed_insert(etag.clone());

            if headers.typed_get::<Range>().is_some() {
                use_range = headers
                    .typed_get::<IfRange>()
                    .map(|if_range| !if_range.is_modified(Some(&etag), Some(&last_modified)))
                    // Always be fresh if there is no validators
                    .unwrap_or(true);
            } else {
                use_range = false;
            }
        }

        // RFC 9110 §14.2: a server MAY ignore Range when the selected
        // representation has no content. A zero-length representation has no
        // non-empty byte range to serve and a 206 response cannot express an
        // empty one, so ignore Range and fall through to a 200 response.
        let ranges = if use_range && size != 0 {
            headers.get(RANGE).map(|range| {
                range
                    .to_str()
                    .ok()
                    .and_then(|range| parse_range(range, size))
            })
        } else {
            None
        };

        res.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_str(&get_content_type(path).await?)?,
        );

        let filename = try_get_file_name(path)?;
        set_content_disposition(res, true, filename)?;

        res.headers_mut().typed_insert(AcceptRanges::bytes());

        if let Some(ranges) = ranges {
            if let Some(ranges) = ranges {
                if ranges.len() == 1 {
                    let (start, end) = ranges[0];
                    file.seek(SeekFrom::Start(start)).await?;
                    let range_size = end - start + 1;
                    *res.status_mut() = StatusCode::PARTIAL_CONTENT;
                    let content_range = format!("bytes {start}-{end}/{size}");
                    res.headers_mut()
                        .insert(CONTENT_RANGE, content_range.parse()?);
                    res.headers_mut()
                        .insert(CONTENT_LENGTH, format!("{range_size}").parse()?);
                    if head_only {
                        return Ok(());
                    }

                    let stream_body = StreamBody::new(
                        LengthLimitedStream::new(file, range_size as usize)
                            .map_ok(Frame::data)
                            .map_err(|err| anyhow!("{err}")),
                    );
                    let boxed_body = stream_body.boxed();
                    *res.body_mut() = boxed_body;
                } else {
                    *res.status_mut() = StatusCode::PARTIAL_CONTENT;
                    let boundary = Uuid::new_v4();
                    let content_type = get_content_type(path).await?;
                    let footer = format!("--{boundary}--\r\n");

                    // Compute the exact length up front, so a HEAD request (and
                    // the Content-Length header) never has to read the file.
                    let mut content_length = footer.len();
                    for (start, end) in &ranges {
                        let range_size = end - start + 1;
                        let part_header = format!(
                            "--{boundary}\r\nContent-Type: {content_type}\r\nContent-Range: bytes {start}-{end}/{size}\r\n\r\n",
                        );
                        content_length = content_length
                            .saturating_add(part_header.len())
                            .saturating_add(usize::try_from(range_size).unwrap_or(usize::MAX))
                            .saturating_add(2);
                    }

                    res.headers_mut().insert(
                        CONTENT_TYPE,
                        format!("multipart/byteranges; boundary={boundary}").parse()?,
                    );
                    res.headers_mut()
                        .insert(CONTENT_LENGTH, format!("{content_length}").parse()?);
                    if head_only {
                        return Ok(());
                    }

                    // Stream the parts instead of materializing the whole body
                    // in memory.
                    let stream = async_stream::try_stream! {
                        let mut buffer = vec![0; BUF_SIZE];
                        for (start, end) in ranges {
                            file.seek(SeekFrom::Start(start)).await?;
                            let part_header = format!(
                                "--{boundary}\r\nContent-Type: {content_type}\r\nContent-Range: bytes {start}-{end}/{size}\r\n\r\n",
                            );
                            yield Bytes::from(part_header);
                            let mut remaining = end - start + 1;
                            while remaining > 0 {
                                let want = remaining.min(BUF_SIZE as u64) as usize;
                                file.read_exact(&mut buffer[..want]).await?;
                                yield Bytes::copy_from_slice(&buffer[..want]);
                                remaining -= want as u64;
                            }
                            yield Bytes::from_static(b"\r\n");
                        }
                        yield Bytes::from(footer);
                    };
                    let stream_body = StreamBody::new(
                        stream
                            .map_ok(Frame::data)
                            .map_err(|err: io::Error| anyhow::Error::new(err)),
                    );
                    *res.body_mut() = stream_body.boxed();
                }
            } else {
                *res.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                res.headers_mut()
                    .insert(CONTENT_RANGE, format!("bytes */{size}").parse()?);
            }
        } else {
            res.headers_mut()
                .insert(CONTENT_LENGTH, format!("{size}").parse()?);
            if head_only {
                return Ok(());
            }

            let reader_stream = ReaderStream::with_capacity(file, BUF_SIZE);
            let stream_body = StreamBody::new(
                reader_stream
                    .map_ok(Frame::data)
                    .map_err(|err| anyhow!("{err}")),
            );
            let boxed_body = stream_body.boxed();
            *res.body_mut() = boxed_body;
        }
        Ok(())
    }

    pub(crate) async fn handle_hash_file(
        &self,
        path: &Path,
        head_only: bool,
        res: &mut Response,
    ) -> Result<()> {
        let output = sha256_file(path).await?;
        res.headers_mut()
            .typed_insert(ContentType::from(mime_guess::mime::TEXT_HTML_UTF_8));
        res.headers_mut()
            .typed_insert(ContentLength(output.len() as u64));
        if !head_only {
            *res.body_mut() = body_full(output);
        }
        Ok(())
    }

    pub(crate) async fn handle_tokengen(
        &self,
        relative_path: &str,
        user: Option<String>,
        head_only: bool,
        res: &mut Response,
    ) -> Result<()> {
        let user = match user {
            Some(user) => user,
            None => {
                self.auth_reject(res, false)?;
                return Ok(());
            }
        };
        let output =
            self.args
                .auth
                .generate_token(relative_path, &user, self.args.set.token_expiration)?;
        res.headers_mut()
            .typed_insert(ContentType::from(mime_guess::mime::TEXT_PLAIN_UTF_8));
        res.headers_mut()
            .typed_insert(ContentLength(output.len() as u64));
        if !head_only {
            *res.body_mut() = body_full(output);
        }
        Ok(())
    }

    pub(crate) async fn handle_propfind_dir(
        &self,
        path: &Path,
        headers: &HeaderMap<HeaderValue>,
        user: Option<String>,
        access_paths: AccessPaths,
        res: &mut Response,
    ) -> Result<()> {
        let depth: u32 = match headers.get("depth") {
            // RFC 4918 9.1: refusing infinite depth with DAV:propfind-finite-depth
            // lets clients fall back to walking the tree with Depth: 1.
            Some(v) if v.as_bytes().eq_ignore_ascii_case(b"infinity") => {
                *res.status_mut() = StatusCode::FORBIDDEN;
                res.headers_mut().insert(
                    "content-type",
                    HeaderValue::from_static("application/xml; charset=utf-8"),
                );
                *res.body_mut() = body_full(
                    r#"<?xml version="1.0" encoding="utf-8" ?>
<D:error xmlns:D="DAV:"><D:propfind-finite-depth/></D:error>"#,
                );
                return Ok(());
            }
            Some(v) => match v.to_str().ok().and_then(|v| v.parse().ok()) {
                Some(0) => 0,
                Some(1) => 1,
                _ => {
                    DufsErrorCode::InvalidDepth.respond(res);
                    return Ok(());
                }
            },
            None => 1,
        };
        let mut paths = match self.to_pathitem(path, &self.args.serve_path).await? {
            Some(v) => vec![v],
            None => vec![],
        };
        if depth == 1 {
            match self
                .list_dir(path, &self.args.serve_path, &access_paths, user.as_deref())
                .await
            {
                Ok(child) => paths.extend(child),
                Err(_) => {
                    DufsErrorCode::InternalError.respond(res);
                    return Ok(());
                }
            }
        }
        let output = paths
            .iter()
            .map(|v| v.to_dav_xml(self.args.uri_prefix.as_str()))
            .fold(String::new(), |mut acc, v| {
                acc.push_str(&v);
                acc
            });
        res_multistatus(res, &output);
        Ok(())
    }

    pub(crate) async fn handle_propfind_file(&self, path: &Path, res: &mut Response) -> Result<()> {
        if let Some(pathitem) = self.to_pathitem(path, &self.args.serve_path).await? {
            res_multistatus(res, &pathitem.to_dav_xml(self.args.uri_prefix.as_str()));
        } else {
            status_not_found(res);
        }
        Ok(())
    }

    pub(crate) async fn handle_mkcol(&self, path: &Path, res: &mut Response) -> Result<()> {
        fs::create_dir_all(path).await?;
        *res.status_mut() = StatusCode::CREATED;
        Ok(())
    }

    pub(crate) async fn handle_copy(&self, path: &Path, req: &HeadRequest, res: &mut Response) -> Result<()> {
        let dest = match self.extract_dest(req, res).await {
            Some(dest) => dest,
            None => {
                return Ok(());
            }
        };

        let meta = fs::symlink_metadata(path).await?;
        if meta.is_dir() {
            DufsErrorCode::IsADirectory.respond(res);
            return Ok(());
        }

        if self.guard_root_contained(&dest).await {
            DufsErrorCode::InvalidDestination.respond(res);
            return Ok(());
        }

        let overwrite = req
            .headers()
            .get("overwrite")
            .map(|v| v.as_bytes() != b"F")
            .unwrap_or(true);
        if fs::symlink_metadata(&dest).await.is_ok() {
            if !overwrite {
                DufsErrorCode::DestinationExists.respond(res);
                return Ok(());
            }
            if !self.args.allow_delete {
                DufsErrorCode::DeleteDisabled.respond(res);
                return Ok(());
            }
        }

        ensure_path_parent(&dest).await?;

        if self.args.allow_delete && overwrite {
            fs::copy(path, &dest).await?;
        } else {
            match copy_new_file(path, &dest).await {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    if overwrite {
                        DufsErrorCode::DeleteDisabled.respond(res);
                    } else {
                        DufsErrorCode::DestinationExists.respond(res);
                    }
                    return Ok(());
                }
                Err(err) => return Err(err.into()),
            }
        }

        status_no_content(res);
        Ok(())
    }

    pub(crate) async fn handle_move(&self, path: &Path, req: &HeadRequest, res: &mut Response) -> Result<()> {
        let dest = match self.extract_dest(req, res).await {
            Some(dest) => dest,
            None => {
                return Ok(());
            }
        };

        // A relative symlink resolves against its own parent directory, so moving
        // it to a different parent changes what it points at without changing the
        // request path. The target check below would catch the new target, but
        // refusing the move as well closes the race between that check and the
        // following filesystem operation. Renaming within the same parent
        // preserves every relative target, so only the target permission check
        // applies to it.
        if self.args.auth.has_rules()
            && path.parent() != dest.parent()
            && contains_symlink(path).await
        {
            DufsErrorCode::Forbidden.respond_with(
                res,
                "Forbidden: cannot move symlinks when access rules are enabled",
            );
            return Ok(());
        }

        if self.guard_root_contained(&dest).await {
            DufsErrorCode::InvalidDestination.respond(res);
            return Ok(());
        }

        let overwrite = req
            .headers()
            .get("overwrite")
            .map(|v| v.as_bytes() != b"F")
            .unwrap_or(true);
        if fs::symlink_metadata(&dest).await.is_ok() && !overwrite {
            DufsErrorCode::DestinationExists.respond(res);
            return Ok(());
        }

        ensure_path_parent(&dest).await?;

        fs::rename(path, &dest).await?;

        status_no_content(res);
        Ok(())
    }

    pub(crate) async fn handle_lock(&self, req_path: &str, auth: bool, res: &mut Response) -> Result<()> {
        let token = if auth {
            format!("opaquelocktoken:{}", Uuid::new_v4())
        } else {
            Utc::now().timestamp().to_string()
        };

        res.headers_mut().insert(
            "content-type",
            HeaderValue::from_static("application/xml; charset=utf-8"),
        );
        res.headers_mut()
            .insert("lock-token", format!("<{token}>").parse()?);

        *res.body_mut() = body_full(format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<D:prop xmlns:D="DAV:"><D:lockdiscovery><D:activelock>
<D:locktoken><D:href>{token}</D:href></D:locktoken>
<D:lockroot><D:href>{req_path}</D:href></D:lockroot>
</D:activelock></D:lockdiscovery></D:prop>"#
        ));
        Ok(())
    }

    pub(crate) async fn handle_proppatch(&self, req_path: &str, res: &mut Response) -> Result<()> {
        let output = format!(
            r#"<D:response>
<D:href>{req_path}</D:href>
<D:propstat>
<D:prop>
</D:prop>
<D:status>HTTP/1.1 403 Forbidden</D:status>
</D:propstat>
</D:response>"#
        );
        res_multistatus(res, &output);
        Ok(())
    }

}

async fn ensure_path_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if fs::symlink_metadata(parent).await.is_err() {
            fs::create_dir_all(&parent).await?;
        }
    }
    Ok(())
}

/// Whether `path` is a symlink, or a directory containing one at any depth.
///
/// `MOVE` relocates a link without changing its text, so a relative target can
/// begin resolving somewhere else after the move. This check lets the caller
/// refuse such moves when path authorization is enabled.
async fn contains_symlink(path: &Path) -> bool {
    match fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_symlink() => true,
        Ok(meta) if meta.is_dir() => {
            let path = path.to_path_buf();
            tokio::task::spawn_blocking(move || {
                WalkDir::new(path)
                    .follow_links(false)
                    .into_iter()
                    .any(|entry| match entry {
                        Ok(entry) => entry.file_type().is_symlink(),
                        // An unreadable subtree could hide a link; fail closed.
                        Err(_) => true,
                    })
            })
            .await
            // Fail closed if the blocking task cannot run.
            .unwrap_or(true)
        }
        _ => false,
    }
}

fn res_multistatus(res: &mut Response, content: &str) {
    *res.status_mut() = StatusCode::MULTI_STATUS;
    res.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    *res.body_mut() = body_full(format!(
        r#"<?xml version="1.0" encoding="utf-8" ?>
<D:multistatus xmlns:D="DAV:">
{content}
</D:multistatus>"#,
    ));
}

async fn copy_new_file(src: &Path, dest: &Path) -> std::io::Result<()> {
    let mut src_file = fs::File::open(src).await?;
    let permissions = src_file.metadata().await?.permissions();
    let mut dest_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .await?;
    if let Err(err) = io::copy(&mut src_file, &mut dest_file).await {
        drop(dest_file);
        let _ = fs::remove_file(dest).await;
        return Err(err);
    }
    drop(dest_file);
    if let Err(err) = fs::set_permissions(dest, permissions).await {
        let _ = fs::remove_file(dest).await;
        return Err(err);
    }
    Ok(())
}

fn extract_cache_headers(meta: &Metadata) -> Option<(ETag, LastModified)> {
    let mtime = meta.modified().ok().or_else(|| meta.created().ok())?;
    let etag = etag_from_metadata(meta)?.parse::<ETag>().ok()?;
    let last_modified = to_last_modified(mtime)?;
    Some((etag, last_modified))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Precondition {
    Passed,
    NotModified,
    Failed,
}

/// Evaluate the conditional request headers against the current representation.
///
/// `allow_not_modified` is true for GET/HEAD, where a matching `If-None-Match`
/// or an unchanged `If-Modified-Since` produces `304 Not Modified`. For all
/// other methods it produces `412 Precondition Failed` instead.
fn evaluate_preconditions(
    headers: &HeaderMap<HeaderValue>,
    cache_headers: Option<&(ETag, LastModified)>,
    allow_not_modified: bool,
) -> Precondition {
    let if_match = headers.typed_get::<IfMatch>();
    if let Some(if_match) = &if_match {
        match cache_headers {
            Some((etag, _)) if if_match.precondition_passes(etag) => {}
            _ => return Precondition::Failed,
        }
    }

    // If-Match takes precedence over If-Unmodified-Since.
    if if_match.is_none() {
        if let (Some(if_unmodified_since), Some((_, last_modified))) =
            (headers.typed_get::<IfUnmodifiedSince>(), cache_headers)
        {
            if !if_unmodified_since.precondition_passes((*last_modified).into()) {
                return Precondition::Failed;
            }
        }
    }

    let if_none_match = headers.typed_get::<IfNoneMatch>();
    if let (Some(if_none_match), Some((etag, _))) = (&if_none_match, cache_headers) {
        if !if_none_match.precondition_passes(etag) {
            return if allow_not_modified {
                Precondition::NotModified
            } else {
                Precondition::Failed
            };
        }
    }

    // If-None-Match takes precedence over If-Modified-Since.
    if if_none_match.is_none() && allow_not_modified {
        if let (Some(if_modified_since), Some((_, last_modified))) =
            (headers.typed_get::<IfModifiedSince>(), cache_headers)
        {
            if !if_modified_since.is_modified((*last_modified).into()) {
                return Precondition::NotModified;
            }
        }
    }

    Precondition::Passed
}

/// Check conditional headers, writing a `304` or `412` response when the
/// request must stop. Returns whether the request may proceed.
fn check_preconditions(
    headers: &HeaderMap<HeaderValue>,
    cache_headers: Option<&(ETag, LastModified)>,
    allow_not_modified: bool,
    res: &mut Response,
) -> bool {
    match evaluate_preconditions(headers, cache_headers, allow_not_modified) {
        Precondition::Passed => true,
        Precondition::NotModified => {
            if let Some((etag, _)) = cache_headers {
                res.headers_mut().typed_insert(etag.clone());
                res.headers_mut()
                    .typed_insert(CacheControl::new().with_no_cache());
            }
            *res.status_mut() = StatusCode::NOT_MODIFIED;
            false
        }
        Precondition::Failed => {
            DufsErrorCode::PreconditionFailed.respond(res);
            false
        }
    }
}

/// Check conditional headers against a target path. Used by the WebDAV
/// methods, where a failed `If-None-Match` must yield `412`, not `304`.
pub(crate) fn check_preconditions_for_meta(
    headers: &HeaderMap<HeaderValue>,
    meta: Option<&Metadata>,
    res: &mut Response,
) -> bool {
    let cache_headers = meta.and_then(extract_cache_headers);
    check_preconditions(headers, cache_headers.as_ref(), false, res)
}

pub(crate) fn status_not_found(res: &mut Response) {
    *res.status_mut() = StatusCode::NOT_FOUND;
    *res.body_mut() = body_full("Not Found");
}

fn status_no_content(res: &mut Response) {
    *res.status_mut() = StatusCode::NO_CONTENT;
}

pub(crate) fn set_content_disposition(res: &mut Response, inline: bool, filename: &str) -> Result<()> {
    let kind = if inline { "inline" } else { "attachment" };
    let filename: String = filename
        .chars()
        .map(|ch| {
            if ch.is_ascii_control() && ch != '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let quoted = filename.replace('\\', "\\\\").replace('"', "\\\"");
    let value = if filename.is_ascii() {
        HeaderValue::from_str(&format!("{kind}; filename=\"{quoted}\"",))?
    } else {
        HeaderValue::from_str(&format!(
            "{kind}; filename=\"{quoted}\"; filename*=UTF-8''{}",
            encode_uri(&filename),
        ))?
    };
    res.headers_mut().insert(CONTENT_DISPOSITION, value);
    Ok(())
}

pub(crate) fn set_webdav_headers(res: &mut Response) {
    res.headers_mut().insert(
        "Allow",
        HeaderValue::from_static(
            "GET,HEAD,PUT,OPTIONS,DELETE,PATCH,PROPFIND,COPY,MOVE,CHECKAUTH,LOGOUT",
        ),
    );
    res.headers_mut()
        .insert("DAV", HeaderValue::from_static("1, 2, 3"));
}

async fn get_content_type(path: &Path) -> Result<String> {
    let mut buffer: Vec<u8> = vec![];
    fs::File::open(path)
        .await?
        .take(1024)
        .read_to_end(&mut buffer)
        .await?;
    let mime = mime_guess::from_path(path).first();
    let is_text = content_inspector::inspect(&buffer).is_text();
    let content_type = if is_text {
        let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
        detector.feed(&buffer, buffer.len() < 1024);
        let enc = detector.guess(None, chardetng::Utf8Detection::Allow);
        let charset = format!("; charset={}", enc.name());
        match mime {
            Some(m) => format!("{m}{charset}"),
            None => format!("text/plain{charset}"),
        }
    } else {
        match mime {
            Some(m) => m.to_string(),
            None => "application/octet-stream".into(),
        }
    };
    Ok(content_type)
}

pub(crate) fn parse_upload_offset(headers: &HeaderMap<HeaderValue>, size: u64) -> Result<Option<u64>> {
    let value = match headers.get("x-update-range") {
        Some(v) => v,
        None => return Ok(None),
    };
    let err = || anyhow!("Invalid X-Update-Range Header");
    let value = value.to_str().map_err(|_| err())?;
    if value == "append" {
        return Ok(Some(size));
    }
    // use the first range
    let ranges = parse_range(value, size).ok_or_else(err)?;
    let (start, _) = ranges.first().ok_or_else(err)?;
    Ok(Some(*start))
}

async fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];

    loop {
        let bytes_read = file.read(&mut buffer).await?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }

    let result = hasher.finalize();
    Ok(hex::encode(result))
}
