# 架构审查报告（2026-12-19）

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；文中 ShareClient / share-server 对应现在的 cld（cld.exe）/ cld-server。
>
> 范围：整个仓库（`server/`、`clients/`、`scripts/`、`docs/`、`dist/`）。
> 结论分两类：**已实施**（本次直接修复）与**暂缓**（记录问题与理由，留到合适时机再做）。

## 1. 现状总览

| 部分 | 说明 | 许可 |
| --- | --- | --- |
| `server/` | dufs v0.47 fork：SQLite 账号/权限/会话/日志 + `/__api__` + `/__web__` Budding 前端 + 标准 WebDAV，约 1.0 万行 | MIT OR Apache-2.0（继承上游） |
| `clients/windows-winfsp/` | Windows 客户端：本地免登录代理 + 自有 WinFsp 文件系统挂载盘符（含 installer 子 crate），约 2400 行 | MIT OR Apache-2.0 |
| `scripts/` | `build.sh` 一键构建、`prepare_payload.py` 安装包负载、`smoke-client.ps1` 挂载盘冒烟、`ui-tests/` Web UI 调试脚本 | — |
| `docs/` | 部署指南、多客户端 MVP 路线、WinFsp 调研、协议契约草稿（暂缓） | — |
| `dist/` | 分发产物（exe 不进版本库），`payload/` 为构建中间产物 | — |

三个 Rust crate（server / client / installer）**有意不合并 workspace**：客户端需要开源且许可隔离，各 crate 独立锁版本、独立构建。

## 2. 已实施

1. **项目没有版本控制（最大风险）**：仓库此前不是 git 仓库，所有历史与回滚能力缺失。
   → `git init` + 编写 `.gitignore`（排除 `**/target/`、`dist/*.exe`、`dist/payload/`、`tmpshare/`、`*.db`、`.workbuddy/`）并提交基线。
2. **`server/README.md` 是上游 dufs 的 README 残留**（CI 徽章、`cargo install dufs`、`--auth` 用法等），会误导使用者。
   → 重写为 fork 说明：fork 来源、相对上游的扩展点、保留的上游能力。
3. **许可文件缺失**：根目录与 `clients/windows-winfsp/` 均无 LICENSE 文件，而文档承诺 MIT OR Apache-2.0。
   → 复制上游 LICENSE-MIT / LICENSE-APACHE 到根目录与客户端目录（fork 衍生作品保留上游版权行）。
4. **Cargo.toml 元数据**：`server` 的 `repository` 指向上游 sigoden/dufs；三个 crate 均可被误发布。
   → 三个 crate 全部加 `publish = false`，server 的 repository 改为注释说明。
5. **调试脚本硬编码个人路径**：`scripts/ui_*.mjs` 内嵌 `C:/Users/note3510/...` 的 Chrome 路径与绝对输出目录，且与正式脚本混在一起。
   → 移入 `scripts/ui-tests/` 并附 README；Chrome 路径支持 `CHROME_BIN` 覆盖、服务端地址支持 `BASE_URL` 覆盖。
6. **vendor 遗留**：`clients/windows-winfsp/vendor/rclone.zip`、`rclone_tmp/` 为 rclone 方案遗留（已不参与构建打包）。
   → 经确认后删除，vendor 仅保留官方 WinFsp MSI。

## 3. 暂缓（已记录，不急于本次处理）

| # | 问题 | 建议方案 | 时机 |
| --- | --- | --- | --- |
| 1 | `server/src/server.rs` 近 3000 行，路由、DAV、Web、静态服务混在一起，M2 加功能会更臃肿 | 按职责拆分为 `dav.rs` / `web_handler.rs` / `static_files.rs` 等模块（行为不变的纯搬家） | M2 开工前 |
| 2 | 安装器用 `include_bytes!("../../../../dist/payload/...")` 相对路径耦合构建顺序 | 构建脚本通过环境变量把 payload 绝对路径传给 installer | 低收益，顺手时做 |
| 3 | 客户端文件句柄把整文件读入内存、关闭时整文件上传，大文件占内存且保存放大 | M2 做块级缓存 / 流式读写（与服务端分块续传一起设计） | M2 |
| 4 | 无 CI：没有自动构建、测试、`cargo-deny` 许可红线检查 | 建议先 GitHub Actions 或内部 CI 跑 `cargo test` + `cargo-deny`（禁 copyleft 依赖进入客户端） | 版本库稳定后 |
| 5 | 三个 crate 版本号都是 0.1.0，无统一发布机制 | 发布时统一 bump（可加脚本或约定），产物名可带版本号 | 首个对外版本 |
| 6 | `docs/webdav-extension-protocol-design.md` 已降级为"暂缓草稿"，与现行实现存在偏差风险 | M2 服务端功能定型后回填为正式契约，否则删除以免误用 | M2 中期 |

## 4. 保持不变的架构原则

- **服务端唯一权威**：所有业务语义（权限、配额、回收站、版本等）只在服务端实现；客户端只消费标准 WebDAV + 未来扩展接口。
- **客户端可插拔**：`clients/<name>/` 一目录一客户端，自包含依赖、构建与许可；相互不共享 crate。
- **许可红线**：客户端保持 MIT OR Apache-2.0；WinFsp 运行时用官方未修改 MSI（GPLv3 + FLOSS 例外）；CI 阶段用 `cargo-deny` 固化。
- **产物即验证**：`scripts/build.sh` 产出的 `dist/` 三件套（server / client / setup）与 `smoke-client.ps1` 是 MVP 的最小验收闭环。
