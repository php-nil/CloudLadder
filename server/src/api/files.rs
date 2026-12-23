//! 文件浏览/目录维护/上传接口（`/files*`），权限与路径解析统一走 `api_common`。

use crate::api_common::{
    bad, can, internal, map_file_error, norm_rel, query_params, resolve_api_fs_path, url_for_rel,
};
use crate::server::Server;
use crate::utils::{fmt_size, fmt_time};
use anyhow::Result;
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::{Method, Request, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::UNIX_EPOCH;

#[derive(serde::Serialize)]
struct FileItem {
    name: String,
    path: String,
    is_dir: bool,
    size: u64,
    mtime: i64,
    can_write: bool,
    can_delete: bool,
    url: String,
    ext: String,
    size_text: String,
    mtime_text: String,
}

/// 读取一层目录项并应用通用过滤：跳过空名与临时文件名（`.cld-tmp-` 前缀），
/// `at_root` 为真时再跳过顶层保留名（`.cld` 及其大小写/尾点空格变体）。
/// 返回 `(名称, 绝对路径, symlink 元数据)`；单项目录读取失败仅跳过该项。
pub(super) async fn read_visible_entries(
    dir_fs: &std::path::Path,
    at_root: bool,
) -> std::io::Result<Vec<(String, std::path::PathBuf, std::fs::Metadata)>> {
    let mut rd = tokio::fs::read_dir(dir_fs).await?;
    let mut out = Vec::new();
    while let Some(ent) = rd.next_entry().await? {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.is_empty() || crate::file_service::is_temp_file_name(&name) {
            continue;
        }
        if at_root && crate::routes::is_hidden_root_entry(&name) {
            continue;
        }
        let Ok(m) = tokio::fs::symlink_metadata(ent.path()).await else {
            continue;
        };
        out.push((name, ent.path(), m));
    }
    Ok(out)
}

pub(super) async fn list_files_route(
    server: &Server,
    req: &Request<()>,
    username: &str,
) -> Result<Value, (StatusCode, String)> {
    let q = query_params(req);
    let dir = q.get("path").map(|s| s.as_str()).unwrap_or("/");
    let rel = norm_rel(dir).map_err(bad)?;
    if !can(server, username, &rel, &Method::GET).await {
        return Err((StatusCode::FORBIDDEN, "无权访问该目录".into()));
    }
    api_list_files(server, username, &rel).await
}

pub(super) async fn mkdir_route(
    server: &Server,
    body: &mut Option<Incoming>,
    username: &str,
) -> Result<Value, (StatusCode, String)> {
    #[derive(Deserialize)]
    struct B {
        path: Option<String>,
        name: Option<String>,
        parent: Option<String>,
    }
    let b = crate::api_common::parse_json::<B>(body).await?;
    let rel = if let Some(name) = b.name {
        let parent = b.parent.unwrap_or_else(|| "/".to_string());
        let prel = norm_rel(&parent).map_err(bad)?;
        let nrel = norm_rel(&name).map_err(bad)?;
        if nrel.is_empty() || nrel.contains('/') {
            return Err(bad("目录名不合法".to_string()));
        }
        if prel.is_empty() {
            nrel
        } else {
            format!("{prel}/{nrel}")
        }
    } else {
        norm_rel(b.path.as_deref().unwrap_or("/")).map_err(bad)?
    };
    if rel.is_empty() {
        return Err(bad("目录名不能为空".to_string()));
    }
    if !can(server, username, &rel, &Method::PUT).await {
        return Err((StatusCode::FORBIDDEN, "无权在该位置创建目录".into()));
    }
    let fs_path = resolve_api_fs_path(server, &rel).await?;
    if tokio::fs::symlink_metadata(&fs_path).await.is_ok() {
        return Err((StatusCode::CONFLICT, "目录或文件已存在".into()));
    }
    // 统一走 FileService::create_dir，确保写入/变更日志（供增量同步等客户端消费）。
    server
        .files
        .create_dir(&fs_path, username)
        .await
        .map_err(map_file_error)?;
    Ok(json!({"path": format!("/{rel}")}))
}

pub(super) async fn delete_route(
    server: &Server,
    req: &Request<()>,
    username: &str,
) -> Result<Value, (StatusCode, String)> {
    let q = query_params(req);
    let raw_path = q
        .get("path")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("缺少文件路径 path".to_string()))?;
    let rel = norm_rel(raw_path).map_err(bad)?;
    if rel.is_empty() {
        return Err(bad("不能删除根目录".to_string()));
    }
    if !can(server, username, &rel, &Method::DELETE).await {
        return Err((StatusCode::FORBIDDEN, "无删除权限".into()));
    }
    let fs_path = resolve_api_fs_path(server, &rel).await?;
    let meta = tokio::fs::symlink_metadata(&fs_path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "文件或目录不存在".to_string()))?;
    server
        .files
        .remove_entry(&fs_path, meta.is_dir(), username)
        .await
        .map_err(internal)?;
    Ok(Value::Null)
}

pub(super) async fn move_route(
    server: &Server,
    body: &mut Option<Incoming>,
    username: &str,
) -> Result<Value, (StatusCode, String)> {
    #[derive(Deserialize)]
    struct B {
        from: String,
        to: String,
    }
    let b = crate::api_common::parse_json::<B>(body).await?;
    let from = norm_rel(&b.from).map_err(bad)?;
    let to = norm_rel(&b.to).map_err(bad)?;
    if from.is_empty() || to.is_empty() {
        return Err(bad("路径不能为空".to_string()));
    }
    if !can(server, username, &from, &Method::PUT).await
        || !can(server, username, &to, &Method::PUT).await
    {
        return Err((StatusCode::FORBIDDEN, "无重命名权限".into()));
    }
    let from_fs = resolve_api_fs_path(server, &from).await?;
    let to_fs = resolve_api_fs_path(server, &to).await?;
    if tokio::fs::symlink_metadata(&from_fs).await.is_err() {
        return Err((StatusCode::NOT_FOUND, "源文件不存在".into()));
    }
    if tokio::fs::symlink_metadata(&to_fs).await.is_ok() {
        return Err((StatusCode::CONFLICT, "目标已存在".into()));
    }
    if let Some(parent) = to_fs.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| internal(e.into()))?;
    }
    server
        .files
        .rename_entry(&from_fs, &to_fs, username)
        .await
        .map_err(internal)?;
    Ok(json!({"path": format!("/{to}")}))
}

pub(super) async fn upload_route(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    username: &str,
) -> Result<Value, (StatusCode, String)> {
    let q = query_params(req);
    let dir = q.get("path").map(|s| s.as_str()).unwrap_or("/");
    let rel = norm_rel(dir).map_err(bad)?;
    if !can(server, username, &rel, &Method::PUT).await {
        return Err((StatusCode::FORBIDDEN, "无权上传到该目录".into()));
    }
    api_upload(server, req, body, &rel, username).await
}

async fn api_list_files(server: &Server, username: &str, rel: &str) -> Result<Value, (StatusCode, String)> {
    let dir_fs = resolve_api_fs_path(server, rel).await?;
    let meta = tokio::fs::symlink_metadata(&dir_fs).await.map_err(|_| (StatusCode::NOT_FOUND, "目录不存在".to_string()))?;
    if !meta.is_dir() {
        return Err(bad("不是目录".to_string()));
    }
    let entries = read_visible_entries(&dir_fs, rel.is_empty())
        .await
        .map_err(|e| internal(e.into()))?;
    let mut items: Vec<FileItem> = Vec::new();
    for (name, _, m) in entries {
        let item_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let is_dir = m.is_dir();
        if !can(server, username, &item_rel, &Method::GET).await {
            continue;
        }
        let can_write = can(server, username, &item_rel, &Method::PUT).await;
        let can_delete = can(server, username, &item_rel, &Method::DELETE).await;
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let ext = if is_dir {
            String::new()
        } else {
            name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
        };
        items.push(FileItem {
            name,
            path: format!("/{item_rel}"),
            is_dir,
            size: if is_dir { 0 } else { m.len() },
            mtime,
            can_write,
            can_delete,
            url: url_for_rel(&server.args.path_prefix, &item_rel),
            ext,
            size_text: if is_dir { "—".to_string() } else { fmt_size(m.len()) },
            mtime_text: fmt_time(mtime),
        });
    }
    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let parent = match rel.rsplit_once('/') {
        Some((p, _)) => format!("/{p}"),
        None => "/".to_string(),
    };
    let can_write_dir = can(server, username, rel, &Method::PUT).await;
    Ok(json!({
        "path": if rel.is_empty() { "/".to_string() } else { format!("/{rel}") },
        "parent": parent,
        "can_write": can_write_dir,
        "items": items,
    }))
}

async fn api_upload(
    server: &Server,
    req: &Request<()>,
    body: &mut Option<Incoming>,
    dir_rel: &str,
    actor: &str,
) -> Result<Value, (StatusCode, String)> {
    let ctype = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let boundary = multer::parse_boundary(&ctype).map_err(|_| bad("需要 multipart/form-data 上传".to_string()))?;
    let Some(incoming) = body.take() else {
        return Err(bad("缺少请求体".to_string()));
    };
    let stream = http_body_util::BodyDataStream::new(incoming);
    let mut multipart = multer::Multipart::new(stream, boundary);
    resolve_api_fs_path(server, dir_rel).await?;
    let mut uploaded: Vec<String> = Vec::new();
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return Err(bad(format!("解析上传内容失败: {e}"))),
        };
        let Some(raw_name) = field.file_name().map(|s| s.to_string()) else {
            continue;
        };
        // 只取文件名部分，拒绝路径穿越
        let name = raw_name.rsplit(['/', '\\']).next().unwrap_or("").trim().to_string();
        if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
            continue;
        }
        let item_rel = if dir_rel.is_empty() { name.clone() } else { format!("{dir_rel}/{name}") };
        let dest = resolve_api_fs_path(server, &item_rel).await?;
        let actual_name = dest
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(name.as_str())
            .to_string();
        let mut staged = server
            .files
            .begin_write(&dest, actor)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("创建文件失败: {e}")))?;
        let mut field = field;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if let Err(e) = staged.write_all(&chunk).await {
                        staged.abort().await;
                        return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("写入失败: {e}")));
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    staged.abort().await;
                    return Err(bad(format!("读取上传分片失败: {e}")));
                }
            }
        }
        staged.finish().await.map_err(map_file_error)?;
        uploaded.push(if dir_rel.is_empty() { format!("/{actual_name}") } else { format!("/{dir_rel}/{actual_name}") });
    }
    if uploaded.is_empty() {
        return Err(bad("没有收到文件".to_string()));
    }
    Ok(json!({"uploaded": uploaded}))
}
