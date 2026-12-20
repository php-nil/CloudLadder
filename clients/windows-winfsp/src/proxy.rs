//! 本地 HTTP 服务：`/local` 控制台 + 其余请求反向代理到服务端（自动注入 Basic 认证，浏览器免登录）。

use crate::config::{normalize_mount_dir, normalize_server, save_config, winfsp_installed, Config};
use crate::mount::MountCmd;
use crate::App;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use futures_util::TryStreamExt;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{
    HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST,
    TRANSFER_ENCODING,
};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

type ResBody = BoxBody<Bytes, std::io::Error>;

const CONSOLE_HTML: &str = include_str!("console.html");

pub async fn serve(listener: tokio::net::TcpListener, app: Arc<App>) {
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(v) => v,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let io = hyper_util::rt::TokioIo::new(stream);
        let app = app.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req| {
                let app = app.clone();
                async move { Ok::<_, Infallible>(handle(req, app).await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, service)
                .await;
        });
    }
}

async fn handle(req: Request<Incoming>, app: Arc<App>) -> Response<ResBody> {
    let path = req.uri().path().to_string();
    let method = req.method().clone();

    if path == "/local" || path == "/local/" {
        return html_response(CONSOLE_HTML);
    }
    if path == "/local/favicon.ico" {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(empty_body())
            .unwrap();
    }
    if path.starts_with("/local/api/") {
        return match (method, path.as_str()) {
            (Method::GET, "/local/api/status") => status_json(&app),
            (Method::POST, "/local/api/config") => handle_config(req, &app).await,
            (Method::POST, "/local/api/remount") => {
                let _ = app.mount_tx.send(MountCmd::Remount);
                json_resp(StatusCode::OK, &json!({"ok": true, "msg": "已触发重新挂载"}))
            }
            (Method::POST, "/local/api/unmount") => {
                let _ = app.mount_tx.send(MountCmd::Unmount);
                json_resp(StatusCode::OK, &json!({"ok": true, "msg": "已卸载盘符"}))
            }
            _ => json_resp(StatusCode::NOT_FOUND, &json!({"ok": false, "msg": "接口不存在"})),
        };
    }
    if path == "/local" || path.starts_with("/local/") {
        return json_resp(StatusCode::NOT_FOUND, &json!({"ok": false, "msg": "资源不存在"}));
    }
    // 旧控制台前缀已迁移到 /local/，保留路径直接 404（不再落入上游或重定向）
    if path == "/__client__" || path.starts_with("/__client__/") {
        return json_resp(
            StatusCode::NOT_FOUND,
            &json!({"ok": false, "msg": "资源不存在（控制台已迁移到 /local/）"}),
        );
    }

    proxy(req, &app).await
}

fn status_json(app: &Arc<App>) -> Response<ResBody> {
    let cfg = app.cfg.read().unwrap().clone();
    let winfsp = winfsp_installed();
    let mounted = app.mounted.load(Ordering::SeqCst);
    let mount_error = app
        .mount_error
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let data = match cfg {
        Some(c) => json!({
            "configured": c.is_configured(),
            "server": c.normalized_server(),
            "username": c.username,
            "port": app.port,
            "mount_enabled": c.mount_enabled,
            "drive": c.drive,
            "mount_dir": c.mount_dir,
            "mount_target": c.mount_target(),
            "mounted": mounted,
            "winfsp": winfsp,
            "mount_error": mount_error,
            "version": env!("CARGO_PKG_VERSION"),
        }),
        None => json!({
            "configured": false,
            "port": app.port,
            "mounted": false,
            "winfsp": winfsp,
            "mount_error": mount_error,
            "version": env!("CARGO_PKG_VERSION"),
        }),
    };
    json_resp(StatusCode::OK, &data)
}

fn bad(msg: &str) -> Response<ResBody> {
    json_resp(StatusCode::BAD_REQUEST, &json!({"ok": false, "msg": msg}))
}

async fn handle_config(req: Request<Incoming>, app: &Arc<App>) -> Response<ResBody> {
    let body = match req.into_body().collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => return bad(&format!("读取请求失败：{e}")),
    };
    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return bad("请求格式错误"),
    };
    let server = normalize_server(v.get("server").and_then(|x| x.as_str()).unwrap_or(""));
    let username = v
        .get("username")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let password_in = v.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let mount_enabled = v.get("mount_enabled").and_then(|x| x.as_bool()).unwrap_or(false);
    let drive_raw = v
        .get("drive")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_uppercase();
    let mount_dir_raw = v
        .get("mount_dir")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    if server.is_empty() || !server.starts_with("http://") {
        return bad("服务端地址需以 http:// 开头，例如 http://192.168.1.10:5000（当前版本本地代理暂不支持 https）");
    }
    if username.is_empty() {
        return bad("请填写用户名");
    }
    if username.contains(':') || username.contains('@') {
        return bad("用户名不能包含冒号或 @ 符号");
    }
    // 挂载方式：mount_dir 非空 = 目录模式（优先），否则盘符模式
    let mount_dir = if mount_dir_raw.is_empty() {
        String::new()
    } else {
        match normalize_mount_dir(&mount_dir_raw) {
            Ok(p) => p,
            Err(e) => return bad(&e),
        }
    };
    let d0 = drive_raw.trim_end_matches('\\').to_string();
    let drive_norm = if d0.len() == 1 && d0.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false) {
        format!("{d0}:")
    } else {
        d0
    };
    let drive = if drive_norm.is_empty() { "X:".to_string() } else { drive_norm };
    if mount_enabled && mount_dir.is_empty() {
        let ok = drive.len() == 2
            && drive.ends_with(':')
            && drive.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false);
        if !ok {
            return bad("盘符格式不正确，例如 X:");
        }
    }

    let prev = app.cfg.read().unwrap().clone();

    // 密码：留空表示不修改（仅当同一账号、同一服务端时允许）
    let password = if password_in.is_empty() {
        match &prev {
            Some(p) if p.username == username && p.normalized_server() == server => p.password(),
            _ => return bad("请填写密码"),
        }
    } else {
        password_in
    };
    if password.is_empty() {
        return bad("请填写密码");
    }

    // 通过服务端登录接口校验账号密码
    let login_url = format!("{server}/.cld/api/login");
    match app
        .http
        .post(&login_url)
        .json(&json!({ "username": username, "password": password }))
        .send()
        .await
    {
        Ok(r) => {
            let ok_status = r.status().is_success();
            let j: Value = r.json().await.unwrap_or(Value::Null);
            if !ok_status || j.get("code").and_then(|c| c.as_i64()) != Some(0) {
                let msg = j
                    .get("msg")
                    .and_then(|m| m.as_str())
                    .unwrap_or("用户名或密码错误");
                return bad(&format!("连接失败：{msg}"));
            }
        }
        Err(e) => {
            return bad(&format!("无法连接服务端（{server}）：{e}"));
        }
    }

    let port = prev.as_ref().map(|c| c.port).unwrap_or(app.port);
    let mut cfg = Config {
        server: server.clone(),
        username: username.clone(),
        password_enc: String::new(),
        port,
        mount_enabled,
        drive,
        mount_dir,
    };
    cfg.set_password(&password);
    if let Err(e) = save_config(&cfg) {
        return bad(&format!("保存配置失败：{e}"));
    }
    *app.cfg.write().unwrap() = Some(cfg);
    let _ = app.mount_tx.send(MountCmd::Reload);
    json_resp(StatusCode::OK, &json!({"ok": true, "msg": "已保存并连接"}))
}

async fn proxy(req: Request<Incoming>, app: &Arc<App>) -> Response<ResBody> {
    let cfg = match app.cfg.read().unwrap().clone() {
        Some(c) if c.is_configured() => c,
        _ => return redirect_setup(app.port),
    };
    let (parts, body) = req.into_parts();
    let pq = parts
        .uri
        .path_and_query()
        .map(|x| x.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let url = format!("{}{}", cfg.normalized_server(), pq);

    let mut headers = HeaderMap::new();
    for (name, value) in parts.headers.iter() {
        if is_hop_by_hop(name) || name == HOST || name == CONTENT_LENGTH {
            continue;
        }
        headers.append(name.clone(), value.clone());
    }
    let token = B64.encode(format!("{}:{}", cfg.username, cfg.password()));
    if let Ok(hv) = HeaderValue::from_str(&format!("Basic {token}")) {
        headers.insert(AUTHORIZATION, hv);
    }

    let len = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    let chunked = parts
        .headers
        .get(TRANSFER_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_lowercase().contains("chunked"))
        .unwrap_or(false);
    let has_body = !matches!(parts.method, Method::GET | Method::HEAD) && (len.map(|n| n > 0).unwrap_or(false) || chunked);

    let mut rb = app
        .http
        .request(parts.method.clone(), &url)
        .headers(headers);
    if has_body {
        let stream = body
            .into_data_stream()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
        rb = rb.body(reqwest::Body::wrap_stream(stream));
    }

    let resp = match rb.send().await {
        Ok(r) => r,
        Err(e) => {
            return html_message(
                StatusCode::BAD_GATEWAY,
                "无法连接文件服务",
                &format!("请确认服务端 {} 可访问、账号有效。错误：{e}", cfg.normalized_server()),
            );
        }
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut rheaders = HeaderMap::new();
    for (name, value) in resp.headers().iter() {
        if is_hop_by_hop(name) || name == CONTENT_LENGTH {
            continue;
        }
        rheaders.append(name.clone(), value.clone());
    }
    let stream = resp
        .bytes_stream()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
        .map_ok(Frame::data);
    let out_body: ResBody = BodyExt::boxed(StreamBody::new(stream));
    let mut out = Response::builder()
        .status(status)
        .body(out_body)
        .unwrap_or_else(|_| Response::new(empty_body()));
    *out.headers_mut() = rheaders;
    out
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn full_body(b: Bytes) -> ResBody {
    Full::new(b)
        .map_err(|never| -> std::io::Error { match never {} })
        .boxed()
}

fn empty_body() -> ResBody {
    full_body(Bytes::new())
}

fn json_resp(status: StatusCode, v: &Value) -> Response<ResBody> {
    let body = serde_json::to_vec(v).unwrap_or_default();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .header("cache-control", "no-store")
        .body(full_body(Bytes::from(body)))
        .unwrap()
}

fn html_response(html: &'static str) -> Response<ResBody> {
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/html; charset=utf-8")
        .header("cache-control", "no-store")
        .body(full_body(Bytes::from_static(html.as_bytes())))
        .unwrap()
}

fn redirect_setup(_port: u16) -> Response<ResBody> {
    Response::builder()
        .status(StatusCode::FOUND)
        .header("location", "/local/")
        .header("cache-control", "no-store")
        .body(empty_body())
        .unwrap()
}

fn html_message(status: StatusCode, title: &str, detail: &str) -> Response<ResBody> {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let html = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{t}</title><style>body{{font-family:system-ui,'Microsoft YaHei',sans-serif;background:#f2f4f7;margin:0;padding:48px 16px}}.box{{max-width:560px;margin:0 auto;background:#fff;border-radius:14px;padding:24px;box-shadow:0 1px 3px rgba(16,24,40,.1)}}h1{{font-size:18px;margin:0 0 10px}}p{{font-size:14px;color:#4b5563;line-height:1.7;word-break:break-all}}a{{color:#1565c0;font-size:14px}}</style></head><body><div class=\"box\"><h1>{t}</h1><p>{d}</p><p><a href=\"/local/\">打开本地控制台检查设置</a> &nbsp;|&nbsp; <a href=\"/\">重试</a></p></div></body></html>",
        t = esc(title),
        d = esc(detail)
    );
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/html; charset=utf-8")
        .header("cache-control", "no-store")
        .body(full_body(Bytes::from(html)))
        .unwrap()
}
