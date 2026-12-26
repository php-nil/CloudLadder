# clients/ — 多客户端实现

服务端只有一个（`../server/`），是所有业务功能与对外协议的**唯一实现方**。
客户端可以有多个，放在本目录下：**一个子目录 = 一个可独立构建/发布的客户端实现**，各自决定技术栈、依赖、安装器与许可，只通过服务端的 HTTP 接口（标准 WebDAV + `/.cld/api` + 后续扩展接口）消费能力。

| 目录 | 说明 | 状态 |
| --- | --- | --- |
| `windows-winfsp/` | Windows 盘符客户端 `cld.exe`（本地免登录代理 + 控制台 + 自有 WinFsp 文件系统），自带 `installer/` 与 `vendor/` | 可用（M1 + M3 块级缓存，2026-12-25）：自有 WinFsp 文件系统（`src/fs/{winfsp,core,handle,block,convert}.rs`）+ 标准 WebDAV 挂载；支持盘符与目录挂载点（默认 `C:\CloudLadder`，目录由 WinFsp 创建/卸载时移除）；元数据 TTL 缓存 + 1 MiB 块级 Range 懒加载/块级 LRU 缓存（`src/cache.rs`）；写修改落本地 spool，关闭时 ≤8 MiB 原子 `PUT`、>8 MiB 走 `/.cld/api/uploads` 分块上传；已移除 rclone |
| `cli/` | 跨平台命令行客户端 `cld-cli`（Rust，独立 crate）：文件、历史版本、回收站、共享链接、分块续传、用量/设备、`sync pull` 增量同步 | 可用（MVP，2026-12-19）：仅消费公开 WebDAV + `/.cld/api`，详见 `cli/README.md` |

后续客户端按需新增（不预先建空目录），例如：`web/`（独立 PWA/SPA）、`desktop-gui/`（壳客户端）、`mobile/` 等——可以用任意语言与框架，不必是 Rust。

> 与 `../gateways/` 的区别：`clients/` 是装在用户侧的消费方；`gateways/` 是部署在服务端侧的可选协议入口（如 `gateways/smb/` 让系统自带 SMB 客户端零安装接入），不装在用户机器上，业务语义同样只在服务端裁决。

## 约定

1. **目录自包含**：依赖清单/锁文件、源码、资源、`vendor/`、安装器、说明都放在各自目录内；客户端之间不互相依赖，也不共享可变代码。
2. **协议/功能逻辑不散落在客户端**：客户端只是服务端 HTTP 表面的消费者；能用标准 WebDAV 就不碰私有接口。业务语义（权限、回收站、版本、配额等）只在服务端实现一次。
3. **新增客户端**：建 `clients/<name>/`，写清“客户端类型 / 依赖 / 如何构建 / 对接服务端哪些接口”；在根 `scripts/build.sh` 增加对应目标（或提供 `clients/<name>/build.sh`），并在上表登记。
4. **许可各自负责**：各客户端自行声明许可与第三方依赖义务。例如 `windows-winfsp/` 使用 WinFsp 运行时，需遵守其 FLOSS 例外或商业授权（见 `docs/winfsp-oss-research.md` §9）；这不会影响其它客户端。
