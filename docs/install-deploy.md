# 安装与部署指南（MVP / M1）

> 适用版本：2026-12-19 构建的 `cld-server.exe`、`cld.exe`、`CloudLadder-Setup.exe`（客户端 0.1.0）。
> 本文覆盖：单服务端部署、Windows 客户端安装与首次配置、升级/卸载、备份、验收清单、排查与已知限制。
> 架构主线见 `docs/multi-client-mvp-plan.md`；客户端技术选型见 `docs/winfsp-oss-research.md`。

---

## 1. 组成与端口

```
┌─────────────────────────── 服务端（唯一）───────────────────────────┐
│  cld-server.exe                                                   │
│  ├─ 标准 WebDAV（PROPFIND / GET / PUT / MKCOL / DELETE / MOVE …）    │
│  ├─ /__api__/*  JSON 接口（登录、文件、用户权限、日志）               │
│  ├─ /__web__/*  Web 管理端与用户端（内嵌 Budding 页面）               │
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
| `cld-server.exe` | 服务器 / 一台常开 PC | TCP `5000`（可改） | 唯一服务端，所有业务规则都在这里 |
| `cld.exe` | 每台 Windows 客户端 | 仅本机 `127.0.0.1:8678`（被占用自动顺延） | 盘符挂载 + 本地免登录 Web 代理 + 本地控制台 |
| `CloudLadder-Setup.exe` | 客户端安装时 | — | 内嵌 `cld.exe` 与 WinFsp MSI，不再需要 `rclone.exe` |

- 客户端与服务器之间只使用标准 HTTP/WebDAV；客户端**不保存**任何业务规则，权限全部由服务端判定。
- 同一台机器可以既跑服务端又跑客户端（把服务端地址填成本机 `http://127.0.0.1:5000`），仅用于测试或单机使用。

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
- 客户端到服务端网络可达（默认 TCP 5000）。**当前客户端本地代理只支持 `http://` 服务端地址**，请在内网或 VPN 中部署，不要直接把明文 HTTP 暴露到公网。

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

# 可选：回收站与历史版本保留策略（不写则用默认值）
# [retention]
# version-max-per-file = 20     # 每个文件保留的历史版本数（0 = 不保留版本）
# version-retain-days = 30      # 历史版本保留天数（0 = 永久）
# trash-retain-days = 30        # 回收站保留天数（0 = 永久）
# trash-max-bytes = "5g"        # 回收站容量上限（0 = 不限）

# 首次启动且数据库无用户时创建的管理员 admin 的初始密码（务必改掉默认值）
admin-password = "请换成强密码"

# 日志文件（相对 config.toml 解析）
log-file = "cld-server.log"
```

说明：

- 配置优先级：`-c/--config <file>` 或环境变量 `DUFS_CONFIG` > 程序同目录的 `config.toml` > 默认值 / 命令行参数；命令行参数与 `DUFS_*` 环境变量会覆盖配置文件同名项。
- `config.toml` 中的相对路径（`serve-path`、`db`、`data-dir`、`log-file`、`tls-cert`、`tls-key`）一律相对 **`config.toml` 所在目录**解析，不受启动时工作目录影响（适合计划任务 / 服务）。
- **数据目录**：`data-dir` 默认是数据库同级的 `cld-data`（启动时自动创建 `versions/`、`recycle/`、`uploads/` 子目录，供 M2 的版本/回收站/分块上传使用）。与 `db`/日志/配置一样，它必须位于共享目录之外；共享目录也不能位于 `data-dir` 内，否则启动直接报错退出。
- 首次启动时数据库为空，才会创建 `admin` 账号并打印初始密码；之后修改 `admin-password` 不会改已有账号密码，请登录 Web 管理端修改。
- 本版本服务端已默认放开上传/删除/归档/哈希等操作开关，**访问控制完全由 SQLite 中「用户 + 目录权限」决定**（`/dir:ro`、`/dir:rw`；管理员为 `/:rw`）。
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
# 浏览器打开 Web 管理端（自动跳转登录页）
Start-Process http://127.0.0.1:5000/

# 或用 curl 验证标准 WebDAV（应返回 207 Multi-Status）
curl.exe -i -u admin:你的密码 -X PROPFIND -H "Depth: 1" http://127.0.0.1:5000/
```

首次登录后请立刻修改 `admin` 密码，并在「用户与权限」中为普通用户创建账号与目录权限（权限文本每行一条：`/目录:ro` 或 `/目录:rw`；不写后缀默认只读）。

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

## 4. 客户端安装与配置（Windows）

### 4.1 分发文件

| 文件 | 说明 |
| --- | --- |
| `dist/CloudLadder-Setup.exe` | 安装程序（约 2.7 MB）。内嵌 `cld.exe`（gzip）与 WinFsp MSI（gzip）；**不包含 rclone**；同时充当卸载程序 |
| `dist/cld.exe` | 客户端主程序（如需手工部署/调试可直接使用） |
| `dist/cld-server.exe` | 服务端主程序 |

品牌图标：客户端与安装程序已内嵌通云梯 Logo（`assets/brand/app.ico`，10 个尺寸）；矢量源为 `assets/brand/logo.svg`（应用图标）与 `assets/brand/logo-lockup.svg`（横版标志），预览 `assets/brand/logo-256.png` / `logo-lockup.png`。

### 4.2 安装步骤

1. 把 `CloudLadder-Setup.exe` 拷到客户端机器，双击运行；弹出 UAC 时选择「是」（安装 WinFsp 与写入程序目录需要管理员权限）。
2. 安装程序依次执行：
   - 结束正在运行的旧 `cld.exe`（及更早版本的 `rclone.exe` / `ShareClient.exe`）；
   - 复制 `cld.exe` 到 `C:\Program Files\CloudLadder\`，并删除旧版本遗留的 `rclone.exe`；
   - 清理 `%LOCALAPPDATA%\cld\` 下旧 rclone 时期的 `rclone.exe / rclone.conf / rclone.pid / rclone-mount.log`（保留 `config.json` 与 `client.log`）；
   - 若未安装 WinFsp，静默安装内嵌的 WinFsp MSI（已安装则跳过）；
   - 写入当前用户开机自启动：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 的 `CloudLadder` = `"C:\Program Files\CloudLadder\cld.exe" --autostart`（并删除旧版 `ShareClient` 值）；
   - 复制自身为 `C:\Program Files\CloudLadder\Uninstall.exe`，并注册「应用和功能」卸载项（`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\CloudLadder`）；
   - 创建**桌面快捷方式「通云梯」**与开始菜单「通云梯」文件夹（`通云梯` / `卸载 通云梯`）：桌面图标点击即运行 `cld.exe --setup` 打开本地控制台，可修改账号密码、更换服务端地址、重新绑定盘符；快捷方式图标取自 `cld.exe` 内嵌 Logo；
   - 启动 `cld.exe --setup`，弹出提示框后自动打开浏览器进入本地控制台。
3. 点击提示框「确定」，在浏览器中完成首次配置（见 4.3）。安装完成后桌面会出现「通云梯」图标，以后随时双击它都能回到本地控制台修改账号密码或重新绑定盘符。

> 静默安装（批量部署/脚本）：`CloudLadder-Setup.exe --silent`，不弹任何提示框，退出码 0 表示成功；未安装 WinFsp 时仍需管理员权限。

### 4.3 首次配置

在本地控制台（`http://127.0.0.1:8678/__client__/`）填写：

| 字段 | 示例 | 说明 |
| --- | --- | --- |
| 服务端地址 | `http://192.168.1.10:5000` | 必须以 `http://` 开头；不要带尾部 `/`（会自动去掉） |
| 用户名 | `zhangsan` | 服务端 Web「用户与权限」中创建的账号 |
| 密码 | `******` | 该账号密码；保存前客户端会先调用服务端 `/__api__/login` 校验 |
| 挂载为 Windows 盘符 | 勾选 | 不勾选则只提供本地免登录 Web 代理 |
| 盘符 | `X:` | 单个字母加冒号，且未被占用 |

点击「保存并连接」后：

- 密码使用 Windows DPAPI（当前用户范围）加密保存到 `%LOCALAPPDATA%\cld\config.json`（`password_enc` 字段）；
- 控制台提示已保存；约 1~2 秒内盘符挂载完成（`/__client__/api/status` 中 `mounted: true`）；
- 浏览器跳转到 `http://127.0.0.1:8678/`，直接进入服务端 Web（无需再次登录；本地代理自动为每个请求注入 Basic 认证）。

### 4.4 客户端行为与数据位置

| 项目 | 说明 |
| --- | --- |
| 本地控制台与代理 | 仅监听 `127.0.0.1:8678`；被占用时端口自动顺延（以 `config.json` 中 `port` 为准；控制台 `/__client__/api/status` 会返回实际端口） |
| 免登录 Web 代理 | 访问 `http://127.0.0.1:端口/` 会转发到服务端，并注入当前账号的 Basic 认证头；服务端下发的 Cookie 原样透传 |
| 盘符挂载 | 客户端自有 WinFsp 文件系统（`FileSystemName = CldFS`，卷标 `通云梯`），通过标准 WebDAV 读写服务端；**不再依赖 rclone** |
| 挂载管理 | 守护线程每 2 秒检查挂载线程状态；挂载线程异常退出会自动重试（间隔 5 秒）；失败原因显示在控制台并写入 `client.log` |
| 网络中断 | 服务端暂时不可达时盘符仍在，文件操作返回 I/O 错误；服务端恢复后无需重新挂载即可继续使用 |
| 开机自启 | `HKCU\...\Run\CloudLadder` → `"C:\Program Files\CloudLadder\cld.exe" --autostart`，登录后自动恢复代理与盘符 |
| 桌面快捷方式 | `%USERPROFILE%\Desktop\通云梯.lnk` → `cld.exe --setup`，图标 `cld.exe,0`；点击打开本地控制台（修改账号密码、更换服务端地址、重新绑定盘符） |
| 开始菜单 | `%APPDATA%\Microsoft\Windows\Start Menu\Programs\通云梯\`：`通云梯.lnk`（同桌面）、`卸载 通云梯.lnk`（→ `Uninstall.exe`） |
| 卸载程序 | `C:\Program Files\CloudLadder\Uninstall.exe`（安装程序自身副本；文件名或 `--uninstall` 参数触发卸载流程） |
| 应用和功能卸载项 | `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\CloudLadder`：`DisplayName` 通云梯 (CloudLadder)、`DisplayIcon` `cld.exe,0`、`UninstallString` `"...\Uninstall.exe"`、`QuietUninstallString` `"...\Uninstall.exe" --uninstall --yes` |
| 配置文件 | `%LOCALAPPDATA%\cld\config.json`（`server` / `username` / `password_enc` / `port` / `mount_enabled` / `drive`） |
| 日志 | `%LOCALAPPDATA%\cld\client.log` |
| 控制台接口 | `GET /__client__/api/status`；`POST /__client__/api/config`；`POST /__client__/api/remount`；`POST /__client__/api/unmount` |

命令行参数（一般不需要手动使用）：

```
cld.exe               启动客户端（未配置或首次运行时打开控制台）
cld.exe --autostart   开机自启动（静默运行）
cld.exe --setup       打开本地控制台；已有实例在运行时唤起其控制台页面
```

调试/测试环境变量：`SHARE_CLIENT_NO_BROWSER=1` 禁止自动打开浏览器；`LOCALAPPDATA` 指向自定义目录可隔离配置目录（用于多实例/自动化测试）。

### 4.5 升级

1. 运行新版 `CloudLadder-Setup.exe`（需要管理员）。
2. 安装程序会结束旧进程、覆盖 `C:\Program Files\CloudLadder\cld.exe` 与 `Uninstall.exe`、刷新卸载项版本号、重建桌面与开始菜单快捷方式、清理旧 rclone 遗留，保留 `%LOCALAPPDATA%\cld\config.json`（账号、密码密文、盘符配置不丢）。
3. WinFsp 已安装时自动跳过；如需升级 WinFsp，请先在「应用和功能」中卸载旧版再运行安装程序。
4. 从更早的版本（无桌面快捷方式 / 无卸载程序）升级：直接运行新版 `CloudLadder-Setup.exe` 即可补齐快捷方式、`Uninstall.exe` 与卸载注册项。

### 4.6 卸载

三种入口（等价）：

1. 「设置 → 应用 → 已安装的应用」搜索「通云梯」→「卸载」；
2. 开始菜单「通云梯」→「卸载 通云梯」，或直接运行 `C:\Program Files\CloudLadder\Uninstall.exe`；
3. 运行 `CloudLadder-Setup.exe --uninstall`（安装包还在手边时）。

弹出确认框后选择：

- **是**：卸载并同时清除本机保存的账号配置与日志（`%LOCALAPPDATA%\cld`）；
- **否**：仅卸载程序，保留账号配置与日志；
- **取消**：放弃卸载。

卸载会自动完成：结束 `cld.exe` → 删除开机自启动（`HKCU\...\Run` 的 `CloudLadder`）→ 删除桌面/开始菜单快捷方式 → 删除「应用和功能」卸载项 → 删除安装目录（卸载程序自身在目录内时约 2 秒后由独立进程清理）。

- WinFsp **不会**自动卸载（可能被 rclone、SSHFS-Win 等共用）；如不再需要，可在「应用和功能」中单独卸载 WinFsp。
- 服务端共享目录中的文件不受影响；服务端程序 `cld-server.exe` 与 `config.toml` 需单独停止并删除。
- 静默卸载（运维/脚本）：`"C:\Program Files\CloudLadder\Uninstall.exe" --uninstall --yes`（保留配置）；追加 `--purge-config` 同时清除账号配置与日志。

如卸载程序被误删，可按以下手动步骤清理（管理员 PowerShell）：

```powershell
# 1. 结束客户端进程
Get-Process cld -ErrorAction SilentlyContinue | Stop-Process -Force

# 2. 删除程序目录与本地配置/日志（会丢失保存的连接配置与密码；旧版目录一并清理）
Remove-Item 'C:\Program Files\CloudLadder' -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item "$env:LOCALAPPDATA\cld" -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item "$env:LOCALAPPDATA\ShareClient" -Recurse -Force -ErrorAction SilentlyContinue

# 3. 删除快捷方式、开机自启动与卸载项
Remove-Item "$env:USERPROFILE\Desktop\通云梯.lnk" -Force -ErrorAction SilentlyContinue
Remove-Item "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\通云梯" -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'CloudLadder' -ErrorAction SilentlyContinue
Remove-Item 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'ShareClient' -ErrorAction SilentlyContinue
Remove-Item 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\CloudLadder' -Recurse -Force -ErrorAction SilentlyContinue

# 4. （可选）卸载 WinFsp —— 若机器上还有 rclone、SSHFS-Win 等依赖它的软件则保留
# Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*' |
#   Where-Object DisplayName -like 'WinFsp*' | ForEach-Object { & msiexec /x $_.PSChildName /qn }
```

---

## 5. 服务端用户与权限（部署后配置）

- 入口：管理员登录 `http://服务器:5000/` → 「用户与权限」页（或直接 `/__api__/admin/users`）。
- 新建用户时填写用户名、密码、是否管理员、目录权限文本：

```
/docs:ro
/docs/public:rw
/部门共享/张三:rw
```

- 语义：每行一个虚拟路径（相对共享根）；`:ro` 只读、`:rw` 读写；省略后缀等同只读；未命中任何规则的路径按无权限处理（管理员拥有 `/:rw`）。
- 注意：
  - 同一目录不要配置大小写/Unicode 规范化后冲突的规则（服务端会拒绝歧义配置）；
  - Windows 上服务端按大小写不敏感解析文件路径，但授权同时校验「请求路径」与「规范化真实目标」，不会因为大小写差异绕过只读规则；
  - 删除/移动目录时，服务端会检查子目录中是否存在更严格的权限规则。

---

## 6. 部署后验收清单

### 6.1 本次（2026-12-19）实测结果

测试环境：Windows x64，WinFsp 2.2.26323，`cld-server.exe` + `cld.exe` 0.1.0（最终产物），全新隔离配置目录；服务端 `127.0.0.1:5000`，客户端挂载 `S:`。

| 检查项 | 结果 |
| --- | --- |
| 服务端启动、默认管理员初始化、Web/WebDAV 可用（PROPFIND → 207） | 通过 |
| 客户端本地控制台 `/__client__/api/status`、`/__client__/` 页面 | 通过 |
| 客户端首次配置（校验登录、DPAPI 保存、自动挂载盘符） | 通过 |
| 本地免登录代理 `/`、`/__web__/`、`/__api__/me`（自动注入 Basic） | 通过 |
| 盘符挂载冒烟（`scripts/smoke-client.ps1`，共 21 项，见下表） | 21/21 通过 |
| 客户端重启后自动恢复盘符并读取服务端文件 | 通过 |
| 服务端重启（客户端保持挂载）后盘符自动恢复可用 | 通过 |
| 安装程序（`CloudLadder-Setup.exe`）：复制客户端（无 rclone）、写入自启动、跳过已装的 WinFsp、拉起 `--setup` | 通过（测试后已清理安装目录、启动项与进程） |
| **安装/卸载隔离验证（`scripts/test-installer.ps1`，31 项）**：cld.exe / Uninstall.exe 写入、Logo 图标嵌入（10/10 尺寸）、桌面与开始菜单快捷方式（目标 `cld.exe --setup`、图标 `cld.exe,0`、说明）、卸载注册项（DisplayName / UninstallString / QuietUninstallString / DisplayIcon / NoModify…）、保留配置卸载、清除配置卸载、延迟清理安装目录 | 31/31 通过（2026-12-19，隔离目录 + 测试注册表子键，不触碰真实安装） |
| **重命名后回归**：新 `dist/cld.exe` 控制台品牌（通云梯 本地控制台 + Logo）、配置保存、挂载 `S:`、`smoke-client.ps1` | 21/21 通过；`console_brand_ok=True` |
| 数据文件位于共享目录内时服务端拒绝启动 | 通过 |
| 服务端单元测试 `cargo test --release` | 55 项全部通过 |
| 资源管理器 / Office GUI 人工冒烟、干净 Win10/11 虚拟机安装 | 未在本机自动化覆盖，交付前请按 6.2 人工确认 |

`scripts/smoke-client.ps1` 实测明细（挂载盘 `S:`）：

| # | 用例 | 结果 |
| --- | --- | --- |
| 1 | 列根目录 | PASS |
| 2 | 递归创建多级目录 | PASS |
| 3 | 写入并读取小文本文件 | PASS |
| 4 | 创建 0 字节文件 | PASS |
| 5 | 写入并读取 2 MiB 随机二进制（SHA-256 一致） | PASS |
| 6 | 创建空目录 | PASS |
| 7 | 重命名文件 | PASS |
| 8 | 重命名目录（含子目录） | PASS |
| 9 | 跨目录移动文件 | PASS |
| 10 | 从本机复制到盘符（哈希一致） | PASS |
| 11 | 从盘符复制到本机（哈希一致） | PASS |
| 12 | 大小写不敏感路径打开（`S:\A\B2\C\MOVED.TXT`） | PASS |
| 13 | 模拟 Office：创建 → 二次打开截断写入 → 关闭 → 改名 | PASS |
| 14 | 以流方式覆盖已有文件 | PASS |
| 15 | 中文 + 空格文件名读写 | PASS |
| 16 | 删除文件 | PASS |
| 17 | 删除空目录 | PASS |
| 18 | 递归删除非空目录 | PASS |
| 19 | 清理测试目录 | PASS |
| 20 | 卷信息（`Get-PSDrive`） | PASS（占位容量） |
| 21 | 卷标 / 文件系统名 | PASS（`Share` / `CldFS`） |

### 6.2 人工验收（交付前执行）

1. 在资源管理器中打开挂载盘符：浏览、新建文件夹、复制/粘贴、拖拽进出、重命名、删除（含多级目录）。
2. 用 Word / Excel 打开盘符上的文档 → 修改 → 保存（含「另存为」与关闭时保存），确认文件不丢失、其他客户端能看到新内容。
3. 登录 `http://服务器:5000/` 查看 Web 端文件列表/日志，确认盘符上的操作有记录。
4. 重启客户端机器（或注销重新登录），确认盘符自动恢复、可直接打开文件。
5. 在干净 Win10/11 虚拟机运行 `CloudLadder-Setup.exe`，确认 UAC → WinFsp 静默安装 → 首次控制台 → 挂载全流程通过。
6. 用普通用户（仅 `/docs:ro` 权限）配置客户端，确认能读不能写、越权操作被拒绝。

---

## 7. 常见问题排查

| 现象 | 排查与处理 |
| --- | --- |
| 服务端启动报错「数据库/日志/配置文件位于共享目录内」 | 按提示把 `db` / `log-file` / `config.toml` 移出 `serve-path`，推荐按 3.1 布局 |
| 客户端挂载失败、`mounted: false` | 看 `%LOCALAPPDATA%\cld\client.log` 与 `/__client__/api/status` 的 `mount_error`；常见原因：未装 WinFsp（`winfsp: false`）、盘符已被占用、目标盘符非法 |
| 控制台保存配置提示「请填写密码」/「账号密码校验失败」 | 确认服务端地址可访问且以 `http://` 开头；确认账号密码正确、账号未被删除；确认服务器防火墙已放行端口 |
| 资源管理器打开盘符很慢或提示拒绝访问 | 检查服务端是否可达；查看服务端日志中的 401/403/404；确认该账号对目标目录有对应权限（`:ro` 不能写入） |
| 资源管理器沿用旧凭据/旧连接 | 在控制台点「重新挂载」，或运行 `cld.exe --setup` 打开控制台后重新保存配置 |
| 客户端端口 8678 被其他程序占用 | 客户端会自动顺延到下一个可用端口；在控制台页面地址栏确认实际端口，或查看 `/__client__/api/status` |
| 找不到卸载入口 / 想重装 | 「设置 → 应用 → 已安装的应用」搜「通云梯」→ 卸载；或开始菜单「通云梯 → 卸载 通云梯」；或运行 `C:\Program Files\CloudLadder\Uninstall.exe`；静默卸载见 4.6 |
| 桌面没有「通云梯」图标 | 运行新版 `CloudLadder-Setup.exe` 升级即可补建快捷方式；也可直接运行 `cld.exe --setup` 打开控制台 |
| 桌面快捷方式图标空白 / 仍是旧图标 | 快捷方式图标指向 `cld.exe,0`；确认 `C:\Program Files\CloudLadder\cld.exe` 已是新版，重新运行安装程序会重建快捷方式 |
| 安装或卸载时 SmartScreen / 「未知发布者」提示 | 未做代码签名，属预期；内网分发可选「更多信息 → 仍要运行」 |
| 某个用户看不到别人能看到的目录 | 检查「用户与权限」中该用户的权限文本是否覆盖该路径（路径相对共享根、区分大小写配置规则） |
| 大文件复制慢 / 内存占用高 | M1 客户端整文件读入内存并在关闭时整文件上传，属已知限制（见第 8 节）；建议 MVP 阶段以中小文件为主 |
| WinFsp 卸载/升级失败 | 先在「应用和功能」或 `msiexec /x` 卸载 WinFsp，再运行新版安装程序；注意其他软件（rclone、SSHFS-Win）可能共用 WinFsp |
| 浏览器访问 `http://127.0.0.1:8678/` 显示目录索引而不是应用界面 | 直接访问 `http://127.0.0.1:8678/__web__/`；或检查服务端版本是否已内置 `/__web__` 页面 |

日志位置：

- 服务端：`config.toml` 中 `log-file` 指定的文件（或前台 stdout）；
- 客户端：`%LOCALAPPDATA%\cld\client.log`；
- 操作审计：Web 管理端「操作日志」页（记录时间、用户、方法、路径、状态码、来源 IP）。

---

## 8. 已知限制（M1，MVP 范围）

**客户端挂载（WinFsp 自有文件系统）**

- 文件打开时整体下载到内存，写操作先写内存，句柄全部关闭（cleanup）时才整文件 `PUT` 回服务端；适合中小文件，超大文件受内存与超时（HTTP 120 秒）限制。
- 不缓存目录与元数据，每次列目录/查询属性都会访问服务端，局域网可用但高延迟网络下体验一般。
- 同一文件多句柄/多客户端并发写时没有合并或锁冲突提示，最后写入者覆盖先写入者；Office 常见的「临时文件 + 改名替换」流程可正常工作（已测）。
- 卷容量为占位值（总 1 TiB / 可用 512 GiB），不是服务端真实配额；卷标 `Share`，文件系统名 `CldFS`。
- 网络中断或服务端重启期间操作会失败（盘符不消失），恢复后自动可用；正在编辑且未关闭的文件在客户端进程异常退出时可能丢失未写回内容。
- 本地免登录代理与配置校验只支持 `http://` 服务端地址。

**服务端**

- 默认无回收站、无历史版本、无共享链接、无配额、无断点续传、无设备凭据（规划在 M2，见表 `docs/multi-client-mvp-plan.md`）。
- 无内置 Windows 服务模式，需要计划任务 / NSSM 等托管。
- 操作日志写入 SQLite，未做自动轮转/归档，长期运行需关注数据库体积。

**安装/运维**

- 安装程序已提供 `--silent` 静默安装、静默卸载（`--uninstall --yes [--purge-config]`）与内置卸载程序（见 4.2 / 4.6）；未做代码签名，SmartScreen 可能提示未知发布者。
- 快捷方式与 HKCU 自启动写入的是**执行安装时的账户**；由标准用户输入管理员凭据安装（UAC 换账户）时，会落到管理员账户而非当前标准用户。
- 无自动更新；升级需重新运行新版安装程序（客户端）或替换服务端 exe 后重启。

---

## 9. 从源码构建（开发者）

环境：Rust（MSVC 工具链，stable）、Python 3、已安装 WinFsp（编译期需要 WinFsp 的 import lib，安装 WinFsp 2.2 会带到 `C:\Program Files (x86)\WinFsp\lib\winfsp-x64.lib`）。图标嵌入需要 Windows SDK 的 `rc.exe`（默认由 build.rs 自动在 `Windows Kits\10\bin\<ver>\x64` 下查找，也可用环境变量 `RC` 指定；找不到时跳过且仅缺 exe 图标）。

```bash
# 可选：修改了 assets/brand/logo*.svg 后重新生成 app.ico 与 PNG（需要本机 Chromium/Chrome）
python scripts/make_icon.py

# 在仓库根目录执行，产物输出到 dist/
bash scripts/build.sh
```

脚本步骤：

1. 构建服务端 → `dist/cld-server.exe`，并复制 `dist/config.toml.example`；
2. 构建客户端 `clients/windows-winfsp` → `dist/cld.exe`（`build.rs` 同时把 `assets/brand/app.ico` 编进 exe）；
3. `python scripts/prepare_payload.py`：把 `dist/cld.exe` 与 `clients/windows-winfsp/vendor/winfsp-*.msi` 压缩为 `dist/payload/*.gz`（旧 rclone payload 会被清理）；
4. 构建安装程序 `clients/windows-winfsp/installer` → `dist/CloudLadder-Setup.exe`（将 payload 嵌入可执行文件，并嵌入同一枚 Logo 图标）。安装器 `build.rs` 默认读取仓库 `dist/payload/`，也可用环境变量 `CLD_PAYLOAD_DIR` 指向其它负载目录；第 3 步仍须先产出负载。

> 说明：`clients/windows-winfsp/vendor/` 只保留官方 WinFsp MSI；rclone 时期的产物已清理。

验证脚本：

```powershell
# 安装/卸载隔离验证（不触碰真实安装目录、桌面、注册表真实卸载项；31 项）
pwsh -NoProfile -File scripts\test-installer.ps1

# 客户端挂载冒烟（需先按 4.3 在真实挂载环境完成配置并挂载盘符）
pwsh -NoProfile -File scripts\smoke-client.ps1 -DriveLetter S
```

`test-installer.ps1` 使用安装程序内置的测试用环境变量做隔离（仅自动化时使用，不影响正常安装）：`CLD_INSTALL_DIR`、`CLD_DESKTOP_DIR`、`CLD_START_MENU_DIR`、`CLD_UNINSTALL_KEY`、`CLD_NO_LAUNCH`。

---

## 10. 附：关键路径速查

| 项目 | 路径 |
| --- | --- |
| 服务端程序 / 配置 / 数据库 / 日志 | `D:\ShareService\`（建议），共享根目录另放如 `D:\Share\` |
| 客户端程序 | `C:\Program Files\CloudLadder\cld.exe` |
| 卸载程序 | `C:\Program Files\CloudLadder\Uninstall.exe` |
| 桌面快捷方式 | `%USERPROFILE%\Desktop\通云梯.lnk`（→ `cld.exe --setup`） |
| 开始菜单 | `%APPDATA%\Microsoft\Windows\Start Menu\Programs\通云梯\`（`通云梯.lnk` / `卸载 通云梯.lnk`） |
| 应用和功能卸载项 | `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\CloudLadder` |
| 品牌 Logo 资源 | `assets/brand/`（`logo.svg` / `logo-lockup.svg` / `app.ico` / `logo-256.png` / `logo-lockup.png`） |
| 客户端配置 | `%LOCALAPPDATA%\cld\config.json` |
| 客户端日志 | `%LOCALAPPDATA%\cld\client.log` |
| 客户端自启动注册表 | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` → `CloudLadder` |
| 本地控制台 | `http://127.0.0.1:8678/__client__/` |
| 本地状态接口 | `http://127.0.0.1:8678/__client__/api/status` |
| 服务端 Web | `http://服务器地址:5000/`（→ `/__web__/`） |
