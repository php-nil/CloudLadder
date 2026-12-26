# SMB 语义桥（smb-oracle）设计与验证说明

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；文中 share-server（含 share-server.exe/.db/.log）已统一改写为 cld-server，历史场景如遇旧产物名按此对应。
>
> 日期：2026-12-19。配套：`docs/smb-gap-matrix.md`（缺口矩阵）、`docs/multi-client-mvp-plan.md`（MVP 路线）、`docs/webdav-extension-protocol-design.md`（扩展契约草稿，暂缓）。
>
> 一句话：**smb-oracle 现在是独立可选协议网关 `gateways/smb/`**（历史名称 smb-oracle）——把 Windows 风格的 SMB2 请求逐条翻译成 cld-server 现有的公开 HTTP 契约（标准 WebDAV），让 Windows/macOS/Linux 桌面**零安装**用系统 SMB 访问（资源管理器 / Office / `net use`）。它不依赖服务端内部，业务语义（权限、回收站、版本等）仍只在 `server/` 实现；翻译不了的语义记录为缺口证据。当前是**功能验证级**实现（可作为内网/受信环境的轻量接入验证），产品化门槛见 §9。

## 0. 服务端内嵌 SMB 网关（2026-12-19 新增，Rust 原生）

2026-12-19 起服务端新增**内嵌 SMB 网关**（`server/src/smb/`，Rust 自研 SMB2 功能验证级子集），config 开关**默认关闭**，与本文所述 Python 网关互为替代：

- **启用**：`config.toml` 配 `[smb]`（`enabled/listen/port/share`）。SMB 登录账号即服务端用户，密码与 Web 登录密码一致：用户设密/改密时由同一明文同时生成 `password_hash`（sha512-crypt）与 `nt_hash`（NTLMv2 验证器，存 `users.nt_hash`），SMB 只读取 `nt_hash` 校验、不接触明文；改密/删用户后凭据快照随 `refresh_auth` 热更新并使旧 SMB 会话失效。业务语义（权限/配额/回收站/版本/变更日志）按该用户经 `FileService` 统一裁决。存量库迁移后 `nt_hash` 为空的用户需重设一次密码。
- **实现范围**：SMB 2.0.2/2.1（含 SMB1 wildcard 协商兼容）、NBSS 帧、NTLMv2（SPNEGO 包裹）、命令 NEGOTIATE/SESSION_SETUP/TREE_CONNECT/CREATE/CLOSE/READ/WRITE/FLUSH/QUERY_DIRECTORY/QUERY_INFO/SET_INFO（改名/删除标记/截断）/LOCK(仅成功)/ECHO/LOGOFF/TREE_DISCONNECT；目录信息类 1/2/3/12/37/38；错误码 anyhow→NTSTATUS 映射。**无**签名/加密/oplock/租约/CHANGE_NOTIFY/IOCTL，打开表与共享模式仅进程内。
- **模块划分**：`proto.rs`（帧/头/常量）、`ntlm.rs`（NTLMv2/SPNEGO/DER）、`info.rs`（MS-FSCC 信息结构）、`conn.rs`（连接状态机与命令处理）、`mod.rs`（配置与启动，std TCP + tokio）。
- **冒烟**：`tests/smoke-smb.py`（impacket 直连内嵌端口，11 项：含错误密码被拒绝；见 `tests/README.md`）。
- **部署注意**：Windows 上 445 通常被 LanmanServer 占用（监听失败拒绝启动），生产建议 Linux 主机/旁路部署；不要暴露到不可信网络（无签名/加密）。Windows 客户端访问非 445 端口 UNC（`\\host@1445\share`）依赖系统行为，可能不可用——手工验证建议用 impacket 或改用本节所述独立网关同端口方案。
- **决策记录**：用户拍板「把 SMB 翻译层写到服务端，可选启用」→ Rust 原生内嵌（最初为独立 SMB 账号；2026-12-26 规整为与服务端用户同一账号、同一密码双验证器）；2026-12-19 第三轮架构审查进一步决策：`gateways/smb/` **冻结为测试 oracle**（只服务语料回放，不加功能、不修产品级 bug），产品化能力只在内嵌网关演进，内嵌网关稳定后评估删除 Python 网关。

## 1. 为什么是“翻译层”而不是先扩协议

- 直接给 Windows 客户端做自研文件系统（M1 的 `clients/windows-winfsp`，WinFsp 盘符）能跑通基本盘符，但 WinFsp 回调是**文件系统语义**，不是 Windows 应用真实发出的 **SMB2 协议语义**（Office 的字节范围锁、oplock/lease、共享模式、delete-pending、`~$` 锁文件、目录通配枚举、`CHANGE_NOTIFY` 等）。
- 用“SMB 翻译层”把 Windows 原生 SMB2 请求翻到现有 HTTP 契约上，有两个好处：
  1. **可执行地量出缺口**：每一条翻不动的语义都变成一条带稳定 ID 的 `gap` 证据（`docs/smb-gap-matrix.md`），而不是靠猜。
  2. **可做差分验证**：同一组回放语料可以分别打到真实 Windows/Samba SMB 共享、WinFsp 客户端（M1）、smb-oracle → cld-server，比较三者的行为差异，作为后续 M2 功能（回收站/版本、分块续传、配额、设备凭据、变更日志）和协议固化的输入。
- 因此它被放在 `gateways/smb/`（原 `tools/smb-oracle/`）：**独立于 `server/`、不引用服务端内部实现、只走公开 HTTP 契约**；它是与 `clients/windows-winfsp/`（M1 已完成）并列的接入形态——前者零安装（系统 SMB），后者要装客户端但能逐步吃满服务端功能。

## 2. 架构与数据流

```
 Windows 原生 SMB 客户端                         impacket SMB2 客户端（回放语料）
 (Explorer / Office / mklink 等)                 tests/corpus/cases.py
        │ SMB2 over TCP (非 445 端口)                    │ SMB2
        ▼                                                ▼
 ┌───────────────────── gateways/smb ─────────────────────────────────┐
 │ OracleSMBServer（继承 impacket SMBSERVER）                          │
 │  ├─ 会话/传输沿用 impacket：NEGOTIATE / SESSION_SETUP(NTLMv2) /     │
 │  │   TREE_CONNECT / TREE_DISCONNECT / LOGOFF / ECHO                 │
 │  ├─ hookSmb2Command 接管文件语义命令：                              │
 │  │   CREATE / CLOSE / FLUSH / READ / WRITE / QUERY_DIRECTORY /      │
 │  │   QUERY_INFO / SET_INFO / LOCK / CHANGE_NOTIFY                   │
 │  ├─ OpenRegistry（进程内打开表/共享模式/delete-pending/字节锁）      │
 │  ├─ 写 spool：打开写时 GET 到本地临时文件，FLUSH/CLOSE 整文件 PUT   │
 │  └─ GapLog：JSONL 逐条记录缺口证据（同一 gap 首次触发打点）          │
 └──────────────────────────────┬──────────────────────────────────────┘
                                │ 标准 HTTP：PROPFIND/GET(Range)/PUT/DELETE/MKCOL/MOVE
                                ▼
        cld-server（server/，唯一服务端；标准 WebDAV + /.cld/api + /.cld/web）
```

- 服务端不做任何改动来“配合 oracle”；oracle 只依赖服务端**已经公开**的接口（`WebDavClient` 用 `http.client` 直接发 WebDAV 请求，Basic 认证）。
- 本轮唯一改动的服务端代码是顺手修掉的 HTTP/2 隐患（见 §6），与本工具无耦合。

## 3. 目录与组件

```
gateways/smb/                            # 可选协议网关（原 tools/smb-oracle）
├─ smb_oracle/
│  ├─ __init__.py
│  ├─ __main__.py       # CLI：python -m smb_oracle --port 1445 --upstream ...
│  ├─ dav.py            # WebDAV/HTTP 客户端（PROPFIND/GET Range/PUT/DELETE/MKCOL/MOVE）
│  ├─ gaps.py           # GapLog：JSONL 证据、同 gap 去重、按用例重置、汇总
│  ├─ info.py           # SMB2 信息结构编码（DirEntry / QueryInfo / QueryFsInfo）
│  └─ server.py         # OracleSMBServer + OpenRegistry + 各命令 handler
├─ requirements.txt     # impacket==0.13.1（h2 仅 tests/h2_check.py 需要，可选）
└─ README.md            # 快速上手命令

tests/corpus/
├─ cases.py             # 12 条 Windows 场景回放用例（Office 保存、~$ 锁文件、重命名冲突、
│                       #   拖拽复制、delete-pending、属性/时间戳/截断、大文件分块写、
│                       #   两客户端共享模式、目录通配枚举、字节范围锁、目录增删、ADS）
├─ run_corpus.py        # 回放执行器：进程内起网关翻译层，跑 cases.py 并断言/汇总
└─ README.md

tests/h2_check.py     # HTTP/2(h2c) 冒烟：带 Microsoft-WebDAV-MiniRedir UA 的 PROPFIND
```

## 4. 语义翻译细节

### 4.1 会话与认证

- `NEGOTIATE`（SMB 2.0.2 / 2.1 方言）、`SESSION_SETUP`（NTLMv2）、`TREE_CONNECT` 由 impacket 骨架处理；oracle 只加一个 SMB 账号：`--user/--password`（默认 `admin/admin123`，即测试 cld-server 的 `--admin-password`）。
- **NTLM challenge 配置必须为 16 个十六进制字符（8 字节）**：impacket 的 `getSMBChallenge()` 返回配置的原始字节，而 NTLM Challenge 字段只有 8 字节，长 challenge 会导致客户端只用前 8 字节、服务端用全长校验而 `STATUS_LOGON_FAILURE`。本仓库配置为 `0123456789abcdef`。
- 上游 cld-server 用 Basic（`--upstream-user/--upstream-password`，默认同 SMB 账号）。历史上还需 `-A/--allow-upload/--allow-delete` 等权限开关；这些开关已随 SQLite 细粒度权限接管而移除（等价于全部放开），旧文档中的示例命令已同步清理。

### 4.2 打开 / 读 / 写 / 关闭

| SMB2 操作 | 翻译 |
| --- | --- |
| `CREATE` 目录 | 存在：校验是目录并按 disposition 处理；不存在：检查父目录后 `MKCOL` |
| `CREATE` 文件（新建/覆盖/截断） | 检查父目录与 disposition；`PUT b""` 建空文件或截断；`SUPERSEDE/OVERWRITE/OVERWRITE_IF` 立即截断 |
| `CREATE` 读打开 | `PROPFIND Depth:0` 取大小/mtime/etag，不下载内容 |
| `CREATE` 写打开 | 已有文件且未被截断：`GET` 整文件进本地 spool 临时文件；后续 `WRITE` 只改 spool |
| `READ` | 有 spool 读 spool；否则 `GET Range: bytes=start-end`（206/200 兼容）；读到末尾返回 `STATUS_END_OF_FILE` |
| `WRITE` | 仅写 spool（偏移写 + 扩展/保持长度） |
| `FLUSH` / `CLOSE`（脏） | 整文件 `PUT` 回服务端；记 `G-PARTIAL-WRITE` |
| `CLOSE`（delete-pending） | 执行 `DELETE`；目录非空返回 `STATUS_DIRECTORY_NOT_EMPTY` |
| `SET_INFO(END_OF_FILE)` | spool 截断（随关闭整文件 PUT 生效） |

- 写打开才下载整文件；只读/属性访问直接 PROPFIND，不拉内容。读打开同时带写权限时也走 spool。
- `FILE_DELETE_ON_CLOSE`（impacket `deleteFile` 用的就是它）、`SET_INFO(DISPOSITION)` 映射为 delete-pending，在关闭时删除。

### 4.3 打开表与锁（仅 oracle 进程内）

`OpenRegistry` 维护 oracle 进程内所有打开记录（fid、连接、tree、路径、访问掩码、共享模式、spool、锁列表）：

- 共享模式冲突：新打开与已有打开的 `DesiredAccess`/`ShareAccess` 双向检查 → `STATUS_SHARING_VIOLATION`；已有 delete-pending → `STATUS_DELETE_PENDING`。
- 字节范围锁：`LOCK` 支持共享/独占、重叠冲突 → `STATUS_LOCK_NOT_GRANTED`；解锁不匹配 → `STATUS_RANGE_NOT_LOCKED`；非重叠范围互不干扰。
- 重命名：`MOVE` 后把同路径其他打开记录跟随到新路径；多于 1 个句柄时记 `G-RENAME-HANDLE`。
- **这些状态不落到服务端**——跨客户端、跨机、以及 HTTP 直连接口都不受其约束，这正是 `G-OPEN-SHARE` / `G-LOCK-LOCAL` / `G-SHARE-MODE` 的证据，不是对服务端的修复。

### 4.4 元数据编码（`info.py`）

- `QUERY_DIRECTORY`：解析 `PROPFIND Depth:1`，按客户端请求的 `FileInformationClass` 用 impacket 结构编码（0x1/0x2/0x3/0xC/0x26/0x25）；首次枚举后缓存于句柄，支持 `REOPEN`/`RESTART_SCANS`、`RETURN_SINGLE_ENTRY`、按 `OutputBufferLength` 截断与 `NextEntryOffset` 链；通配模式在本地 `fnmatch` 过滤并记 `G-DIR-PATTERN`。
- `QUERY_INFO(FILE)`：`BASIC/STANDARD/INTERNAL/EA/ACCESS/NAME/ALL/NETWORK_OPEN/ATTRIBUTE_TAG/POSITION/MODE/ALIGNMENT` 由 stat 合成（时间统一为 mtime；目录为 `ATTR_DIRECTORY`，文件为 `ATTR_NORMAL|ATTR_ARCHIVE`）；`STREAM` 返回空；`COMPRESSION/OBJECT_ID/ALTERNATE_NAME` 返回 `NOT_SUPPORTED`；安全描述符 → `ACCESS_DENIED` 并记 `G-ACL`；配额 → `NOT_SUPPORTED` 并记 `G-QUOTA`。
- `QUERY_INFO(FILESYSTEM)`：卷标 `SHARE`、FS `ShareFS`、设备为磁盘、扇区 512；容量返回 **1 TiB 占位**（记 `G-QUOTA`）；属性返回大小写保留 + Unicode 占位（记 `G-FS-ATTR`）。
- `SET_INFO`：见 `docs/smb-gap-matrix.md` §1.5；未识别类记 `G-SET-{level}` 并返回 `NOT_SUPPORTED`。
- 时间从 Unix 秒转 FILETIME（`smb.POSIXtoFT`）；`FileIndex` 取路径 MD5 前 15 个十六进制位。

### 4.5 错误码映射与严格模式

- `DAVError` → SMB2 状态：401/403 → `ACCESS_DENIED`；404（父路径类）→ `OBJECT_PATH_NOT_FOUND`，否则 `OBJECT_NAME_NOT_FOUND`；405 `already-exists` → `OBJECT_NAME_COLLISION`、其他 → `NOT_SUPPORTED`；412 → `OBJECT_NAME_COLLISION`；400 → `INVALID_PARAMETER`；507 → `DISK_FULL`。
- 默认（非严格）模式：属性/时间戳设置“接受但不持久化”（记 gap），尽量让 Windows 流程继续。
- `--strict` 模式：`SET_INFO(BASIC_INFO)` 的时间/属性、`G-ADS` 等场景返回 `NOT_SUPPORTED`（当前实现中 strict 影响 `_h_set_info` 的 BASIC_INFO 分支）。
- `--quiet` 关闭控制台逐条 gap 打印；`gaps.jsonl` 始终写入（同一 gap 只记首次）。

### 4.6 gap 日志格式

每行一个 JSON：`{"ts": "...", "gap": "G-PARTIAL-WRITE", "op": "WRITE/FLUSH", "degraded": true, "path": "smoke_test.txt", "detail": "..."}`。`degraded=false` 仅信息性（如未知 create context），`degraded=true` 表示该行为在服务端没有对应能力。`run_corpus.py` 每条用例前重置去重集合，因此每条用例都能看到自己的首次触发点。

## 5. 运行与验证

### 5.1 环境准备（Windows）

```powershell
# 首次：创建独立 venv 并安装依赖（在 gateways/smb 下）
python -m venv .venv
.venv\Scripts\python.exe -m pip install -r requirements.txt
# 可选：tests/h2_check.py 需要 h2（纯 Python）
.venv\Scripts\python.exe -m pip install h2
```

### 5.2 启动 cld-server（测试实例，非 445/非 80 端口）

```powershell
# 示例目录：C:\dev\dufs\tmpshare\oracle\{root,db}
dist\cld-server.exe C:\dev\dufs\tmpshare\oracle\root -b 127.0.0.1 -p 5011 `
  --db C:\dev\dufs\tmpshare\oracle\db\cld-server.db `
  --admin-password admin123
```

### 5.3 方式 A：自动回放语料（推荐先跑这个）

```powershell
# 在仓库根目录
gateways\smb\.venv\Scripts\python.exe tests\corpus\run_corpus.py --upstream http://127.0.0.1:5011 `
  --gap-log C:\dev\dufs\tmpshare\oracle\gaps.jsonl --report C:\dev\dufs\tmpshare\oracle\report.json
```

预期输出（实际运行结果，12/12 通过）：

```
=== smb-oracle corpus: 12 cases  (oracle :<临时端口> -> http://127.0.0.1:5011) ===
[PASS] office_open_save              0.29s  gaps=G-PARTIAL-WRITE
[PASS] office_lock_file              0.19s  gaps=G-PARTIAL-WRITE,G-SET-ATTR
[PASS] rename_conflict               0.51s  gaps=G-RENAME-HANDLE
[PASS] explorer_drag_copy            0.22s  gaps=G-PARTIAL-WRITE
[PASS] delete_pending                0.20s  gaps=G-OPEN-SHARE
[PASS] attrs_times_and_truncate      0.14s  gaps=G-PARTIAL-WRITE,G-SET-ATTR
[PASS] large_file_chunked_write      0.52s  gaps=G-PARTIAL-WRITE
[PASS] two_clients_share_modes       0.30s  gaps=G-OPEN-SHARE,G-PARTIAL-WRITE
[PASS] directory_enum_pattern        0.16s  gaps=G-DIR-PATTERN
[PASS] byte_range_locks              0.24s  gaps=G-LOCK-LOCAL
[PASS] mkdir_rmdir                   0.41s  gaps=-
[PASS] ads_denied                    0.05s  gaps=G-ADS
=== 12/12 passed ===
```

`run_corpus.py` 会在每个用例结束后用 WebDAV 读回服务端真实状态做断言，并清掉用例目录；失败时退出码 1 并打印堆栈。

### 5.4 方式 B：作为常驻 SMB 服务端，用 Windows/客户端手工验证

```powershell
cd gateways\smb
.venv\Scripts\python.exe -m smb_oracle --listen-host 127.0.0.1 --port 1445 `
  --share share --user admin --password admin123 `
  --upstream http://127.0.0.1:5011 --gap-log C:\dev\dufs\tmpshare\oracle\gaps.jsonl
```

- **实测结论（Windows 10.0.19044）**：用系统自带重定向器 `net use \\127.0.0.1@1445\share /user:admin admin123` 返回“系统错误 67 / 找不到网络名”——Windows 的 UNC 内 `@port` 写法并不可靠（取决于系统版本/策略，不能作为通用验证路径）；`dir` 也报“找不到网络路径”。
- **本机手工验证（推荐）**：用同 venv 的 impacket 客户端直接连常驻 oracle（与 `run_corpus.py` 同一套 SMB2 实现）：

```powershell
# 浏览
.venv\Scripts\python.exe -c "from impacket.smbconnection import SMBConnection; c=SMBConnection('SHAREORACLE','127.0.0.1',sess_port=1445); c.login('admin','admin123'); print([(f.get_longname(), f.get_filesize()) for f in c.listPath('share','/*')]); c.close()"

# 写一个文件再读回
.venv\Scripts\python.exe -c "from impacket.smbconnection import SMBConnection; c=SMBConnection('SHAREORACLE','127.0.0.1',sess_port=1445); c.login('admin','admin123'); t=c.connectTree('share'); f=c.createFile(t,'demo.txt',creationDisposition=2); c.writeFile(t,f,b'hello via oracle',0); c.closeFile(t,f); f=c.openFile(t,'demo.txt'); print(c.readFile(t,f,0,100)); c.closeFile(t,f); c.close()"
```

  每次操作后看 `gaps.jsonl`（如写入触发 `G-PARTIAL-WRITE`）并用普通 HTTP/WebDAV 客户端（如 `curl -u admin:admin123 http://127.0.0.1:5011/demo.txt`）核对服务端真实内容。
- **要在资源管理器里手工点开（可选，需 445）**：本机 `LanmanServer`（SYSTEM，PID 4）常驻占用 445，普通权限绑定 oracle 会 `PermissionError`。只有当你愿意在自己的测试机上停用本机 Server 服务（管理员执行 `net stop lanmanserver`，验证后 `net start lanmanserver`）或换一台 445 空闲的测试机时，才能把 `--port` 设为 445 后用 `net use \\127.0.0.1\share /user:admin admin123`；不要在正式工作机上随意改系统服务。
- Windows 10/11 默认禁止“不安全的来宾登录”，无论哪种访问方式都要用带用户名/密码的**非来宾**登录（oracle 只注册了 `--user/--password` 一个账号）。
- 若 445 可用，资源管理器里可手工做：浏览/新建/重命名/删除/拖拽复制、右键属性（容量为占位 1 TiB）、Office 打开→保存（观察服务端文件内容与 `gaps.jsonl`）。

### 5.5 方式 C：HTTP/2 冒烟（验证服务端修复）

```powershell
# 在仓库根目录
gateways\smb\.venv\Scripts\python.exe tests\h2_check.py http://127.0.0.1:5011 admin admin123
# 预期：HTTP/2 status=207 bytes=... connection_headers=[] / H2 CHECK PASS
```

### 5.6 手动触发其余 gap（可选）

回放语料覆盖的 7 类之外，可直接用同一 `SMBConnection` 触发：

- `G-LEASE`：`createFile(..., oplockLevel=1)` 或带 `RqLs` create context；
- `G-DURABLE`：带 `DHnQ`/`DH2Q` create context；
- `G-ACL`：`queryInfo(..., infoType=smb2.SMB2_0_INFO_SECURITY)`（返回 `ACCESS_DENIED`）；
- `G-QUOTA`：`queryInfo(..., fileInfoClass=smb2.SMB2_FILESYSTEM_SIZE_INFO)`（1 TiB 占位）或 `infoType=SMB2_0_INFO_QUOTA`；
- `G-FS-ATTR`：`queryInfo(..., fileInfoClass=smb2.SMB2_FILESYSTEM_ATTRIBUTE_INFO)`；
- `G-CHANGE-NOTIFY`：需要直接组 `SMB2_CHANGE_NOTIFY` 包（impacket 高层无封装）；
- `G-SET-{level}`：`setInfo` 一个未处理的 `FileInfoClass`（返回 `NOT_SUPPORTED`）。

## 6. 本轮同时修复的服务端问题：HTTP/2 下的 `Connection: close`

- 现状：`server/` 用 `hyper_util::server::conn::auto::Builder` + TLS ALPN `[h2, http1.1]` 启动，**HTTP/2 已实际启用**（`curl --http2`、支持 h2 的 WebDAV/Office/代理客户端/浏览器会自动协商 h2）。
- 原代码在 `server/src/server.rs` 的 `handle()` 里对 `User-Agent` 以 `microsoft-webdav-miniredir/` 开头的请求**无条件**注入 `Connection: close`。该响应头在 HTTP/2 中是非法/无意义的逐跳头，h2 客户端可能按协议错误处理，也会破坏长连接复用。
- 修复：仅当 `req.version() == hyper::Version::HTTP_11` 时才注入；HTTP/2 下不发 `Connection`。
- `server/src/http_utils.rs` 的 `drain_or_close_body` 本身就只在 HTTP/1.1 生效（非 1.1 直接返回），h2 的小请求体未读不会污染连接（hyper 按流 RST，不会把字节漏进下一个请求），无需改动。
- 验证：新版 `dist/cld-server.exe` 已重建；`tests/h2_check.py` 用 h2c prior-knowledge、UA `Microsoft-WebDAV-MiniRedir/10.0.19045` 发 `PROPFIND Depth: 0`，得到 `HTTP/2 207` 且响应头无 `connection`（修复前该场景会带非法头）。
- 对标准 WebDAV 客户端的影响：HTTP/1.1 下行为不变（`Connection: close` 仍会返回给 MiniRedir）。

## 7. 已知限制与注意事项

- **功能验证级（非生产就绪）**：打开表/锁只在网关进程内，重启即丢、跨进程无效；不含 SMB3 加密/签名强制、多通道、Kerberos、命名管道业务；`IOCTL`/`CHANGE_NOTIFY` 未完整实现；仅面向受信网络与测试账号。产品化门槛见 §9。
- **身份模型**：当前只有 `--user/--password` 一个 SMB 账号，且所有 SMB 会话共享同一个上游 Basic 身份（`--upstream-user/--upstream-password`）；没有“SMB 用户 → 服务端账号/权限”的逐用户映射。多用户部署前必须补齐（权限仍由服务端裁决）。
- **传输安全**：impacket 骨架为 SMB 2.0.2/2.1 方言，无 SMB3 加密/签名强制，NTLM challenge 固定为 8 字节；只能用于可信内网/VPN/回环，**不要暴露到不可信网络**。
- **端口与部署位置**：Windows 上 445 被系统 `LanmanServer` 占用，与自带 SMB 服务同机不可行；生产部署应放在 Linux 主机/容器或独立旁路主机（445 需 root 或 `CAP_NET_BIND_SERVICE`）；非 445 端口时 Windows 资源管理器 UNC 不支持带端口（`\\host@port\share` 在 Win10 实测错误 67）。
- **impacket 0.13.1 API 差异**（脚本已适配）：`SessionError` 公共异常用 `getErrorCode()`；`SharedFile` 用 `get_longname()/get_filesize()/get_attributes()`；`SMB3.lock()` 存在序列化 bug（用 `str(element)` 发出 ASCII hex），回放用例 `smb_lock()` 直接按 24 字节锁项组包绕过；`queryDirectory` 解码依赖 `smb.SMBFindFileFullDirectoryInfo`（与网关的 0x2 编码匹配）。
- **性能**：`FLUSH`/`CLOSE` 整文件 PUT；大文件写打开要先 GET 全文件；只适合功能验证，不是高性能实现。
- **时间/属性**：读回的时间都是 mtime；DOS 属性合成；容量 1 TiB 占位；不要把这些占位当作服务端真实能力。
- **路径**：WebDAV 客户端使用相对共享根的 POSIX 风格路径；网关拒绝 `..` 与冒号流名；Windows UNC 由 SMB 重定向器做路径规范化后再发给网关。

## 8. 后续如何使用这些结果

1. **对照缺口排 M2 优先级**：`G-PARTIAL-WRITE`（大文件整传）与 `G-OPEN-SHARE`/`G-LOCK-LOCAL`（并发覆盖）对 Office 体验影响最大，分别对应 M2-#3 分块续传与 M2-#1 历史版本；`G-CHANGE-NOTIFY` 对应 M2-#6 变更日志。
2. **协议固化时逐项关闭**：`docs/smb-gap-matrix.md` §2 给出每个 gap 的最小服务端功能与扩展草稿条目；功能做进服务端后，更新矩阵状态并把 `gap` 断言从语料中移除/改为正向断言。
3. **差分回放**：以 `tests/corpus/cases.py` 为共同语料，分别对真实 Windows 共享（或 Samba）与 `gateways/smb → cld-server` 回放，对比返回状态码与服务端最终文件状态；WinFsp 客户端（M1）也可按相同场景做结果对比，形成一致性基线。

## 9. 组件归属、部署形态与演进

**当前归属**：独立可选协议网关 `gateways/smb/`（与 `server/`、`clients/` 并列；`tools/` 已移除）。

- 不是客户端：不装用户机器、不进客户端安装包；与 `clients/windows-winfsp/` 是并列接入形态（零安装系统 SMB vs WinFsp 盘符客户端）。
- 不是业务实现方：只做 SMB2 ↔ 公开 HTTP 的协议翻译，不裁决业务；权限/回收站/版本/配额只在 `server/` 实现。
- 不是测试工具：回放执行器在 `tests/corpus/run_corpus.py`，HTTP/2 冒烟在 `tests/h2_check.py`，缺口证据与矩阵在 `docs/smb-gap-matrix.md`。

**部署形态（当前）**：`gateways/smb/` 独立进程，部署在服务端旁路/同机（建议 Linux 容器或独立主机），指向 `--upstream http://<cld-server>:<port>`；不启用时对服务端零影响。仅建议内网/受信环境试用。

**内嵌网关（2026-12-19 已落地，见 §0）**：Rust 原生实现已并入 `server/src/smb/`，config `[smb]` 可选启用（默认关闭）；文件语义统一经 `FileService`。本目录 Python 网关冻结为测试 oracle（只服务语料回放与兼容验证），内嵌网关稳定后评估删除。仍待补齐的产品化事项：

1. **身份与凭据**：已统一为服务端用户账号（2026-12-26）：SMB 登录名即服务端用户名，密码与 Web 登录密码一致，设密/改密时同明文生成 `nt_hash` 存 `users.nt_hash`；无独立 SMB 账号与 `map-to` 映射。安全取舍：NT hash 无盐，仅用于受信内网 SMB 校验，DB/API/日志不对外暴露。
2. **传输安全**：当前均为 SMB 2.0.2/2.1、NTLMv2，无签名/加密/oplock/租约；需评估是否引入 SMB3 加密/签名，或明确仅限受信内网/VPN。
3. **并发与语义**：打开表/共享模式/字节锁仅在进程内仲裁；`G-PARTIAL-WRITE`（整文件回写）仍属整文件内存模型，流式读写与大文件续传待评估；其余缺口见 `docs/smb-gap-matrix.md`。
4. **端口与部署**：Windows 上 445 被 `LanmanServer` 占用（监听失败拒绝启动），生产建议 Linux 主机/容器或独立旁路主机；非 445 端口时 Explorer 的 UNC 访问受限（见 §7）。
5. **可观测与运维**：内嵌网关随服务端启动/停止与日志（`log_file` / 审计日志）；Python 网关依赖 impacket 仅用于测试，不随主产品发布。
