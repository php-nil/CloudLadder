//! 文件相关命令：ls / get / put（含分块续传）/ mkdir / rm / mv / uploads。

use crate::api::{enc, Client};
use crate::config::{self, UploadEntry};
use crate::util::{
    fingerprint_file, format_size, join_remote, normalize_remote, parse_size, remote_basename,
};
use crate::Cli;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const MIN_CHUNK_SIZE: u64 = 64 * 1024;
const MAX_CHUNK_SIZE: u64 = 64 * 1024 * 1024;
/// 超过该大小的文件默认走分块上传（可断点续传）。
const CHUNK_THRESHOLD: u64 = 1024 * 1024;

pub fn cmd_ls(cli: &Cli, client: &Client, path: Option<&str>) -> Result<()> {
    let norm = normalize_remote(path.unwrap_or("/"))?;
    let data = client.api("GET", "files", &[("path", norm.as_str())], None)?;
    if cli.json {
        return crate::print_json(&data);
    }
    let empty = Vec::new();
    let items = data["items"].as_array().unwrap_or(&empty);
    for it in items {
        let is_dir = it["is_dir"].as_bool().unwrap_or(false);
        let size = it["size_text"].as_str().unwrap_or("-");
        let mtime = it["mtime_text"].as_str().unwrap_or("");
        let name = it["name"].as_str().unwrap_or("");
        if is_dir {
            println!("d {:>10}  {:16}  {name}/", size, mtime);
        } else {
            println!("- {:>10}  {:16}  {name}", size, mtime);
        }
    }
    Ok(())
}

pub fn cmd_get(cli: &Cli, client: &Client, remote: &str, local: Option<&str>) -> Result<()> {
    let raw = remote.trim();
    if raw.is_empty() || raw.ends_with('/') || raw.ends_with('\\') {
        bail!("get 仅支持下载单个文件；下载整个目录请使用 `cld-cli sync pull --remote <目录> --local <目录>`");
    }
    let norm = normalize_remote(remote)?;
    if norm == "/" {
        bail!("get 需要一个文件路径");
    }
    let basename = remote_basename(&norm)
        .ok_or_else(|| anyhow!("无法从远端路径确定文件名: {remote}"))?
        .to_string();
    let dest: Option<PathBuf> = match local {
        Some("-") => None,
        Some(s) => {
            let p = PathBuf::from(s);
            if s.ends_with('/') || s.ends_with('\\') || p.is_dir() {
                Some(p.join(&basename))
            } else {
                Some(p)
            }
        }
        None => Some(PathBuf::from(&basename)),
    };
    let n = client.download(&norm, dest.as_deref())?;
    if let Some(p) = dest {
        if cli.json {
            crate::print_json(&json!({
                "path": norm,
                "local": p.display().to_string(),
                "bytes": n,
            }))?;
        } else {
            println!(
                "已下载 {} -> {}（{}）",
                norm,
                p.display(),
                format_size(n)
            );
        }
    }
    Ok(())
}

pub fn cmd_put(
    cli: &Cli,
    client: &Client,
    local: &Path,
    remote: &str,
    chunk_size: Option<&str>,
    resume: bool,
) -> Result<()> {
    let meta = fs::metadata(local)
        .map_err(|e| anyhow!("读取本地文件失败 {}: {e}", local.display()))?;
    if !meta.is_file() {
        bail!("put 仅支持上传单个文件: {}", local.display());
    }
    let size = meta.len();

    // 远端目标是目录时（以 / 结尾、或已存在同名目录），自动拼上本地文件名。
    let raw_remote = remote.trim();
    let mut target = normalize_remote(raw_remote)?;
    let mut is_dir = raw_remote.is_empty()
        || raw_remote.ends_with('/')
        || raw_remote.ends_with('\\')
        || target == "/";
    if !is_dir {
        let probe = client.api("GET", "files", &[("path", target.as_str())], None);
        if probe.is_ok() {
            is_dir = true;
        }
    }
    if is_dir {
        let name = local
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("无法确定本地文件名: {}", local.display()))?;
        target = join_remote(&target, name);
    }

    let chunk_arg = match chunk_size {
        Some(s) => {
            let n = parse_size(s)?;
            if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&n) {
                bail!("chunk-size 需在 64 KiB 到 64 MiB 之间（如 64k / 8m）");
            }
            Some(n)
        }
        None => None,
    };
    let use_chunked = chunk_arg.is_some() || resume || size >= CHUNK_THRESHOLD;
    if !use_chunked {
        client.put_file(&target, local, size)?;
        if cli.json {
            crate::print_json(&json!({
                "path": target,
                "size": size,
                "mode": "simple",
            }))?;
        } else {
            println!("上传完成：{}（{}）", target, format_size(size));
        }
        return Ok(());
    }
    chunked_upload(cli, client, local, &target, size, chunk_arg, resume)
}

struct ChunkStats {
    session: String,
    chunk_size: u64,
    chunk_count: u64,
    skipped: u64,
    uploaded_now: u64,
    resumed: bool,
    total: u64,
}

fn chunked_upload(
    cli: &Cli,
    client: &Client,
    local: &Path,
    target: &str,
    size: u64,
    chunk_arg: Option<u64>,
    resume: bool,
) -> Result<()> {
    let fp = fingerprint_file(local)?;
    let mut state = config::load_upload_state();

    let data = client.api("GET", "uploads", &[], None)?;
    let empty = Vec::new();
    let sessions = data["items"].as_array().unwrap_or(&empty);
    let open_ids: HashSet<String> = sessions
        .iter()
        .filter_map(|s| s["id"].as_str().map(|x| x.to_string()))
        .collect();

    let mut chosen: Option<Value> = None;
    for s in sessions {
        if s["path"].as_str() != Some(target) || s["total_size"].as_i64() != Some(size as i64) {
            continue;
        }
        let sid = s["id"].as_str().unwrap_or("");
        let fp_ok = state
            .sessions
            .get(sid)
            .map(|e| {
                e.local_path == fp.path && e.size == fp.size && e.mtime_ns == fp.mtime_ns
            })
            .unwrap_or(false);
        if fp_ok {
            chosen = Some(s.clone());
            break;
        }
        if resume && chosen.is_none() {
            chosen = Some(s.clone());
        }
    }

    // 清理已不在服务端打开的会话记录，避免状态文件无限增长。
    state.sessions.retain(|k, _| open_ids.contains(k));

    let resumed = chosen.is_some();
    let session = match chosen {
        Some(s) => s,
        None => {
            let mut body = json!({ "path": target, "total_size": size });
            if let Some(cs) = chunk_arg {
                body["chunk_size"] = json!(cs);
            }
            let s = client.api("POST", "uploads", &[], Some(&body))?;
            let sid = s["id"]
                .as_str()
                .ok_or_else(|| anyhow!("服务端未返回上传会话 id"))?
                .to_string();
            state.sessions.insert(
                sid,
                UploadEntry {
                    local_path: fp.path.clone(),
                    remote: target.to_string(),
                    size: fp.size,
                    mtime_ns: fp.mtime_ns,
                },
            );
            config::save_upload_state(&state)?;
            s
        }
    };

    let id = session["id"]
        .as_str()
        .ok_or_else(|| anyhow!("服务端未返回上传会话 id"))?
        .to_string();
    let chunk_size = session["chunk_size"]
        .as_u64()
        .ok_or_else(|| anyhow!("服务端未返回 chunk_size"))?;
    let total = session["total_size"].as_u64().unwrap_or(size);
    let count = session["chunk_count"].as_u64().unwrap_or(0);
    let uploaded: HashSet<u64> = session["uploaded"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_u64()).collect())
        .unwrap_or_default();
    let skipped = uploaded.len() as u64;

    if resumed && !cli.json {
        println!(
            "发现未完成的上传会话 {}（已上传 {}/{} 片），继续上传…",
            &id[..id.len().min(12)],
            skipped,
            count
        );
    }

    let mut file = File::open(local)?;
    let mut uploaded_now = 0u64;
    for idx in 0..count {
        if uploaded.contains(&idx) {
            continue;
        }
        let offset = idx * chunk_size;
        if offset >= total {
            bail!("分块元数据不一致：分片 {idx} 偏移超出文件大小");
        }
        let len = std::cmp::min(chunk_size, total - offset) as usize;
        let mut buf = vec![0u8; len];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut buf)
            .with_context(|| "读取本地文件分片失败（本地文件可能已被修改）")?;
        client.put_chunk(&id, idx, &buf).with_context(|| {
            format!(
                "分片 {idx}/{count} 上传中断；本地已保留续传记录，重新执行相同 put 命令或加 --resume 可继续"
            )
        })?;
        uploaded_now += 1;
    }

    let completed = client.api(
        "POST",
        &format!("uploads/{}/complete", enc(&id)),
        &[],
        None,
    )?;
    state.sessions.remove(&id);
    config::save_upload_state(&state)?;

    let stats = ChunkStats {
        session: id,
        chunk_size,
        chunk_count: count,
        skipped,
        uploaded_now,
        resumed,
        total,
    };

    if cli.json {
        crate::print_json(&json!({
            "path": target,
            "size": stats.total,
            "chunk_size": stats.chunk_size,
            "chunks": stats.chunk_count,
            "uploaded_chunks": stats.uploaded_now,
            "skipped_chunks": stats.skipped,
            "resumed": stats.resumed,
            "session": stats.session,
            "result": completed,
        }))?;
    } else if stats.skipped > 0 || stats.resumed {
        println!(
            "上传完成（续传）：{}（{}，跳过已上传 {} 片，本次上传 {} 片）",
            target,
            format_size(stats.total),
            stats.skipped,
            stats.uploaded_now
        );
    } else {
        println!(
            "上传完成：{}（{}，分 {} 片）",
            target,
            format_size(stats.total),
            stats.chunk_count
        );
    }
    Ok(())
}

pub fn cmd_mkdir(cli: &Cli, client: &Client, path: &str) -> Result<()> {
    let norm = normalize_remote(path)?;
    if norm == "/" {
        bail!("目录路径不能为空");
    }
    let data = client.api("POST", "files/mkdir", &[], Some(&json!({ "path": norm })))?;
    if cli.json {
        crate::print_json(&data)?;
    } else {
        println!("已创建目录：{}", data["path"].as_str().unwrap_or(norm.as_str()));
    }
    Ok(())
}

pub fn cmd_rm(cli: &Cli, client: &Client, path: &str) -> Result<()> {
    let norm = normalize_remote(path)?;
    if norm == "/" {
        bail!("不能删除根目录");
    }
    client.api("DELETE", "files", &[("path", norm.as_str())], None)?;
    if cli.json {
        crate::print_json(&json!({ "path": norm, "trashed": true }))?;
    } else {
        println!("已删除（移入回收站）：{norm}");
    }
    Ok(())
}

pub fn cmd_mv(cli: &Cli, client: &Client, from: &str, to: &str) -> Result<()> {
    let from_norm = normalize_remote(from)?;
    let to_norm = normalize_remote(to)?;
    if from_norm == "/" || to_norm == "/" {
        bail!("源与目标都不能是根目录");
    }
    let data = client.api(
        "POST",
        "files/move",
        &[],
        Some(&json!({ "from": from_norm, "to": to_norm })),
    )?;
    if cli.json {
        crate::print_json(&data)?;
    } else {
        println!("已移动：{} -> {}", from_norm, to_norm);
    }
    Ok(())
}

pub fn cmd_uploads_list(cli: &Cli, client: &Client) -> Result<()> {
    let data = client.api("GET", "uploads", &[], None)?;
    if cli.json {
        return crate::print_json(&data);
    }
    let empty = Vec::new();
    let items = data["items"].as_array().unwrap_or(&empty);
    if items.is_empty() {
        println!("没有未完成的上传会话");
        return Ok(());
    }
    for s in items {
        println!(
            "{}  {}  {}/{}  {}  {}",
            s["id"].as_str().unwrap_or(""),
            s["state"].as_str().unwrap_or(""),
            s["uploaded_count"].as_u64().unwrap_or(0),
            s["chunk_count"].as_u64().unwrap_or(0),
            s["size_text"].as_str().unwrap_or(""),
            s["path"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

pub fn cmd_uploads_abort(cli: &Cli, client: &Client, id: &str) -> Result<()> {
    client.api("DELETE", &format!("uploads/{}", enc(id)), &[], None)?;
    let mut state = config::load_upload_state();
    state.sessions.remove(id);
    let _ = config::save_upload_state(&state);
    if cli.json {
        crate::print_json(&json!({ "aborted": id }))?;
    } else {
        println!("已取消上传会话：{id}");
    }
    Ok(())
}
