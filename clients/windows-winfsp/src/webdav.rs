//! 最小 WebDAV 客户端（只实现 M1 需要的标准方法）：
//! PROPFIND（Depth 0/1）、GET、PUT、MKCOL、DELETE、MOVE。
//!
//! 只依赖服务端现有标准 WebDAV（dufs 内核），不涉及任何扩展协议。

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, Method};
use std::time::{Duration, SystemTime};
use winfsp_wrs::{
    NTSTATUS, STATUS_ACCESS_DENIED, STATUS_DISK_FULL, STATUS_INVALID_PARAMETER,
    STATUS_NETWORK_UNREACHABLE, STATUS_NOT_SUPPORTED, STATUS_OBJECT_NAME_COLLISION,
    STATUS_OBJECT_NAME_NOT_FOUND, STATUS_SHARING_VIOLATION, STATUS_UNEXPECTED_IO_ERROR,
};

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>"#;

#[derive(Debug, Clone)]
pub struct DavEntry {
    /// 已解码、去掉尾部 `/` 的 href 路径（仅用于解析名字/过滤自身）
    pub href_path: String,
    /// 条目名（最后一段，已解码）
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

#[derive(Clone)]
pub struct DavClient {
    http: Client,
    base: String,
}

impl DavClient {
    pub fn new(server: &str, username: &str, password: &str) -> Result<Self, String> {
        let token = B64.encode(format!("{username}:{password}"));
        let mut headers = HeaderMap::new();
        let auth = HeaderValue::from_str(&format!("Basic {token}"))
            .map_err(|e| format!("构造认证头失败：{e}"))?;
        headers.insert(AUTHORIZATION, auth);

        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .default_headers(headers)
            .build()
            .map_err(|e| format!("初始化 WebDAV HTTP 客户端失败：{e}"))?;

        Ok(Self {
            http,
            base: server.trim_end_matches('/').to_string(),
        })
    }

    fn url(&self, vpath: &str) -> String {
        format!("{}{}", self.base, encoded_path(vpath))
    }

    fn method(name: &'static str) -> Method {
        Method::from_bytes(name.as_bytes()).expect("valid HTTP method")
    }

    /// PROPFIND，返回 XML 中所有 response 条目。
    async fn propfind(&self, vpath: &str, depth: &str) -> Result<Vec<DavEntry>, NTSTATUS> {
        let resp = self
            .http
            .request(Self::method("PROPFIND"), self.url(vpath))
            .header("Depth", depth)
            .header(CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(PROPFIND_BODY)
            .send()
            .await
            .map_err(map_reqwest)?;
        let code = resp.status().as_u16();
        if code != 207 && code != 200 {
            return Err(map_status(code));
        }
        let text = resp.text().await.map_err(map_reqwest)?;
        parse_multistatus(&text)
    }

    pub async fn stat(&self, vpath: &str) -> Result<DavEntry, NTSTATUS> {
        let entries = self.propfind(vpath, "0").await?;
        entries.into_iter().next().ok_or(STATUS_OBJECT_NAME_NOT_FOUND)
    }

    /// 列出目录子项（不包含目录自身）。
    /// dufs 的 PROPFIND Depth:1 响应固定把目录自身放在第一条（见 server.rs handle_propfind_dir）。
    pub async fn list(&self, dir_vpath: &str) -> Result<Vec<DavEntry>, NTSTATUS> {
        let entries = self.propfind(dir_vpath, "1").await?;
        let mut out = Vec::new();
        let mut iter = entries.into_iter();
        match iter.next() {
            // 第一条是目录自身：跳过
            Some(first) if first.is_dir => {}
            Some(first) => out.push(first),
            None => {}
        }
        out.extend(iter);
        Ok(out)
    }

    pub async fn get(&self, vpath: &str) -> Result<Vec<u8>, NTSTATUS> {
        let resp = self.http.get(self.url(vpath)).send().await.map_err(map_reqwest)?;
        let code = resp.status().as_u16();
        if !(200..300).contains(&code) {
            return Err(map_status(code));
        }
        Ok(resp.bytes().await.map_err(map_reqwest)?.to_vec())
    }

    pub async fn put(&self, vpath: &str, data: &[u8]) -> Result<(), NTSTATUS> {
        let resp = self
            .http
            .put(self.url(vpath))
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(data.to_vec())
            .send()
            .await
            .map_err(map_reqwest)?;
        let code = resp.status().as_u16();
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(map_status(code))
        }
    }

    pub async fn mkcol(&self, vpath: &str) -> Result<(), NTSTATUS> {
        let resp = self
            .http
            .request(Self::method("MKCOL"), self.url(vpath))
            .send()
            .await
            .map_err(map_reqwest)?;
        let code = resp.status().as_u16();
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(map_status(code))
        }
    }

    pub async fn delete(&self, vpath: &str) -> Result<(), NTSTATUS> {
        let resp = self
            .http
            .request(Self::method("DELETE"), self.url(vpath))
            .send()
            .await
            .map_err(map_reqwest)?;
        let code = resp.status().as_u16();
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(map_status(code))
        }
    }

    pub async fn mv(&self, from: &str, to: &str, overwrite: bool) -> Result<(), NTSTATUS> {
        let dest = self.url(to);
        let resp = self
            .http
            .request(Self::method("MOVE"), self.url(from))
            .header("Destination", dest)
            .header("Overwrite", if overwrite { "T" } else { "F" })
            .send()
            .await
            .map_err(map_reqwest)?;
        let code = resp.status().as_u16();
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(map_status(code))
        }
    }
}

/// 虚拟路径（`/a/b` 形式，不含 scheme/host）→ URL 编码后的路径。
pub fn encoded_path(vpath: &str) -> String {
    if vpath == "/" || vpath.is_empty() {
        return "/".to_string();
    }
    let mut out = String::new();
    for seg in vpath.trim_start_matches('/').split('/') {
        if seg.is_empty() {
            continue;
        }
        out.push('/');
        out.push_str(&utf8_percent_encode(seg, NON_ALPHANUMERIC).to_string());
    }
    if out.is_empty() {
        "/".to_string()
    } else {
        out
    }
}

fn basename_of(vpath: &str) -> &str {
    vpath.rsplit('/').next().unwrap_or("")
}

fn map_reqwest(e: reqwest::Error) -> NTSTATUS {
    if e.is_timeout() || e.is_connect() {
        STATUS_NETWORK_UNREACHABLE
    } else {
        STATUS_UNEXPECTED_IO_ERROR
    }
}

fn map_status(code: u16) -> NTSTATUS {
    match code {
        400 => STATUS_INVALID_PARAMETER,
        401 | 403 => STATUS_ACCESS_DENIED,
        404 => STATUS_OBJECT_NAME_NOT_FOUND,
        405 => STATUS_NOT_SUPPORTED,
        409 | 412 => STATUS_OBJECT_NAME_COLLISION,
        423 => STATUS_SHARING_VIOLATION,
        507 => STATUS_DISK_FULL,
        _ => STATUS_UNEXPECTED_IO_ERROR,
    }
}

fn parse_multistatus(xml: &str) -> Result<Vec<DavEntry>, NTSTATUS> {
    let doc = roxmltree::Document::parse(xml).map_err(|_| STATUS_UNEXPECTED_IO_ERROR)?;
    let mut out = Vec::new();
    for resp in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "response")
    {
        let mut href = String::new();
        let mut is_dir = false;
        let mut size = 0u64;
        let mut mtime = None;
        for node in resp.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "href"
                    if node
                        .parent_element()
                        .map(|p| p.tag_name().name() == "response")
                        .unwrap_or(false) =>
                {
                    href = node.text().unwrap_or("").trim().to_string();
                }
                "collection" => is_dir = true,
                "getcontentlength" => {
                    size = node
                        .text()
                        .and_then(|t| t.trim().parse::<u64>().ok())
                        .unwrap_or(0);
                }
                "getlastmodified" => {
                    mtime = node.text().and_then(|t| httpdate::parse_http_date(t.trim()).ok());
                }
                _ => {}
            }
        }
        if href.is_empty() {
            continue;
        }
        let decoded = percent_decode_str(&href).decode_utf8_lossy();
        let href_path = decoded
            .split('?')
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        let name = basename_of(&href_path).to_string();
        out.push(DavEntry {
            href_path,
            name,
            is_dir,
            size,
            mtime,
        });
    }
    Ok(out)
}
