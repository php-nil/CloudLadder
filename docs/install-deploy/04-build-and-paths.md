# 安装与部署指南（v0.2） — 源码构建与路径速查

> 所属主文档：[安装与部署指南（v0.2）](../install-deploy.md)；本文档覆盖 §9–§10。
> 返回主文档导航：[`../install-deploy.md`](../install-deploy.md)

---

## 9. 从源码构建（开发者）

环境：Rust（MSVC 工具链，stable）、Python 3、已安装 WinFsp（编译期需要 WinFsp 的 import lib，安装 WinFsp 2.2 会带到 `C:\Program Files (x86)\WinFsp\lib\winfsp-x64.lib`）。图标嵌入需要 Windows SDK 的 `rc.exe`（默认由 build.rs 自动在 `Windows Kits\10\bin\<ver>\x64` 下查找，也可用环境变量 `RC` 指定；找不到时跳过且仅缺 exe 图标）。

```bash
# 可选：修改了 assets/brand/logo*.svg 后重新生成 app.ico 与 PNG（需要本机 Chromium/Chrome）
python scripts/make_icon.py

# 在仓库根目录执行，产物输出到 dist/
bash scripts/build.sh
```

脚本步骤（对应 `scripts/build.sh` 的 5 步）：

1. 构建服务端 → `dist/cld-server.exe`，并复制 `dist/config.toml.example`；
2. 构建客户端 `clients/windows-winfsp` → `dist/cld.exe`（`build.rs` 同时把 `assets/brand/app.ico` 编进 exe）；
3. 构建命令行客户端 `clients/cli` → `dist/cld-cli.exe`；
4. `python scripts/prepare_payload.py`：把 `dist/cld.exe` 与 `clients/windows-winfsp/vendor/winfsp-*.msi` 压缩为 `dist/payload/*.gz`（旧 rclone payload 会被清理）；
5. 构建安装程序 `clients/windows-winfsp/installer` → `dist/CloudLadder-Setup.exe`（将 payload 嵌入可执行文件，并嵌入同一枚 Logo 图标）。安装器 `build.rs` 默认读取仓库 `dist/payload/`，也可用环境变量 `CLD_PAYLOAD_DIR` 指向其它负载目录；第 4 步仍须先产出负载。

> 说明：`clients/windows-winfsp/vendor/` 只保留官方 WinFsp MSI；rclone 时期的产物已清理。

验证脚本：

```powershell
# 服务端单元测试（114 项）与集成测试（2 项，rbac_api / data_layer_api）
cargo test --release --manifest-path server\Cargo.toml

# 命令行客户端单元测试（12 项）与端到端冒烟（78 项）
cargo test --manifest-path clients\cli\Cargo.toml
pwsh -NoProfile -File tests\smoke-cli.ps1

# 安装/卸载隔离验证（不触碰真实安装目录、桌面、注册表真实卸载项；31 项）
pwsh -NoProfile -File tests\test-installer.ps1

# 客户端挂载冒烟（需先按 4.3 在真实挂载环境完成配置并挂载；目录挂载用 -MountDir）
pwsh -NoProfile -File tests\smoke-client.ps1 -DriveLetter S
```

`test-installer.ps1` 使用安装程序内置的测试用环境变量做隔离（仅自动化时使用，不影响正常安装）：`CLD_INSTALL_DIR`、`CLD_DESKTOP_DIR`、`CLD_START_MENU_DIR`、`CLD_UNINSTALL_KEY`、`CLD_NO_LAUNCH`。

---

## 10. 附：关键路径速查

| 项目 | 路径 |
| --- | --- |
| 服务端程序 / 配置 / 数据库 / 数据目录 / 日志 | `D:\ShareService\`（建议；`cld-data\` 为默认 M2 数据目录），共享根目录另放如 `D:\Share\` |
| 客户端程序 | `C:\Program Files\CloudLadder\cld.exe` |
| 命令行客户端 | `dist\cld-cli.exe`（配置：`%APPDATA%\cld-cli\config.json`；macOS/Linux `~/.config/cld-cli/`） |
| 卸载程序 | `C:\Program Files\CloudLadder\Uninstall.exe` |
| 桌面快捷方式 | `%USERPROFILE%\Desktop\通云梯.lnk`（→ `cld.exe --setup`，重新选择挂载方式） |
| 开始菜单 | `%APPDATA%\Microsoft\Windows\Start Menu\Programs\通云梯\`（`通云梯.lnk` / `卸载 通云梯.lnk`） |
| 应用和功能卸载项 | `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\CloudLadder` |
| 品牌 Logo 资源 | `assets/brand/`（`logo.svg` / `logo-lockup.svg` / `app.ico` / `logo-256.png` / `logo-lockup.png`） |
| 客户端配置 | `%LOCALAPPDATA%\cld\config.json`（含 `mount_enabled` / `mount_dir` / `drive`） |
| 客户端日志 | `%LOCALAPPDATA%\cld\client.log` |
| 客户端自启动注册表 | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` → `CloudLadder` |
| 本地控制台 | `http://127.0.0.1:8678/local/` |
| 本地状态接口 | `http://127.0.0.1:8678/local/api/status` |
| 服务端 Web | `http://服务器地址:5000/`（直接返回内置 Web，不再跳转） |
