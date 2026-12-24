mod api;
mod api_common;
mod archive;
mod args;
mod auth;
mod auth_digest;
mod data_layout;
mod dav;
mod error;
mod file_service;
mod fs_path;
mod http_logger;
mod http_utils;
mod listing;
mod logger;
mod m2_api;
mod routes;
mod server;
mod share;
mod session;
mod smb;
mod store;
mod utils;
mod web;

#[macro_use]
extern crate log;

use crate::args::{build_cli, print_completions, print_settings_help, Args};
use crate::auth::{build_access_control, AuthHandle};
use crate::store::Store;
use crate::server::Server;
#[cfg(feature = "tls")]
use crate::utils::{load_certs, load_private_key};

use anyhow::{anyhow, bail, Context, Result};
use args::BindAddr;
use clap_complete::Shell;
use futures_util::future::join_all;

use hyper::{body::Incoming, service::service_fn, Request};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
};
use std::net::{IpAddr, SocketAddr, TcpListener as StdTcpListener};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::time::timeout;
use tokio::{net::TcpListener, task::JoinHandle};
#[cfg(feature = "tls")]
use tokio_rustls::{
    rustls::{crypto::ring, ServerConfig},
    TlsAcceptor,
};

#[tokio::main]
async fn main() -> Result<()> {
    let cmd = build_cli();
    let matches = cmd.get_matches();
    if let Some(generator) = matches.get_one::<Shell>("completions") {
        let mut cmd = build_cli();
        print_completions(*generator, &mut cmd);
        return Ok(());
    }
    if matches
        .get_many::<String>("set")
        .map(|values| values.into_iter().any(|value| value == "help"))
        .unwrap_or(false)
    {
        print_settings_help();
        return Ok(());
    }
    let mut args = Args::parse(matches)?;
    reject_data_files_inside_share(&args)?;
    // M2 数据目录：默认在数据库同级 cld-data，启动时创建 versions/recycle/uploads/objects 子目录。
    let data_dir =
        data_layout::effective_data_dir(args.data_dir.as_deref(), args.db_path.as_deref());
    data_layout::init_data_dirs(&data_dir)?;
    args.data_dir = Some(data_dir);
    logger::init(args.log_file.clone()).map_err(|e| anyhow!("Failed to init logger, {e}"))?;
    if let Some(config_path) = &args.config_path {
        println!("已加载配置文件：{}", config_path.display());
    }

    // 账号/权限/会话/日志全部走 SQLite，不再依赖 --auth 规则
    let db_path = args
        .db_path
        .clone()
        .unwrap_or_else(|| std::path::PathBuf::from("cld-server.db"));
    let store = Store::open_with_settings(&db_path, args.storage.clone())
        .with_context(|| format!("Failed to open database {}", db_path.display()))?;
    if store.user_count() == 0 {
        let admin_pw = args
            .admin_password
            .clone()
            .or_else(|| std::env::var("SHARE_ADMIN_PASSWORD").ok())
            .unwrap_or_else(|| "admin123".to_string());
        store.create_user("admin", &admin_pw, true, &[])?;
        println!("已初始化管理员账号 admin（密码：{admin_pw}），请登录后尽快修改密码");
    }
    let tokengen_secret = match store.get_meta("tokengen_secret") {
        Some(v) if !v.is_empty() => v,
        _ => {
            let v = format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            );
            store.set_meta("tokengen_secret", &v)?;
            v
        }
    };
    args.auth = AuthHandle::new(build_access_control(&store, &tokengen_secret)?);
    // 细粒度权限由 SQLite 规则控制；dufs 的 allow_* 操作开关已移除（等价于全部放开）

    let (new_addrs, print_addrs) = check_addrs(&args)?;
    args.addrs = new_addrs;
    let running = Arc::new(AtomicBool::new(true));
    let listening = print_listening(&args, &print_addrs)?;
    let handles = serve(args, running.clone(), store)?;
    println!("{listening}");

    tokio::select! {
        ret = join_all(handles) => {
            for r in ret {
                if let Err(e) = r {
                    error!("{e}");
                }
            }
            Ok(())
        },
        _ = shutdown_signal() => {
            running.store(false, Ordering::SeqCst);
            Ok(())
        },
    }
}

fn serve(args: Args, running: Arc<AtomicBool>, store: Store) -> Result<Vec<JoinHandle<()>>> {
    let addrs = args.addrs.clone();
    let port = args.port;
    let tls_config = (args.tls_cert.clone(), args.tls_key.clone());
    let server_handle = Arc::new(Server::init(args, running, store)?);
    // 启动维护：迁移/对账 + 一轮按保留策略的清理（后台执行，不阻塞监听）。
    {
        let files = server_handle.files.clone();
        tokio::spawn(async move { files.startup_maintenance().await });
    }
    // 常驻周期维护：按保留策略清理过期版本/回收站/上传/会话/日志/变更与零引用对象。
    {
        let files = server_handle.files.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(
                crate::file_service::PERIODIC_MAINTENANCE_SECS,
            ));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await; // 第一次立即触发，跳过（启动维护已执行）
            loop {
                tick.tick().await;
                files.periodic_maintenance().await;
            }
        });
    }
    let mut handles = vec![];
    // 可选 SMB 网关：[smb] enabled=true 时启用；账号与映射在启动时强校验。
    if server_handle.args.smb.enabled {
        handles.push(start_smb_gateway(&server_handle)?);
    }
    for bind_addr in addrs.iter() {
        let server_handle = server_handle.clone();
        match bind_addr {
            BindAddr::IpAddr(ip) => {
                let listener = create_listener(SocketAddr::new(*ip, port))
                    .with_context(|| format!("Failed to bind `{ip}:{port}`"))?;

                match &tls_config {
                    #[cfg(feature = "tls")]
                    (Some(cert_file), Some(key_file)) => {
                        let certs = load_certs(cert_file)?;
                        let key = load_private_key(key_file)?;
                        // Select the `ring` provider explicitly instead of relying on
                        // rustls' feature-based auto-detection, which panics when more
                        // than one provider is enabled (e.g. via dev-dependencies).
                        let mut config =
                            ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
                                .with_safe_default_protocol_versions()?
                                .with_no_client_auth()
                                .with_single_cert(certs, key)?;
                        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
                        let config = Arc::new(config);
                        let tls_accepter = TlsAcceptor::from(config);
                        let handshake_timeout = Duration::from_secs(10);

                        let handle = tokio::spawn(async move {
                            loop {
                                let Ok((stream, addr)) = listener.accept().await else {
                                    continue;
                                };
                                let tls_accepter = tls_accepter.clone();
                                let server_handle = server_handle.clone();
                                tokio::spawn(async move {
                                    let Some(stream) =
                                        timeout(handshake_timeout, tls_accepter.accept(stream))
                                            .await
                                            .ok()
                                            .and_then(|v| v.ok())
                                    else {
                                        return;
                                    };
                                    let stream = TokioIo::new(stream);
                                    handle_stream(server_handle, stream, Some(addr)).await;
                                });
                            }
                        });

                        handles.push(handle);
                    }
                    (None, None) => {
                        let handle = tokio::spawn(async move {
                            loop {
                                let Ok((stream, addr)) = listener.accept().await else {
                                    continue;
                                };
                                let stream = TokioIo::new(stream);
                                tokio::spawn(handle_stream(
                                    server_handle.clone(),
                                    stream,
                                    Some(addr),
                                ));
                            }
                        });
                        handles.push(handle);
                    }
                    _ => {
                        bail!("tls-cert and tls-key must be set together")
                    }
                };
            }
            #[cfg(unix)]
            BindAddr::SocketPath(path) => {
                let socket_path = if path.starts_with("@")
                    && cfg!(any(target_os = "linux", target_os = "android"))
                {
                    let mut path_buf = path.as_bytes().to_vec();
                    path_buf[0] = b'\0';
                    unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&path_buf) }
                        .to_os_string()
                } else {
                    let _ = std::fs::remove_file(path);
                    path.into()
                };
                let listener = tokio::net::UnixListener::bind(socket_path)
                    .with_context(|| format!("Failed to bind `{path}`"))?;
                let handle = tokio::spawn(async move {
                    loop {
                        let Ok((stream, _addr)) = listener.accept().await else {
                            continue;
                        };
                        let stream = TokioIo::new(stream);
                        tokio::spawn(handle_stream(server_handle.clone(), stream, None));
                    }
                });

                handles.push(handle);
            }
        }
    }
    Ok(handles)
}

/// 启动内嵌 SMB 网关（`[smb] enabled=true`）；配置错误时拒绝启动。
fn start_smb_gateway(server: &Arc<Server>) -> Result<JoinHandle<()>> {
    let settings = &server.args.smb;
    if server.args.path_is_file {
        bail!("SMB 网关不支持单文件共享模式（serve-path 是文件）");
    }
    if settings.share.is_empty() {
        bail!("[smb] share 不能为空");
    }
    if settings.accounts.is_empty() {
        bail!(
            "[smb] enabled=true 但未配置任何 SMB 账号。请在 config.toml 增加 \
             [[smb.accounts]]（user / password / map-to），SMB 不复用 Web 账号密码（sha512-crypt 推不出 NT hash）"
        );
    }
    for acct in &settings.accounts {
        if acct.user.is_empty() || acct.password.is_empty() {
            bail!("[smb] 账号 {} 缺少 user 或 password", acct.user);
        }
        let map_to = acct.effective_map();
        if server.store.get_user(map_to).is_none() {
            bail!("[smb] 账号 {} 映射的服务端用户 {} 不存在", acct.user, map_to);
        }
    }
    let listen_ip: IpAddr = settings
        .listen
        .parse()
        .with_context(|| format!("Invalid [smb] listen `{}`", settings.listen))?;
    let smb_addr = SocketAddr::new(listen_ip, settings.port);
    let settings = Arc::new(settings.clone());
    let handle = smb::spawn_from_parts(
        server.args.serve_path.clone(),
        server.files.clone(),
        server.args.auth.clone(),
        settings.clone(),
        smb_addr,
    )
    .with_context(|| {
        format!(
            "Failed to bind SMB `{smb_addr}`（Windows 上 445 通常被 LanmanServer 占用：\
             改用高位端口测试，生产部署建议 Linux 主机/旁路机）"
        )
    })?;
    println!(
        "SMB 网关已启用：{smb_addr}（共享名: {}，账号: {} 个，功能验证级：无签名/加密）",
        settings.share,
        settings.accounts.len()
    );
    Ok(handle)
}

async fn handle_stream<T>(handle: Arc<Server>, stream: TokioIo<T>, addr: Option<SocketAddr>)
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let hyper_service =
        service_fn(move |request: Request<Incoming>| handle.clone().call(request, addr));

    match Builder::new(TokioExecutor::new())
        .title_case_headers(true)
        .serve_connection_with_upgrades(stream, hyper_service)
        .await
    {
        Ok(()) => {}
        Err(_err) => {
            // This error only appears when the client doesn't send a request and terminate the connection.
            //
            // If client sends one request then terminate connection whenever, it doesn't appear.
        }
    }
}

fn create_listener(addr: SocketAddr) -> Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    // On Windows `SO_REUSEADDR` allows binding an address that is already in use,
    // so a second instance would start successfully but never receive connections.
    // Only set it elsewhere, where it just allows rebinding a port in `TIME_WAIT`.
    #[cfg(not(windows))]
    socket.set_reuse_address(true)?;
    socket.bind(&addr.into())?;
    socket.listen(1024 /* Default backlog */)?;
    let std_listener = StdTcpListener::from(socket);
    std_listener.set_nonblocking(true)?;
    let listener = TcpListener::from_std(std_listener)?;
    Ok(listener)
}

fn check_addrs(args: &Args) -> Result<(Vec<BindAddr>, Vec<BindAddr>)> {
    let mut new_addrs = vec![];
    let mut print_addrs = vec![];
    let has_unspecified = args
        .addrs
        .iter()
        .any(|a| matches!(a, BindAddr::IpAddr(ip) if ip.is_unspecified()));
    let (ipv4_addrs, ipv6_addrs) = if has_unspecified {
        interface_addrs()?
    } else {
        (vec![], vec![])
    };
    for bind_addr in args.addrs.iter() {
        new_addrs.push(bind_addr.clone());
        match bind_addr {
            BindAddr::IpAddr(ip) => match &ip {
                IpAddr::V4(_) => {
                    if ip.is_unspecified() {
                        print_addrs.extend(ipv4_addrs.clone());
                    } else {
                        print_addrs.push(bind_addr.clone());
                    }
                }
                IpAddr::V6(_) => {
                    if ip.is_unspecified() {
                        print_addrs.extend(ipv6_addrs.clone());
                    } else {
                        print_addrs.push(bind_addr.clone());
                    }
                }
            },
            #[cfg(unix)]
            _ => print_addrs.push(bind_addr.clone()),
        }
    }
    print_addrs.sort_unstable();
    Ok((new_addrs, print_addrs))
}

fn interface_addrs() -> Result<(Vec<BindAddr>, Vec<BindAddr>)> {
    let (mut ipv4_addrs, mut ipv6_addrs) = (vec![], vec![]);
    let ifaces =
        if_addrs::get_if_addrs().with_context(|| "Failed to get local interface addresses")?;
    for iface in ifaces.into_iter() {
        let ip = iface.ip();
        if ip.is_ipv4() {
            ipv4_addrs.push(BindAddr::IpAddr(ip))
        }
        if ip.is_ipv6() {
            ipv6_addrs.push(BindAddr::IpAddr(ip))
        }
    }
    Ok((ipv4_addrs, ipv6_addrs))
}

fn print_listening(args: &Args, print_addrs: &[BindAddr]) -> Result<String> {
    let mut output = String::new();
    let urls = print_addrs
        .iter()
        .map(|bind_addr| match bind_addr {
            BindAddr::IpAddr(addr) => {
                let addr = match addr {
                    IpAddr::V4(_) => format!("{}:{}", addr, args.port),
                    IpAddr::V6(_) => format!("[{}]:{}", addr, args.port),
                };
                let protocol = if args.tls_cert.is_some() {
                    "https"
                } else {
                    "http"
                };
                format!("{}://{}{}", protocol, addr, args.uri_prefix)
            }
            #[cfg(unix)]
            BindAddr::SocketPath(path) => path.to_string(),
        })
        .collect::<Vec<_>>();

    if urls.len() == 1 {
        output.push_str(&format!("Listening on {}", urls[0]))
    } else {
        let info = urls
            .iter()
            .map(|v| format!("  {v}"))
            .collect::<Vec<String>>()
            .join("\n");
        output.push_str(&format!("Listening on:\n{info}\n"))
    }

    Ok(output)
}

async fn shutdown_signal() {
    if let Err(e) = tokio::signal::ctrl_c().await {
        error!("Failed to install CTRL+C signal handler, {e}");
    }
}


/// 数据库 / 数据目录 / 日志 / 配置文件必须位于共享目录之外，否则可能通过 Web/WebDAV 被下载。
fn reject_data_files_inside_share(args: &Args) -> Result<()> {
    if args.path_is_file {
        return Ok(());
    }
    let Ok(root) = std::fs::canonicalize(&args.serve_path) else {
        return Ok(());
    };
    let canonical_lenient = data_layout::canonical_lenient;
    let mut targets: Vec<(&str, PathBuf)> = Vec::new();
    let db = args
        .db_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("cld-server.db"));
    targets.push(("数据库（--db / config.toml 的 db）", canonical_lenient(&db)));
    if let Some(p) = &args.log_file {
        targets.push(("日志文件（--log-file / config.toml 的 log-file）", canonical_lenient(p)));
    }
    if let Some(p) = &args.config_path {
        targets.push(("配置文件（config.toml）", canonical_lenient(p)));
    }
    for (label, p) in targets {
        if p.starts_with(&root) {
            bail!(
                "{label} {} 位于共享目录 {} 内，会被 Web / WebDAV 公开下载（含账号密码哈希、会话与日志）。\n请把它移到共享目录之外（推荐：与 cld-server.exe 同目录，serve-path 指向单独的共享目录）。",
                p.display(),
                root.display()
            );
        }
    }
    data_layout::check_data_dir_isolated(
        &args.serve_path,
        &data_layout::effective_data_dir(args.data_dir.as_deref(), args.db_path.as_deref()),
    )?;
    Ok(())
}
