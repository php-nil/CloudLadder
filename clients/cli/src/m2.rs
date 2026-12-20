//! M2 能力命令：历史版本、回收站、共享链接、用量配额、设备令牌、变更日志。

use crate::api::{enc, Client};
use crate::util::normalize_remote;
use crate::Cli;
use anyhow::{bail, Result};
use serde_json::json;

pub fn cmd_versions_list(cli: &Cli, client: &Client, path: &str) -> Result<()> {
    let norm = normalize_remote(path)?;
    if norm == "/" {
        bail!("请指定文件路径");
    }
    let data = client.api(
        "GET",
        "files/versions",
        &[("path", norm.as_str())],
        None,
    )?;
    if cli.json {
        return crate::print_json(&data);
    }
    let empty = Vec::new();
    let items = data["items"].as_array().unwrap_or(&empty);
    if items.is_empty() {
        println!("{} 没有历史版本", data["path"].as_str().unwrap_or(norm.as_str()));
        return Ok(());
    }
    println!("{} 的历史版本：", data["path"].as_str().unwrap_or(norm.as_str()));
    for v in items {
        println!(
            "v{}  {:16}  {:>10}  {}  {}\t{}",
            v["version"].as_i64().unwrap_or(0),
            v["created_text"].as_str().unwrap_or(""),
            v["size_text"].as_str().unwrap_or(""),
            v["created_by"].as_str().unwrap_or(""),
            v["sha256_short"].as_str().unwrap_or(""),
            v["note"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

pub fn cmd_versions_restore(cli: &Cli, client: &Client, path: &str, version: i64) -> Result<()> {
    let norm = normalize_remote(path)?;
    if norm == "/" {
        bail!("请指定文件路径");
    }
    if version <= 0 {
        bail!("版本号必须大于 0");
    }
    let data = client.api(
        "POST",
        "files/versions/restore",
        &[],
        Some(&json!({ "path": norm, "version": version })),
    )?;
    if cli.json {
        crate::print_json(&data)?;
    } else {
        println!(
            "已恢复 {} 到版本 v{}（恢复前的内容已保留为新版本）",
            data["path"].as_str().unwrap_or(norm.as_str()),
            version
        );
    }
    Ok(())
}

pub fn cmd_recycle_list(cli: &Cli, client: &Client) -> Result<()> {
    let data = client.api("GET", "recycle", &[], None)?;
    if cli.json {
        return crate::print_json(&data);
    }
    let empty = Vec::new();
    let items = data["items"].as_array().unwrap_or(&empty);
    if items.is_empty() {
        println!("回收站为空");
        return Ok(());
    }
    for r in items {
        println!(
            "{}  {}  {}  {}  {}  {}  {}",
            r["id"].as_str().unwrap_or(""),
            r["kind_text"].as_str().unwrap_or(""),
            r["size_text"].as_str().unwrap_or(""),
            r["orig_path"].as_str().unwrap_or(""),
            r["deleted_by"].as_str().unwrap_or(""),
            r["deleted_text"].as_str().unwrap_or(""),
            r["expires_text"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

pub fn cmd_recycle_restore(cli: &Cli, client: &Client, id: &str, overwrite: bool) -> Result<()> {
    let data = client.api(
        "POST",
        &format!("recycle/{}/restore", enc(id)),
        &[],
        Some(&json!({ "overwrite": overwrite })),
    )?;
    if cli.json {
        crate::print_json(&data)?;
    } else {
        println!("已从回收站恢复：{}", data["path"].as_str().unwrap_or(""));
    }
    Ok(())
}

pub fn cmd_recycle_purge(cli: &Cli, client: &Client, id: &str) -> Result<()> {
    client.api("DELETE", &format!("recycle/{}", enc(id)), &[], None)?;
    if cli.json {
        crate::print_json(&json!({ "purged": id }))?;
    } else {
        println!("已彻底删除回收站条目：{id}");
    }
    Ok(())
}

pub fn cmd_recycle_empty(cli: &Cli, client: &Client) -> Result<()> {
    let data = client.api("DELETE", "recycle", &[], None)?;
    if cli.json {
        crate::print_json(&data)?;
    } else {
        println!("已清空回收站（清理 {} 条）", data["removed"].as_i64().unwrap_or(0));
    }
    Ok(())
}

/// 服务端返回的分享 URL 可能是相对于站点根的路径（如 `/.cld/share/<token>`），
/// CLI 展示时补全为完整可复制地址。
fn absolute_share_url(client: &Client, url: &str) -> String {
    if url.starts_with('/') {
        format!("{}{}", client.base(), url)
    } else {
        url.to_string()
    }
}

pub fn cmd_share_create(
    cli: &Cli,
    client: &Client,
    path: &str,
    perm: &str,
    password: Option<&str>,
    expires_days: Option<i64>,
    max_downloads: Option<i64>,
) -> Result<()> {
    let norm = normalize_remote(path)?;
    let mut body = json!({ "path": norm, "perm": perm });
    if let Some(pw) = password.filter(|p| !p.is_empty()) {
        body["password"] = json!(pw);
    }
    if let Some(d) = expires_days {
        body["expires_in_days"] = json!(d);
    }
    if let Some(m) = max_downloads {
        body["max_downloads"] = json!(m);
    }
    let data = client.api("POST", "shares", &[], Some(&body))?;
    if cli.json {
        return crate::print_json(&data);
    }
    println!(
        "已创建共享链接：{}",
        absolute_share_url(client, data["url"].as_str().unwrap_or(""))
    );
    println!(
        "路径：{}  权限：{}  状态：{}  有效期：{}",
        data["path"].as_str().unwrap_or(""),
        data["perm_text"].as_str().unwrap_or(""),
        data["status_text"].as_str().unwrap_or(""),
        data["expires_text"].as_str().unwrap_or("")
    );
    if let Some(pw) = password.filter(|p| !p.is_empty()) {
        println!("提取码：{pw}（仅本次显示，请转告接收方）");
    }
    Ok(())
}

pub fn cmd_share_list(cli: &Cli, client: &Client) -> Result<()> {
    let data = client.api("GET", "shares", &[], None)?;
    if cli.json {
        return crate::print_json(&data);
    }
    let empty = Vec::new();
    let items = data["items"].as_array().unwrap_or(&empty);
    if items.is_empty() {
        println!("没有共享链接");
        return Ok(());
    }
    for s in items {
        println!(
            "{}  {}  {}  {}  {}",
            s["token"].as_str().unwrap_or(""),
            s["perm_text"].as_str().unwrap_or(""),
            s["status_text"].as_str().unwrap_or(""),
            s["path"].as_str().unwrap_or(""),
            absolute_share_url(client, s["url"].as_str().unwrap_or(""))
        );
    }
    Ok(())
}

pub fn cmd_share_revoke(cli: &Cli, client: &Client, token: &str) -> Result<()> {
    client.api("DELETE", &format!("shares/{}", enc(token)), &[], None)?;
    if cli.json {
        crate::print_json(&json!({ "revoked": token }))?;
    } else {
        println!("已撤销共享链接：{token}");
    }
    Ok(())
}

pub fn cmd_usage(cli: &Cli, client: &Client) -> Result<()> {
    let data = client.api("GET", "me/usage", &[], None)?;
    if cli.json {
        return crate::print_json(&data);
    }
    println!("用户：{}", data["username"].as_str().unwrap_or(""));
    println!("已归属用量：{}", data["owned_text"].as_str().unwrap_or(""));
    println!("全局跟踪总量：{}", data["total_text"].as_str().unwrap_or(""));
    let empty = Vec::new();
    let quotas = data["quotas"].as_array().unwrap_or(&empty);
    if quotas.is_empty() {
        println!("没有适用的配额限制");
    } else {
        for q in quotas {
            println!(
                "配额 [{}] {}：{} / {}（{}%）",
                q["scope_text"].as_str().unwrap_or(""),
                q["target"].as_str().unwrap_or(""),
                q["used_text"].as_str().unwrap_or(""),
                q["limit_text"].as_str().unwrap_or(""),
                q["percent"].as_i64().unwrap_or(0)
            );
        }
    }
    Ok(())
}

pub fn cmd_devices_list(cli: &Cli, client: &Client) -> Result<()> {
    let data = client.api("GET", "me/devices", &[], None)?;
    if cli.json {
        return crate::print_json(&data);
    }
    let empty = Vec::new();
    let items = data["items"].as_array().unwrap_or(&empty);
    if items.is_empty() {
        println!("没有设备令牌");
        return Ok(());
    }
    for d in items {
        println!(
            "{}  {}  {}  {}  {}",
            d["id"].as_str().unwrap_or(""),
            d["name"].as_str().unwrap_or(""),
            if d["active"].as_bool().unwrap_or(false) { "有效" } else { "已吊销" },
            d["created_text"].as_str().unwrap_or(""),
            d["last_seen_text"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

pub fn cmd_devices_create(cli: &Cli, client: &Client, name: Option<&str>) -> Result<()> {
    let body = match name.filter(|n| !n.trim().is_empty()) {
        Some(n) => json!({ "name": n }),
        None => json!({}),
    };
    let data = client.api("POST", "me/devices", &[], Some(&body))?;
    if cli.json {
        return crate::print_json(&data);
    }
    println!(
        "已创建设备令牌：{}（id: {}）",
        data["device"]["name"].as_str().unwrap_or(""),
        data["device"]["id"].as_str().unwrap_or("")
    );
    println!("令牌：{}", data["token"].as_str().unwrap_or(""));
    println!("{}", data["hint"].as_str().unwrap_or("设备令牌只显示这一次，请立即保存。"));
    Ok(())
}

pub fn cmd_devices_revoke(cli: &Cli, client: &Client, id: &str) -> Result<()> {
    client.api("DELETE", &format!("me/devices/{}", enc(id)), &[], None)?;
    if cli.json {
        crate::print_json(&json!({ "revoked": id }))?;
    } else {
        println!("已吊销设备令牌：{id}");
    }
    Ok(())
}

pub fn cmd_changes(cli: &Cli, client: &Client, cursor: i64, limit: i64) -> Result<()> {
    let cursor_s = cursor.max(0).to_string();
    let limit_s = limit.clamp(1, 500).to_string();
    let data = client.api(
        "GET",
        "changes",
        &[("cursor", cursor_s.as_str()), ("limit", limit_s.as_str())],
        None,
    )?;
    if cli.json {
        return crate::print_json(&data);
    }
    let empty = Vec::new();
    let items = data["items"].as_array().unwrap_or(&empty);
    for ch in items {
        let kind = ch["kind"].as_str().unwrap_or("");
        let detail = ch["detail"].as_str().unwrap_or("");
        println!(
            "seq={} {} [{}] {} {} ({})",
            ch["seq"].as_i64().unwrap_or(0),
            ch["time_text"].as_str().unwrap_or(""),
            kind,
            ch["path"].as_str().unwrap_or(""),
            detail,
            ch["username"].as_str().unwrap_or("")
        );
    }
    if data["expired"].as_bool() == Some(true) {
        println!("游标已过期：服务端变更日志已裁剪，请执行全量同步（sync pull --full）");
    }
    println!("next_cursor={}", data["next_cursor"].as_i64().unwrap_or(0));
    Ok(())
}
