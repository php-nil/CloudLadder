//! 纯工具函数：远端路径规范化、容量解析、文件指纹与时间/容量格式化。
//! 不依赖网络与配置，便于跨平台单元测试。

use anyhow::{bail, Result};
use std::path::Path;
use std::time::UNIX_EPOCH;

/// 顶层保留名判定（与服务端 `routes::is_reserved_root` 一致：大小写不敏感，忽略尾点/尾空格）。
pub fn is_reserved_root(seg: &str) -> bool {
    seg.trim_end_matches(['.', ' ']).eq_ignore_ascii_case(".cld")
}

/// 把用户输入的远端路径规范化为以 `/` 开头的虚拟绝对路径；根目录为 `/`。
///
/// 规则与服务端 `norm_rel` 对齐：折叠重复 `/`、拒绝 `.` / `..` / 反斜杠 / NUL，
/// 并拒绝顶层保留名 `.cld`（含大小写与尾点/空格变体）。不访问网络。
pub fn normalize_remote(input: &str) -> Result<String> {
    let raw = input.trim();
    let trimmed = raw.trim_matches('/');
    if trimmed.is_empty() {
        return Ok("/".to_string());
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." || seg.contains('\\') || seg.contains('\0') {
            bail!("远端路径不合法: {input}");
        }
        if parts.is_empty() && is_reserved_root(seg) {
            bail!("路径使用了保留名 .cld: {input}");
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

/// 远端路径的父目录（根目录的父目录仍是 `/`）。
pub fn remote_parent(path: &str) -> String {
    let norm = path.trim_end_matches('/');
    match norm.rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) if parent.is_empty() => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

/// 远端路径的最后一段文件名；根目录返回 `None`。
pub fn remote_basename(path: &str) -> Option<&str> {
    let norm = path.trim_end_matches('/');
    if norm.is_empty() {
        return None;
    }
    norm.rsplit('/').next().filter(|s| !s.is_empty())
}

/// 若 `path` 位于根 `root` 之下，返回相对 `root` 的路径（根自身返回 `Some("")`）。
/// 按路径段匹配，避免 `/docs` 误匹配 `/docs2`。
pub fn rel_under(path: &str, root: &str) -> Option<String> {
    if root == "/" {
        if !path.starts_with('/') {
            return None;
        }
        Some(path.trim_start_matches('/').to_string())
    } else if path == root {
        Some(String::new())
    } else if let Some(rest) = path.strip_prefix(root) {
        rest.strip_prefix('/').map(|s| s.to_string())
    } else {
        None
    }
}

/// 把相对路径拼回远端绝对路径。
pub fn join_remote(root: &str, rel: &str) -> String {
    let rel = rel.trim_matches('/');
    if root == "/" {
        if rel.is_empty() {
            "/".to_string()
        } else {
            format!("/{rel}")
        }
    } else if rel.is_empty() {
        root.to_string()
    } else {
        format!("{root}/{rel}")
    }
}

/// 解析容量大小：支持 `b/k/kb/kib/m/mb/mib/g/gb/gib/t/tb/tib`，纯数字按字节。
pub fn parse_size(input: &str) -> Result<u64> {
    let value = input.trim();
    if value.is_empty() {
        bail!("容量不能为空");
    }
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        bail!("无效的容量 `{value}`，示例：8m / 65536 / 64k");
    }
    let num: u64 = value[..i]
        .parse()
        .map_err(|_| anyhow::anyhow!("无效的容量 `{value}`"))?;
    let unit = value[i..].to_ascii_lowercase();
    let factor: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024 * 1024 * 1024 * 1024,
        _ => bail!("无效的容量单位 `{unit}`（支持 b/k/m/g/t）"),
    };
    num.checked_mul(factor)
        .ok_or_else(|| anyhow::anyhow!("容量过大 `{value}`"))
}

/// 与 Web 端一致的人类可读容量格式。
pub fn format_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", n as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

/// 本地文件指纹：规范路径 + 大小 + 修改时间（纳秒），用于判断能否续传。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFingerprint {
    pub path: String,
    pub size: u64,
    pub mtime_ns: u64,
}

pub fn fingerprint_file(path: &Path) -> Result<LocalFingerprint> {
    let meta = std::fs::metadata(path).map_err(|e| anyhow::anyhow!("读取本地文件失败 {}: {e}", path.display()))?;
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    Ok(LocalFingerprint {
        path: canonical.to_string_lossy().to_string(),
        size: meta.len(),
        mtime_ns,
    })
}

/// 服务端地址规范化：去掉尾斜杠，只接受 http/https，不允许 query/fragment。
pub fn normalize_base(input: &str) -> Result<String> {
    let raw = input.trim();
    if raw.is_empty() {
        bail!("服务端地址不能为空");
    }
    let lower = raw.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        bail!("服务端地址必须以 http:// 或 https:// 开头: {input}");
    }
    if raw.contains('?') || raw.contains('#') {
        bail!("服务端地址不能包含查询串或片段: {input}");
    }
    let base = raw.trim_end_matches('/').to_string();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or("");
    if rest.is_empty() || rest.starts_with('/') {
        bail!("服务端地址缺少主机名: {input}");
    }
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_remote_cases() {
        assert_eq!(normalize_remote("/").unwrap(), "/");
        assert_eq!(normalize_remote("").unwrap(), "/");
        assert_eq!(normalize_remote("a/b").unwrap(), "/a/b");
        assert_eq!(normalize_remote("//a//b/").unwrap(), "/a/b");
        assert_eq!(normalize_remote("/文档/报告 2026.txt").unwrap(), "/文档/报告 2026.txt");
        for bad in ["a/../b", "./a", "a\\b", "/.cld/api", "/.CLD", "/.cld.", "/.cld /x"] {
            assert!(normalize_remote(bad).is_err(), "should reject {bad:?}");
        }
        // 子目录下的 .cld 是合法普通目录名
        assert_eq!(normalize_remote("/docs/.cld").unwrap(), "/docs/.cld");
    }

    #[test]
    fn parent_basename_join() {
        assert_eq!(remote_parent("/a/b/c.txt"), "/a/b");
        assert_eq!(remote_parent("/a"), "/");
        assert_eq!(remote_parent("/"), "/");
        assert_eq!(remote_basename("/a/b.txt"), Some("b.txt"));
        assert_eq!(remote_basename("/"), None);
        assert_eq!(join_remote("/", "a/b"), "/a/b");
        assert_eq!(join_remote("/docs", "a/b"), "/docs/a/b");
        assert_eq!(join_remote("/docs", ""), "/docs");
    }

    #[test]
    fn rel_under_segment_aware() {
        assert_eq!(rel_under("/docs/a.txt", "/docs").as_deref(), Some("a.txt"));
        assert_eq!(rel_under("/docs", "/docs").as_deref(), Some(""));
        assert_eq!(rel_under("/docs2/a.txt", "/docs"), None);
        assert_eq!(rel_under("/a.txt", "/").as_deref(), Some("a.txt"));
        assert_eq!(rel_under("/", "/").as_deref(), Some(""));
    }

    #[test]
    fn parse_size_cases() {
        assert_eq!(parse_size("65536").unwrap(), 65536);
        assert_eq!(parse_size("64k").unwrap(), 64 * 1024);
        assert_eq!(parse_size("8M").unwrap(), 8 * 1024 * 1024);
        assert_eq!(parse_size("1g").unwrap(), 1024 * 1024 * 1024);
        assert!(parse_size("").is_err());
        assert!(parse_size("12x").is_err());
        assert!(parse_size("-1").is_err());
    }

    #[test]
    fn format_size_cases() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn normalize_base_cases() {
        assert_eq!(normalize_base("http://127.0.0.1:5000/").unwrap(), "http://127.0.0.1:5000");
        assert_eq!(normalize_base("https://host/files/").unwrap(), "https://host/files");
        for bad in ["", "ftp://host", "http://", "http:///x", "http://h?x=1", "http://h#a"] {
            assert!(normalize_base(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn reserved_root_variants() {
        for s in [".cld", ".CLD", ".cld.", ".cld "] {
            assert!(is_reserved_root(s));
        }
        for s in ["cld", "docs/.cld", "x.cld"] {
            assert!(!is_reserved_root(s));
        }
    }
}
