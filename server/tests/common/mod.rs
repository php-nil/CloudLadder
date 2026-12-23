//! 集成测试公共夹具：启动真实 `cld-server` 进程（隔离临时共享目录与 SQLite）。

#![allow(dead_code)]

use reqwest::blocking::{Client, Response};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct TestServer {
    child: Child,
    pub base: String,
    root: PathBuf,
}

impl TestServer {
    /// 启动服务端；`label` 用于临时目录名，`prepare` 在启动前准备共享目录内容。
    pub fn start(label: &str, prepare: impl FnOnce(&Path)) -> Self {
        let root = std::env::temp_dir().join(format!("cld-{label}-it-{}", uuid::Uuid::new_v4()));
        let share = root.join("share");
        std::fs::create_dir_all(&share).unwrap();
        prepare(&share);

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

pub fn client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

pub fn cookie_from(resp: &Response) -> String {
    resp.headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap_or("")
        .to_string()
}
