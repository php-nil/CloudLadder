//! 共享文件系统路径解析与越界防护。
//!
//! WebDAV 入口与 `/.cld/api/files/*` JSON 文件接口共用同一套解析规则：
//! 逐段按目录项真实名字匹配（Windows 下大小写不敏感回退）、拒绝 8.3 短名与
//! NTFS 数据流等别名、以及未开启 `external_symlinks` 时拒绝指向共享根之外的符号链接。
//! 鉴权侧的路径身份解析（符号链接展开、大小写折叠探测、别名判定）也归本模块，
//! 保证"请求路径 -> 磁盘真实身份"只有一套事实源。
use crate::utils::{contains_ntfs_stream_syntax, is_valid_new_component, uses_windows_short_name};
use lazy_static::lazy_static;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use tokio::fs;

pub enum FsPathResolution {
    Found(PathBuf),
    Alias,
    Invalid,
}

/// 原子写入临时文件前缀（保留名，不参与目录列举，拒绝通过请求路径访问/创建）。
pub const TEMP_FILE_PREFIX: &str = ".cld-tmp-";

/// 是否为内部临时文件名（目录列举时隐藏，请求路径拒绝）。
pub fn is_temp_file_name(name: &str) -> bool {
    name.starts_with(TEMP_FILE_PREFIX)
}

/// 单个路径分量是否允许出现在请求路径中：拒绝 NTFS 数据流语法；
/// Windows 下还要求它是可创建/寻址的合法名字（无保留名、无尾部点空格等）。
pub fn is_valid_request_component(part: &str) -> bool {
    if contains_ntfs_stream_syntax(part) {
        return false;
    }
    if cfg!(windows) && !is_valid_new_component(part) {
        return false;
    }
    true
}

/// 已解码的单个请求路径分量是否合法：拒绝空段、`.`/`..`、路径分隔符、反斜杠、
/// NUL 与平台非法分量（NTFS 数据流、Windows 保留名/尾点空格等）。
/// WebDAV、API 与分享路由的分段校验共用本函数。
pub fn is_valid_request_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains(['/', '\\', '\0'])
        && is_valid_request_component(seg)
}

/// 请求路径是否使用了 Windows 8.3 短名别名。
pub async fn uses_short_name_alias(root: &Path, relative: &str) -> bool {
    uses_windows_short_name(root, relative).await
}

/// Resolve a relative request path against the filesystem by matching each
/// existing component exactly against its parent directory's entries.
///
/// Operating system path lookup folds case, strips trailing dots/spaces,
/// expands 8.3 names, interprets `:` streams and normalizes Unicode. Those
/// aliases must never decide which authorization rule applies. Matching
/// the real directory entry name first means an alias spelling is rejected
/// instead of silently resolved. Missing tail components are kept for
/// creation (upload/MKCOL/MOVE/COPY), after validating that creating such a
/// name cannot be rewritten into another entry by the platform.
pub async fn resolve_fs_path(root: &Path, relative: &str) -> FsPathResolution {
    let mut path = root.to_path_buf();
    if relative.is_empty() {
        return FsPathResolution::Found(path);
    }
    for part in relative.split('/') {
        if part.is_empty() {
            continue;
        }
        let mut exact_name: Option<OsString> = None;
        // Windows 文件系统大小写不敏感，客户端（Explorer / WinFsp / Office）经常以
        // 与磁盘上不同的大小写访问同一文件；这里回退到大小写不敏感匹配并返回真实
        // 目录项名。授权仍由 guard_with_target 对请求路径与 canonical 目标双重校验。
        let mut ci_name: Option<OsString> = None;
        if let Ok(mut entries) = fs::read_dir(&path).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name();
                if name.as_os_str() == std::ffi::OsStr::new(part) {
                    exact_name = Some(name);
                    break;
                }
                if cfg!(windows) && ci_name.is_none() {
                    if let Some(name_str) = name.to_str() {
                        if name_str.to_lowercase() == part.to_lowercase() {
                            ci_name = Some(name);
                        }
                    }
                }
            }
        }
        if let Some(name) = exact_name.or(ci_name) {
            path.push(name);
            continue;
        }
        if !is_valid_new_component(part) {
            return FsPathResolution::Invalid;
        }
        let candidate = path.join(part);
        if fs::symlink_metadata(&candidate).await.is_ok() {
            return FsPathResolution::Alias;
        }
        path.push(part);
    }
    FsPathResolution::Found(path)
}

/// 路径的最近已存在祖先经规范化后是否越出共享根。
/// 返回 `true` 表示已越界（未开启 `external_symlinks` 时应拒绝）；路径不存在时逐级向上查找。
pub async fn guard_root_contained(root: &Path, external_symlinks: bool, path: &Path) -> bool {
    if external_symlinks {
        return false;
    }
    !is_within_root(root, path).await
}

/// `candidate`（或其最近已存在祖先）经规范化后是否仍在 `root` 内；
/// `root` 与候选路径都先 canonicalize，任一失败按越界处理。
///
/// 这是仓库内唯一的目录包含判断实现：WebDAV / API 的共享根越界防护与
/// 分享根（share root）越界防护共用。分享根边界由分享者定义，独立于
/// `external_symlinks`，调用方自行决定是否短路。
pub async fn is_within_root(root: &Path, candidate: &Path) -> bool {
    let Ok(root_canon) = fs::canonicalize(root).await else {
        return false;
    };
    let mut cur = candidate.to_path_buf();
    loop {
        if let Ok(c) = fs::canonicalize(&cur).await {
            return c.starts_with(&root_canon);
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p.to_path_buf(),
            _ => return false,
        }
    }
}

/// 路径经规范化后是否仍在共享根内；无法规范化时按越界处理。
/// （共享根启动时已 canonicalize，仅为历史调用形态保留。）
pub async fn is_root_contained(root: &Path, path: &Path) -> bool {
    is_within_root(root, path).await
}

// ---------------- 路径身份解析（鉴权用） ----------------

/// Where a request path resolves to after following symbolic links.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ResolvedTarget {
    /// The target is inside the served root, as a `/`-separated relative path.
    Inside(String),
    /// The target is outside the served root, where no path rule applies.
    Outside,
    /// The target cannot be resolved, for example because of a link loop, a
    /// dangling intermediate component, or invalid components.
    Unresolved,
}

/// Resolve `path` (relative to `root`) to its canonical target.
///
/// Missing paths are resolved through their nearest existing ancestor so that
/// uploads and directory creation are checked against the directory they will
/// actually land in. A dangling final symlink is resolved through its link
/// text, since creating a file through it writes to the link target.
pub(crate) async fn resolve_target_rel(path: &str, root: &Path) -> ResolvedTarget {
    let path = path.trim_matches('/');
    if path.is_empty() {
        return ResolvedTarget::Inside(String::new());
    }
    if Path::new(path)
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return ResolvedTarget::Unresolved;
    }
    let abs = root.join(path);
    if let Ok(target) = tokio::fs::canonicalize(&abs).await {
        return match target.strip_prefix(root) {
            Ok(rel) => match path_to_rel(rel) {
                Some(rel) => ResolvedTarget::Inside(rel),
                None => ResolvedTarget::Unresolved,
            },
            Err(_) => ResolvedTarget::Outside,
        };
    }

    // `canonicalize` fails for a dangling final symlink. Resolve its text
    // against the canonical parent directory so that `..` and any further
    // links in the text are resolved by the filesystem, not lexically.
    if let Ok(meta) = tokio::fs::symlink_metadata(&abs).await {
        if meta.is_symlink() {
            let link = match tokio::fs::read_link(&abs).await {
                Ok(link) => link,
                Err(_) => return ResolvedTarget::Unresolved,
            };
            let parent = match abs.parent() {
                Some(parent) => parent,
                None => return ResolvedTarget::Unresolved,
            };
            let parent = match tokio::fs::canonicalize(parent).await {
                Ok(parent) => parent,
                Err(_) => return ResolvedTarget::Unresolved,
            };
            return resolve_missing_rel(&parent.join(link), root).await;
        }
    }

    resolve_missing_rel(&abs, root).await
}

/// Whether the final component of `path` is itself a symbolic link.
///
/// Unlike [`resolve_target_rel`], this deliberately does not follow the final
/// component: a delete or move of a link acts on the link entry, while a path
/// whose intermediate components contain a link still names the real target.
pub(crate) async fn is_symlink_entry(path: &str, root: &Path) -> bool {
    tokio::fs::symlink_metadata(root.join(path.trim_matches('/')))
        .await
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// Resolve an absolute path whose tail may not exist yet.
///
/// The nearest existing ancestor is canonicalized so that every symlink in the
/// existing prefix is honored, then the missing components are appended. The
/// input is deliberately not normalized lexically: `..` components must be
/// resolved by the filesystem, after any preceding symlinks have been followed.
async fn resolve_missing_rel(abs: &Path, root: &Path) -> ResolvedTarget {
    let mut ancestor = abs;
    let mut missing: Vec<&std::ffi::OsStr> = vec![];
    while tokio::fs::symlink_metadata(ancestor).await.is_err() {
        let name = match ancestor.file_name() {
            Some(name) => name,
            None => return ResolvedTarget::Unresolved,
        };
        missing.push(name);
        ancestor = match ancestor.parent() {
            Some(parent) => parent,
            None => return ResolvedTarget::Unresolved,
        };
    }
    let canonical = match tokio::fs::canonicalize(ancestor).await {
        Ok(canonical) => canonical,
        Err(_) => return ResolvedTarget::Unresolved,
    };
    let mut target = match canonical.strip_prefix(root) {
        Ok(target) => target.to_path_buf(),
        Err(_) => return ResolvedTarget::Outside,
    };
    for name in missing.into_iter().rev() {
        target.push(name);
    }
    match path_to_rel(&target) {
        Some(rel) => ResolvedTarget::Inside(rel),
        None => ResolvedTarget::Unresolved,
    }
}

fn path_to_rel(path: &Path) -> Option<String> {
    let mut parts = vec![];
    for component in path.components() {
        if let Component::Normal(name) = component {
            parts.push(name.to_str()?.to_string());
        }
    }
    Some(parts.join("/"))
}

/// Resolve the on-disk identity of `root/<prefix...>/<name>`.
pub(crate) async fn path_identity(root: &Path, prefix: &[&str], name: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for part in prefix {
        path.push(part);
    }
    path.push(name);
    tokio::fs::canonicalize(path).await.ok()
}

/// Whether the filesystem containing `root` folds ASCII case. This is only
/// used to protect not-yet-existing names; existing aliases are resolved by
/// object identity. Windows is always treated as folding.
pub(crate) fn fs_folds_case(root: &Path) -> bool {
    if cfg!(windows) {
        return true;
    }
    lazy_static! {
        static ref FOLD_CACHE: Mutex<HashMap<PathBuf, bool>> = Mutex::new(HashMap::new());
    }
    if let Ok(cache) = FOLD_CACHE.lock() {
        if let Some(value) = cache.get(root) {
            return *value;
        }
    }
    let folded = probe_case_fold(root);
    if let Ok(mut cache) = FOLD_CACHE.lock() {
        cache.insert(root.to_path_buf(), folded);
    }
    folded
}

fn probe_case_fold(root: &Path) -> bool {
    let Some(name) = root.file_name().and_then(|v| v.to_str()) else {
        return false;
    };
    let Some(parent) = root.parent() else {
        return false;
    };
    let mut toggled = String::with_capacity(name.len());
    let mut changed = false;
    for c in name.chars() {
        if !changed && c.is_ascii_alphabetic() {
            toggled.push(if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            });
            changed = true;
        } else {
            toggled.push(c);
        }
    }
    if !changed {
        return false;
    }
    let candidate = parent.join(toggled);
    match (
        std::fs::canonicalize(root),
        std::fs::canonicalize(candidate),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Whether `name` could be a filesystem alias of the configured child `key`.
pub(crate) fn could_alias(name: &str, key: &str) -> bool {
    if !is_plain_name(name) || !is_plain_name(key) {
        return true;
    }
    name.eq_ignore_ascii_case(key)
}

fn is_plain_name(name: &str) -> bool {
    name.is_ascii()
        && !name.contains(':')
        && !name.contains('~')
        && !name.ends_with('.')
        && !name.ends_with(' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn test_resolve_target_rel() {
        use assert_fs::prelude::*;
        use std::os::unix::fs::symlink;

        let dir = assert_fs::TempDir::new().unwrap();
        dir.child("public/locked/secret.txt")
            .write_str("x")
            .unwrap();
        dir.child("private/secret.txt").write_str("x").unwrap();
        dir.child("deep/inner").create_dir_all().unwrap();
        let outside = assert_fs::TempDir::new().unwrap();
        outside.child("secret.txt").write_str("x").unwrap();
        symlink("locked", dir.path().join("public/linkdir")).unwrap();
        symlink("locked/secret.txt", dir.path().join("public/linkfile")).unwrap();
        symlink("locked/notyet.txt", dir.path().join("public/dangling")).unwrap();
        symlink("../private/secret.txt", dir.path().join("public/inside")).unwrap();
        symlink(outside.path(), dir.path().join("public/escape")).unwrap();
        // A dangling link whose target text traverses another link must resolve
        // through that link instead of falling back to the link text.
        symlink("../private", dir.path().join("public/aliasdir")).unwrap();
        symlink(
            "aliasdir/notyet.txt",
            dir.path().join("public/deep-dangling"),
        )
        .unwrap();
        symlink(
            "escape/notyet.txt",
            dir.path().join("public/escape-dangling"),
        )
        .unwrap();
        // `..` after a link is resolved against the link's target, not against
        // the link text.
        symlink("../deep/inner", dir.path().join("public/to-deep")).unwrap();
        symlink(
            "to-deep/../missing.txt",
            dir.path().join("public/dotdot-dangling"),
        )
        .unwrap();
        // A link loop cannot be resolved and must not be authorized.
        symlink("loop-b", dir.path().join("public/loop-a")).unwrap();
        symlink("loop-a", dir.path().join("public/loop-b")).unwrap();
        let root = tokio::fs::canonicalize(dir.path()).await.unwrap();

        let cases = [
            (
                "public/linkdir",
                ResolvedTarget::Inside("public/locked".into()),
            ),
            (
                "public/linkfile",
                ResolvedTarget::Inside("public/locked/secret.txt".into()),
            ),
            (
                "public/dangling",
                ResolvedTarget::Inside("public/locked/notyet.txt".into()),
            ),
            (
                "public/deep-dangling",
                ResolvedTarget::Inside("private/notyet.txt".into()),
            ),
            (
                "public/dotdot-dangling",
                ResolvedTarget::Inside("deep/missing.txt".into()),
            ),
            ("public/escape-dangling", ResolvedTarget::Outside),
            (
                "public/inside",
                ResolvedTarget::Inside("private/secret.txt".into()),
            ),
            (
                "public/new.txt",
                ResolvedTarget::Inside("public/new.txt".into()),
            ),
            (
                "public/missing/deep.txt",
                ResolvedTarget::Inside("public/missing/deep.txt".into()),
            ),
            ("public/escape", ResolvedTarget::Outside),
            ("public/loop-a", ResolvedTarget::Unresolved),
        ];
        for (path, expected) in cases {
            assert_eq!(resolve_target_rel(path, &root).await, expected, "{path}");
        }
    }

    #[test]
    fn test_could_alias() {
        // case variants and alias-shaped names need the filesystem to decide
        assert!(could_alias("TEST.TXT", "test.txt"));
        assert!(could_alias("Dir1", "dir1"));
        assert!(could_alias("test.txt::$DATA", "test.txt"));
        assert!(could_alias("test.txt.", "test.txt"));
        assert!(could_alias("test.txt ", "test.txt"));
        assert!(could_alias("SUPERS~1", "supersecretstorage"));
        assert!(could_alias("supersecretstorage", "SUPERS~1"));
        assert!(could_alias("café", "cafe\u{301}"));
        // plain ASCII names that differ by more than case never alias
        assert!(!could_alias("other.txt", "test.txt"));
        assert!(!could_alias("test.txt.bak", "test.txt"));
    }
}
