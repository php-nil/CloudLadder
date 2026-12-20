# SMB 网关（gateways/smb，原 smb-oracle）

> 命名注记：本目录原称 `smb-oracle`（`tools/smb-oracle`）；历史名称 ShareClient / share-server 对应现在的 `cld.exe` / `cld-server`。

把 Windows 风格 SMB2 请求逐条翻译成 cld-server 现有公开 HTTP 契约（标准 WebDAV），让 Windows/macOS/Linux 桌面直接用系统 SMB 访问（资源管理器 / Office / `net use`），**无需安装 `cld` 客户端**。

- **独立于 `server/`**：只调用服务端公开 HTTP 接口，不引用服务端内部实现；业务语义（权限、回收站、版本、配额）仍只在服务端裁决。
- **翻译不了的语义不假装支持**：降级或返回真实错误码，并写 `gaps.jsonl` 缺口证据（gap id 定义见 `docs/smb-gap-matrix.md`）。
- **功能验证级实现（历史定位）**：只适合内网/受信环境的轻量零安装接入验证；产品化门槛（多用户身份映射、SMB3 传输安全、445 部署约束、打开表/锁与整文件回写限制等）见 `docs/smb-oracle-shim.md` §7、§9，**不要直接暴露到不可信网络**。
- **定位与代码结构（2026-12-19 冻结为测试 oracle）**：不随主产品构建、**不再加功能、不修产品级 bug**；只保留语料回放（`tests/corpus/run_corpus.py`）与兼容验证用途。产品化 SMB 接入走服务端内嵌网关（`server/src/smb/`，config `[smb]` 默认关闭，见 `docs/smb-oracle-shim.md` §0）；`smb_oracle/server.py` 维持现状，不按 `transport` / `state` / `translate` 拆分。

相关文档：`docs/smb-oracle-shim.md`（设计/运行/限制）、`docs/smb-gap-matrix.md`（缺口矩阵）、`tests/corpus/`（回放语料与执行器）。

## 快速开始

```powershell
# 0) 首次准备（在 gateways/smb 下）
python -m venv .venv
.venv\Scripts\python.exe -m pip install -r requirements.txt
# 可选：tests/h2_check.py 需要
.venv\Scripts\python.exe -m pip install h2

# 1) 启动测试用 cld-server（另一个终端，在仓库根目录）
#    共享目录与数据库/日志不要放在同一目录树内（服务端启动保护）
dist\cld-server.exe tmpshare\oracle\root -b 127.0.0.1 -p 5011 `
  --db tmpshare\oracle\db\cld-server.db `
  --admin-password admin123

# 2) 自动回放 12 条回放语料（在仓库根目录；推荐先跑）
gateways\smb\.venv\Scripts\python.exe tests\corpus\run_corpus.py --upstream http://127.0.0.1:5011 `
  --gap-log tmpshare\oracle\gaps.jsonl --report tmpshare\oracle\report.json
# 预期最后一行：=== 12/12 passed ===

# 3) 或者启动常驻 SMB 网关，用 impacket 客户端 / 资源管理器手工验证（在 gateways/smb 下）
.venv\Scripts\python.exe -m smb_oracle --listen-host 127.0.0.1 --port 1445 `
  --share share --user admin --password admin123 `
  --upstream http://127.0.0.1:5011 --gap-log ..\..\tmpshare\oracle\gaps.jsonl

# 另一个终端：impacket 客户端连（与 run_corpus.py 同一套 SMB2 实现）
gateways\smb\.venv\Scripts\python.exe -c "from impacket.smbconnection import SMBConnection; c=SMBConnection('SHAREORACLE','127.0.0.1',sess_port=1445); c.login('admin','admin123'); print([(f.get_longname(), f.get_filesize()) for f in c.listPath('share','/*')]); c.close()"

# 用普通 WebDAV 客户端核对服务端真实内容（demo.txt 来自设计文档 §5.4 的写入示例）
curl -u admin:admin123 http://127.0.0.1:5011/demo.txt
```

> **Windows 自带重定向器的非 445 UNC 不可靠**：本机 Win10 实测 `net use \\127.0.0.1@1445\share` 返回
> 系统错误 67（找不到网络名）。本机手工验证请用上面的 impacket 客户端；
> 若要在资源管理器里点开，需要网关监听 445——但 Windows 本机 445 被 `LanmanServer`（SYSTEM，PID 4）
> 占用，须管理员临时 `net stop lanmanserver`（验证后 `net start lanmanserver`）或换一台 445 空闲的
> 测试机；**生产部署应放在 Linux 主机/容器（或独立旁路主机），不要与 Windows 自带 SMB 服务同机抢端口**。
> 详见 `docs/smb-oracle-shim.md` §5.4。
> Windows 10/11 默认禁止不安全来宾登录，请使用带用户名/密码的非来宾登录。

## 命令行参数

`python -m smb_oracle`（在 `gateways/smb` 下运行）：

| 参数 | 默认 | 说明 |
| --- | --- | --- |
| `--listen-host` | `127.0.0.1` | SMB 监听地址 |
| `--port` | `1445` | SMB 监听端口（445 被占用时用高位端口） |
| `--share` | `share` | 导出共享名 |
| `--user` / `--password` | `admin` / `admin123` | SMB 登录凭据（NTLMv2）；同时作为上游 Basic 默认凭据 |
| `--upstream` | `http://127.0.0.1:5011` | cld-server 基址 |
| `--upstream-user` / `--upstream-password` | 同 SMB 凭据 | 上游 Basic 凭据（可单独指定） |
| `--gap-log` | `gaps.jsonl` | gap 证据 JSONL 输出 |
| `--strict` | 关 | 属性/时间戳等缺口处返回 `NOT_SUPPORTED` 而非接受后忽略 |
| `--quiet` | 关 | 不在控制台逐条打印 gap（仍写 JSONL） |

`tests/corpus/run_corpus.py`：`--upstream`、`--only a,b`（只跑指定用例）、`--list`、`--port 0`（临时端口）、
`--gap-log`（默认 `tests/corpus/gaps.jsonl`）、`--report`（JSON 报告）。退出码 0 = 全部通过。

## 回放语料（tests/corpus/cases.py）

每条用例用 impacket 客户端发真实 SMB2 请求序列，再用 WebDAV 读回服务端状态断言：

| 用例 | 覆盖的 Windows 场景 | 断言触发/X 的 gap |
| --- | --- | --- |
| `office_open_save` | Office 打开 → 原地保存 → 另存为 | G-PARTIAL-WRITE |
| `office_lock_file` | Word `~$` 锁文件（隐藏/系统属性）创建、写入、删除 | G-SET-ATTR、（G-PARTIAL-WRITE） |
| `rename_conflict` | 覆盖式重命名 / 不覆盖冲突 / 双客户端同文件改名 | G-RENAME-HANDLE |
| `explorer_drag_copy` | 拖拽复制（分块读源、写目标） | G-PARTIAL-WRITE |
| `delete_pending` | 打开句柄 + delete-pending、其他客户端打开被拒、关闭即删 | G-OPEN-SHARE |
| `attrs_times_and_truncate` | 设置只读/隐藏属性不持久化；`END_OF_FILE` 截断生效 | G-SET-ATTR（G-PARTIAL-WRITE） |
| `large_file_chunked_write` | 2 MiB 分块写 + 重开后局部覆盖写 | G-PARTIAL-WRITE |
| `two_clients_share_modes` | 共享模式冲突、共享读、释放后可写 | G-OPEN-SHARE |
| `directory_enum_pattern` | 目录枚举 `*.txt` 通配与子目录识别 | G-DIR-PATTERN |
| `byte_range_locks` | 独占/共享重叠冲突、非重叠加锁、解锁与错误解锁 | G-LOCK-LOCAL |
| `mkdir_rmdir` | 建目录、删除非空目录被拒、清空后删除 | （无） |
| `ads_denied` | 打开 `file.txt:Zone.Identifier` 被拒 | G-ADS |

## HTTP/2 冒烟（验证服务端修复，脚本在 tests/h2_check.py）

```powershell
gateways\smb\.venv\Scripts\python.exe tests\h2_check.py http://127.0.0.1:5011 admin admin123
# 预期：HTTP/2 status=207 bytes=... connection_headers=[] / H2 CHECK PASS
```

对应修复：`server/src/server.rs` 仅在 HTTP/1.1 时为 `Microsoft-WebDAV-MiniRedir` UA 注入
`Connection: close`（HTTP/2 禁止该头）；`h2_check.py` 用 h2c prior-knowledge 带该 UA 发
`PROPFIND`，修复前响应会带非法 `connection` 头。

## 已知限制

- 打开表 / 共享模式 / 字节锁只在网关进程内仲裁，重启即丢，跨进程/HTTP 直连无效（是缺口证据，不是修复）。
- 写打开会把整文件 GET 到本地 spool，FLUSH/CLOSE 整文件 PUT；只适合功能验证，不适合大文件/高并发。
- 单 SMB 账号（`--user/--password`），所有 SMB 会话共享同一个上游 Basic 身份；无多用户映射。
- 不支持 SMB3 加密/签名强制、多通道、Kerberos、命名管道业务、IOCTL、完整 CHANGE_NOTIFY。
- impacket 0.13.1 的 `SMB3.lock()` 有序列化 bug，用例内 `smb_lock()` 已绕过；`SessionError.getErrorCode()`、
  `SharedFile.get_longname()` 等 0.13 API 差异已在脚本中适配。
