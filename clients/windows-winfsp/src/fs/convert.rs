//! WinFsp 路径/时间/FileInfo 转换辅助（无网络、无缓存状态，可独立单测）。

use crate::webdav::DavEntry;
use std::time::{SystemTime, UNIX_EPOCH};
use winfsp_wrs::{
    FileAttributes, FileInfo, U16CStr, NTSTATUS, STATUS_OBJECT_NAME_INVALID,
};

pub(super) const ALLOC_UNIT: u64 = 4096;
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;

pub(super) fn u16_to_string(s: &U16CStr) -> String {
    String::from_utf16_lossy(s.as_slice())
}

/// WinFsp 路径（`\dir\file.txt` / `\`）→ 服务端虚拟路径（`/dir/file.txt` / `/`）。
pub(super) fn to_vpath(file_name: &U16CStr) -> Result<String, NTSTATUS> {
    let raw = u16_to_string(file_name);
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split(['\\', '/']) {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." || seg.contains('\0') {
            return Err(STATUS_OBJECT_NAME_INVALID);
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

pub(super) fn join_vpath(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

pub(super) fn now_filetime() -> u64 {
    systemtime_to_filetime(SystemTime::now())
}

pub(super) fn systemtime_to_filetime(t: SystemTime) -> u64 {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    d.as_secs() * 10_000_000 + (d.subsec_nanos() as u64) / 100 + FILETIME_UNIX_EPOCH
}

pub(super) fn align_up(size: u64) -> u64 {
    if size == 0 {
        0
    } else {
        size.div_ceil(ALLOC_UNIT) * ALLOC_UNIT
    }
}

/// 路径 → 64 位 FNV-1a 哈希，作为稳定的文件索引号。
fn path_index(vpath: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in vpath.to_lowercase().as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

pub(super) fn entry_to_info(e: &DavEntry, vpath: &str) -> FileInfo {
    let ft = e.mtime.map(systemtime_to_filetime).unwrap_or_else(now_filetime);
    let size = if e.is_dir { 0 } else { e.size };
    let mut fi = FileInfo::default();
    fi.set_file_attributes(if e.is_dir {
        FileAttributes::DIRECTORY
    } else {
        FileAttributes::ARCHIVE
    })
    .set_time(ft)
    .set_file_size(size)
    .set_allocation_size(if e.is_dir { 0 } else { align_up(size) })
    .set_index_number(path_index(vpath))
    .set_hard_links(1);
    fi
}

pub(super) fn dir_info_stub(vpath: &str) -> FileInfo {
    let mut fi = FileInfo::default();
    fi.set_file_attributes(FileAttributes::DIRECTORY)
        .set_time(now_filetime())
        .set_file_size(0)
        .set_allocation_size(0)
        .set_index_number(path_index(vpath))
        .set_hard_links(1);
    fi
}

#[cfg(test)]
mod tests {
    use super::*;
    use winfsp_wrs::U16CString;

    #[test]
    fn to_vpath_normalizes_separators_and_root() {
        let root = U16CString::from_str("\\").unwrap();
        assert_eq!(to_vpath(root.as_ucstr()).unwrap(), "/");
        let nested = U16CString::from_str("\\dir\\sub\\file.txt").unwrap();
        assert_eq!(to_vpath(nested.as_ucstr()).unwrap(), "/dir/sub/file.txt");
        let mixed = U16CString::from_str("/a//b/").unwrap();
        assert_eq!(to_vpath(mixed.as_ucstr()).unwrap(), "/a/b");
    }

    #[test]
    fn to_vpath_rejects_dot_segments() {
        for raw in ["\\a\\..\\b", "\\a\\.\\b"] {
            let s = U16CString::from_str(raw).unwrap();
            assert_eq!(to_vpath(s.as_ucstr()), Err(STATUS_OBJECT_NAME_INVALID));
        }
    }

    #[test]
    fn join_vpath_and_align_up() {
        assert_eq!(join_vpath("/", "a.txt"), "/a.txt");
        assert_eq!(join_vpath("/dir", "a.txt"), "/dir/a.txt");
        assert_eq!(align_up(0), 0);
        assert_eq!(align_up(1), 4096);
        assert_eq!(align_up(4096), 4096);
        assert_eq!(align_up(4097), 8192);
    }
}
