# 安装与部署指南（v0.2） — 服务端部署

> 所属主文档：[安装与部署指南（v0.2）](../install-deploy.md)；本文档覆盖 §1–§3。
> 返回主文档导航：[`../install-deploy.md`](../install-deploy.md)

---

## 1. 组成与端口

```
┌─────────────────────────── 服务端（唯一）───────────────────────────┐
│  cld-server.exe                                                   │
│  ├─ 标准 WebDAV（PROPFIND / GET / PUT / MKCOL / DELETE / MOVE …）    │
│  ├─ /.cld/api/*  JSON 接口（登录、文件、用户权限、日志、M2 能力）      │
│  ├─ /.cld/web/*  Web 管理端与用户端静态资源（入口 / 直接 200）         │
│  ├─ /.cld/share/* 公开分享链接                                        │
│  ├─ /.cld/health 健康检查（免鉴权；/.cld/ext 预留）                    │
│  └─ SQLite（账号 / 目录权限 / 会话 / 操作日志）                       │
└───────────────▲──────────────────────────────────▲──────────────────┘
                │ HTTP（默认 TCP 5000）            │
   ┌────────────┴─────────────┐        ┌───────────┴──────────────┐
   │ cld.exe（Windows）│        │ 浏览器 / 第三方 WebDAV    │
   │  ├─ 自有 WinFsp 文件系统  │        │（Windows 映射盘、Office…）│
   │  │   → 挂载为盘符（如 X:） │        └──────────────────────────┘
   │  └─ 127.0.0.1:8678       │
   │      本地免登录代理+控制台 │
   └──────────────────────────┘
```

| 组件 | 运行位置 | 默认端口 | 说明 |
| --- | --- | --- | --- |
| `cld-server.exe` | 服务器 / 一台常开 PC | TCP `5000`（可改）；可选 SMB `445`（`[smb]`，默认关闭） | 唯一服务端，所有业务规则都在这里 |
| `cld.exe` | 每台 Windows 客户端 | 仅本机 `127.0.0.1:8678`（被占用自动顺延） | 盘符/目录挂载 + 本地免登录 Web 代理 + 本地控制台 |
| `cld-cli.exe` | 任意用户机器（Windows / macOS / Linux） | — | 命令行客户端，只消费公开 WebDAV + `/.cld/api`，支持 `http://` / `https://` |
| `CloudLadder-Setup.exe` | 客户端安装时 | — | 内嵌 `cld.exe` 与 WinFsp MSI，不再需要 `rclone.exe` |

- 客户端与服务器之间只使用公开 HTTP 接口（标准 WebDAV + `/.cld/api`）；客户端**不保存**任何业务规则，权限全部由服务端判定。
- 同一台机器可以既跑服务端又跑客户端（把服务端地址填成本机 `http://127.0.0.1:5000`），仅用于测试或单机使用。
- 可选内嵌 SMB 网关（`server/src/smb/`，config `[smb]`，默认关闭）：功能验证级（SMB 2.0.2/2.1 + NTLMv2，无签名/加密/oplock/租约），SMB 登录账号即服务端用户、密码与 Web 登录密码一致；Windows 上 445 通常被 LanmanServer 占用，生产建议 Linux 主机/旁路部署，勿暴露到不可信网络（见 `docs/smb-oracle-shim.md` §0）。

---

## 2. 环境要求

### 2.1 服务端

- 操作系统：Windows 10 / 11 x64、Windows Server 2019+（服务端源码同样可在 Linux/macOS 构建，但本文以 Windows 部署为例）。
- 运行时不依赖 Rust；只需 `cld-server.exe` 与 `config.toml`。
- 磁盘：程序 + 数据库 + 共享目录。数据库与日志会随用户/文件操作增长，预留空间。
- 权限：普通用户即可运行（监听 1024 以上端口无需管理员）；如需注册计划任务/防火墙规则，需要管理员。

### 2.2 客户端

- 操作系统：Windows 10 / 11 x64。
- 盘符挂载依赖 [WinFsp](https://winfsp.dev/) 2.2+（安装程序内嵌 `winfsp-2.2.26323.msi`，已安装则跳过；首次安装需要管理员权限）。
- 客户端到服务端网络可达（默认 TCP 5000）。**`cld.exe` 本地代理与登录校验只支持 `http://` 服务端地址**（`cld-cli` 支持 `https://`），请在内网或 VPN 中部署，不要直接把明文 HTTP 暴露到公网。

---

## 3. 服务端部署

### 3.1 目录规划（重要）

**数据库、日志、配置文件必须放在共享目录之外。** 从 v0.1.0（2026-12-19）起，服务端启动时会自检：只要发现 `db` / `log-file` / `config.toml` 位于 `serve-path` 目录之内，会直接报错退出（否则这些含账号密码哈希、会话与日志的文件会被 Web/WebDAV 下载）。

推荐布局：

```
D:\ShareService\                 ← 程序与数据（不对外共享）
├─ cld-server.exe
├─ config.toml
├─ cld-server.db               ← 运行时自动生成
├─ cld-data\                   ← M2 数据目录（回收站/历史版本/上传分片），默认生成
├─ cld-server.log              ← 如配置了 log-file
└─ （可选）cld-server.db-wal / cld-server.db-shm

D:\Share\                        ← 共享根目录（只放用户文件/目录）
```

### 3.2 配置文件 `config.toml`

把 `dist/config.toml.example` 复制到 `D:\ShareService\config.toml`，按实际修改：

```toml
# 共享根目录（必填；可写绝对路径，或相对 config.toml 所在目录的路径）
serve-path = "D:/Share"

# 监听地址与端口：局域网使用 0.0.0.0；只允许本机可写 127.0.0.1
bind = "0.0.0.0"
port = 5000

# SQLite 数据库（账号 / 目录权限 / 会话 / 操作日志）
db = "cld-server.db"

# 可选：M2 数据目录（回收站 / 历史版本 / 上传会话），默认数据库同级的 cld-data
# 必须位于共享目录之外，且不能包含共享目录
# data-dir = "cld-data"

# 可选：回收站、历史版本、访问日志与变更日志保留策略（不写则用默认值）
# [retention]
# version-max-per-file = 20     # 每个文件保留的历史版本数（0 = 不保留版本）
# version-retain-days = 30      # 历史版本保留天数（0 = 永久）
# trash-retain-days = 30        # 回收站保留天数（0 = 永久）
# trash-max-bytes = "5g"        # 回收站容量上限（0 = 不限）
# log-retain-days = 90          # 访问日志保留天数（0 = 永久；启动与每小时周期维护时裁剪）
# change-retain-days = 90       # 变更日志保留天数（0 = 永久；裁剪后旧游标客户端自动全量重扫）

# 可选：SQLite 连接调优（默认值如下；对写连接与只读连接池的新连接统一生效）
# [storage]
# synchronous = "full"          # full（默认，断电不丢已提交事务）| normal（WAL 下更快，断电可能丢最近事务但不损坏库）
# cache-size-kib = 4096         # 每连接页缓存 KiB（0 = SQLite 默认 2000；每个只读连接各占一份）
# temp-store = "memory"         # memory（默认）| file（临时表/大排序落盘，省内存）

# 首次启动且数据库无用户时创建的管理员 admin 的初始密码（务必改掉默认值）
admin-password = "请换成强密码"

# 日志文件（相对 config.toml 解析）
log-file = "cld-server.log"
```

说明：

- 配置优先级：`-c/--config <file>` 或环境变量 `DUFS_CONFIG` > 程序同目录的 `config.toml` > 默认值 / 命令行参数；命令行参数与 `DUFS_*` 环境变量会覆盖配置文件同名项。
- `config.toml` 中的相对路径（`serve-path`、`db`、`data-dir`、`log-file`、`tls-cert`、`tls-key`）一律相对 **`config.toml` 所在目录**解析，不受启动时工作目录影响（适合计划任务 / 服务）。
- **数据目录**：`data-dir` 默认是数据库同级的 `cld-data`（启动时自动创建 `versions/`、`recycle/`、`uploads/`、`objects/` 子目录，供 M2 的版本/回收站/分块上传与 schema v5 历史版本对象库使用）。与 `db`/日志/配置一样，它必须位于共享目录之外；共享目录也不能位于 `data-dir` 内，否则启动直接报错退出。
- **存储调优（`[storage]`）**：`synchronous` 默认 `full`（每次提交同步落盘，断电不丢已提交事务）；改为 `normal` 在 WAL 下写入更快，但断电/强制关机可能丢失最近若干已提交事务（数据库不会损坏），仅在可接受该取舍时启用。`cache-size-kib` 每个连接各占一份内存（默认 4096 KiB，0 = SQLite 默认 2000）；`temp-store = "file"` 可将大排序临时数据落盘以省内存。未知字段/非法枚举启动即报错。运行指标（指标接口 `GET /.cld/api/admin/metrics`：DB 阻塞调用/写锁等待/缓存命中/访问日志队列；压测脚本 `tests/bench-http.py`）可用于调参验证。
- 首次启动时数据库为空，才会创建 `admin` 账号（属于内置「系统管理员」角色）并打印初始密码；之后修改 `admin-password` 不会改已有账号密码，请登录 Web 管理端修改。
- 本版本服务端已默认放开上传/删除/归档/哈希等操作开关，**访问控制完全由 SQLite 中的角色与目录权限（RBAC）决定**：管理员为 `/:rw`；普通用户按所属角色目录规则与个人附加权限取并集（同路径 `rw > ro`，子路径规则覆盖祖先；未命中即无权）。另可在 `config.toml` 中可选启用内嵌 SMB 网关（`[smb]`，默认关闭），字段见 `config.toml.example`。
- 服务端内置 TLS 能力（`tls-cert` / `tls-key`），但当前 Windows 客户端只接受 `http://` 服务端地址；在客户端支持 HTTPS 之前，请保持内网 HTTP 或通过 VPN 加密通道访问。

### 3.3 首次启动与初始化

```powershell
cd D:\ShareService
.\cld-server.exe
```

看到类似输出即成功：

```
已初始化管理员账号 admin（密码：……），请登录后尽快修改密码
Listening on http://0.0.0.0:5000/
```

验证：

```powershell
# 浏览器打开内置 Web（未登录时展示登录页）
Start-Process http://127.0.0.1:5000/

# 或用 curl 验证标准 WebDAV（应返回 207 Multi-Status）
curl.exe -i -u admin:你的密码 -X PROPFIND -H "Depth: 1" http://127.0.0.1:5000/
```

首次登录后请立刻修改 `admin` 密码，并在「用户管理」「角色与权限」中为普通用户创建账号、分配角色与目录权限（目录可由目录树选择或手动输入，权限为只读/读写；同路径多角色取最宽）。

### 3.4 防火墙

仅当客户端不在本机时需要在服务器上放行入站 TCP 端口（管理员 PowerShell）：

```powershell
New-NetFirewallRule -DisplayName "cld-server (TCP 5000)" -Direction Inbound -Protocol TCP -LocalPort 5000 -Action Allow
```

如修改了 `port`，同步改 `-LocalPort`。不要放行其他无关端口；客户端本地 `8678` 只监听 `127.0.0.1`，无需也不应该放行。

### 3.5 设置开机自启（计划任务）

`cld-server.exe` 是普通控制台程序（不是 Windows 服务），推荐用「任务计划程序」以系统账户在开机时启动；也可以使用 NSSM / WinSW 包装为服务。

```powershell
$action  = New-ScheduledTaskAction -Execute "D:\ShareService\cld-server.exe" -WorkingDirectory "D:\ShareService"
$trigger = New-ScheduledTaskTrigger -AtStartup
$setting = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
Register-ScheduledTask -TaskName "cld-server" -Action $action -Trigger $trigger -Setting $setting -User "SYSTEM" -RunLevel Highest
Start-ScheduledTask -TaskName "cld-server"
```

- 运行日志见 `D:\ShareService\cld-server.log`（需在 `config.toml` 配 `log-file`，否则 stdout 不会落盘）。
- 停止 / 重启：`Stop-ScheduledTask -TaskName "cld-server"`、`Start-ScheduledTask -TaskName "cld-server"`。
- 升级前先停止任务，替换 `cld-server.exe` 后再启动；SQLite 数据库与配置保持不变。

### 3.6 备份与恢复

需要备份的内容：

1. `D:\ShareService\config.toml`
2. `D:\ShareService\cld-server.db`（账号、权限、会话、日志；若运行中直接复制，建议同时复制同目录的 `cld-server.db-wal`、`cld-server.db-shm`，或先停止服务再复制）
3. `D:\ShareService\cld-data\`（若已启用数据目录：回收站与历史版本内容；默认位置，随 `data-dir` 配置变化）
4. 共享根目录 `D:\Share\` 下的业务文件（按需纳入既有备份策略）

恢复：停止服务 → 放回 `config.toml` / 数据库文件 → 启动服务。数据库文件丢失会重新初始化 `admin` 账号；共享目录里的文件本身不受影响。

---

