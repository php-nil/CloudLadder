# 通云梯 (CloudLadder) — 文件共享（cld / cld-server）最小可用版本 (MVP)

> 产品命名（2026-12-19）：中文正式名 **通云梯**，英文/程序内部名 **CloudLadder**，程序内部统一短名 **`cld`**。

基于 [dufs](https://github.com/sigoden/dufs) 的 Windows 文件共享方案：

- **服务端 `cld-server.exe`**：dufs 内核（HTTP / WebDAV） + SQLite（账号、角色与目录权限、会话、操作日志） + Budding 实现的 Web 管理端与用户端 + 可选内嵌 SMB 网关（`server/src/smb/`，默认关闭）。
- **客户端 `cld.exe`**：本机常驻，提供 **本地免登录网页代理**（浏览器访问本地端口直接进入服务端 Web，无需再登录），并通过 **自有 WinFsp 文件系统**（内嵌于客户端的 `winfsp_wrs` 绑定，不再使用 rclone）把服务端标准 WebDAV 挂载为 Windows 盘符或目录挂载点（资源管理器直接用，体验类似 SMB 映射盘）。
- **命令行客户端 `cld-cli.exe`**：跨平台（Windows / macOS / Linux），只消费服务端公开接口（详见 `clients/cli/README.md`）。
- **安装程序 `CloudLadder-Setup.exe`**：双击安装（自动请求管理员权限、内嵌客户端与 WinFsp MSI、写入开机自启动、创建桌面/开始菜单快捷方式、注册卸载程序与「应用和功能」卸载项、安装完打开首次设置页面）；内嵌通云梯 Logo 图标。

> 当前目标为 MVP：**服务端只有一个**，功能与接口都在服务端实现；**客户端可以有多个**（`clients/` 下各自独立），当前有 `clients/windows-winfsp/`（Windows 挂载客户端 `cld.exe`）与 `clients/cli/`（跨平台命令行客户端 `cld-cli`）。**可选零安装接入**：服务端可开启内嵌 SMB 网关（`server/src/smb/`，config `[smb]` 默认关闭，功能验证级）；`gateways/smb/`（Python + impacket）已冻结为测试 oracle（见 `gateways/README.md`）。先让功能跑起来可用，协议固化后置（见 `docs/multi-client-mvp-plan.md`）。
>
> **完整安装、部署、升级、卸载、验收与排查见 [`docs/install-deploy.md`](docs/install-deploy.md)。**

---

## 一、目录结构

```
dufs/
├─ server/                             # 唯一服务端（Rust，fork 自 dufs v0.47）
│  ├─ src/api.rs                       # /.cld/api/* JSON API（登录、文件、角色与权限、用户、日志）
│  ├─ src/m2_api.rs                    # M2 接口：回收站/历史版本/共享链接/分块上传/配额/设备/会话/变更
│  ├─ src/share.rs                     # 公开共享链接路由 /.cld/share/<token>[/<subpath>]
│  ├─ src/web.rs                       # /.cld/web/* 内置 Budding 前端资源
│  ├─ src/routes.rs                    # 路由与 /.cld 保留命名空间单一事实源（public_url 含 path_prefix）
│  ├─ src/session.rs                   # Cookie / Bearer / Basic 会话解析（设备令牌可作 Basic 密码）
│  ├─ src/fs_path.rs                   # WebDAV 与 API 共用的文件路径解析与越界防护
│  ├─ src/data_layout.rs               # M2 数据目录（data-dir）：默认位置、子目录初始化与隔离自检
│  ├─ src/file_service.rs              # 共享文件服务层：原子写入/版本/回收站/配额/归属/变更日志统一出口
│  ├─ src/store.rs                     # SQLite：users / perms / sessions / logs / meta + M2 表 + RBAC 表（roles / role_perms / user_roles，schema v6：含 objects / blob_refs 版本对象库、日志/变更治理索引；单写连接 + 只读连接池）
│  ├─ src/auth.rs                      # 原 dufs 鉴权 + AuthHandle（可热更新）+ access_for_user（auth_digest.rs 为 HTTP 认证原语）
│  ├─ src/server.rs                    # 请求入口/日志/CORS、路由与方法分发、鉴权衔接
│  ├─ src/dav.rs                       # WebDAV/文件方法（上传下载、Range、PROPFIND、COPY/MOVE/LOCK 等）
│  ├─ src/listing.rs                   # 目录项元数据、PROPFIND XML 与可见性过滤
│  ├─ src/archive.rs                   # 目录 ?zip 打包下载与受限目录遍历流
│  ├─ src/smb/                         # 可选内嵌 SMB 网关（config [smb] 默认关闭）：proto/ntlm/info/conn
│  ├─ src/main.rs                      # 初始化 DB、默认管理员、build_access_control
│  ├─ tests/rbac_api.rs                # RBAC 集成测试（角色/权限 API 与 WebDAV 热生效）
│  └─ assets/web/                      # Budding 运行时 + app.js + rbac.js/css + pages/*.json（登录/文件/概览/RBAC/用户/日志等）+ versions.html / upload.html
├─ clients/                            # 多客户端：每个子目录自包含、独立依赖与构建（见 clients/README.md）
│  ├─ windows-winfsp/                  # Windows 挂载客户端（cld.exe）
│  │  ├─ src/main.rs                   # 单实例、启动流程、--setup / --autostart
│  │  ├─ src/config.rs                 # 配置（DPAPI 加密保存密码）、WinFsp 安装检测、目录挂载点校验
│  │  ├─ src/proxy.rs                  # 127.0.0.1 本地 HTTP：/local 控制台 + 反向代理注入 Basic 认证
│  │  ├─ src/console.html              # 本地控制台页面（通云梯品牌：首次设置 / 状态 / 重新挂载 / 卸载）
│  │  ├─ src/cache.rs                  # PROPFIND 元数据 TTL 缓存 + 整文件 GET LRU 缓存
│  │  ├─ src/webdav.rs                 # 标准 WebDAV 客户端（PROPFIND / GET / PUT / MKCOL / DELETE / MOVE）
│  │  ├─ src/fs.rs                     # 自有 WinFsp 文件系统回调实现（列目录 / 读写 / 改名 / 删除 / 卷信息）
│  │  ├─ src/mount.rs                  # 挂载管理：独立文件系统线程 + 失败重试 + 清理旧 rclone 遗留
│  │  ├─ build.rs                      # WinFsp delay-load + 嵌入 Logo 图标（rc.exe）
│  │  ├─ installer/                    # 安装程序（Rust）：安装 + 快捷方式（shortcut.rs）+ Uninstall.exe + 卸载项（同一 exe 支持 --uninstall）
│  │  └─ vendor/                       # 该客户端专用第三方二进制：winfsp-2.2.26323.msi（官方未修改 MSI）
│  └─ cli/                             # 跨平台命令行客户端（cld-cli，Rust 独立 crate）
│     ├─ src/{main,api,config,files,m2,sync,util}.rs  # 登录/设备令牌、文件、M2 命令、sync pull、工具
│     └─ README.md                     # 命令与同步语义说明
├─ gateways/                           # 可选协议网关（部署在服务端侧；见 gateways/README.md）
│  └─ smb/                             # SMB 网关（原 smb-oracle，Python + impacket）：SMB2 → 公开 HTTP；已冻结为测试 oracle
├─ assets/brand/                       # 通云梯品牌 Logo：logo.svg / logo-lockup.svg / app.ico / PNG 预览
├─ tests/                              # 测试脚本与测试产物（详见 tests/README.md）
│  ├─ corpus/                          # SMB 回放语料 cases.py + 执行器 run_corpus.py
│  ├─ ui/                              # Web UI 冒烟脚本（CDP，无 npm 依赖；env.mjs 统一浏览器/路径解析）
│  ├─ smoke-client.ps1                 # 挂载冒烟（盘符或目录挂载点）
│  ├─ smoke-cli.ps1                    # CLI 客户端端到端冒烟（隔离服务端，78 项）
│  ├─ smoke-smb.py                     # 内嵌 SMB 网关冒烟（impacket 直连，10 项）
│  ├─ ci-mount-smoke.ps1               # 客户端挂载端到端编排（CI 与本地共用）
│  ├─ test-installer.ps1               # 安装/卸载隔离验证（快捷方式、卸载程序、注册项，31 项）
│  └─ h2_check.py                      # 服务端 HTTP/2 冒烟（验证 Connection: close 仅 HTTP/1.1 注入）
├─ docs/                               # 方案与契约文档（分类文档索引见 AGENTS.md 第六节）
│  ├─ architecture-review.md           # 架构审查报告（问题清单与处理决策）
│  ├─ admin-role-permission-design.md  # 角色与目录权限（RBAC）设计、决策与实施结果（原型在 prototypes/）
│  ├─ install-deploy.md                # 安装与部署指南索引（子文档在 install-deploy/：服务端部署、客户端与权限、验收排查、构建与路径）
│  ├─ multi-client-mvp-plan.md         # 当前主线：单服务端 + 多客户端 + 功能优先路线
│  ├─ m2-foundation.md                 # M2 地基：数据目录、schema v2/v3/v4 表结构、共享文件服务层、保留策略
│  ├─ m2-features.md                   # M2 #1–#6 功能接口与行为汇总（已实现）
│  ├─ http-url-plan.md                 # HTTP URL 统一规划索引（子文档在 http-url-plan/：现状、统一方案、实施与决策）
│  ├─ smb-oracle-shim.md               # SMB 网关设计与内嵌 SMB 网关说明（§0）、运行与产品化门槛
│  ├─ smb-gap-matrix.md                # SMB2 ↔ 现有 HTTP 契约缺口矩阵与 gap ID
│  ├─ winfsp-oss-research.md           # WinFsp 调研与客户端选型索引（子文档在 winfsp-oss-research/）
│  ├─ webdav-extension-protocol-design.md  # 服务端契约草稿（暂缓；索引，子文档在同名目录）
│  ├─ prototypes/                      # 交互原型（admin-role-permission.html）
│  └─ changes/                         # 每日详细变更记录（YYYY-MM-DD.md）
├─ scripts/                            # 构建与资源生成脚本
│  ├─ build.sh                         # 一键构建
│  ├─ prepare_payload.py               # 准备安装包负载（客户端 + WinFsp MSI）
│  └─ make_icon.py                     # 由 SVG 生成 app.ico 与 Logo PNG（Chromium 无头渲染）
└─ dist/                               # 构建产物
```

---

## 二、快速开始

### 1. 构建

需要 Rust（MSVC 工具链）与 Python 3：

```bash
bash scripts/build.sh
```

产物在 `dist/`：`cld-server.exe`、`cld.exe`、`cld-cli.exe`、`CloudLadder-Setup.exe`。

### 2. 启动服务端

推荐方式：把 `config.toml` 放在 `cld-server.exe` **同一目录**，直接运行 `cld-server.exe` 即可，启动时自动读取（无需任何命令行参数）。可从 `dist/config.toml.example` 复制修改：

```toml
serve-path = "D:/Share"      # 共享目录
bind = "0.0.0.0"             # 监听地址（也可写 ["0.0.0.0", "::"]）
port = 5000                  # 端口
db = "cld-server.db"       # SQLite 数据库
admin-password = "admin123"  # 首次初始化管理员密码
log-file = "cld-server.log"
```

- 配置文件优先级：`-c/--config <file>`（或 `DUFS_CONFIG`）> 程序目录下的 `config.toml`；不存在时退回默认值 / 命令行参数。命令行参数 / `DUFS_*` 环境变量覆盖配置文件同名项。
- `config.toml` 中的相对路径（`serve-path`、`db`、`log-file`、`tls-cert`、`tls-key`）相对于 `config.toml` 所在目录解析；`db` 缺省时数据库也放同目录。完整配置项见 `server/config.toml.example`；未知配置项或写错位置（如把 `sort` 写在顶层而非 `[set]` 下）直接报错。
- M2 已全部实现（详见 `docs/m2-features.md`、`docs/m2-foundation.md`）：数据目录 `data-dir`（`versions/`、`recycle/`、`uploads/`、schema v5 起另有 `objects/` 版本对象库）与 `[retention]`；WebDAV 与 `/.cld/api/files/*` 统一经 `FileService` 原子写入/版本/回收站/配额/变更日志；新增回收站、历史版本、共享链接、分块续传、配额（超限 507）、设备凭据与会话、变更日志接口及对应 Web 页（夹带 `versions.html`、`upload.html`）。
- RBAC 已实现（2026-12-20，schema v4，见 `docs/admin-role-permission-design.md` §11）：内置「系统管理员」「普通成员」+ 自定义角色，多角色并集（同路径 `rw > ro`，子路径优先）；`users.perms` 为个人附加权限；Web 新增「角色与权限」页并重做「用户管理」页。Windows 客户端接入 M2 排入 M3。
- 数据层与版本存储（2026-12-20，schema v5/v6，见 `docs/nas-expansion-feasibility.md`）：历史版本使用 `data-dir/objects/` 内容寻址对象库（CAS 去重 + 引用计数）；`Store` 单写连接 + 只读连接池；配额用量查询走主键范围扫描；`[retention]` 新增 `log-retain-days` / `change-retain-days`（默认 90 天），每小时周期维护裁剪日志/变更/版本/回收站/对象；变更游标过期时 `cld-cli sync pull` 自动全量重扫。
- 仍兼容原有 YAML 配置（`-c config.yaml`，解析规则不变）。

也可以用命令行参数启动：

```powershell
# 最简单的用法：共享 D:\Share 目录，监听 0.0.0.0:5000
.\dist\cld-server.exe D:\Share -b 0.0.0.0 -p 5000 --allow-all

# 指定数据库位置与初始管理员密码（首次启动时生效）
.\dist\cld-server.exe D:\Share --db D:\share\data.db --admin-password "YourPass123"
```

- 首次启动且数据库中没有用户时，会创建管理员 `admin`，密码取 `--admin-password`（或 config.toml 的 `admin-password`）/ 环境变量 `SHARE_ADMIN_PASSWORD`，都没有则为 `admin123`（启动日志会打印提示，请登录后修改）。
- 数据库默认在配置文件同目录（无配置文件时在当前目录）的 `cld-server.db`。**账号、目录权限、会话、操作日志都在其中**，不再使用 `--auth` 规则。
- **数据库 / 日志 / 配置文件必须放在共享目录之外**：启动时自检发现它们位于 `serve-path` 内会直接报错退出（防止被 Web/WebDAV 下载）。
- 服务端已默认放开 `--allow-all / --allow-upload / --allow-delete / --allow-archive / --allow-hash`（实际访问由账号与目录权限控制）。

**浏览器打开 `http://服务器地址:5000/`** → 直接返回内置 Web 登录页（`/` 200，不再跳转）。旧 `__api__` / `__web__` / `__share__` / `__dufs__` 前缀与 `dufs_sid` Cookie 已一次性移除（旧路径 404），统一规则见 `docs/http-url-plan.md`。

- 服务端已移除 dufs 原生页面（`server/assets/index.*`、`noscript`、`?edit / ?view / ?simple / ?json`、目录搜索、`--render-*` / `--assets` 等）；浏览器访问任意目录（`Accept: text/html`）302 到 `/#/?path=/该目录`，非浏览器请求目录返回 404。目录打包下载（`?zip`）与文件哈希校验（`?hash`）保留。

标准 WebDAV 客户端（Windows「映射网络驱动器」、RaiDrive、rclone 等）直接使用 `http://服务器地址:5000/` 与网页端相同的账号密码。

### 3. 客户端安装与首次配置

1. 双击 `CloudLadder-Setup.exe`（会弹 UAC 请求管理员权限，用于安装 WinFsp）。
   - 复制 `cld.exe` 到 `C:\Program Files\CloudLadder\`（并清理旧版本遗留的 `rclone.exe`）
   - 静默安装内嵌的 WinFsp（已安装则跳过）
   - 写入 `HKCU\...\Run` 开机自启动：`"C:\Program Files\CloudLadder\cld.exe" --autostart`
   - 复制自身为 `C:\Program Files\CloudLadder\Uninstall.exe`，并注册「设置 → 应用」卸载项
   - 创建**桌面快捷方式「通云梯」**与开始菜单项（`通云梯`、`卸载 通云梯`）；以后双击桌面图标即可打开本地控制台修改账号密码、更换服务端地址或重新选择挂载方式
   - 启动 `cld.exe --setup`，打开浏览器进入本地控制台 `http://127.0.0.1:8678/local/`
2. 在控制台填写：**服务端地址**（如 `http://192.168.1.10:5000`）、**用户名**、**密码**，选择**挂载方式**（`不挂载` 仅用网页代理 / `挂载到目录`（推荐，默认 `C:\CloudLadder`）/ `挂载为盘符`，如 `X:`），点击「保存并连接」。
   - 客户端先向服务端 `/.cld/api/login` 验证账号密码，成功后用 Windows DPAPI 加密保存密码并写入配置。
   - 随后自动按所选方式挂载（目录或盘符），并跳转到 `http://127.0.0.1:8678/` —— 直接进入服务端文件管理页面，**无需再次登录**。
   - 挂载到目录：目录由 WinFsp 创建、卸载时自动移除（需位于 NTFS 分区；父目录会自动创建；已有非空目录会被拒绝，已存在的空目录会先移除再挂载）。
3. 以后每次开机：客户端随登录自动启动，自动恢复本地代理与挂载。

### 4. 客户端行为说明

| 项目 | 说明 |
| --- | --- |
| 本地端口 | 默认 `8678`（被占用会自动顺延），**仅绑定 `127.0.0.1`** |
| 免登录代理 | 浏览器访问 `http://127.0.0.1:端口/` → 转发到服务端 Web；每个转发请求自动注入 `Authorization: Basic 账号:密码` |
| 本地控制台 | `http://127.0.0.1:端口/local/`：修改连接设置、查看状态、重新挂载 / 卸载 |
| 挂载方式 | 不挂载 / 挂载到目录（默认推荐，如 `C:\CloudLadder`；目录由 WinFsp 创建并在卸载时移除，不能指向已有非空目录）/ 挂载为盘符（如 `X:`） |
| 挂载实现 | 自有 WinFsp 文件系统（`FileSystemName = CldFS`，卷标 `通云梯`）通过标准 WebDAV 读写服务端；由客户端守护，挂载线程异常退出会自动重试（间隔 5 秒），服务端短暂不可达后恢复无需重挂 |
| 缓存 | PROPFIND（stat/列目录）走约 1s TTL 缓存，整文件 GET 走约 2s TTL 的 LRU 缓存（单文件上限 64 MiB、总量 256 MiB）；本客户端写操作成功后立即失效相关条目 |
| 挂载引擎 | 客户端内嵌 `winfsp_wrs`（MIT）绑定，运行期依赖系统已安装的 WinFsp（安装程序内嵌 MSI 静默安装）；**不再需要 rclone** |
| 配置文件 | `%LOCALAPPDATA%\cld\config.json`（`server` / `username` / `password_enc` / `port` / `mount_enabled` / `mount_dir` / `drive`；密码为 DPAPI 密文）、`client.log` |
| 桌面快捷方式 | 桌面 `通云梯.lnk` → `cld.exe --setup`（图标为 cld.exe 内嵌 Logo）；点击打开控制台改账号密码 / 重新选择挂载方式 |
| 卸载 | 「设置 → 应用」中的「通云梯 (CloudLadder)」、开始菜单「卸载 通云梯」、`C:\Program Files\CloudLadder\Uninstall.exe`，或 `CloudLadder-Setup.exe --uninstall` |

客户端命令行参数（一般不需要手动使用）：

```
cld.exe               启动服务（未配置时自动打开控制台）
cld.exe --autostart   开机自启动（静默运行）
cld.exe --setup       打开本地控制台页面（若已运行则唤起现有实例的控制台）
```

> 调试用环境变量：`CLD_NO_BROWSER=1` 时不自动打开浏览器；`LOCALAPPDATA` 可用于隔离配置目录（便于多实例/测试）。

### 5. 命令行客户端（`cld-cli`，跨平台）

`dist/cld-cli.exe`（macOS/Linux 可在 `clients/cli` 用 `cargo build --release` 得到 `cld-cli`）只消费服务端公开接口，支持 Windows / macOS / Linux：

```bash
cld-cli login http://服务器地址:5000 --username alice --password 'YourPass'   # 换取设备令牌并保存（也可用 CLD_PASSWORD）
cld-cli ls /团队文档
cld-cli put ./big.zip /团队文档/big.zip --chunk-size 8m                    # 大文件分块上传，中断后重新执行同一命令可续传（--resume）
cld-cli versions list /团队文档/a.docx && cld-cli versions restore /团队文档/a.docx 2
cld-cli recycle list && cld-cli recycle restore <id> [--overwrite]
cld-cli share create /团队文档/a.docx --password 1234 --expires-days 7
cld-cli sync pull --remote /团队文档 --local ./团队文档                       # 首次全量，之后按 changes 游标增量拉取
cld-cli logout                                                              # 吊销当前设备令牌并清除本地配置
```

- 配置目录：Windows `%APPDATA%\cld-cli`，macOS/Linux `~/.config/cld-cli`（可用 `CLD_CLI_CONFIG_DIR` 覆盖）；仅保存服务端地址、用户名与设备令牌（`cld_...`），不保存密码。
- 支持 `http://` 与 `https://`（rustls，不依赖系统 OpenSSL）以及服务端 `path_prefix`；全局 `--json` 便于脚本处理。完整命令与同步语义见 [`clients/cli/README.md`](clients/cli/README.md)。

卸载：使用内置卸载程序（「设置 → 应用」→「通云梯 (CloudLadder)」→ 卸载，或开始菜单「卸载 通云梯」，或 `C:\Program Files\CloudLadder\Uninstall.exe`）。卸载时可选择是否一并清除 `%LOCALAPPDATA%\cld` 中的账号配置与日志；自启动、快捷方式、卸载注册项与安装目录会自动清理；WinFsp 保留（可能被其他软件共用）。静默卸载：`Uninstall.exe --uninstall --yes`（可加 `--purge-config`）。详见 `docs/install-deploy.md` 4.6。

---

## 三、服务端 Web（Budding）

静态文件全部内嵌进 `cld-server.exe`（`include_str!/include_bytes!`），统一收在保留根 `/.cld/` 下：页面入口为 `/`（直接 200 返回 `index.html`，`/.cld/web/` 302 到 `/`），静态资源在 `/.cld/web/*`；顶层 `.cld` 禁止用户创建（大小写与 Windows 尾点/空格变体同样拒绝），启动自检发现共享根已有 `.cld` 会拒绝启动；PROPFIND / API 列表 / 根 zip 均不显示它。

| 路径 | 说明 |
| --- | --- |
| `/`（`index.html`） | 加载 Budding 运行时（`budding.js` / `budding.css` / 图标字体）与 `app.js`；注入 `window.__CLD_BASE__`（= `path_prefix` + `/.cld`）与 `window.__CLD_ROOT__` |
| `/.cld/web/favicon.ico` | 站点图标（内嵌 `assets/brand/app.ico`）；根 `/favicon.ico` 302 到此 |
| `/.cld/web/app.js` | 启动逻辑：`/.cld/api/me` 判断登录 → 渲染登录页或管理后台壳（`admin` 组件 + hash 路由） |
| `/.cld/web/pages/login.json` | 登录页（POST `/.cld/api/login`，成功后重新挂载应用） |
| `/.cld/web/pages/files.json` | 文件管理：面包屑（hash query `#/?path=/dir`）、上传（多选、选择后立即上传）、新建文件夹、重命名、删除（确认框） |
| `/.cld/web/pages/admin-overview.json` | 管理员概览：统计卡片（用户数、日志数、近 24h 操作）、我的权限、快捷入口 |
| `/.cld/web/pages/roles.json` | 角色与权限：角色卡片与权限编辑、目录树选择器、手动输入校验、成员管理、复制/删除（`cld:rbac` 渲染节点，由 `rbac.js` 挂载） |
| `/.cld/web/pages/admin-users.json` | 用户管理：列表、新建（角色勾选 + 权限预览）、编辑（多角色 / 改密 / 个人附加权限 / 目录测试器）、删除 |
| `/.cld/web/rbac.js` + `rbac.css` | 角色与权限原生模块（`window.CldRbac`，内联 Budding 渲染器 `cld:rbac`），供角色页与用户页共用 |
| `/.cld/web/pages/recycle.json` | 回收站：列表、恢复（冲突可选覆盖）、彻底删除、清空 |
| `/.cld/web/pages/shares.json` | 共享链接：创建（路径/权限/提取码/有效期/次数）、列表与撤销 |
| `/.cld/web/pages/devices.json` | 设备与安全：设备令牌列表/新建/吊销、登录会话列表与退出 |
| `/.cld/web/pages/quotas.json` | 容量配额（管理员）：按用户/目录设上限、查看用量 |
| `/.cld/web/pages/changes.json` | 变更日志（管理员）：按游标查看变更记录 |
| `/.cld/web/pages/admin-logs.json` | 操作日志：分页表格（`page` / `pageSize`），按用户、方法筛选 |
| `/.cld/web/versions.html` | 历史版本独立页（`?path=/a/b`），由文件列表行操作「历史版本」跳转 |
| `/.cld/web/upload.html` | 大文件分块上传页，由文件列表工具栏「大文件上传」进入 |

- 普通用户页签：「文件」「共享链接」「回收站」「设备与安全」；管理员另有「概览」「角色与权限」「用户管理」「操作日志」「容量配额」「变更日志」。
- 登录态：`POST /.cld/api/login` 成功后下发 `cld_sid` HttpOnly Cookie（7 天），同时支持 `Authorization: Bearer <token>`；文件下载直接走原路径（会话 Cookie 或 Basic 均可）。

### 服务端 JSON API 摘要（前缀 `/.cld/api`）

| 方法与路径 | 说明 |
| --- | --- |
| `POST login` / `POST logout` | 登录（`{username,password}`）/ 退出 |
| `GET me` | 当前用户 `{id,username,is_admin,role_mode,perms,roles}`（`perms` 为合并后的有效权限） |
| `GET files?path=/dir` | 列目录（按 GET 权限过滤）：`{path,parent,can_write,items:[{name,path,is_dir,size,ext,can_write,can_delete,url,size_text,mtime_text}]}` |
| `POST files/mkdir` | `{path}` 或 `{name,parent}`，需目标 PUT 权限 |
| `POST files/upload?path=/dir` | `multipart/form-data`（字段名任意，取 `filename` 基名），需目录 PUT 权限 |
| `POST files/move` | `{from,to}`（完整虚拟路径），重命名/移动，需源/目标 PUT 权限 |
| `DELETE files?path=/a/b` | 删除文件或目录（目录递归删除并移入回收站），需 DELETE 权限 |
| `GET admin/users` / `POST admin/users` | 用户列表 / 新建 `{username,password,role_ids|role_mode|is_admin,perms_text|perms}`；列表项含 `roles` 与 `effective_perms` |
| `PUT admin/users/:id` | 按 id 修改 `{username?,password?,role_ids?,role_mode?,perms_text?,perms?}`（`perms` 为个人附加权限） |
| `DELETE admin/users/:id` | 按 id 删除（保护：不能删除自己、至少保留一个管理员） |
| `GET/POST admin/roles`、`GET/PUT/DELETE admin/roles/:id`、`POST admin/roles/:id/copy`、`PUT admin/roles/:id/members` | 角色 CRUD、复制与成员全量替换（系统角色保护；删除角色时零角色成员自动转入普通成员并返回 `moved_to_member`） |
| `GET admin/dirs?path=/` | 目录选择器数据源（懒加载一层目录 `{path,name,has_children,children}`，过滤临时/保留名） |
| `GET admin/logs?page&pageSize&username&method` | 分页日志 `{items,total,page,pageSize}`（`pageSize` 默认 20、最大 200） |
| `GET admin/stats` | `{users,logs,recent_24h,username,is_admin,perms,perms_text}` |

统一响应信封：`{code:0,msg:"ok",data}` 成功；失败 `{code:<http status>,msg,data:null}`。

M2 接口（回收站、历史版本、共享、分块上传、配额、设备与会话、变更日志）同样位于 `/.cld/api`，完整清单见 `docs/m2-features.md`。健康检查 `GET /.cld/health`（免鉴权）返回 `{"status":"OK"}`；公开分享在 `/.cld/share/<token>[/<subpath>]`；`/.cld/ext/v1/*` 仅预留（返回 404）。

### 操作日志

业务请求都会写入 `logs` 表：时间、用户（未登录为空）、方法、路径、状态码、来源 IP。其中：
- 文件与 WebDAV 访问（GET/HEAD/PROPFIND/PUT/DELETE/MKCOL/MOVE/COPY…）全部记录；
- `/.cld/api/*` 只记录会改变状态的操作（POST/PUT/DELETE，如上传、新建目录、重命名、删除、用户管理、登录），跳过列表 / 状态查询等只读 GET；`POST /.cld/api/logout`、`/.cld/web/*`、`/favicon.ico` 与浏览器访问根 `/` 不记录。查询串中的 `pwd`、`token` 值在 HTTP 访问日志里脱敏为 `***`（业务日志表只存路径，不含 query）。

---

## 四、实现要点

- **鉴权热更新**：`AuthHandle(ArcSwap<AccessControl>)` 包装原 dufs 的 `AccessControl`；账号/权限变更后由 `store.auth_accounts()` 取出结构化账号，经 `AccessControl::from_accounts` 直接重建并原子替换，无需重启服务（`--auth` 文本解析仅保留 CLI 兼容）。
- **会话解析**：`server/src/session.rs` 统一解析 Cookie `cld_sid` / Bearer（网页会话与设备令牌）；显式 `Authorization` 优先于 Cookie，显式 Bearer/Basic 校验失败时不回退 Cookie；WebDAV 的 Basic 密码位也可使用设备令牌 `cld_...`。任务本地变量 `REQ_USER` 把登录用户带到请求日志里。
- **Web 与 API 拦截**：`/.cld/{web,api,share,health,ext}` 在鉴权前按 `server/src/routes.rs` 统一分发；浏览器访问根 `/`（`Accept` 含 `text/html`）直接 200 返回内置 Web，访问其它目录（`Accept: text/html`）302 到 `/#/?path=/目录`；保留命名空间多余尾斜杠 308 去斜杠（`/.cld`、`/.cld/web/` 仍 302 到 `/`），`/favicon.ico` 302 到 `/.cld/web/favicon.ico`。
- **客户端免登录**：本地代理为每个转发到服务端的请求注入 Basic 认证头，因此服务端所有页面、接口与下载在浏览器中都已是登录状态；服务端会话 Cookie 也原样透传。
- **WinFsp 挂载**：客户端内嵌自有 WinFsp 文件系统（`clients/windows-winfsp/src/fs.rs`），可挂载为盘符或目录挂载点，用标准 WebDAV 完成 `PROPFIND / GET / PUT / MKCOL / DELETE / MOVE`；文件打开时载入内存、关闭时整文件写回（M1 取舍），PROPFIND/GET 走短 TTL 缓存（`src/cache.rs`）；每个挂载运行在独立线程与独立 tokio runtime 中，回调经 `catch_unwind` 防护；挂载管理器负责启动、失败重试与守护。
- **Windows 路径兼容**：服务端在 Windows 上按大小写不敏感匹配真实目录项名（同时保留对请求路径与 canonical 目标的权限双校验），避免 Explorer / Office 以不同大小写访问时被误判为 403。JSON 文件接口（`/.cld/api/files/*`）与 WebDAV 共用 `server/src/fs_path.rs`：同样拒绝 8.3 短名、NTFS 流/非法名并做符号链接越界防护。

## 五、已知限制（MVP）

- `cld.exe` 本地代理与登录校验仅支持 `http://` 服务端（未编译 TLS 依赖，填写 `https://` 会在保存配置时被拒绝）；`cld-cli` 支持 `http://` 与 `https://`。
- 挂载采用自有 WinFsp 文件系统（M1）：文件打开时整体读入内存、关闭时整文件上传；元数据/内容走短 TTL 缓存（1–2 秒，外部变更存在最多约 2 秒脏读窗口）；不支持多句柄并发写合并（最后写入生效）；卷容量为占位值（1 TiB / 512 GiB）。详见 `docs/install-deploy.md` 第 8 节。
- Windows 客户端（`cld.exe`）尚未提供 M2 功能入口（历史版本、回收站、共享链接、配额与断点续传目前通过服务端 Web、`/.cld/api` 与 `cld-cli` 使用），排入 M3（见 `docs/multi-client-mvp-plan.md`）；内嵌 SMB 网关经 `FileService` 自动适用服务端的版本/回收站/配额/变更日志，但为功能验证级（无签名/加密/oplock/租约，默认关闭，勿暴露到不可信网络）。
- CLI 客户端同步目前为单向拉取（`sync pull`，远端 → 本地），会覆盖本地对已跟踪文件的修改；双向推送/冲突合并尚未实现。
- 未做代码签名（SmartScreen 可能提示未知发布者）；无自动更新，升级需重新运行新版安装程序。
- Budding 页面未使用第三方 Pack（无图表 / PDF 预览等扩展，文件预览依赖浏览器直接打开下载链接）。
