# tests/ — 测试脚本与测试产出

所有测试脚本统一放在本目录（`scripts/` 只保留构建与资源生成脚本）。测试产物写入 `tmpshare/`（已被 `.gitignore` 忽略）或系统临时目录，不污染业务源码目录。

| 路径 | 类型 | 依赖 | 说明 |
| --- | --- | --- | --- |
| `corpus/` | SMB 回放语料 | Python + `gateways/smb/.venv`（impacket） | `cases.py` 用例 + `run_corpus.py` 执行器：经 SMB 网关回放 12 条 Windows 场景并断言服务端状态，见 `corpus/README.md` |
| `ui/` | Web UI 冒烟 | Node 22+、Chrome/Chromium/Edge、运行中的服务端 | CDP 直连（无 npm 依赖）：`ui_test.mjs`、`ui_test_flows.mjs`、`ui_probe.mjs`、`ui_proxy_test.mjs`，见 `ui/README.md` |
| `h2_check.py` | HTTP/2 冒烟 | Python + `h2` | h2c prior-knowledge 带 `Microsoft-WebDAV-MiniRedir` UA 发 PROPFIND，验证 `Connection: close` 仅 HTTP/1.1 注入 |
| `smoke-client.ps1` | 挂载冒烟 | PowerShell 7+、已挂载的 Windows 客户端 | WinFsp 挂载 23 项读写/目录冒烟（含 10 MiB 分块上传与已有大文件局部改写）；支持盘符（`-DriveLetter S`）与目录挂载（`-MountDir C:\CloudLadder`） |
| `test-installer.ps1` | 安装器隔离验证 | PowerShell 7+、已构建的 `dist/CloudLadder-Setup.exe` | 31 项：安装/快捷方式/卸载程序/注册项/保留与清除配置卸载（隔离目录 + 测试注册表子键） |
| `smoke-cli.ps1` | CLI 端到端冒烟 | PowerShell 7+、已构建的 `dist/cld-server.exe` 与 `dist/cld-cli.exe` | 78 项：启动隔离服务端，覆盖登录/设备令牌、文件操作、分块续传、版本/回收站/共享、用量设备、变更日志、`sync pull` 全量/增量/预演/清理、退出吊销 |
| `smoke-smb.py` | 内嵌 SMB 网关冒烟 | Python + `gateways/smb/.venv`（impacket）、以 `[smb] enabled=true` 启动的 `dist/cld-server.exe` | 11 项：错误密码被拒绝、NTLMv2 登录（账号即服务端用户）、列目录、写入/读回/覆盖、建目录、子目录写入、改名、删除文件与空目录，直连内嵌 SMB 端口 |
| `ci-mount-smoke.ps1` | 挂载端到端编排 | PowerShell 7+、已构建的 `dist/cld-server.exe` 与 `dist/cld.exe`、WinFsp | 编排脚本：自动起隔离服务端与客户端（隔离 LOCALAPPDATA），经 `/local/api` 配置账号并等待挂载，依次跑 `smoke-client.ps1`（23 项）与 `ui_proxy_test.mjs`（无浏览器时跳过），结束卸载并清理；默认选空闲盘符，可选 `-MountDir <不存在目录>` 改用目录挂载；CI 挂载冒烟与本地复用同一入口 |
| `bench-http.py` | HTTP 最小压测基准 | Python 3（仅标准库）、运行中的服务端与管理员账号 | 并发压测 `get`/`put`/`propfind`/`changes`/`logs`，输出 rps/p50/p95/p99 与 `/.cld/api/admin/metrics` 指标增量（DB blocking/写锁等待/缓存/访问日志队列）；自动创建并清理共享根下 `bench-<随机>` 临时目录；`--json` 便于采集 |

## 常用命令（在仓库根目录执行）

> 服务端 Rust 集成测试位于 `server/tests/`（`rbac_api.rs`：角色/权限 API 与 WebDAV 热生效端到端；`data_layer_api.rs`：访问日志异步落库、日志键集/页码分页、`admin/metrics`、会话/密码缓存失效与默认 `[storage]` PRAGMA），随 `cd server && cargo test --release` 自动运行。

```powershell
# 安装器隔离验证（先执行 bash scripts/build.sh）
pwsh -NoProfile -File tests/test-installer.ps1

# 客户端挂载冒烟（先完成客户端配置并挂载；目录挂载用 -MountDir）
pwsh -NoProfile -File tests/smoke-client.ps1 -DriveLetter S
pwsh -NoProfile -File tests/smoke-client.ps1 -MountDir C:\CloudLadder

# CLI 客户端端到端冒烟（自启隔离服务端，无需预先启动；先构建 dist/cld-server.exe 与 dist/cld-cli.exe）
pwsh -NoProfile -File tests/smoke-cli.ps1

# 客户端挂载端到端编排（自启服务端与客户端、自动配置挂载；CI 与本地共用）
pwsh -NoProfile -File tests/ci-mount-smoke.ps1            # 含本地代理 UI 冒烟（需 Chrome/Edge）
pwsh -NoProfile -File tests/ci-mount-smoke.ps1 -SkipUiProxy  # 无浏览器环境
pwsh -NoProfile -File tests/ci-mount-smoke.ps1 -SkipUiProxy -MountDir D:\tmp\cld-mnt  # 目录挂载（无盘符权限环境）

# Web UI 冒烟（先启动服务端，默认 http://127.0.0.1:5055，admin）
node tests/ui/ui_test.mjs
node tests/ui/ui_test_flows.mjs

# HTTP/2 冒烟
gateways\smb\.venv\Scripts\python.exe tests\h2_check.py http://127.0.0.1:5011 admin admin123

# HTTP 压测基准（先启动服务端，默认 127.0.0.1:5055 admin/admin123）
python tests/bench-http.py --base http://127.0.0.1:5055 --user admin --password admin123 --concurrency 8 --duration 3
python tests/bench-http.py --base http://127.0.0.1:5055 --concurrency 4 --duration 2 --scenarios get,put,logs --json

# SMB 回放语料（先启动测试服务端）
gateways\smb\.venv\Scripts\python.exe tests\corpus\run_corpus.py --upstream http://127.0.0.1:5011

# 内嵌 SMB 网关冒烟（先以 [smb] enabled=true 启动 dist/cld-server.exe；账号即服务端用户，密码与 Web 登录一致）
gateways\smb\.venv\Scripts\python.exe tests\smoke-smb.py --host 127.0.0.1 --port 1445 --user admin --password admin123 --share share
```

## 约定

- 新增功能、核心逻辑变更或 Bug 修复必须补充对应单元测试（服务端 / 客户端内 `#[cfg(test)]`）或本目录下的回归/冒烟脚本。
- 新增测试脚本放本目录，并在上表登记；跨目录引用脚本路径时同步更新 `AGENTS.md`、`docs/` 与脚本注释。
- 测试不得依赖个人绝对路径；浏览器、仓库根等公共解析分别放在 `tests/ui/env.mjs` 等公共文件中。
