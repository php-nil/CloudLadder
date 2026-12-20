//! 数据层改造（§4.4 剩余项）HTTP 级验收：
//! 访问日志异步批量落库 + 键集分页 + 缓存总数、`/api/admin/metrics` 指标、
//! 会话缓存注销即时失效、Basic 密码校验缓存与默认 `[storage]` PRAGMA。

use reqwest::blocking::{Client, Response};
use serde_json::{json, Value};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct TestServer {
    child: Child,
    base: String,
    root: PathBuf,
}

impl TestServer {
    fn start() -> Self {
        let root = std::env::temp_dir().join(format!("cld-data-it-{}", uuid::Uuid::new_v4()));
        let share = root.join("share");
        std::fs::create_dir_all(&share).unwrap();
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let exe = env!("CARGO_BIN_EXE_cld-server");
        let child = Command::new(exe)
            .arg(&share)
            .args(["-b", "127.0.0.1", "-p", &port.to_string(), "--admin-password", "admin123"])
            .arg("--db")
            .arg(root.join("test.db"))
            .arg("--data-dir")
            .arg(root.join("data"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cld-server");
        let srv = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            root,
        };
        srv.wait_ready();
        srv
    }

    fn wait_ready(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(r) = reqwest::blocking::get(format!("{}/.cld/health", self.base)) {
                if r.status().is_success() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("服务端未在 20s 内就绪");
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

fn cookie_from(resp: &Response) -> String {
    resp.headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .unwrap_or("")
        .to_string()
}

fn api_json(resp: Response) -> Value {
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    assert!(status.is_success(), "HTTP {status}: {text}");
    let v: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(v["code"], 0, "{v}");
    v["data"].clone()
}

#[test]
fn logs_keyset_metrics_auth_cache_and_storage_pragmas() {
    let srv = TestServer::start();
    let c = client();

    // 0) WebDAV 初始准备与 6 次读取（Basic 走 auth_digest 哈希校验缓存；访问日志走异步队列）
    for _ in 0..5 {
        let r = c
            .get(format!("{}/hello.txt", srv.base))
            .basic_auth("admin", Some("admin123"))
            .send()
            .unwrap();
        assert_eq!(r.status().as_u16(), 404, "文件尚不存在也算业务请求并记日志");
    }
    let r = c
        .put(format!("{}/hello.txt", srv.base))
        .basic_auth("admin", Some("admin123"))
        .body("hello")
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 201);
    for _ in 0..5 {
        let r = c
            .get(format!("{}/hello.txt", srv.base))
            .basic_auth("admin", Some("admin123"))
            .send()
            .unwrap();
        assert_eq!(r.status().as_u16(), 200);
    }

    // 1) 轮询日志直到异步队列批量落库（最多 2s）
    let mut total = 0i64;
    for _ in 0..40 {
        let data = api_json(
            c.get(format!("{}/.cld/api/admin/logs?page=1&pageSize=2", srv.base))
                .basic_auth("admin", Some("admin123"))
                .send()
                .unwrap(),
        );
        total = data["total"].as_i64().unwrap_or(0);
        if total >= 10 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(total >= 10, "访问日志应由异步队列批量落库（total={total}）");

    // 2) 页码模式仍返回 {items, total, page, pageSize}
    let page = api_json(
        c.get(format!("{}/.cld/api/admin/logs?page=2&pageSize=2", srv.base))
            .basic_auth("admin", Some("admin123"))
            .send()
            .unwrap(),
    );
    assert_eq!(page["page"], 2);
    assert_eq!(page["pageSize"], 2);
    assert_eq!(page["items"].as_array().unwrap().len(), 2);

    // 3) 键集分页（before_id）：逐页按 id 倒序、无重叠、无遗漏，直到 has_more=false
    let mut seen_ids: Vec<i64> = Vec::new();
    let mut cursor: Option<i64> = None;
    for _ in 0..20 {
        let url = match cursor {
            None => format!("{}/.cld/api/admin/logs?pageSize=3&before_id=", srv.base),
            Some(id) => format!("{}/.cld/api/admin/logs?pageSize=3&before_id={id}", srv.base),
        };
        let data = api_json(
            c.get(&url)
                .basic_auth("admin", Some("admin123"))
                .send()
                .unwrap(),
        );
        let items = data["items"].as_array().unwrap();
        assert!(items.len() <= 3);
        for item in items {
            let id = item["id"].as_i64().unwrap();
            if let Some(prev) = seen_ids.last() {
                assert!(id < *prev, "键集分页必须严格按 id 倒序：{id} < {prev}");
            }
            if let Some(cur) = cursor {
                assert!(id < cur, "下一页所有 id 必须小于游标 {cur}");
            }
            seen_ids.push(id);
        }
        let has_more = data["has_more"].as_bool().unwrap();
        let next = data["next_before_id"].as_i64();
        assert_eq!(has_more, next.is_some(), "has_more 与 next_before_id 一致");
        assert_eq!(data["total"].as_i64().unwrap(), total, "总数来自缓存且保持一致");
        if !has_more {
            break;
        }
        cursor = next;
    }
    assert_eq!(seen_ids.len() as i64, total, "键集翻页覆盖全部日志");
    let mut sorted = seen_ids.clone();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(sorted, seen_ids, "全局无重复且严格倒序");

    // 过滤条件 + 键集
    let filtered = api_json(
        c.get(format!(
            "{}/.cld/api/admin/logs?pageSize=100&before_id=&username=admin&method=GET",
            srv.base
        ))
        .basic_auth("admin", Some("admin123"))
        .send()
        .unwrap(),
    );
    let fitems = filtered["items"].as_array().unwrap();
    assert!(fitems.len() >= 10);
    assert!(fitems
        .iter()
        .all(|i| i["username"] == "admin" && i["method"] == "GET"));

    // 4) 指标接口：DB 耗时/锁等待、Basic 哈希校验缓存命中、访问日志队列、PRAGMA 默认值
    let metrics = api_json(
        c.get(format!("{}/.cld/api/admin/metrics", srv.base))
            .basic_auth("admin", Some("admin123"))
            .send()
            .unwrap(),
    );
    assert!(metrics["db"]["blocking_calls"].as_u64().unwrap() > 0);
    assert!(metrics["db"]["writer_locks"].as_u64().unwrap() > 0);
    assert!(metrics["access_log"]["inserted"].as_u64().unwrap() >= 10);
    assert_eq!(metrics["access_log"]["dropped"], 0);
    assert!(
        metrics["basic_hash_cache"]["hits"].as_u64().unwrap() > 0,
        "重复 Basic 请求应命中 sha512-crypt 校验缓存: {metrics}"
    );
    assert_eq!(metrics["pragma"]["synchronous"], "full");
    assert_eq!(metrics["pragma"]["cache_size_kib"], 4096);
    assert_eq!(metrics["pragma"]["temp_store"], "memory");

    // 未登录访问指标接口被拒绝
    let unauth = c
        .get(format!("{}/.cld/api/admin/metrics", srv.base))
        .send()
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // 5) 会话缓存：登录 → 两次 /api/me（第二次命中缓存）→ 注销后同一 Cookie 立即 401
    let login = c
        .post(format!("{}/.cld/api/login", srv.base))
        .json(&json!({"username": "admin", "password": "admin123"}))
        .send()
        .unwrap();
    assert!(login.status().is_success());
    let cookie = cookie_from(&login);
    assert!(cookie.starts_with("cld_sid="), "{cookie}");
    for _ in 0..2 {
        let me = api_json(
            c.get(format!("{}/.cld/api/me", srv.base))
                .header("cookie", &cookie)
                .send()
                .unwrap(),
        );
        assert_eq!(me["username"], "admin");
    }
    let logout = c
        .post(format!("{}/.cld/api/logout", srv.base))
        .header("cookie", &cookie)
        .send()
        .unwrap();
    assert!(logout.status().is_success());
    let after = c
        .get(format!("{}/.cld/api/me", srv.base))
        .header("cookie", &cookie)
        .send()
        .unwrap();
    assert_eq!(after.status().as_u16(), 401, "注销必须立即失效（缓存同步清除）");
    let metrics2 = api_json(
        c.get(format!("{}/.cld/api/admin/metrics", srv.base))
            .basic_auth("admin", Some("admin123"))
            .send()
            .unwrap(),
    );
    assert!(metrics2["db"]["session_cache_hits"].as_u64().unwrap() >= 1);
}
