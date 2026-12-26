//! 基于 WinFsp 的共享盘文件系统（M1 + M3 块级缓存）：
//! 用标准 WebDAV + `/.cld/api/uploads` 对接 cld-server，实现资源管理器可用的基本文件操作：
//! 列目录 / 读 / 写 / 建目录 / 改名 / 删除 / 卷信息（可挂载为盘符或目录挂载点）。
//!
//! 模块边界：
//! - [`convert`]：WinFsp 路径/时间/FileInfo 转换辅助（无网络、无缓存状态，可单测）；
//! - [`block`]：块级文件工作副本（1 MiB 块、本地 spool 脏块、可单测）；
//! - [`core`]：WebDAV 对接、元数据/块缓存协调与写回上传；
//! - [`handle`]：打开文件/目录的句柄状态与读写/写回操作；
//! - [`winfsp`]：WinFsp 回调适配与挂载入口。
//!
//! 读写与写回策略：
//! - 元数据（stat/list）走短 TTL 缓存，文件内容按 1 MiB 块经 HTTP Range GET 懒加载
//!   并进入共享块 LRU 缓存；不再在打开时整文件读入内存；
//! - 写入先落到本地 spool 临时文件（`%LOCALAPPDATA%\cld\tmp`）并标记脏块，
//!   关闭（cleanup）时写回：≤ 8 MiB 单次原子 `PUT`，> 8 MiB 走 `/.cld/api/uploads` 分块会话；
//! - 本客户端变更（PUT/分块上传/MKCOL/DELETE/MOVE）成功后立即失效相关缓存条目；
//! - 所有网络调用在 WinFsp 回调线程内通过专用 tokio runtime 同步等待，单请求超时 120s。

mod block;
mod convert;
mod core;
mod handle;
mod winfsp;

pub use core::FsCore;
pub use winfsp::start_filesystem;
