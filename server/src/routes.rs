//! HTTP 路由与保留命名空间的单一事实源。
//!
//! `/` 是用户文件空间（WebDAV 根）；服务端自有端点全部收在唯一保留根
//! `/.cld/` 下，二级命名空间固定为 `web / api / share / ext / health`。
//! 所有保留路径判断、对外 URL 生成（含 `path_prefix`）与前端基址注入都必须
//! 经过本模块，禁止在其它文件散落 `"/.cld/..."` 或旧 `__xxx__` 字面量。
//!
//! 设计约定（见 `docs/http-url-plan.md` §4.1）：
//! - 路由只匹配**精确小写** `.cld` 作为第一段（`split_reserved`）；
//! - 写入/启动检查按**大小写不敏感 + Windows 尾点/空格规范化**拒绝保留名
//!   （`is_reserved_root`），`.cld`、`.CLD`、`.cld.`、`.cld ` 均视为保留名；
//! - 子目录同名不受限（`/docs/.cld` 合法），只有顶层段被保留。

/// 保留根（顶层段）。
pub const ROOT: &str = ".cld";
/// 二级命名空间。
pub const SEG_WEB: &str = "web";
pub const SEG_API: &str = "api";
pub const SEG_SHARE: &str = "share";
pub const SEG_EXT: &str = "ext";
pub const SEG_HEALTH: &str = "health";
/// 客户端本机代理的保留根（独立 origin，不在服务端保留；客户端侧自行维护，这里仅登记）。
#[allow(dead_code)]
pub const CLIENT_ROOT: &str = "local";

/// 顶层段是否为保留根或其规范化变体（大小写不敏感，忽略尾点/尾空格）。
///
/// 用于写入拒绝、启动自检与列举过滤；也覆盖 Windows 会折叠到 `.cld` 的写法。
pub fn is_reserved_root(seg: &str) -> bool {
    let trimmed = seg.trim_end_matches(['.', ' ']);
    trimmed.eq_ignore_ascii_case(ROOT)
}

/// 相对路径（剥掉 `path_prefix`、无前导斜杠）的第一段是否为保留名。
pub fn is_reserved_rel(rel: &str) -> bool {
    rel.split('/').next().is_some_and(is_reserved_root)
}

/// 目录项是否应隐藏（仅顶层调用方使用：`is_hidden_root_entry` 只对顶层项生效）。
pub fn is_hidden_root_entry(name: &str) -> bool {
    is_reserved_root(name)
}

/// 拆分保留命名空间。`rel_path` 是剥掉 `path_prefix` 后、已规范化的相对路径
/// （无前导/尾随斜杠，如 `.cld/api/me`）。
///
/// 仅当第一段**精确等于** `.cld` 时命中，返回 `(二级命名空间, 剩余子路径)`；
/// `.cld` 自身返回 `("", "")`。大小写变体不命中（由调用方按非法路径拒绝）。
pub fn split_reserved(rel_path: &str) -> Option<(&str, &str)> {
    let (first, rest) = rel_path.split_once('/').unwrap_or((rel_path, ""));
    if first != ROOT {
        return None;
    }
    if rest.is_empty() {
        return Some(("", ""));
    }
    let (seg, sub) = rest.split_once('/').unwrap_or((rest, ""));
    Some((seg, sub))
}

/// 拼接对外 URL：`path` 为虚拟绝对路径（以 `/` 开头），统一带上 `path_prefix`。
pub fn public_url(path_prefix: &str, path: &str) -> String {
    let prefix = path_prefix.trim_matches('/');
    let p = path.trim_start_matches('/');
    if prefix.is_empty() {
        if p.is_empty() {
            "/".to_string()
        } else {
            format!("/{p}")
        }
    } else if p.is_empty() {
        format!("/{prefix}")
    } else {
        format!("/{prefix}/{p}")
    }
}

/// 站点根 URL（带尾斜杠），用于前端 hash 路由与根跳转。
pub fn root_url(path_prefix: &str) -> String {
    let prefix = path_prefix.trim_matches('/');
    if prefix.is_empty() {
        "/".to_string()
    } else {
        format!("/{prefix}/")
    }
}

/// `/.cld` 基址（带 `path_prefix`），注入前端 `window.__CLD_BASE__`。
pub fn base_url(path_prefix: &str) -> String {
    public_url(path_prefix, &format!("/{ROOT}"))
}

/// 剥掉 `path_prefix`（按段匹配，不是字符串前缀）。
///
/// 返回带前导斜杠的剩余路径；`/prefix` 自身返回 `/`；不匹配返回 `None`。
pub fn strip_path_prefix<'a>(path_prefix: &str, path: &'a str) -> Option<&'a str> {
    let prefix = path_prefix.trim_matches('/');
    if prefix.is_empty() {
        return Some(path);
    }
    let rest = path.strip_prefix(&format!("/{prefix}"))?;
    if rest.is_empty() {
        Some("/")
    } else if rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_root_matches_variants_only() {
        for name in [".cld", ".CLD", ".Cld", ".cld.", ".cld ", ".cld.. ", ".CLD. "] {
            assert!(is_reserved_root(name), "should reserve {name:?}");
        }
        for name in ["cld", ".cldx", "..cld", "x.cld", "", "web", "local"] {
            assert!(!is_reserved_root(name), "should not reserve {name:?}");
        }
        assert!(is_reserved_rel(".cld/api"));
        assert!(is_reserved_rel(".CLD"));
        assert!(!is_reserved_rel("docs/.cld"));
        assert!(!is_reserved_rel(""));
    }

    #[test]
    fn split_reserved_only_exact_lowercase() {
        assert_eq!(split_reserved(".cld"), Some(("", "")));
        assert_eq!(split_reserved(".cld/web/app.js"), Some(("web", "app.js")));
        assert_eq!(split_reserved(".cld/api"), Some(("api", "")));
        assert_eq!(
            split_reserved(".cld/share/tok/a/b"),
            Some(("share", "tok/a/b"))
        );
        assert_eq!(split_reserved(".CLD/api"), None);
        assert_eq!(split_reserved(".cld."), None);
        assert_eq!(split_reserved("docs/.cld"), None);
        assert_eq!(split_reserved(""), None);
        assert_eq!(split_reserved("a/b"), None);
    }

    #[test]
    fn public_url_applies_prefix() {
        assert_eq!(public_url("", "/.cld/api/me"), "/.cld/api/me");
        assert_eq!(public_url("", "/"), "/");
        assert_eq!(public_url("files", "/.cld/api/me"), "/files/.cld/api/me");
        assert_eq!(public_url("files/", "/.cld"), "/files/.cld");
        assert_eq!(public_url("files", "/"), "/files");
        assert_eq!(base_url(""), "/.cld");
        assert_eq!(base_url("files"), "/files/.cld");
        assert_eq!(root_url(""), "/");
        assert_eq!(root_url("files"), "/files/");
        assert_eq!(
            public_url("files", "/#/?path=/a"),
            "/files/#/?path=/a"
        );
    }

    #[test]
    fn strip_path_prefix_matches_segment() {
        assert_eq!(strip_path_prefix("", "/.cld/api"), Some("/.cld/api"));
        assert_eq!(strip_path_prefix("files", "/files/.cld/api"), Some("/.cld/api"));
        assert_eq!(strip_path_prefix("files", "/files"), Some("/"));
        assert_eq!(strip_path_prefix("files", "/files/"), Some("/"));
        assert_eq!(strip_path_prefix("files", "/files2/.cld"), None);
        assert_eq!(strip_path_prefix("files", "/.cld/api"), None);
    }
}
