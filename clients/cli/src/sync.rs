//! 增量拉取同步：`cld-cli sync pull`。
//!
//! 首次（或 `--full`）按远端目录树全量拉取并记录游标；之后基于服务端
//! `/.cld/api/changes?cursor=` 增量应用 put/delete/mkdir/move/restore。
//! 本地状态保存在同步目录内的 `.cld-sync.json`（服务端地址、远端根、游标、已跟踪文件）。
//! 单向拉取（远端 -> 本地）：`--delete` 仅清理“曾经同步过、但服务端已不存在”的本地文件，
//! 不触碰未跟踪的本地文件。

use crate::api::Client;
use crate::util::{format_size, normalize_remote, rel_under, remote_parent};
use crate::Cli;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const STATE_FILE: &str = ".cld-sync.json";
const PAGE_LIMIT: usize = 500;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
struct SyncFile {
    size: u64,
    mtime: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct SyncState {
    version: u32,
    server: String,
    remote: String,
    cursor: i64,
    #[serde(default)]
    files: BTreeMap<String, SyncFile>,
}

impl Default for SyncState {
    fn default() -> Self {
        SyncState {
            version: 1,
            server: String::new(),
            remote: "/".to_string(),
            cursor: 0,
            files: BTreeMap::new(),
        }
    }
}

#[derive(Default, Debug)]
struct Stats {
    downloaded: u64,
    deleted: u64,
    skipped: u64,
    dirs: u64,
}

struct Ctx<'a> {
    cli: &'a Cli,
    client: &'a Client,
    root: String,
    local_root: PathBuf,
    dry_run: bool,
}

impl Ctx<'_> {
    fn say(&self, msg: impl AsRef<str>) {
        if !self.cli.json {
            println!("{}", msg.as_ref());
        }
    }

    fn local_path(&self, rel: &str) -> PathBuf {
        if rel.is_empty() {
            self.local_root.clone()
        } else {
            self.local_root.join(rel)
        }
    }

    fn ensure_dir(&self, rel: &str, stats: &mut Stats) -> Result<()> {
        if rel.is_empty() {
            return Ok(());
        }
        let p = self.local_path(rel);
        if p.is_dir() {
            return Ok(());
        }
        if self.dry_run {
            self.say(format!("[预演] 创建目录 {rel}"));
        } else {
            fs::create_dir_all(&p).map_err(|e| anyhow!("创建本地目录失败 {}: {e}", p.display()))?;
            self.say(format!("创建目录 {rel}"));
        }
        stats.dirs += 1;
        Ok(())
    }
}

fn item_meta(item: &Value) -> SyncFile {
    SyncFile {
        size: item["size"].as_u64().unwrap_or(0),
        mtime: item["mtime"].as_i64().unwrap_or(0),
    }
}

fn remove_path(path: &Path) -> Result<bool> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(false);
    };
    if meta.is_dir() {
        fs::remove_dir_all(path).map_err(|e| anyhow!("删除本地目录失败 {}: {e}", path.display()))?;
    } else {
        fs::remove_file(path).map_err(|e| anyhow!("删除本地文件失败 {}: {e}", path.display()))?;
    }
    Ok(true)
}

fn remove_local_path(rel: &str, ctx: &Ctx, stats: &mut Stats) -> Result<()> {
    let rel = rel.trim_matches('/');
    if rel.is_empty() {
        return Ok(());
    }
    let local = ctx.local_path(rel);
    if ctx.dry_run {
        if local.exists() {
            ctx.say(format!("[预演] 删除本地 {rel}"));
            stats.deleted += 1;
        }
        return Ok(());
    }
    if remove_path(&local)? {
        ctx.say(format!("删除本地 {rel}"));
        stats.deleted += 1;
    }
    Ok(())
}

fn remove_local_tracked(
    rel: &str,
    ctx: &Ctx,
    files: &mut BTreeMap<String, SyncFile>,
    stats: &mut Stats,
) -> Result<()> {
    let rel = rel.trim_matches('/');
    if rel.is_empty() {
        return Ok(());
    }
    let before = files.len();
    let prefix = format!("{rel}/");
    files.retain(|k, _| k != rel && !k.starts_with(&prefix));
    let tracked_changed = before != files.len();
    let local = ctx.local_path(rel);
    let existed = local.exists();
    remove_local_path(rel, ctx, stats)?;
    if tracked_changed && !existed {
        stats.deleted += 1;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn download_entry(
    remote_path: &str,
    rel: &str,
    meta: SyncFile,
    ctx: &Ctx,
    files: &mut BTreeMap<String, SyncFile>,
    stats: &mut Stats,
) -> Result<()> {
    if ctx.dry_run {
        ctx.say(format!("[预演] 下载 {remote_path}"));
        files.insert(rel.to_string(), meta);
        stats.downloaded += 1;
        return Ok(());
    }
    let dest = ctx.local_path(rel);
    if dest.is_dir() {
        bail!("本地路径已存在同名目录，无法下载文件: {}", dest.display());
    }
    ctx.client.download(remote_path, Some(&dest))?;
    ctx.say(format!(
        "下载 {remote_path}（{}）",
        format_size(meta.size)
    ));
    files.insert(rel.to_string(), meta);
    stats.downloaded += 1;
    Ok(())
}

/// 拉取最新变更游标：从 0 开始翻页直到服务端返回不足一页，返回 next_cursor（= 当前最新）。
fn latest_cursor(client: &Client) -> Result<i64> {
    let mut cursor = 0i64;
    loop {
        let cursor_s = cursor.to_string();
        let limit_s = PAGE_LIMIT.to_string();
        let data = client.api(
            "GET",
            "changes",
            &[("cursor", cursor_s.as_str()), ("limit", limit_s.as_str())],
            None,
        )?;
        let count = data["items"].as_array().map(|a| a.len()).unwrap_or(0);
        let next = data["next_cursor"].as_i64().unwrap_or(cursor);
        if next <= cursor || count < PAGE_LIMIT {
            return Ok(next.max(cursor));
        }
        cursor = next;
    }
}

fn fetch_remote_item(client: &Client, remote_path: &str) -> Result<Option<Value>> {
    let parent = remote_parent(remote_path);
    let data = client.api("GET", "files", &[("path", parent.as_str())], None)?;
    let items = data["items"].as_array().cloned().unwrap_or_default();
    Ok(items
        .into_iter()
        .find(|it| it["path"].as_str() == Some(remote_path)))
}

/// 全量拉取一棵远端目录树到本地，写入 `new_files`。
fn full_tree(
    remote_dir: &str,
    rel_dir: &str,
    ctx: &Ctx,
    old_files: &BTreeMap<String, SyncFile>,
    new_files: &mut BTreeMap<String, SyncFile>,
    stats: &mut Stats,
) -> Result<()> {
    ctx.ensure_dir(rel_dir, stats)?;
    let data = ctx
        .client
        .api("GET", "files", &[("path", remote_dir)], None)?;
    let items = data["items"].as_array().cloned().unwrap_or_default();
    for item in items {
        let path = match item["path"].as_str() {
            Some(p) => p.to_string(),
            None => continue,
        };
        let Some(rel) = rel_under(&path, &ctx.root) else {
            continue;
        };
        if rel.is_empty() {
            continue;
        }
        if item["is_dir"].as_bool().unwrap_or(false) {
            full_tree(&path, &rel, ctx, old_files, new_files, stats)?;
        } else {
            let meta = item_meta(&item);
            if old_files.get(&rel) == Some(&meta) && ctx.local_path(&rel).is_file() {
                stats.skipped += 1;
                new_files.insert(rel, meta);
                continue;
            }
            download_entry(&path, &rel, meta, ctx, new_files, stats)?;
        }
    }
    Ok(())
}

/// 同步某个远端路径（文件或目录树）到本地，用于变更事件中的 move 等场景。
fn sync_path(
    remote_path: &str,
    rel: &str,
    ctx: &Ctx,
    state: &mut SyncState,
    stats: &mut Stats,
) -> Result<()> {
    let Some(item) = fetch_remote_item(ctx.client, remote_path)? else {
        return Ok(());
    };
    if item["is_dir"].as_bool().unwrap_or(false) {
        let old = state.files.clone();
        let mut new_files = std::mem::take(&mut state.files);
        let res = full_tree(remote_path, rel, ctx, &old, &mut new_files, stats);
        state.files = new_files;
        res?;
    } else {
        // 变更事件（put/restore/移入）直接以服务端当前内容为准并下载：
        // 远端 mtime 只有秒级精度，同秒覆盖时仅靠 size+mtime 会误判为未变化。
        let meta = item_meta(&item);
        let mut files = std::mem::take(&mut state.files);
        let res = download_entry(remote_path, rel, meta, ctx, &mut files, stats);
        state.files = files;
        res?;
    }
    Ok(())
}

fn sync_file_change(
    remote_path: &str,
    rel: &str,
    ctx: &Ctx,
    state: &mut SyncState,
    stats: &mut Stats,
) -> Result<()> {
    let Some(item) = fetch_remote_item(ctx.client, remote_path)? else {
        return Ok(());
    };
    if item["is_dir"].as_bool().unwrap_or(false) {
        let old = state.files.clone();
        let mut new_files = state.files.clone();
        full_tree(remote_path, rel, ctx, &old, &mut new_files, stats)?;
        state.files = new_files;
    } else {
        // 同 sync_path：变更事件驱动的下载不做 size+mtime 跳过（秒级 mtime 可能同秒覆盖）。
        let meta = item_meta(&item);
        let mut files = std::mem::take(&mut state.files);
        let res = download_entry(remote_path, rel, meta, ctx, &mut files, stats);
        state.files = files;
        res?;
    }
    Ok(())
}

fn move_state_keys(files: &mut BTreeMap<String, SyncFile>, from: &str, to: &str) {
    let prefix = format!("{from}/");
    let moved: Vec<(String, SyncFile)> = files
        .iter()
        .filter(|(k, _)| k.as_str() == from || k.starts_with(&prefix))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (k, v) in moved {
        files.remove(&k);
        let new_key = if k == from {
            to.to_string()
        } else {
            format!("{to}/{}", &k[prefix.len()..])
        };
        files.insert(new_key, v);
    }
}

fn apply_change(
    item: &Value,
    ctx: &Ctx,
    state: &mut SyncState,
    stats: &mut Stats,
) -> Result<()> {
    let kind = item["kind"].as_str().unwrap_or("");
    let path = item["path"].as_str().unwrap_or("");
    match kind {
        "put" | "restore" => {
            if let Some(rel) = rel_under(path, &ctx.root) {
                if !rel.is_empty() {
                    sync_file_change(path, &rel, ctx, state, stats)?;
                }
            }
        }
        "mkdir" => {
            if let Some(rel) = rel_under(path, &ctx.root) {
                if !rel.is_empty() {
                    ctx.ensure_dir(&rel, stats)?;
                }
            }
        }
        "delete" => {
            if let Some(rel) = rel_under(path, &ctx.root) {
                if !rel.is_empty() {
                    remove_local_tracked(&rel, ctx, &mut state.files, stats)?;
                }
            }
        }
        "move" => {
            let detail: Value =
                serde_json::from_str(item["detail"].as_str().unwrap_or("")).unwrap_or(Value::Null);
            let from = detail["from"].as_str().unwrap_or("");
            let to = detail["to"].as_str().unwrap_or("");
            let rf = rel_under(from, &ctx.root);
            let rt = rel_under(to, &ctx.root);
            match (rf, rt) {
                (Some(rf), Some(rt)) if !rf.is_empty() && !rt.is_empty() => {
                    let from_local = ctx.local_path(&rf);
                    let to_local = ctx.local_path(&rt);
                    if ctx.dry_run {
                        ctx.say(format!("[预演] 移动本地 {rf} -> {rt}"));
                    } else if from_local.exists() {
                        if let Some(parent) = to_local.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        if to_local.exists() {
                            remove_path(&to_local)?;
                        }
                        fs::rename(&from_local, &to_local)
                            .map_err(|e| anyhow!("本地移动失败 {rf} -> {rt}: {e}"))?;
                        ctx.say(format!("移动本地 {rf} -> {rt}"));
                    } else {
                        // 本地没有源文件（例如未同步过）：按目标重新同步
                        sync_path(to, &rt, ctx, state, stats)?;
                    }
                    move_state_keys(&mut state.files, &rf, &rt);
                }
                (Some(rf), None) if !rf.is_empty() => {
                    remove_local_tracked(&rf, ctx, &mut state.files, stats)?;
                }
                (None, Some(rt)) if !rt.is_empty() => {
                    sync_path(to, &rt, ctx, state, stats)?;
                }
                _ => {}
            }
        }
        // 分享链接变更不影响文件内容
        "share" | "unshare" => {}
        _ => {}
    }
    Ok(())
}

/// 增量应用服务端变更；返回 `Ok(true)` 表示服务端游标已过期（变更日志已裁剪），
/// 调用方应改走全量重扫。
fn apply_changes(ctx: &Ctx, state: &mut SyncState, stats: &mut Stats) -> Result<bool> {
    let mut cursor = state.cursor.max(0);
    loop {
        let cursor_s = cursor.to_string();
        let limit_s = PAGE_LIMIT.to_string();
        let data = ctx.client.api(
            "GET",
            "changes",
            &[("cursor", cursor_s.as_str()), ("limit", limit_s.as_str())],
            None,
        )?;
        if data["expired"].as_bool() == Some(true) {
            return Ok(true);
        }
        let items = data["items"].as_array().cloned().unwrap_or_default();
        let next = data["next_cursor"].as_i64().unwrap_or(cursor);
        for item in &items {
            apply_change(item, ctx, state, stats)?;
        }
        let old = cursor;
        cursor = next;
        if items.len() < PAGE_LIMIT || cursor <= old {
            break;
        }
    }
    state.cursor = cursor;
    Ok(false)
}

fn save_state(local_root: &Path, state: &SyncState) -> Result<()> {
    let path = local_root.join(STATE_FILE);
    let data = serde_json::to_vec_pretty(state)?;
    fs::write(&path, data).map_err(|e| anyhow!("写入同步状态失败 {}: {e}", path.display()))?;
    Ok(())
}

fn load_state(local_root: &Path) -> Option<SyncState> {
    let path = local_root.join(STATE_FILE);
    let data = fs::read(path).ok()?;
    let st: SyncState = serde_json::from_slice(&data).ok()?;
    if st.version == 1 {
        Some(st)
    } else {
        None
    }
}

pub fn cmd_sync_pull(
    cli: &Cli,
    client: &Client,
    remote: &str,
    local: &Path,
    delete: bool,
    full: bool,
    dry_run: bool,
) -> Result<()> {
    let remote_root = normalize_remote(remote)?;
    let local_root = local.to_path_buf();
    if !dry_run {
        fs::create_dir_all(&local_root)
            .map_err(|e| anyhow!("创建本地目录失败 {}: {e}", local_root.display()))?;
    } else if !local_root.exists() {
        // 预演时允许目录不存在
    }

    let ctx = Ctx {
        cli,
        client,
        root: remote_root.clone(),
        local_root: local_root.clone(),
        dry_run,
    };
    let mut stats = Stats::default();

    let existing = load_state(&local_root);
    let valid_existing = existing.filter(|s| {
        s.version == 1 && s.server == client.base() && s.remote == remote_root
    });
    let had_valid_state = valid_existing.is_some();
    let mut state = match valid_existing {
        Some(s) => s,
        None => SyncState {
            version: 1,
            server: client.base().to_string(),
            remote: remote_root.clone(),
            cursor: 0,
            files: BTreeMap::new(),
        },
    };

    let mut do_full = full || !had_valid_state;
    let mut cursor_expired = false;
    if !do_full && apply_changes(&ctx, &mut state, &mut stats)? {
        // 服务端变更日志已按保留策略裁剪、本地游标失效：自动回退一次全量重扫。
        cursor_expired = true;
        do_full = true;
    }
    if do_full {
        let base_cursor = latest_cursor(client)?;
        let old_files = state.files.clone();
        let mut new_files = BTreeMap::new();
        // 远端根是目录时直接列树；对文件/不存在会由服务端报错并向上传递。
        full_tree(&remote_root, "", &ctx, &old_files, &mut new_files, &mut stats)?;
        if delete {
            for rel in old_files.keys() {
                if !new_files.contains_key(rel) {
                    remove_local_path(rel, &ctx, &mut stats)?;
                }
            }
        }
        state.files = new_files;
        state.cursor = base_cursor;
        state.server = client.base().to_string();
        state.remote = remote_root.clone();
        state.version = 1;
        // 全量拉取期间发生的变更：从 base_cursor 起补应用，避免漏更新。
        let _ = apply_changes(&ctx, &mut state, &mut stats)?;
    }

    if !dry_run {
        save_state(&local_root, &state)?;
    }

    if cli.json {
        crate::print_json(&serde_json::json!({
            "remote": remote_root,
            "local": local_root.display().to_string(),
            "mode": if do_full { "full" } else { "incremental" },
            "downloaded": stats.downloaded,
            "deleted": stats.deleted,
            "skipped": stats.skipped,
            "dirs_created": stats.dirs,
            "cursor": state.cursor,
            "cursor_expired": cursor_expired,
            "dry_run": dry_run,
        }))?;
    } else {
        if cursor_expired {
            println!("服务端变更日志已裁剪、本地游标已过期，已自动执行全量重扫");
        }
        println!(
            "同步完成{}：下载 {}，删除 {}，跳过 {}，游标 {}",
            if dry_run { "（预演，未修改本地文件）" } else { "" },
            stats.downloaded,
            stats.deleted,
            stats.skipped,
            state.cursor
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_state_keys_file_and_dir() {
        let mut files = BTreeMap::new();
        let meta = SyncFile { size: 3, mtime: 10 };
        files.insert("a.txt".to_string(), meta.clone());
        files.insert("dir/b.txt".to_string(), meta.clone());
        files.insert("dir/sub/c.txt".to_string(), meta.clone());
        files.insert("dir2/d.txt".to_string(), meta.clone());
        move_state_keys(&mut files, "dir", "moved");
        assert!(!files.contains_key("dir/b.txt"));
        assert_eq!(files.get("moved/b.txt"), Some(&meta));
        assert_eq!(files.get("moved/sub/c.txt"), Some(&meta));
        assert_eq!(files.get("dir2/d.txt"), Some(&meta));
        assert_eq!(files.get("a.txt"), Some(&meta));
    }

    #[test]
    fn state_roundtrip_json() {
        let mut st = SyncState::default();
        st.server = "http://127.0.0.1:5000".into();
        st.remote = "/docs".into();
        st.cursor = 42;
        st.files.insert(
            "a.txt".into(),
            SyncFile { size: 5, mtime: 1700000000 },
        );
        let s = serde_json::to_string(&st).unwrap();
        let back: SyncState = serde_json::from_str(&s).unwrap();
        assert_eq!(back.cursor, 42);
        assert_eq!(back.files.get("a.txt").unwrap().size, 5);
    }
}
