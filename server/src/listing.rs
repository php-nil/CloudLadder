//! 目录项元数据、WebDAV `PROPFIND` 属性 XML 与可见性过滤。

use crate::auth::AccessPaths;
use crate::server::Server;
use crate::utils::{encode_uri, get_file_name, glob};

use anyhow::Result;
use chrono::{LocalResult, TimeZone, Utc};
use hyper::Method;
use std::fs::Metadata;
use std::path::{Component, Path};
use std::time::SystemTime;
use tokio::fs;
use xml::escape::escape_str_pcdata;

impl Server {
    /// Path components of `path` relative to the served root, used to resolve
    /// auth rules and filesystem aliases of configured names.
    fn relative_parts<'a>(&self, path: &'a Path) -> Vec<&'a str> {
        path.strip_prefix(&self.args.serve_path)
            .unwrap_or(Path::new(""))
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect()
    }

    pub(crate) async fn list_dir(
        &self,
        entry_path: &Path,
        base_path: &Path,
        access_paths: &AccessPaths,
        user: Option<&str>,
    ) -> Result<Vec<PathItem>> {
        let mut paths: Vec<PathItem> = vec![];
        if access_paths.perm().indexonly() {
            for name in access_paths.child_names() {
                let entry_path = entry_path.join(name);
                self.add_pathitem(&mut paths, base_path, &entry_path, user)
                    .await;
            }
        } else {
            let mut rd = fs::read_dir(entry_path).await?;
            while let Ok(Some(entry)) = rd.next_entry().await {
                let entry_path = entry.path();
                self.add_pathitem(&mut paths, base_path, &entry_path, user)
                    .await;
            }
        }
        Ok(paths)
    }

    async fn add_pathitem(
        &self,
        paths: &mut Vec<PathItem>,
        base_path: &Path,
        entry_path: &Path,
        user: Option<&str>,
    ) {
        let base_name = get_file_name(entry_path);
        // 原子写入的暂存文件不参与任何目录列举（无论是否被 open 句柄引用）。
        if crate::file_service::is_temp_file_name(base_name) {
            return;
        }
        // 顶层保留名不参与列举（正常磁盘上不存在，防御：运行期被外部写入也不可见）。
        if entry_path.parent() == Some(self.args.serve_path.as_path())
            && crate::routes::is_hidden_root_entry(base_name)
        {
            return;
        }
        if let Ok(Some(item)) = self.to_pathitem(entry_path, base_path).await {
            if is_hidden(&self.args.hidden, base_name, item.is_dir()) {
                return;
            }
            if self.entry_visible(entry_path, user).await {
                paths.push(item);
            }
        }
    }

    /// Whether a directory entry reached through a filesystem alias (symlink
    /// or parent component) has a readable canonical target. The request path
    /// itself was already authorized when the listing was entered.
    async fn entry_visible(&self, entry_path: &Path, user: Option<&str>) -> bool {
        if self.args.auth.has_rules() && self.path_resolves_elsewhere(entry_path).await {
            return self.path_can_access(entry_path, &Method::GET, user).await;
        }
        true
    }

    /// Whether `path` does not name its canonical target directly, for example
    /// because it is a symbolic link or a parent component is one.
    ///
    /// Dangling links do not canonicalize and are reported as aliases so the
    /// authorization check still runs for them.
    async fn path_resolves_elsewhere(&self, path: &Path) -> bool {
        match fs::canonicalize(path).await {
            Ok(canonical) => canonical != path,
            Err(_) => true,
        }
    }

    /// Whether `user` may perform `method` on `path`, accounting for the
    /// canonical target of any symbolic link on the way.
    async fn path_can_access(&self, path: &Path, method: &Method, user: Option<&str>) -> bool {
        let rel_path = self.relative_parts(path).join("/");
        self.args
            .auth
            .can_access(user, &rel_path, method, &self.args.serve_path)
            .await
    }

    pub(crate) async fn to_pathitem<P: AsRef<Path>>(&self, path: P, base_path: P) -> Result<Option<PathItem>> {
        let path = path.as_ref();
        let (meta, meta2) = tokio::join!(fs::metadata(&path), fs::symlink_metadata(&path));
        let (meta, meta2) = (meta?, meta2?);
        let is_symlink = meta2.is_symlink();
        if !self.args.external_symlinks && is_symlink && !self.is_root_contained(path).await {
            return Ok(None);
        }
        let is_dir = meta.is_dir();
        let path_type = match (is_symlink, is_dir) {
            (true, true) => PathType::SymlinkDir,
            (false, true) => PathType::Dir,
            (true, false) => PathType::SymlinkFile,
            (false, false) => PathType::File,
        };
        let mtime = match meta.modified().ok().or_else(|| meta.created().ok()) {
            Some(v) => to_timestamp(&v),
            None => 0,
        };
        let size = match path_type {
            PathType::File | PathType::SymlinkFile => meta.len(),
            PathType::Dir | PathType::SymlinkDir => 0,
        };
        let etag = match path_type {
            PathType::File | PathType::SymlinkFile => etag_from_metadata(&meta),
            PathType::Dir | PathType::SymlinkDir => None,
        };
        let rel_path = path.strip_prefix(base_path)?;
        if rel_path.to_str().is_none() {
            return Ok(None);
        }
        let name = normalize_path(rel_path);
        Ok(Some(PathItem {
            path_type,
            name,
            mtime,
            size,
            etag,
        }))
    }
}

#[derive(Debug)]
pub struct PathItem {
    pub path_type: PathType,
    pub name: String,
    pub mtime: u64,
    pub size: u64,
    pub etag: Option<String>,
}

impl PathItem {
    pub fn is_dir(&self) -> bool {
        self.path_type == PathType::Dir || self.path_type == PathType::SymlinkDir
    }

    pub fn to_dav_xml(&self, prefix: &str) -> String {
        let mtime = match Utc.timestamp_millis_opt(self.mtime as i64) {
            LocalResult::Single(v) => format!("{}", v.format("%a, %d %b %Y %H:%M:%S GMT")),
            _ => String::new(),
        };
        let mut href = encode_uri(&format!("{}{}", prefix, self.name));
        if self.is_dir() && !href.ends_with('/') {
            href.push('/');
        }
        let displayname = escape_str_pcdata(self.base_name());
        let etag = self
            .etag
            .as_deref()
            .map(|etag| format!("<D:getetag>{}</D:getetag>\n", escape_str_pcdata(etag)))
            .unwrap_or_default();
        match self.path_type {
            PathType::Dir | PathType::SymlinkDir => format!(
                r#"<D:response>
<D:href>{href}</D:href>
<D:propstat>
<D:prop>
<D:displayname>{displayname}</D:displayname>
<D:getlastmodified>{mtime}</D:getlastmodified>
<D:resourcetype><D:collection/></D:resourcetype>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
</D:response>"#
            ),
            PathType::File | PathType::SymlinkFile => format!(
                r#"<D:response>
<D:href>{href}</D:href>
<D:propstat>
<D:prop>
<D:displayname>{displayname}</D:displayname>
{etag}<D:getcontentlength>{}</D:getcontentlength>
<D:getlastmodified>{mtime}</D:getlastmodified>
<D:resourcetype></D:resourcetype>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
</D:response>"#,
                self.size
            ),
        }
    }

    pub fn base_name(&self) -> &str {
        self.name.split('/').next_back().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum PathType {
    Dir,
    SymlinkDir,
    File,
    SymlinkFile,
}

fn to_timestamp(time: &SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Build an ETag from file metadata without reading the file contents.
/// Nanosecond mtime and, on Unix, device/inode reduce collisions between files.
pub(crate) fn etag_from_metadata(meta: &Metadata) -> Option<String> {
    let mtime = meta.modified().ok()?;
    let timestamp = mtime
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let size = meta.len();

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(format!(
            r#""{timestamp}-{size}-{:x}-{:x}""#,
            meta.dev(),
            meta.ino()
        ))
    }

    #[cfg(not(unix))]
    {
        Some(format!(r#""{timestamp}-{size}""#))
    }
}

pub(crate) fn normalize_path<P: AsRef<Path>>(path: P) -> String {
    let path = path.as_ref().to_str().unwrap_or_default();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

pub(crate) fn is_hidden(hidden: &[String], file_name: &str, is_dir: bool) -> bool {
    hidden.iter().any(|v| {
        if is_dir {
            if let Some(x) = v.strip_suffix('/') {
                return glob(x, file_name);
            }
        }
        glob(v, file_name)
    })
}
