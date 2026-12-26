# 安装与部署指南（v0.2） — Windows 客户端与用户权限

> 所属主文档：[安装与部署指南（v0.2）](../install-deploy.md)；本文档覆盖 §4–§5。
> 返回主文档导航：[`../install-deploy.md`](../install-deploy.md)

---

## 4. 客户端安装与配置（Windows）

### 4.1 分发文件

| 文件 | 说明 |
| --- | --- |
| `dist/CloudLadder-Setup.exe` | 安装程序（约 2.5 MiB）。内嵌 `cld.exe`（gzip）与 WinFsp MSI（gzip）；**不包含 rclone**；同时充当卸载程序 |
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
   - 创建**桌面快捷方式「通云梯」**与开始菜单「通云梯」文件夹（`通云梯` / `卸载 通云梯`）：桌面图标点击即运行 `cld.exe --setup` 打开本地控制台，可修改账号密码、更换服务端地址、重新选择挂载方式；快捷方式图标取自 `cld.exe` 内嵌 Logo；
   - 启动 `cld.exe --setup`，弹出提示框后自动打开浏览器进入本地控制台。
3. 点击提示框「确定」，在浏览器中完成首次配置（见 4.3）。安装完成后桌面会出现「通云梯」图标，以后随时双击它都能回到本地控制台修改账号密码或重新选择挂载方式。

> 静默安装（批量部署/脚本）：`CloudLadder-Setup.exe --silent`，不弹任何提示框，退出码 0 表示成功；未安装 WinFsp 时仍需管理员权限。

### 4.3 首次配置

在本地控制台（`http://127.0.0.1:8678/local/`）填写：

| 字段 | 示例 | 说明 |
| --- | --- | --- |
| 服务端地址 | `http://192.168.1.10:5000` | 必须以 `http://` 开头；不要带尾部 `/`（会自动去掉） |
| 用户名 | `zhangsan` | 服务端 Web「用户管理」中创建的账号 |
| 密码 | `******` | 该账号密码；保存前客户端会先调用服务端 `/.cld/api/login` 校验 |
| 挂载方式 | `挂载到目录`（推荐） | 三选一：`不挂载`（仅本地免登录 Web 代理）/ `挂载到目录`（默认 `C:\CloudLadder`）/ `挂载为盘符` |
| 挂载目录 | `C:\CloudLadder` | 仅目录模式：本地盘绝对路径；由 WinFsp 创建并在卸载时移除（不能指向已有非空目录，已存在的空目录会先移除再挂载，父目录自动创建，需 NTFS） |
| 盘符 | `X:` | 仅盘符模式：单个字母加冒号，且未被占用 |

点击「保存并连接」后：

- 密码使用 Windows DPAPI（当前用户范围）加密保存到 `%LOCALAPPDATA%\cld\config.json`（`password_enc` 字段）；
- 控制台提示已保存；约 1~2 秒内按所选方式完成挂载（`/local/api/status` 中 `mounted: true`，`mount_target` 为实际挂载点）；
- 浏览器跳转到 `http://127.0.0.1:8678/`，直接进入服务端 Web（无需再次登录；本地代理自动为每个请求注入 Basic 认证）。

### 4.4 客户端行为与数据位置

| 项目 | 说明 |
| --- | --- |
| 本地控制台与代理 | 仅监听 `127.0.0.1:8678`；被占用时端口自动顺延（以 `config.json` 中 `port` 为准；控制台 `/local/api/status` 会返回实际端口） |
| 免登录 Web 代理 | 访问 `http://127.0.0.1:端口/` 会转发到服务端，并注入当前账号的 Basic 认证头；服务端下发的 Cookie 原样透传 |
| 挂载方式 | 不挂载 / 挂载到目录（默认推荐，如 `C:\CloudLadder`）/ 挂载为盘符（如 `X:`）；目录模式优先于盘符，目录由 WinFsp 创建并在卸载时移除 |
| 挂载实现 | 客户端自有 WinFsp 文件系统（`FileSystemName = CldFS`，卷标 `通云梯`），通过标准 WebDAV 读写服务端；**不再依赖 rclone** |
| 缓存 | PROPFIND（stat/列目录）走约 1s TTL 缓存；文件内容按 1 MiB 块经 HTTP Range GET 懒加载，并进入约 2s TTL 的块级 LRU 缓存（总量 256 MiB）；写入仅把脏块落到本地暂存文件，句柄关闭时 ≤8 MiB 原子 `PUT`、>8 MiB 走 `/.cld/api/uploads` 分块上传；本客户端变更成功后立即失效相关条目 |
| 挂载管理 | 守护线程每 2 秒检查挂载线程状态；挂载线程异常退出会自动重试（间隔 5 秒）；失败原因显示在控制台并写入 `client.log` |
| 网络中断 | 服务端暂时不可达时挂载点仍在，文件操作返回 I/O 错误；服务端恢复后无需重新挂载即可继续使用 |
| 开机自启 | `HKCU\...\Run\CloudLadder` → `"C:\Program Files\CloudLadder\cld.exe" --autostart`，登录后自动恢复代理与挂载 |
| 桌面快捷方式 | `%USERPROFILE%\Desktop\通云梯.lnk` → `cld.exe --setup`，图标 `cld.exe,0`；点击打开本地控制台（修改账号密码、更换服务端地址、重新选择挂载方式） |
| 开始菜单 | `%APPDATA%\Microsoft\Windows\Start Menu\Programs\通云梯\`：`通云梯.lnk`（同桌面）、`卸载 通云梯.lnk`（→ `Uninstall.exe`） |
| 卸载程序 | `C:\Program Files\CloudLadder\Uninstall.exe`（安装程序自身副本；文件名或 `--uninstall` 参数触发卸载流程） |
| 应用和功能卸载项 | `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\CloudLadder`：`DisplayName` 通云梯 (CloudLadder)、`DisplayIcon` `cld.exe,0`、`UninstallString` `"...\Uninstall.exe"`、`QuietUninstallString` `"...\Uninstall.exe" --uninstall --yes` |
| 配置文件 | `%LOCALAPPDATA%\cld\config.json`（`server` / `username` / `password_enc` / `port` / `mount_enabled` / `mount_dir` / `drive`） |
| 日志 | `%LOCALAPPDATA%\cld\client.log` |
| 写暂存 | `%LOCALAPPDATA%\cld\tmp\write-*.spool`（仅保存未写回的脏块；句柄关闭/写回后即删除，崩溃遗留会在下次启动时清理） |
| 控制台接口 | `GET /local/api/status`；`POST /local/api/config`；`POST /local/api/remount`；`POST /local/api/unmount` |

命令行参数（一般不需要手动使用）：

```
cld.exe               启动客户端（未配置或首次运行时打开控制台）
cld.exe --autostart   开机自启动（静默运行）
cld.exe --setup       打开本地控制台；已有实例在运行时唤起其控制台页面
```

调试/测试环境变量：`CLD_NO_BROWSER=1` 禁止自动打开浏览器；`LOCALAPPDATA` 指向自定义目录可隔离配置目录（用于多实例/自动化测试）。

### 4.5 升级

1. 运行新版 `CloudLadder-Setup.exe`（需要管理员）。
2. 安装程序会结束旧进程、覆盖 `C:\Program Files\CloudLadder\cld.exe` 与 `Uninstall.exe`、刷新卸载项版本号、重建桌面与开始菜单快捷方式、清理旧 rclone 遗留，保留 `%LOCALAPPDATA%\cld\config.json`（账号、密码密文、挂载配置不丢）。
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

## 5. 服务端用户与角色权限（部署后配置）

- 入口：管理员登录 `http://服务器:5000/` → 「角色与权限」「用户管理」页（或直接 `/.cld/api/admin/roles`、`/.cld/api/admin/users`）。
- **角色**（「角色与权限」页）：把一组目录权限定义成角色（内置「系统管理员」「普通成员」不可改名/删除；可新建/编辑/复制/删除自定义角色）。每个目录规则可选「只读」或「读写」，通过目录树勾选或手动输入路径（如 `/docs`、`/docs/public`）；子路径规则优先于父路径。
- **用户**（「用户管理」页）：新建/编辑用户时为该用户勾选一个或多个角色（至少一个），页面实时预览合并后的有效权限及来源；也可在编辑抽屉的「个人附加权限」高级区按行补充仅属于该用户的规则。
- **有效权限**：所有角色与个人附加权限取并集，同一路径 `读写 > 只读`；未命中任何规则的路径按无权限处理（管理员拥有 `/:rw`）。
- 个人附加权限文本格式（每行一条，相对共享根的虚拟路径）：`:ro` 只读、`:rw` 读写，省略后缀等同只读，例如：

```
/docs:ro
/docs/public:rw
/部门共享/张三:rw
```
- 注意：
  - 同一目录不要配置大小写/Unicode 规范化后冲突的规则（服务端会拒绝歧义配置）；
  - Windows 上服务端按大小写不敏感解析文件路径，但授权同时校验「请求路径」与「规范化真实目标」，不会因为大小写差异绕过只读规则；
  - 删除/移动目录时，服务端会检查子目录中是否存在更严格的权限规则。

---

