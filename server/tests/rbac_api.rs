//! RBAC 角色与目录权限 HTTP 级集成测试（P2 验收）。
//!
//! 启动真实 `cld-server` 进程（隔离临时共享目录与 SQLite），经 `/.cld/api` 与 WebDAV
//! 验证角色 CRUD / 用户多角色 / 保护规则 / 错误码 / 权限热生效 / 旧字段兼容。

use reqwest::blocking::{Client, Response};
use reqwest::Method;
use serde_json::{json, Value};
use std::io::Read;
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
        let root = std::env::temp_dir().join(format!("cld-rbac-it-{}", uuid::Uuid::new_v4()));
        let share = root.join("share");
        std::fs::create_dir_all(share.join("docs/internal")).unwrap();
        std::fs::create_dir_all(share.join("public")).unwrap();
        std::fs::create_dir_all(share.join("gallery/2024")).unwrap();
        std::fs::write(share.join("docs/a.txt"), "a").unwrap();
        std::fs::write(share.join("public/b.txt"), "b").unwrap();
        std::fs::write(share.join("root.txt"), "r").unwrap();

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
        .and_then(|s| s.split(';').next())
        .unwrap_or("")
        .to_string()
}

fn login(base: &str, username: &str, password: &str) -> String {
    let resp = client()
        .post(format!("{base}/.cld/api/login"))
        .json(&json!({"username": username, "password": password}))
        .send()
        .unwrap();
    assert_eq!(resp.status(), 200, "登录 {username} 失败");
    let cookie = cookie_from(&resp);
    assert!(cookie.starts_with("cld_sid="), "缺少会话 Cookie: {cookie}");
    cookie
}

fn api(
    base: &str,
    cookie: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut req = client()
        .request(method, format!("{base}/.cld/api{path}"))
        .header("Cookie", cookie);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().unwrap_or_default();
    let v = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, v)
}

fn api_ok(base: &str, cookie: &str, method: Method, path: &str, body: Option<Value>) -> Value {
    let (status, v) = api(base, cookie, method, path, body);
    assert_eq!(status, 200, "{path} 期望 200，实际 {status}: {v}");
    assert_eq!(v["code"], 0, "{path} 返回错误: {v}");
    v["data"].clone()
}

fn put_file(base: &str, cookie: &str, path: &str, content: &str) -> u16 {
    client()
        .put(format!("{base}{path}"))
        .header("Cookie", cookie)
        .body(content.to_string())
        .send()
        .unwrap()
        .status()
        .as_u16()
}

fn get_file(base: &str, cookie: &str, path: &str) -> (u16, String) {
    let resp = client()
        .get(format!("{base}{path}"))
        .header("Cookie", cookie)
        .send()
        .unwrap();
    let status = resp.status().as_u16();
    let mut s = String::new();
    let _ = resp.take(1024 * 64).read_to_string(&mut s);
    (status, s)
}

fn role_id(roles: &Value, name: &str) -> i64 {
    roles["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("未找到角色 {name}: {roles}"))["id"]
        .as_i64()
        .unwrap()
}

fn user_by_name(users: &Value, name: &str) -> Value {
    users["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["username"] == name)
        .unwrap_or_else(|| panic!("未找到用户 {name}: {users}"))
        .clone()
}

#[test]
fn rbac_http_end_to_end() {
    let srv = TestServer::start();
    let base = srv.base.as_str();
    let admin = login(base, "admin", "admin123");

    // ---- 内置角色与管理员保护 ----
    let roles = api_ok(base, &admin, Method::GET, "/admin/roles", None);
    assert_eq!(roles["items"].as_array().unwrap().len(), 2);
    let admin_role = role_id(&roles, "系统管理员");
    let member_role = role_id(&roles, "普通成员");

    // 403：非管理员尚不存在，用未登录验证 401，再创建普通用户验证 403
    let unauth = client()
        .get(format!("{base}/.cld/api/admin/roles"))
        .send()
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // 系统角色保护：admin 权限固定/不可改名/不可删；member 可改权限但不可改名/不可删
    assert_eq!(api(base, &admin, Method::PUT, &format!("/admin/roles/{admin_role}"), Some(json!({"permissions": []}))).0, 400);
    assert_eq!(api(base, &admin, Method::PUT, &format!("/admin/roles/{admin_role}"), Some(json!({"name": "改名"}))).0, 400);
    assert_eq!(api(base, &admin, Method::DELETE, &format!("/admin/roles/{admin_role}"), None).0, 400);
    assert_eq!(api(base, &admin, Method::PUT, &format!("/admin/roles/{member_role}"), Some(json!({"name": "改名"}))).0, 400);
    assert_eq!(api(base, &admin, Method::DELETE, &format!("/admin/roles/{member_role}"), None).0, 400);
    let member = api_ok(
        base,
        &admin,
        Method::PUT,
        &format!("/admin/roles/{member_role}"),
        Some(json!({"description": "默认只读公开目录", "permissions": [{"path": "/public", "perm": "ro"}]})),
    );
    assert_eq!(member["permissions"], json!([{"path": "/public", "perm": "ro"}]));

    // ---- 角色 CRUD 与错误码 ----
    assert_eq!(api(base, &admin, Method::POST, "/admin/roles", Some(json!({"name": "A"}))).0, 400);
    assert_eq!(
        api(base, &admin, Method::POST, "/admin/roles", Some(json!({"name": "格式错误", "permissions": [{"path": "/x", "perm": "xx"}]}))).0,
        400
    );
    assert_eq!(
        api(base, &admin, Method::POST, "/admin/roles", Some(json!({"name": "重复路径", "permissions": [{"path": "/a", "perm": "ro"}, {"path": "/a/", "perm": "rw"}]}))).0,
        400
    );
    let project = api_ok(
        base,
        &admin,
        Method::POST,
        "/admin/roles",
        Some(json!({
            "name": "项目组",
            "description": "项目文档",
            "permissions": [{"path": "/docs", "perm": "ro"}]
        })),
    );
    let project_id = project["id"].as_i64().unwrap();
    assert_eq!(project["builtin_key"], Value::Null);
    assert_eq!(project["member_count"], 0);

    // 重名 409；不存在 404
    assert_eq!(api(base, &admin, Method::POST, "/admin/roles", Some(json!({"name": "项目组"}))).0, 409);
    assert_eq!(api(base, &admin, Method::GET, "/admin/roles/999999", None).0, 404);
    assert_eq!(api(base, &admin, Method::PUT, "/admin/roles/999999", Some(json!({"description": "x"}))).0, 404);
    assert_eq!(api(base, &admin, Method::DELETE, "/admin/roles/999999", None).0, 404);

    // 更新（改名 + 子路径覆盖）
    let updated = api_ok(
        base,
        &admin,
        Method::PUT,
        &format!("/admin/roles/{project_id}"),
        Some(json!({
            "name": "项目组二",
            "permissions": [{"path": "/docs", "perm": "ro"}, {"path": "/docs/internal", "perm": "rw"}]
        })),
    );
    assert_eq!(updated["name"], "项目组二");
    assert_eq!(updated["permissions"].as_array().unwrap().len(), 2);
    let detail = api_ok(base, &admin, Method::GET, &format!("/admin/roles/{project_id}"), None);
    assert_eq!(detail["members"], json!([]));

    // 复制 + 删除副本
    let copy = api_ok(base, &admin, Method::POST, &format!("/admin/roles/{project_id}/copy"), Some(json!({})));
    assert_eq!(copy["name"], "项目组二 副本");
    assert_eq!(copy["permissions"], updated["permissions"]);
    let copy_id = copy["id"].as_i64().unwrap();
    let deleted = api_ok(base, &admin, Method::DELETE, &format!("/admin/roles/{copy_id}"), None);
    assert_eq!(deleted["moved_to_member"], json!([]));

    // ---- 用户多角色、有效权限、目录接口 ----
    assert_eq!(
        api(base, &admin, Method::POST, "/admin/users", Some(json!({"username": "alice", "password": "pass1234", "role_ids": [member_role, project_id]}))).0,
        200
    );
    assert_eq!(api(base, &admin, Method::POST, "/admin/users", Some(json!({"username": "alice", "password": "pass1234", "role_ids": [member_role]}))).0, 409);
    assert_eq!(api(base, &admin, Method::POST, "/admin/users", Some(json!({"username": "alice2", "password": "pass1234", "role_ids": [999999]}))).0, 404);
    assert_eq!(api(base, &admin, Method::POST, "/admin/users", Some(json!({"username": "alice3", "password": "pass1234", "role_ids": []}))).0, 400);

    let users = api_ok(base, &admin, Method::GET, "/admin/users", None);
    let alice = user_by_name(&users, "alice");
    let alice_id = alice["id"].as_i64().unwrap();
    assert_eq!(alice["roles"].as_array().unwrap().len(), 2);
    let eff = alice["effective_perms"].as_array().unwrap();
    let find_eff = |p: &str| eff.iter().find(|r| r["path"] == p).cloned();
    assert_eq!(find_eff("/public").unwrap()["perm"], "ro");
    assert_eq!(find_eff("/public").unwrap()["sources"], json!([format!("role:{member_role}")]));
    assert_eq!(find_eff("/docs").unwrap()["perm"], "ro");
    assert_eq!(find_eff("/docs/internal").unwrap()["perm"], "rw");
    assert_eq!(find_eff("/docs/internal").unwrap()["sources"], json!([format!("role:{project_id}")]));
    assert!(find_eff("/gallery").is_none());

    let dirs = api_ok(base, &admin, Method::GET, "/admin/dirs?path=/", None);
    let names: Vec<&str> = dirs["children"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"docs") && names.contains(&"public") && names.contains(&"gallery"));
    assert!(!names.contains(&"root.txt"), "文件不应出现在目录选择器");
    assert_eq!(dirs["has_children"], true);
    let docs_dirs = api_ok(base, &admin, Method::GET, "/admin/dirs?path=/docs", None);
    assert_eq!(docs_dirs["children"].as_array().unwrap()[0]["path"], "/docs/internal");
    assert_eq!(api(base, &admin, Method::GET, "/admin/dirs?path=/not-exist", None).0, 404);

    // ---- 非管理员 403 + 权限热生效（旧会话立即生效） ----
    let alice_cookie = login(base, "alice", "pass1234");
    assert_eq!(api(base, &alice_cookie, Method::GET, "/admin/roles", None).0, 403);
    assert_eq!(api(base, &alice_cookie, Method::GET, "/admin/users", None).0, 403);
    assert_eq!(api(base, &alice_cookie, Method::GET, "/admin/dirs", None).0, 403);
    assert_eq!(get_file(base, &alice_cookie, "/docs/a.txt").0, 200);
    assert_eq!(get_file(base, &alice_cookie, "/root.txt").0, 403);
    assert_eq!(put_file(base, &alice_cookie, "/docs/new.txt", "x"), 403);
    assert_eq!(put_file(base, &alice_cookie, "/docs/internal/new.txt", "x"), 201);
    assert_eq!(put_file(base, &alice_cookie, "/public/new.txt", "x"), 403);

    // 修改角色权限：/docs 提升为 rw；alice 不重新登录，旧 Cookie 立即按新权限
    api_ok(
        base,
        &admin,
        Method::PUT,
        &format!("/admin/roles/{project_id}"),
        Some(json!({"permissions": [{"path": "/docs", "perm": "rw"}]})),
    );
    assert_eq!(put_file(base, &alice_cookie, "/docs/new.txt", "x"), 201);
    assert_eq!(get_file(base, &alice_cookie, "/docs/new.txt").1, "x");

    // ---- 删除角色兜底 + 零角色 / 最后管理员保护 ----
    let bob = api_ok(
        base,
        &admin,
        Method::POST,
        "/admin/users",
        Some(json!({"username": "bob", "password": "pass1234", "role_ids": [project_id]})),
    );
    let bob_id = bob["id"].as_i64().unwrap();
    let (st, v) = api(base, &admin, Method::PUT, &format!("/admin/roles/{project_id}/members"), Some(json!({"user_ids": []})));
    assert_eq!(st, 400, "零角色成员移出应被拒绝: {v}");
    assert!(v.to_string().contains("仅属于该角色") || v.to_string().contains("没有任何角色"), "{v}");
    let removed = api_ok(base, &admin, Method::DELETE, &format!("/admin/roles/{project_id}"), None);
    assert_eq!(removed["moved_to_member"], json!(["bob"]));
    let users = api_ok(base, &admin, Method::GET, "/admin/users", None);
    let bob_after = user_by_name(&users, "bob");
    assert_eq!(bob_after["roles"].as_array().unwrap().len(), 1);
    assert_eq!(bob_after["roles"][0]["builtin_key"], "member");
    assert!(bob_after["effective_perms"].as_array().unwrap().iter().any(|r| r["path"] == "/public" && r["perm"] == "ro"));
    let alice_after = user_by_name(&users, "alice");
    assert_eq!(alice_after["roles"].as_array().unwrap().len(), 1);
    assert_eq!(alice_after["roles"][0]["builtin_key"], "member");
    assert!(alice_after["effective_perms"].as_array().unwrap().iter().all(|r| r["path"] != "/docs"));

    // 用户至少一个角色
    assert_eq!(api(base, &admin, Method::PUT, &format!("/admin/users/{alice_id}"), Some(json!({"role_ids": []}))).0, 400);
    // 最后一名管理员不可降级/删除
    let admin_user_id = user_by_name(&users, "admin")["id"].as_i64().unwrap();
    let (st, v) = api(base, &admin, Method::PUT, &format!("/admin/users/{admin_user_id}"), Some(json!({"role_ids": [member_role]})));
    assert_eq!(st, 400, "最后管理员降级应被拒绝: {v}");
    assert_eq!(api(base, &admin, Method::DELETE, &format!("/admin/users/{admin_user_id}"), None).0, 400);

    // ---- 旧字段兼容：role_mode 与 perms_text/perms 仍表示个人附加权限 ----
    let promoted = api_ok(base, &admin, Method::PUT, &format!("/admin/users/{alice_id}"), Some(json!({"role_mode": "admin"})));
    assert_eq!(promoted["is_admin"], true);
    assert!(promoted["roles"].as_array().unwrap().iter().any(|r| r["builtin_key"] == "admin"));
    assert_eq!(promoted["effective_admin"], true);
    let demoted = api_ok(base, &admin, Method::PUT, &format!("/admin/users/{alice_id}"), Some(json!({"role_mode": "user", "perms_text": "/private:ro"})));
    assert_eq!(demoted["is_admin"], false);
    assert_eq!(demoted["roles"].as_array().unwrap().len(), 1);
    assert_eq!(demoted["roles"][0]["builtin_key"], "member");
    assert_eq!(demoted["perms"], json!([{"path": "/private", "perm": "ro"}]));
    let eff2 = demoted["effective_perms"].as_array().unwrap();
    let direct = eff2.iter().find(|r| r["path"] == "/private").expect("应包含个人附加权限");
    assert_eq!(direct["perm"], "ro");
    assert_eq!(direct["sources"], json!(["direct"]));
    // 显式 role_ids 时忽略旧字段 is_admin/role_mode
    let explicit = api_ok(base, &admin, Method::PUT, &format!("/admin/users/{alice_id}"), Some(json!({"role_ids": [member_role], "is_admin": true, "role_mode": "admin"})));
    assert_eq!(explicit["is_admin"], false);
    assert_eq!(explicit["roles"].as_array().unwrap().len(), 1);

    // 不存在的用户 404
    assert_eq!(api(base, &admin, Method::PUT, "/admin/users/999999", Some(json!({"role_ids": [member_role]}))).0, 404);

    // 清理：删除测试用户
    assert_eq!(api(base, &admin, Method::DELETE, &format!("/admin/users/{bob_id}"), None).0, 200);
    assert_eq!(api(base, &admin, Method::DELETE, &format!("/admin/users/{alice_id}"), None).0, 200);

    let _ = &srv.root;
}
