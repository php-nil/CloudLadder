//! 目录 zip 打包下载（`?zip`）与受限目录遍历流。
#![allow(clippy::too_many_arguments)]

use crate::auth::{AccessPaths, AuthHandle};
use crate::dav::set_content_disposition;
use crate::listing::{is_hidden, normalize_path};
use crate::server::{Response, Server, BUF_SIZE};
use crate::utils::{get_file_name, try_get_file_name, ArchivePathMapper};

use anyhow::{anyhow, Result};
use async_deflate_zip::{CompressionLevel, EntryOptions, ZipWriter};
use futures_util::{pin_mut, TryStreamExt};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use hyper::header::HeaderValue;
use hyper::Method;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::atomic::{self, AtomicBool};
use std::sync::Arc;
use tokio::fs;
use tokio::io::AsyncWrite;
use tokio_util::io::ReaderStream;
use walkdir::{DirEntry, WalkDir};

impl Server {
    pub(crate) async fn handle_zip_dir(
        &self,
        path: &Path,
        head_only: bool,
        user: Option<String>,
        access_paths: AccessPaths,
        res: &mut Response,
    ) -> Result<()> {
        let (mut writer, reader) = tokio::io::duplex(BUF_SIZE);
        let filename = try_get_file_name(path)?;
        set_content_disposition(res, false, &format!("{filename}.zip"))?;
        res.headers_mut()
            .insert("content-type", HeaderValue::from_static("application/zip"));
        if head_only {
            return Ok(());
        }
        let path = path.to_owned();
        let hidden = self.args.hidden.clone();
        let running = self.running.clone();
        let compression = self.args.compress.to_compression();
        let follow_symlinks = self.args.external_symlinks;
        let serve_path = self.args.serve_path.clone();
        let auth = self.args.auth.clone();
        tokio::spawn(async move {
            if let Err(e) = zip_dir(
                &mut writer,
                &path,
                access_paths,
                &hidden,
                compression,
                follow_symlinks,
                serve_path,
                auth,
                user,
                running,
            )
            .await
            {
                error!("Failed to zip {}, {e}", path.display());
            }
        });
        let reader_stream = ReaderStream::with_capacity(reader, BUF_SIZE);
        let stream_body = StreamBody::new(
            reader_stream
                .map_ok(Frame::data)
                .map_err(|err| anyhow!("{err}")),
        );
        let boxed_body = stream_body.boxed();
        *res.body_mut() = boxed_body;
        Ok(())
    }
}

async fn zip_dir<W: AsyncWrite + Unpin>(
    writer: &mut W,
    dir: &Path,
    access_paths: AccessPaths,
    hidden: &[String],
    compression: CompressionLevel,
    follow_symlinks: bool,
    serve_path: PathBuf,
    auth: AuthHandle,
    user: Option<String>,
    running: Arc<AtomicBool>,
) -> Result<()> {
    let hidden = Arc::new(hidden.to_vec());
    let entries = stream_dir_entries(
        access_paths,
        running,
        dir.to_path_buf(),
        hidden,
        follow_symlinks,
        serve_path,
        auth,
        user,
        move |x| {
            // Include both files and directories. Symbolic links are already
            // resolved by `follow_links`, so `file_type` reports the target's
            // type.
            x.path().symlink_metadata().is_ok() && {
                let file_type = x.file_type();
                file_type.is_file() || file_type.is_dir()
            }
        },
    );
    pin_mut!(entries);
    let mut zip = ZipWriter::new(&mut *writer).with_compression_level(compression);
    let mut names = ArchivePathMapper::new();
    while let Some(zip_path) = futures_util::StreamExt::next(&mut entries).await {
        let relative = match zip_path
            .strip_prefix(dir)
            .ok()
            .and_then(|v| v.to_str())
            .map(|v| v.replace(MAIN_SEPARATOR, "/"))
        {
            Some(v) => v,
            None => continue,
        };
        // Follow symlinks so that a symlinked entry records the permissions
        // and modification time of its target.
        let meta = match tokio::fs::metadata(&zip_path).await {
            Ok(v) => v,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        let filename = names.map_entry(&relative, is_dir);
        if filename.is_empty() {
            continue;
        }
        if is_dir {
            let options = EntryOptions::from_path_following(&zip_path).await?;
            zip.add_directory(&filename, &options).await?;
        } else {
            zip.add_file(&filename, &zip_path).await?;
        }
    }
    zip.finish().await?;
    Ok(())
}

fn stream_dir_entries<F>(
    access_paths: AccessPaths,
    running: Arc<AtomicBool>,
    path: PathBuf,
    hidden: Arc<Vec<String>>,
    follow_symlinks: bool,
    serve_path: PathBuf,
    auth: AuthHandle,
    user: Option<String>,
    include_entry: F,
) -> impl futures_util::Stream<Item = PathBuf>
where
    F: Fn(&DirEntry) -> bool,
{
    async_stream::stream! {
        for dir in access_paths.entry_paths(&path) {
            let mut it = WalkDir::new(&dir).follow_links(true).into_iter();
            it.next();
            while let Some(entry) = it.next() {
                if !running.load(atomic::Ordering::SeqCst) {
                    break;
                }
                let entry = match entry {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let entry_path = entry.path();
                let base_name = get_file_name(entry_path);
                let is_dir = entry.file_type().is_dir();
                // 顶层保留名不参与根目录打包（正常磁盘上不存在，防御性过滤）。
                if entry.depth() == 1 && crate::routes::is_hidden_root_entry(base_name) {
                    if is_dir {
                        it.skip_current_dir();
                    }
                    continue;
                }
                if entry.file_name().to_str().is_none() {
                    if is_dir {
                        it.skip_current_dir();
                    }
                    continue;
                }
                if is_hidden(&hidden, base_name, is_dir) {
                    if is_dir {
                        it.skip_current_dir();
                    }
                    continue;
                }

                if !follow_symlinks
                    && !fs::canonicalize(entry_path)
                        .await
                        .ok()
                        .map(|v| v.starts_with(&serve_path))
                        .unwrap_or_default()
                {
                    // We walked outside the server's root. This could only have
                    // happened if we followed a symlink, and hence we only allow it
                    // if external symlinks are enabled, otherwise we skip this entry.
                    if is_dir {
                        it.skip_current_dir();
                    }
                    continue;
                }

                // Check every entry, not only links: a junction or another
                // filesystem alias may not report as a symlink, and a link below a
                // symlinked directory changes the target of paths that are not
                // links themselves. Without this, an archive or search could read
                // through the alias and bypass path rules.
                if auth.has_rules() {
                    let Some(rel_path) = entry_path
                        .strip_prefix(&serve_path)
                        .ok()
                        .and_then(|v| v.to_str())
                        .map(normalize_path)
                    else {
                        if is_dir {
                            it.skip_current_dir();
                        }
                        continue;
                    };
                    if !auth
                        .can_access(user.as_deref(), &rel_path, &Method::GET, &serve_path)
                        .await
                    {
                        if is_dir {
                            it.skip_current_dir();
                        }
                        continue;
                    }
                }

                if !include_entry(&entry) {
                    continue;
                }
                yield entry_path.to_path_buf();
            }
        }
    }
}
