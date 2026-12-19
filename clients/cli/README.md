# clients/cli/ — 通云梯跨平台命令行客户端（`cld-cli`）

> 状态：MVP 已实现（2026-12-19）。自包含 Rust crate，独立构建与发布，许可 MIT OR Apache-2.0（见目录内 `LICENSE-*`）。

## 定位

- **跨平台**（Windows / macOS / Linux）：只消费服务端公开接口——标准 WebDAV 用户文件空间（下载 / 小文件 `PUT`）+ `/.cld/api` JSON API；不依赖 WinFsp 等系统驱动，不做任何业务裁决。
- **补齐自动化与同步**：把 M2 能力（历史版本、回收站、共享链接、分块续传、配额用量、设备令牌、变更日志）串成一个可脚本化的 CLI，并提供基于 `changes` 游标的增量拉取同步。
- 与 `clients/windows-winfsp/` 并列、互不依赖；与 `gateways/smb/` 的区别见 `clients/README.md`。

## 构建与依赖

需要 Rust（任意平台工具链即可；TLS 用 rustls，不依赖系统 OpenSSL）：

```bash
cd clients/cli
cargo build --release      # 产物：target/release/cld-cli（Windows 为 cld-cli.exe）
cargo test                 # 12 项单元测试（路径规范化、容量解析、URL 编码、响应信封解析、同步状态等）
```

也可以在仓库根执行 `bash scripts/build.sh`，会一并构建并复制到 `dist/cld-cli.exe`。

依赖仅 `anyhow / clap / serde / serde_json / ureq(2.x, tls) / urlencoding`，均为 MIT/Apache 类宽松许可。

## 配置与鉴权

- 配置目录优先级：`CLD_CLI_CONFIG_DIR` >（Windows）`%APPDATA%\cld-cli` >（macOS/Linux）`$XDG_CONFIG_HOME/cld-cli` 或 `~/.config/cld-cli`。
- `login` 用账号密码调用 `/.cld/api/login` 换取**设备令牌**（`cld_...`）并保存到 `config.json`（Unix 下权限 0600；不保存密码），随后立即登出该网页会话。之后所有 API 与 WebDAV 请求统一使用 `Authorization: Bearer <设备令牌>`；可在 Web 端或 `cld-cli devices` 单独吊销。
- 全局参数：`--server <URL>`（环境变量 `CLD_SERVER`）、`--token <TOKEN>`（`CLD_TOKEN`）覆盖配置；`--json` 以 JSON 输出。服务端地址支持 `http://` / `https://` 及 `path_prefix`（如 `https://host/files`）。
- `logout` 吊销当前设备令牌并删除本地配置；服务端不可达时仍清除本地配置并给出警告。

## 命令一览

| 命令 | 说明 |
| --- | --- |
| `login <server> --username <user> --password <pw>` | 登录并保存设备令牌（建议用 `CLD_PASSWORD` 环境变量传密码；`--device-name` 默认 `cld-cli@主机名`） |
| `logout` / `whoami` | 退出并吊销当前设备令牌 / 查看当前用户与权限 |
| `ls [path]` | 列出远端目录（`--json` 输出原始字段） |
| `get <remote> [local]` | 下载单文件；`local` 为目录时落到同名文件，为 `-` 时写标准输出 |
| `put <local> <remote> [--chunk-size SIZE] [--resume]` | 上传单文件；目标以 `/` 结尾或指向已存在目录时自动拼本地文件名；**≥ 1 MiB 或指定 `--chunk-size` 自动走分块上传** |
| `mkdir <path>` / `rm <path>` / `mv <from> <to>` | 建目录 / 删除（移入回收站）/ 重命名移动 |
| `versions list <path>` / `versions restore <path> <version>` | 历史版本列表 / 回滚（恢复前内容保留为新版本） |
| `recycle list` / `recycle restore <id> [--overwrite]` / `recycle purge <id>` / `recycle empty` | 回收站列表 / 恢复（目标存在默认冲突 409，`--overwrite` 覆盖）/ 彻底删除 / 清空（管理员） |
| `share create <path> [--perm ro\|rw] [--password P] [--expires-days N] [--max-downloads N]` | 创建共享链接；人类可读输出拼接完整 URL 并提示提取码 |
| `share list` / `share revoke <token>` | 列出 / 撤销共享链接 |
| `uploads list` / `uploads abort <id>` | 查看 / 取消未完成的分块上传会话 |
| `usage` | 当前用户已归属用量、全局跟踪总量与适用配额 |
| `devices list` / `devices create [--name N]` / `devices revoke <id>` | 设备令牌管理（`create` 明文只显示一次） |
| `changes [--cursor N] [--limit N]` | 查询变更日志并输出 `next_cursor` |
| `sync pull [--remote R] [--local L] [--delete] [--full] [--dry-run]` | 单向拉取同步（远端 → 本地），见下 |

## 分块上传与断点续传（`put`）

- **≥ 1 MiB** 的文件、指定 `--chunk-size`（64 KiB–64 MiB，如 `64k`/`8m`）或 `--resume` 时走 `/.cld/api/uploads` 分块会话；小文件直接 WebDAV `PUT`（服务端原子落盘）。
- 每片上传失败/进程中断后，本地 `uploads.json` 记录会话 id 与本地文件指纹（规范路径 + 大小 + mtime）；重新执行同一 `put` 命令会列出服务端未完成会话（`GET /uploads`），按“远端路径 + 大小 + 本地指纹”匹配并跳过已上传分片。
- `--resume` 允许在本地没有续传记录时，仅按“远端路径 + 总大小”匹配已有会话（适合换机器/清过本地状态；请自行确认本地文件未变）。
- 已上传分片由服务端校验长度，合并经 `FileService::StagedWrite` 原子写入（含版本/配额/变更日志）。

## 增量拉取同步（`sync pull`）

- 状态文件：本地同步目录内 `.cld-sync.json`（`server` / `remote` / `cursor` / `files{rel: {size,mtime}}`）。
- **首次**（无状态或服务端/远端根变化）：记录当前最新 `changes` 游标后全量列目录树下载（本地已跟踪且 size+mtime 未变则跳过），随后补应用全量期间产生的变更。
- **之后**：请求 `GET /.cld/api/changes?cursor=<state.cursor>&limit=500` 增量应用 `put` / `restore` / `delete` / `mkdir` / `move`；`share`/`unshare` 忽略。变更事件驱动的下载不做 size+mtime 跳过（远端 mtime 为秒级，同秒覆盖会误判）。
- `--full`：强制全量列表并跳过未变文件（仍从最新游标继续）；`--delete` 只清理“状态文件中已跟踪、但服务端已不存在”的本地路径，**不触碰未跟踪的本地文件**。
- `--dry-run`：只打印将执行的动作，不修改本地文件与状态、不推进游标。
- 语义：**单向拉取（远端 → 本地）**，会覆盖本地对已跟踪文件的修改；双向推送与冲突合并留待后续（避免在客户端做业务裁决）。

## 验证

- 单元测试：`cd clients/cli && cargo test`（12 项）。
- 端到端冒烟（真实服务端，隔离临时目录/端口/配置）：`pwsh -NoProfile -File tests/smoke-cli.ps1`（78 项，见 `tests/README.md`）。

## 已知限制（MVP）

- 单向同步（仅 `sync pull`）；不做本地修改上传与冲突解决。
- `get` 仅单文件（目录请用 `sync pull` 或 `?zip` 浏览器下载）；无进度条（脚本友好）。
- 文件同步依赖服务端 `changes` 可见性（按用户 GET 权限过滤）；无权限目录不会被同步。
- 不支持 `--profile` 多配置切换（可用不同 `CLD_CLI_CONFIG_DIR`）。
