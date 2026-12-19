//! 通云梯（CloudLadder）跨平台命令行客户端 `cld-cli`。
//!
//! 只消费服务端公开接口：标准 WebDAV 用户文件空间 + `/.cld/api` JSON API。
//! 不包含任何业务裁决逻辑（权限、版本、回收站、配额等均由服务端决定）。
//! 鉴权优先使用设备令牌 `cld_...`（`login` 时用账号密码换取并保存）。

mod api;
mod config;
mod files;
mod m2;
mod sync;
mod util;

use anyhow::{anyhow, Result};
use api::Client;
use clap::{Parser, Subcommand};
use config::Config;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "cld-cli",
    version,
    about = "通云梯 (CloudLadder) 跨平台命令行客户端：文件 / 版本 / 回收站 / 分享 / 分块续传 / 增量同步",
    disable_help_subcommand = true
)]
struct Cli {
    /// 服务端地址（覆盖配置，如 http://127.0.0.1:5000 或 https://host/prefix）
    #[arg(long, global = true, env = "CLD_SERVER")]
    server: Option<String>,
    /// 设备令牌覆盖（默认使用 login 后保存的 cld_...）
    #[arg(long = "token", global = true, env = "CLD_TOKEN")]
    token_override: Option<String>,
    /// 以 JSON 输出结果
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 用账号密码登录，换取设备令牌并保存到本地配置
    Login {
        /// 服务端地址（也可用全局 --server 或环境变量 CLD_SERVER）
        server: Option<String>,
        /// 用户名（可用环境变量 CLD_USERNAME）
        #[arg(long, env = "CLD_USERNAME")]
        username: String,
        /// 密码（建议用环境变量 CLD_PASSWORD，避免出现在命令历史中）
        #[arg(long, env = "CLD_PASSWORD")]
        password: Option<String>,
        /// 设备令牌名称（默认 cld-cli@主机名）
        #[arg(long)]
        device_name: Option<String>,
    },
    /// 吊销当前设备令牌并删除本地配置
    Logout,
    /// 查看当前登录用户与权限
    Whoami,
    /// 列出远端目录
    Ls {
        /// 远端目录路径（默认 /）
        path: Option<String>,
    },
    /// 下载单个远端文件（local 为 - 时写到标准输出）
    Get {
        remote: String,
        /// 本地目标文件或目录（默认当前目录同名文件）
        local: Option<String>,
    },
    /// 上传本地文件（超过 1 MiB 自动走分块续传；可用 --resume 强制续传）
    Put {
        local: PathBuf,
        /// 远端目标文件路径；以 / 结尾或指向已存在目录时自动拼上本地文件名
        remote: String,
        /// 指定分片大小（64 KiB–64 MiB，如 64k / 8m）；指定后强制走分块上传
        #[arg(long, value_name = "SIZE")]
        chunk_size: Option<String>,
        /// 续传：按远端路径与文件大小匹配未完成上传会话（即使本地没有续传记录）
        #[arg(long)]
        resume: bool,
    },
    /// 创建远端目录
    Mkdir { path: String },
    /// 删除远端文件或目录（服务端会移入回收站）
    Rm { path: String },
    /// 重命名或移动远端文件/目录
    Mv { from: String, to: String },
    /// 历史版本
    Versions {
        #[command(subcommand)]
        cmd: VersionsCmd,
    },
    /// 回收站
    Recycle {
        #[command(subcommand)]
        cmd: RecycleCmd,
    },
    /// 公开共享链接
    Share {
        #[command(subcommand)]
        cmd: ShareCmd,
    },
    /// 未完成的分块上传会话
    Uploads {
        #[command(subcommand)]
        cmd: UploadsCmd,
    },
    /// 查看当前用户用量与适用配额
    Usage,
    /// 设备令牌管理
    Devices {
        #[command(subcommand)]
        cmd: DevicesCmd,
    },
    /// 查询变更日志
    Changes {
        #[arg(long, default_value_t = 0)]
        cursor: i64,
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
    /// 增量同步
    Sync {
        #[command(subcommand)]
        cmd: SyncCmd,
    },
}

#[derive(Subcommand, Debug)]
enum VersionsCmd {
    /// 列出某文件的历史版本
    List { path: String },
    /// 把文件恢复到指定历史版本（当前内容会先保留为新版本）
    Restore { path: String, version: i64 },
}

#[derive(Subcommand, Debug)]
enum RecycleCmd {
    /// 列出回收站条目
    List,
    /// 从回收站恢复条目到原位置
    Restore {
        id: String,
        /// 原位置已存在同名文件/目录时覆盖
        #[arg(long)]
        overwrite: bool,
    },
    /// 彻底删除某个回收站条目
    Purge { id: String },
    /// 清空回收站（管理员）
    Empty,
}

#[derive(Subcommand, Debug)]
enum ShareCmd {
    /// 创建共享链接
    Create {
        path: String,
        /// 权限：ro 只读 / rw 读写
        #[arg(long, default_value = "ro")]
        perm: String,
        /// 提取码（可选）
        #[arg(long)]
        password: Option<String>,
        /// 有效天数（0 表示永久）
        #[arg(long)]
        expires_days: Option<i64>,
        /// 最大下载次数（可选）
        #[arg(long)]
        max_downloads: Option<i64>,
    },
    /// 列出共享链接
    List,
    /// 撤销共享链接
    Revoke { token: String },
}

#[derive(Subcommand, Debug)]
enum UploadsCmd {
    /// 列出未完成的上传会话
    List,
    /// 取消上传会话并清理服务端分片
    Abort { id: String },
}

#[derive(Subcommand, Debug)]
enum DevicesCmd {
    /// 列出当前用户的设备令牌（不含明文）
    List,
    /// 创建新的设备令牌（明文只显示一次）
    Create {
        #[arg(long)]
        name: Option<String>,
    },
    /// 吊销设备令牌
    Revoke { id: String },
}

#[derive(Subcommand, Debug)]
enum SyncCmd {
    /// 单向拉取（远端 -> 本地）：首次全量，之后按 changes 游标增量更新
    Pull {
        /// 远端目录（同步该目录及其下所有内容）
        #[arg(long, default_value = "/")]
        remote: String,
        /// 本地目录（默认当前目录；状态保存在该目录的 .cld-sync.json）
        #[arg(long, default_value = ".")]
        local: PathBuf,
        /// 清理本地已跟踪、但服务端已删除的文件（不触碰未跟踪文件）
        #[arg(long)]
        delete: bool,
        /// 强制全量拉取（仍会跳过本地已最新的文件）
        #[arg(long)]
        full: bool,
        /// 只打印将要执行的操作，不修改本地文件与状态
        #[arg(long)]
        dry_run: bool,
    },
}

pub fn print_json(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn default_device_host() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "cli".to_string())
}

fn client_for(cli: &Cli) -> Result<Client> {
    let cfg = config::load_config().ok();
    let base = cli
        .server
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cfg.as_ref().map(|c| c.server.clone()))
        .ok_or_else(|| {
            anyhow!("尚未配置服务端地址：请先执行 `cld-cli login <server> --username <user>`，或设置 CLD_SERVER / --server")
        })?;
    let token = cli
        .token_override
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cfg.as_ref().map(|c| c.token.clone()))
        .ok_or_else(|| {
            anyhow!("尚未登录：请先执行 `cld-cli login`，或设置 CLD_TOKEN / --token")
        })?;
    Client::new(&base, Some(&token))
}

fn cmd_login(
    cli: &Cli,
    server: Option<&str>,
    username: &str,
    password: Option<&str>,
    device_name: Option<&str>,
) -> Result<()> {
    let raw_base = server
        .map(|s| s.to_string())
        .or_else(|| cli.server.clone())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("请提供服务端地址：cld-cli login <server> --username <user>"))?;
    let base = util::normalize_base(&raw_base)?;
    let username = username.trim();
    if username.is_empty() {
        return Err(anyhow!("用户名不能为空"));
    }
    let password = password
        .filter(|p| !p.is_empty())
        .ok_or_else(|| anyhow!("缺少密码：请使用 --password 或环境变量 CLD_PASSWORD"))?;

    let client = Client::new(&base, None)?;
    let (_login_data, sid) = client.login(username, password)?;

    let dev_name = device_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("cld-cli@{}", default_device_host()));
    let created = client.api_as(
        &sid,
        "POST",
        "me/devices",
        &[],
        Some(&json!({ "name": dev_name })),
    )?;
    let token = created["token"]
        .as_str()
        .ok_or_else(|| anyhow!("服务端未返回设备令牌"))?
        .to_string();
    let device_id = created["device"]["id"].as_str().unwrap_or("").to_string();
    // 会话令牌只用于本次换取设备令牌，换取后立即登出该网页会话。
    let _ = client.api_as(&sid, "POST", "logout", &[], None);

    let cfg = Config {
        server: base.clone(),
        username: username.to_string(),
        token,
        device_id,
        device_name: dev_name,
    };
    let path = config::save_config(&cfg)?;
    if cli.json {
        print_json(&json!({
            "server": cfg.server,
            "username": cfg.username,
            "device_id": cfg.device_id,
            "device_name": cfg.device_name,
            "config": path.display().to_string(),
        }))?;
    } else {
        println!("已登录：{} @ {}", cfg.username, cfg.server);
        println!(
            "设备令牌已保存到 {}（之后无需再输入密码；可在设备管理中单独吊销）",
            path.display()
        );
    }
    Ok(())
}

fn cmd_logout(cli: &Cli) -> Result<()> {
    let cfg = match config::load_config() {
        Ok(c) => c,
        Err(_) => {
            if cli.json {
                print_json(&json!({ "logged_out": false, "message": "当前未登录" }))?;
            } else {
                println!("当前未登录");
            }
            return Ok(());
        }
    };
    let mut revoked = false;
    if !cfg.device_id.is_empty() {
        match Client::new(&cfg.server, Some(&cfg.token))
            .and_then(|c| c.api("DELETE", &format!("me/devices/{}", api::enc(&cfg.device_id)), &[], None))
        {
            Ok(_) => revoked = true,
            Err(e) => eprintln!("警告：服务端吊销设备令牌失败（仍清除本地配置）：{e:#}"),
        }
    }
    config::remove_config()?;
    if cli.json {
        print_json(&json!({
            "logged_out": true,
            "server": cfg.server,
            "username": cfg.username,
            "device_revoked": revoked,
        }))?;
    } else {
        println!(
            "已退出{}：{} @ {}",
            if revoked { "并吊销设备令牌" } else { "" },
            cfg.username,
            cfg.server
        );
    }
    Ok(())
}

fn cmd_whoami(cli: &Cli, client: &Client) -> Result<()> {
    let data = client.api("GET", "me", &[], None)?;
    if cli.json {
        return print_json(&data);
    }
    println!("用户名：{}", data["username"].as_str().unwrap_or(""));
    println!(
        "角色：{}",
        if data["is_admin"].as_bool().unwrap_or(false) {
            "管理员"
        } else {
            "普通用户"
        }
    );
    println!("服务端：{}", client.base());
    let empty = Vec::new();
    let perms = data["perms"].as_array().unwrap_or(&empty);
    if perms.is_empty() {
        println!("权限：无");
    } else {
        println!("权限：");
        for p in perms {
            println!(
                "  {}:{}",
                p["path"].as_str().unwrap_or(""),
                p["perm"].as_str().unwrap_or("")
            );
        }
    }
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    match &cli.command {
        Commands::Login {
            server,
            username,
            password,
            device_name,
        } => cmd_login(
            &cli,
            server.as_deref(),
            username,
            password.as_deref(),
            device_name.as_deref(),
        ),
        Commands::Logout => cmd_logout(&cli),
        Commands::Whoami => {
            let client = client_for(&cli)?;
            cmd_whoami(&cli, &client)
        }
        Commands::Ls { path } => {
            let client = client_for(&cli)?;
            files::cmd_ls(&cli, &client, path.as_deref())
        }
        Commands::Get { remote, local } => {
            let client = client_for(&cli)?;
            files::cmd_get(&cli, &client, remote, local.as_deref())
        }
        Commands::Put {
            local,
            remote,
            chunk_size,
            resume,
        } => {
            let client = client_for(&cli)?;
            files::cmd_put(&cli, &client, local, remote, chunk_size.as_deref(), *resume)
        }
        Commands::Mkdir { path } => {
            let client = client_for(&cli)?;
            files::cmd_mkdir(&cli, &client, path)
        }
        Commands::Rm { path } => {
            let client = client_for(&cli)?;
            files::cmd_rm(&cli, &client, path)
        }
        Commands::Mv { from, to } => {
            let client = client_for(&cli)?;
            files::cmd_mv(&cli, &client, from, to)
        }
        Commands::Uploads { cmd } => {
            let client = client_for(&cli)?;
            match cmd {
                UploadsCmd::List => files::cmd_uploads_list(&cli, &client),
                UploadsCmd::Abort { id } => files::cmd_uploads_abort(&cli, &client, id),
            }
        }
        Commands::Versions { cmd } => {
            let client = client_for(&cli)?;
            match cmd {
                VersionsCmd::List { path } => m2::cmd_versions_list(&cli, &client, path),
                VersionsCmd::Restore { path, version } => {
                    m2::cmd_versions_restore(&cli, &client, path, *version)
                }
            }
        }
        Commands::Recycle { cmd } => {
            let client = client_for(&cli)?;
            match cmd {
                RecycleCmd::List => m2::cmd_recycle_list(&cli, &client),
                RecycleCmd::Restore { id, overwrite } => {
                    m2::cmd_recycle_restore(&cli, &client, id, *overwrite)
                }
                RecycleCmd::Purge { id } => m2::cmd_recycle_purge(&cli, &client, id),
                RecycleCmd::Empty => m2::cmd_recycle_empty(&cli, &client),
            }
        }
        Commands::Share { cmd } => {
            let client = client_for(&cli)?;
            match cmd {
                ShareCmd::Create {
                    path,
                    perm,
                    password,
                    expires_days,
                    max_downloads,
                } => m2::cmd_share_create(
                    &cli,
                    &client,
                    path,
                    perm,
                    password.as_deref(),
                    *expires_days,
                    *max_downloads,
                ),
                ShareCmd::List => m2::cmd_share_list(&cli, &client),
                ShareCmd::Revoke { token } => m2::cmd_share_revoke(&cli, &client, token),
            }
        }
        Commands::Usage => {
            let client = client_for(&cli)?;
            m2::cmd_usage(&cli, &client)
        }
        Commands::Devices { cmd } => {
            let client = client_for(&cli)?;
            match cmd {
                DevicesCmd::List => m2::cmd_devices_list(&cli, &client),
                DevicesCmd::Create { name } => m2::cmd_devices_create(&cli, &client, name.as_deref()),
                DevicesCmd::Revoke { id } => m2::cmd_devices_revoke(&cli, &client, id),
            }
        }
        Commands::Changes { cursor, limit } => {
            let client = client_for(&cli)?;
            m2::cmd_changes(&cli, &client, *cursor, *limit)
        }
        Commands::Sync { cmd } => {
            let client = client_for(&cli)?;
            match cmd {
                SyncCmd::Pull {
                    remote,
                    local,
                    delete,
                    full,
                    dry_run,
                } => sync::cmd_sync_pull(
                    &cli,
                    &client,
                    remote,
                    &local,
                    *delete,
                    *full,
                    *dry_run,
                ),
            }
        }
    }
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("错误: {e:#}");
        std::process::exit(1);
    }
}
