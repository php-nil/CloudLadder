//! 虚拟路径（`/` 分隔、以 `/` 开头的 POSIX 风格路径）辅助函数。

/// 上级目录；根目录与其自身返回 `/`。
pub fn parent_of(vpath: &str) -> &str {
    match vpath.rfind('/') {
        Some(0) => "/",
        Some(i) => &vpath[..i],
        None => "/",
    }
}

/// 末段名称（不含路径）。
pub fn basename_of(vpath: &str) -> &str {
    vpath.rsplit('/').next().unwrap_or("")
}
