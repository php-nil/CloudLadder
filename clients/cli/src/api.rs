//! HTTP 传输层：统一走服务端公开接口（`/.cld/api` JSON + 用户文件空间 WebDAV GET/PUT）。
//! 鉴权统一使用设备令牌 `Authorization: Bearer cld_...`（服务端对 API 与 WebDAV 均接受）。

use crate::util::{normalize_base, normalize_remote};
use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Client {
    base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

/// 对路径/令牌等放进 URL 段的字符做百分号编码。
pub fn enc(s: &str) -> String {
    urlencoding::encode(s).to_string()
}

fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(format!(".cld-cli-tmp-{}", std::process::id()));
    path.with_file_name(name)
}

fn truncate(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        t.chars().take(max).collect::<String>() + "…"
    }
}

impl Client {
    pub fn new(base: &str, token: Option<&str>) -> Result<Self> {
        let base = normalize_base(base)?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .build();
        Ok(Client {
            base,
            token: token.filter(|t| !t.is_empty()).map(|t| t.to_string()),
            agent,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn api_url(&self, endpoint: &str, query: &[(&str, String)]) -> String {
        let endpoint = endpoint.trim_start_matches('/');
        let mut url = format!("{}/.cld/api/{}", self.base, endpoint);
        if !query.is_empty() {
            url.push('?');
            let joined = query
                .iter()
                .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
                .collect::<Vec<_>>()
                .join("&");
            url.push_str(&joined);
        }
        url
    }

    fn file_url(&self, remote: &str) -> Result<String> {
        let norm = normalize_remote(remote)?;
        if norm == "/" {
            return Ok(format!("{}/", self.base));
        }
        let encoded = norm
            .trim_start_matches('/')
            .split('/')
            .map(enc)
            .collect::<Vec<_>>()
            .join("/");
        Ok(format!("{}/{}", self.base, encoded))
    }

    fn raw_call(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        json_body: Option<&Value>,
    ) -> Result<ureq::Response> {
        let mut req = self
            .agent
            .request(method, url)
            .set("Accept", "application/json");
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            req = req.set("Authorization", &format!("Bearer {t}"));
        }
        let res = match json_body {
            Some(v) => {
                let body = serde_json::to_string(v)?;
                req.set("Content-Type", "application/json")
                    .send_string(&body)
            }
            None => req.call(),
        };
        match res {
            Ok(r) => Ok(r),
            Err(ureq::Error::Status(_, r)) => Ok(r),
            Err(e) => bail!("网络请求失败（{method} {url}）: {e}"),
        }
    }

    fn parse_envelope(status: u16, text: &str) -> Result<Value> {
        match serde_json::from_str::<Value>(text) {
            Ok(v) => {
                let code = v
                    .get("code")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(status as i64);
                if code == 0 {
                    Ok(v.get("data").cloned().unwrap_or(Value::Null))
                } else {
                    let msg = v
                        .get("msg")
                        .and_then(|x| x.as_str())
                        .unwrap_or("请求失败");
                    bail!("{msg}")
                }
            }
            Err(_) => {
                if (200..300).contains(&status) {
                    bail!("服务端响应不是合法 JSON: {}", truncate(text, 200));
                } else {
                    bail!("HTTP {status}: {}", truncate(text, 300));
                }
            }
        }
    }

    fn envelope(resp: ureq::Response) -> Result<Value> {
        let status = resp.status();
        let text = resp
            .into_string()
            .map_err(|e| anyhow!("读取服务端响应失败: {e}"))?;
        Self::parse_envelope(status, &text)
    }

    fn api_impl(
        &self,
        token: Option<&str>,
        method: &str,
        endpoint: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let url = self.api_url(endpoint, query);
        let resp = self.raw_call(method, &url, token, body)?;
        Self::envelope(resp)
    }

    /// 以当前配置的设备令牌调用 `/.cld/api`。
    pub fn api(
        &self,
        method: &str,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let q: Vec<(&str, String)> = query.iter().map(|(k, v)| (*k, v.to_string())).collect();
        self.api_impl(self.token.as_deref(), method, endpoint, &q, body)
    }

    /// 用指定令牌（如刚登录拿到的会话令牌）调用 `/.cld/api`。
    pub fn api_as(
        &self,
        token: &str,
        method: &str,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let q: Vec<(&str, String)> = query.iter().map(|(k, v)| (*k, v.to_string())).collect();
        self.api_impl(Some(token), method, endpoint, &q, body)
    }

    /// 账号密码登录，返回（响应数据，会话令牌）。会话令牌仅用于本次换取设备令牌与登出。
    pub fn login(&self, username: &str, password: &str) -> Result<(Value, String)> {
        let url = self.api_url("login", &[]);
        let body = serde_json::json!({ "username": username, "password": password });
        let resp = self.raw_call("POST", &url, None, Some(&body))?;
        let cookie = resp.header("set-cookie").map(|s| s.to_string());
        let data = Self::envelope(resp)?;
        let token = cookie
            .as_deref()
            .and_then(extract_cookie_token)
            .ok_or_else(|| anyhow!("登录成功但未收到会话 Cookie（cld_sid）"))?;
        Ok((data, token))
    }

    /// 下载远端文件到本地（`dest = None` 时写到标准输出）。返回写入字节数。
    pub fn download(&self, remote: &str, dest: Option<&Path>) -> Result<u64> {
        let url = self.file_url(remote)?;
        let token = self.token.as_deref().unwrap_or("");
        let res = self
            .agent
            .request("GET", &url)
            .set("Authorization", &format!("Bearer {token}"))
            .call();
        let resp = match res {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => bail!("下载失败（{remote}）: {e}"),
        };
        let status = resp.status();
        if !(200..300).contains(&status) {
            let text = resp.into_string().unwrap_or_default();
            bail!("下载失败 {remote}: HTTP {status}: {}", truncate(&text, 300));
        }
        let mut reader = resp.into_reader();
        match dest {
            None => {
                let stdout = io::stdout();
                let mut lock = stdout.lock();
                let n = io::copy(&mut reader, &mut lock)
                    .map_err(|e| anyhow!("写入标准输出失败: {e}"))?;
                lock.flush().ok();
                Ok(n)
            }
            Some(path) => {
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)?;
                    }
                }
                let tmp = temp_sibling(path);
                let result = (|| -> Result<u64> {
                    let mut f = File::create(&tmp)?;
                    let n = io::copy(&mut reader, &mut f)?;
                    f.flush()?;
                    drop(f);
                    if fs::rename(&tmp, path).is_err() {
                        let _ = fs::remove_file(path);
                        fs::rename(&tmp, path)?;
                    }
                    Ok(n)
                })();
                if result.is_err() {
                    let _ = fs::remove_file(&tmp);
                }
                result
            }
        }
    }

    /// 小文件上传：直接走标准 WebDAV `PUT`（单次原子写入）。
    pub fn put_file(&self, remote: &str, local: &Path, size: u64) -> Result<()> {
        let url = self.file_url(remote)?;
        let token = self.token.as_deref().unwrap_or("");
        let file = File::open(local)
            .map_err(|e| anyhow!("打开本地文件失败 {}: {e}", local.display()))?;
        let res = self
            .agent
            .request("PUT", &url)
            .set("Authorization", &format!("Bearer {token}"))
            .set("Content-Type", "application/octet-stream")
            .set("Content-Length", &size.to_string())
            .send(file);
        let resp = match res {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => bail!("上传失败（{remote}）: {e}"),
        };
        let status = resp.status();
        if !(200..300).contains(&status) {
            let text = resp.into_string().unwrap_or_default();
            bail!("上传失败 {remote}: HTTP {status}: {}", truncate(&text, 300));
        }
        Ok(())
    }

    /// 上传一个分块（原始字节请求体）到分块上传会话。
    pub fn put_chunk(&self, upload_id: &str, idx: u64, bytes: &[u8]) -> Result<Value> {
        let endpoint = format!("uploads/{}/chunks/{}", enc(upload_id), idx);
        let url = self.api_url(&endpoint, &[]);
        let token = self.token.as_deref().unwrap_or("");
        let res = self
            .agent
            .request("PUT", &url)
            .set("Authorization", &format!("Bearer {token}"))
            .set("Accept", "application/json")
            .set("Content-Type", "application/octet-stream")
            .set("Content-Length", &bytes.len().to_string())
            .send_bytes(bytes);
        let resp = match res {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => bail!("上传分片 {idx} 失败: {e}"),
        };
        Self::envelope(resp)
    }
}

/// 从 `Set-Cookie` 头中取出指定 Cookie 的值。
fn extract_cookie_token(set_cookie: &str) -> Option<String> {
    for part in set_cookie.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("cld_sid=") {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_extract() {
        assert_eq!(
            extract_cookie_token("cld_sid=abc123; Path=/; HttpOnly; SameSite=Lax; Max-Age=604800").as_deref(),
            Some("abc123")
        );
        assert_eq!(extract_cookie_token("other=1; cld_sid=xyz"), Some("xyz".to_string()));
        assert_eq!(extract_cookie_token("cld_sid=; Path=/"), None);
        assert_eq!(extract_cookie_token("nothing"), None);
    }

    #[test]
    fn urls_keep_path_prefix_and_encode() {
        let c = Client::new("http://127.0.0.1:5000/files/", Some("cld_x")).unwrap();
        assert_eq!(c.base(), "http://127.0.0.1:5000/files");
        assert_eq!(c.api_url("files", &[("path", "/a b".to_string())]), "http://127.0.0.1:5000/files/.cld/api/files?path=%2Fa%20b");
        assert_eq!(c.file_url("/a b/c#d.txt").unwrap(), "http://127.0.0.1:5000/files/a%20b/c%23d.txt");
        assert_eq!(c.file_url("/").unwrap(), "http://127.0.0.1:5000/files/");
        assert!(c.file_url("../x").is_err());
    }

    #[test]
    fn envelope_success_and_error_shapes() {
        let ok = Client::parse_envelope(200, r#"{"code":0,"msg":"ok","data":{"x":1}}"#).unwrap();
        assert_eq!(ok["x"], 1);
        let null_data =
            Client::parse_envelope(200, r#"{"code":0,"msg":"ok","data":null}"#).unwrap();
        assert!(null_data.is_null());
        let err = Client::parse_envelope(409, r#"{"code":409,"msg":"目标已存在","data":null}"#)
            .unwrap_err();
        assert_eq!(err.to_string(), "目标已存在");
        let http_err = Client::parse_envelope(404, "not found").unwrap_err();
        assert!(http_err.to_string().contains("HTTP 404"));
        let bad_ok = Client::parse_envelope(200, "<html>oops</html>").unwrap_err();
        assert!(bad_ok.to_string().contains("不是合法 JSON"));
        // 服务端 body 里 code 非 0 时即使 HTTP 200 也按错误处理
        let code_err = Client::parse_envelope(200, r#"{"code":507,"msg":"超出配额"}"#).unwrap_err();
        assert_eq!(code_err.to_string(), "超出配额");
    }
}
