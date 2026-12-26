//! 服务端内嵌 SMB 网关（可选启用，默认关闭）。
//!
//! 把 SMB2 请求翻译成本地共享文件系统操作（`fs_path` 解析 + `FileService` 落盘），
//! 让 Windows/macOS/Linux 桌面用系统 SMB 零安装接入。与旧 `gateways/smb`（Python +
//! impacket）能力对齐：SMB 2.0.2/2.1、NTLMv2 认证、无签名/加密、无 oplock/租约。
//!
//! 账号模型：SMB 登录账号即服务端用户，密码与 Web 登录密码一致。用户设密/改密时由同一
//! 明文同时生成 `password_hash`（sha512-crypt）与 `nt_hash`（SMB NTLMv2 验证器）；
//! 权限、配额、归属、变更日志都按该用户经 `AccessControl` 与 `FileService` 统一裁决。
//!
//! 部署提醒：Windows 上 445 被系统 LanmanServer 占用，监听失败会拒绝启动；
//! 生产部署建议放在 Linux 主机/容器或独立旁路主机。

pub mod conn;
pub mod info;
pub mod ntlm;
pub mod proto;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::auth::AuthHandle;
use crate::file_service::FileService;

pub use self::conn::SmbContext;

/// `[smb]` 配置段。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct SmbSettings {
    /// 是否启用 SMB 网关（默认 false，不监听任何端口）。
    pub enabled: bool,
    /// SMB 监听地址。
    pub listen: String,
    /// SMB 监听端口；Windows 上 445 通常被 LanmanServer 占用。
    pub port: u16,
    /// 导出的共享名。
    pub share: String,
}

/// 绑定端口并启动 accept 循环；绑定失败（如 Windows 445 被占用）直接返回错误。
pub fn start(ctx: SmbContext, addr: SocketAddr) -> Result<JoinHandle<()>> {
    let std_listener = std::net::TcpListener::bind(addr)
        .with_context(|| format!("Failed to bind SMB listener `{addr}`"))?;
    std_listener.set_nonblocking(true)?;
    let listener = TcpListener::from_std(std_listener)?;
    Ok(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    let ctx = ctx.clone();
                    tokio::spawn(async move {
                        if let Err(e) = conn::Connection::new(ctx).run(stream).await {
                            debug!("SMB 连接 {peer} 结束: {e:#}");
                        }
                    });
                }
                Err(e) => {
                    warn!("SMB accept 失败: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            }
        }
    }))
}

/// 从 Server 装配 SMB 上下文并启动；返回 accept 循环句柄。
pub fn spawn_from_parts(
    root: PathBuf,
    files: FileService,
    auth: AuthHandle,
    settings: Arc<SmbSettings>,
    addr: SocketAddr,
) -> Result<JoinHandle<()>> {
    let ctx = SmbContext {
        root,
        files,
        auth,
        settings,
    };
    start(ctx, addr)
}
