//! M2 数据目录布局。
//!
//! 回收站、历史版本、上传会话等 M2 功能的数据统一放在 `data-dir`（默认取数据库
//! 同级的 `cld-data`），与共享目录物理隔离：不得位于 `serve-path` 内，共享目录
//! 也不得位于数据目录内（避免被 Web / WebDAV 公开下载或形成循环）。
use anyhow::{bail, Context, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// 未显式配置 `data-dir` 时，数据库同级目录下使用的默认子目录名。
pub const DEFAULT_DATA_DIR_NAME: &str = "cld-data";
pub const VERSIONS_SUBDIR: &str = "versions";
pub const RECYCLE_SUBDIR: &str = "recycle";
pub const UPLOADS_SUBDIR: &str = "uploads";
/// 历史版本内容对象库（schema v5，CAS）：`objects/<sha 前 2 位>/<sha256>`。
pub const OBJECTS_SUBDIR: &str = "objects";

/// 解析生效的数据目录：显式 `data-dir` 优先，否则取数据库所在目录下的 `cld-data`。
pub fn effective_data_dir(data_dir: Option<&Path>, db_path: Option<&Path>) -> PathBuf {
    if let Some(dir) = data_dir {
        return dir.to_path_buf();
    }
    let db = db_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("cld-server.db"));
    match db.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(DEFAULT_DATA_DIR_NAME),
        _ => PathBuf::from(DEFAULT_DATA_DIR_NAME),
    }
}

/// 把路径转为绝对路径并尽量规范化（目标不存在时规范化最近的已存在祖先）。
pub fn canonical_lenient(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut tail: Vec<OsString> = Vec::new();
    let mut cur: &Path = abs.as_path();
    loop {
        if let Ok(mut out) = std::fs::canonicalize(cur) {
            for seg in tail.iter().rev() {
                out.push(seg);
            }
            return out;
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => return abs,
        }
    }
}

/// 创建数据目录及 M2 子目录（versions / recycle / uploads / objects）。
/// 子目录由 FileService 按需写入（历史版本 / 回收站 / 分块上传分片 / 内容对象库）。
pub fn init_data_dirs(dir: &Path) -> Result<()> {
    let dirs = [
        dir.to_path_buf(),
        dir.join(VERSIONS_SUBDIR),
        dir.join(RECYCLE_SUBDIR),
        dir.join(UPLOADS_SUBDIR),
        dir.join(OBJECTS_SUBDIR),
    ];
    for d in dirs {
        std::fs::create_dir_all(&d)
            .with_context(|| format!("无法创建数据目录 {}", d.display()))?;
    }
    Ok(())
}

/// 校验数据目录与共享目录互不包含；不满足时返回面向运维的错误说明。
pub fn check_data_dir_isolated(serve_root: &Path, data_dir: &Path) -> Result<()> {
    let root = canonical_lenient(serve_root);
    let data = canonical_lenient(data_dir);
    if data.starts_with(&root) {
        bail!(
            "数据目录（data-dir）{} 位于共享目录 {} 内，会被 Web / WebDAV 公开下载（含回收站、历史版本等）。\n请把它移到共享目录之外（默认放在数据库同级的 cld-data）。",
            data.display(),
            root.display()
        );
    }
    if root.starts_with(&data) {
        bail!(
            "共享目录 {} 位于数据目录（data-dir）{} 内，共享内容可能与服务端数据混在一起。\n请让两者使用互不包含的目录。",
            root.display(),
            data.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cld-layout-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_data_dir_next_to_db() {
        assert_eq!(
            effective_data_dir(None, Some(Path::new("/srv/cld-server.db"))),
            PathBuf::from("/srv/cld-data")
        );
        assert_eq!(
            effective_data_dir(None, Some(Path::new("cld-server.db"))),
            PathBuf::from("cld-data")
        );
        assert_eq!(effective_data_dir(None, None), PathBuf::from("cld-data"));
    }

    #[test]
    fn explicit_data_dir_wins() {
        assert_eq!(
            effective_data_dir(Some(Path::new("/data/cld")), Some(Path::new("/srv/cld-server.db"))),
            PathBuf::from("/data/cld")
        );
    }

    #[test]
    fn data_dir_inside_share_is_rejected() {
        let tmp = temp_dir("inside");
        let share = tmp.join("share");
        std::fs::create_dir_all(&share).unwrap();
        let data = share.join("cld-data");
        let err = check_data_dir_isolated(&share, &data).unwrap_err().to_string();
        assert!(err.contains("位于共享目录"), "{err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn share_inside_data_dir_is_rejected() {
        let tmp = temp_dir("nested");
        let data = tmp.join("cld-data");
        let share = data.join("share");
        std::fs::create_dir_all(&share).unwrap();
        let err = check_data_dir_isolated(&share, &data).unwrap_err().to_string();
        assert!(err.contains("位于数据目录"), "{err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sibling_dirs_are_allowed() {
        let tmp = temp_dir("sibling");
        let share = tmp.join("share");
        let data = tmp.join("cld-data");
        std::fs::create_dir_all(&share).unwrap();
        check_data_dir_isolated(&share, &data).unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn init_creates_expected_subdirs() {
        let tmp = temp_dir("init");
        let data = tmp.join("cld-data");
        init_data_dirs(&data).unwrap();
        for sub in ["", VERSIONS_SUBDIR, RECYCLE_SUBDIR, UPLOADS_SUBDIR, OBJECTS_SUBDIR] {
            let p = if sub.is_empty() { data.clone() } else { data.join(sub) };
            assert!(p.is_dir(), "missing {}", p.display());
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
