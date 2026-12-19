//! 共享文件系统路径解析与越界防护。
//!
//! WebDAV 入口与 `/.cld/api/files/*` JSON 文件接口共用同一套解析规则：
//! 逐段按目录项真实名字匹配（Windows 下大小写不敏感回退）、拒绝 8.3 短名与
//! NTFS 数据流等别名、以及未开启 `external_symlinks` 时拒绝指向共享根之外的符号链接。
use crate::utils::{contains_ntfs_stream_syntax, is_valid_new_component, uses_windows_short_name};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use tokio::fs;

pub enum FsPathResolution {
    Found(PathBuf),
    Alias,
    Invalid,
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
    let mut check_path = path.to_path_buf();
    while fs::symlink_metadata(&check_path).await.is_err() {
        match check_path.parent() {
            Some(parent) => check_path = parent.to_path_buf(),
            None => return true,
        }
    }
    !is_root_contained(root, check_path.as_path()).await
}

/// 路径经规范化（canonicalize）后是否仍在共享根内；无法规范化时按越界处理。
pub async fn is_root_contained(root: &Path, path: &Path) -> bool {
    fs::canonicalize(path)
        .await
        .ok()
        .map(|v| v.starts_with(root))
        .unwrap_or_default()
}
