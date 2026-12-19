# tests/ — 测试脚本与测试产出

所有测试脚本统一放在本目录（`scripts/` 只保留构建与资源生成脚本）。测试产物写入 `tmpshare/`（已被 `.gitignore` 忽略）或系统临时目录，不污染业务源码目录。

| 路径 | 类型 | 依赖 | 说明 |
| --- | --- | --- | --- |
| `corpus/` | SMB 回放语料 | Python + `gateways/smb/.venv`（impacket） | `cases.py` 用例 + `run_corpus.py` 执行器：经 SMB 网关回放 12 条 Windows 场景并断言服务端状态，见 `corpus/README.md` |
| `ui/` | Web UI 冒烟 | Node 22+、Chrome/Chromium/Edge、运行中的服务端 | CDP 直连（无 npm 依赖）：`ui_test.mjs`、`ui_test_flows.mjs`、`ui_probe.mjs`、`ui_proxy_test.mjs`，见 `ui/README.md` |
| `h2_check.py` | HTTP/2 冒烟 | Python + `h2` | h2c prior-knowledge 带 `Microsoft-WebDAV-MiniRedir` UA 发 PROPFIND，验证 `Connection: close` 仅 HTTP/1.1 注入 |
| `smoke-client.ps1` | 挂载盘冒烟 | PowerShell 7+、已挂载盘符的 Windows 客户端 | WinFsp 挂载盘 21 项读写/目录冒烟，在已挂载的盘符上运行 |
| `test-installer.ps1` | 安装器隔离验证 | PowerShell 7+、已构建的 `dist/CloudLadder-Setup.exe` | 31 项：安装/快捷方式/卸载程序/注册项/保留与清除配置卸载（隔离目录 + 测试注册表子键） |
| `smoke-cli.ps1` | CLI 端到端冒烟 | PowerShell 7+、已构建的 `dist/cld-server.exe` 与 `dist/cld-cli.exe` | 78 项：启动隔离服务端，覆盖登录/设备令牌、文件操作、分块续传、版本/回收站/共享、用量设备、变更日志、`sync pull` 全量/增量/预演/清理、退出吊销 |

## 常用命令（在仓库根目录执行）

```powershell
# 安装器隔离验证（先执行 bash scripts/build.sh）
pwsh -NoProfile -File tests/test-installer.ps1

# 客户端挂载盘冒烟（先完成客户端配置并挂载盘符）
pwsh -NoProfile -File tests/smoke-client.ps1 -DriveLetter S

# CLI 客户端端到端冒烟（自启隔离服务端，无需预先启动；先构建 dist/cld-server.exe 与 dist/cld-cli.exe）
pwsh -NoProfile -File tests/smoke-cli.ps1

# Web UI 冒烟（先启动服务端，默认 http://127.0.0.1:5055，admin）
node tests/ui/ui_test.mjs
node tests/ui/ui_test_flows.mjs

# HTTP/2 冒烟
gateways\smb\.venv\Scripts\python.exe tests\h2_check.py http://127.0.0.1:5011 admin admin123

# SMB 回放语料（先启动测试服务端）
gateways\smb\.venv\Scripts\python.exe tests\corpus\run_corpus.py --upstream http://127.0.0.1:5011
```

## 约定

- 新增功能、核心逻辑变更或 Bug 修复必须补充对应单元测试（`server/` 内 `#[cfg(test)]`）或本目录下的回归/冒烟脚本。
- 新增测试脚本放本目录，并在上表登记；跨目录引用脚本路径时同步更新 `README.md`、`docs/` 与脚本注释。
- 测试不得依赖个人绝对路径；浏览器、仓库根等公共解析分别放在 `tests/ui/env.mjs` 等公共文件中。
