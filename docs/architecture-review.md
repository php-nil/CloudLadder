# 架构审查报告（2026-12-19）

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；文中 ShareClient / share-server 对应现在的 cld（cld.exe）/ cld-server。
>
> URL 注记（2026-12-19）：本文记录的是 URL 统一（`docs/http-url-plan.md`）之前的实现与验证；文中 `__api__` / `__web__` / `__share__` / `__dufs__` / `__client__` / `__ext__` 与 `dufs_sid` 均为旧前缀/旧 Cookie 名，现行规则为 `/.cld/{web,api,share,ext,health}`、客户端本机 `/local/*`、Cookie `cld_sid`，以此为准。
>
> 范围：整个仓库（`server/`、`clients/`、`scripts/`、`docs/`、`dist/`）。
> 结论分两类：**已实施**（本次直接修复）与**暂缓**（记录问题与理由，留到合适时机再做）。

## 1. 现状总览

| 部分 | 说明 | 许可 |
| --- | --- | --- |
| `server/` | dufs v0.47 fork：SQLite 账号/权限/会话/日志 + `/__api__` + `/__web__` Budding 前端 + 标准 WebDAV，约 1.0 万行 | MIT OR Apache-2.0（继承上游） |
| `clients/windows-winfsp/` | Windows 客户端：本地免登录代理 + 自有 WinFsp 文件系统挂载盘符（含 installer 子 crate），约 2400 行 | MIT OR Apache-2.0 |
| `scripts/` | `build.sh` 一键构建、`prepare_payload.py` 安装包负载、`smoke-client.ps1` 挂载盘冒烟、`ui-tests/` Web UI 调试脚本 | — |
| `docs/` | 部署指南、多客户端 MVP 路线、WinFsp 调研、协议契约草稿（暂缓） | — |
| `dist/` | 分发产物（exe 不进版本库），`payload/` 为构建中间产物 | — |

三个 Rust crate（server / client / installer）**有意不合并 workspace**：客户端需要开源且许可隔离，各 crate 独立锁版本、独立构建。

## 2. 已实施

1. **项目没有版本控制（最大风险）**：仓库此前不是 git 仓库，所有历史与回滚能力缺失。
   → `git init` + 编写 `.gitignore`（排除 `**/target/`、`dist/*.exe`、`dist/payload/`、`tmpshare/`、`*.db`、`.workbuddy/`）并提交基线。
2. **`server/README.md` 是上游 dufs 的 README 残留**（CI 徽章、`cargo install dufs`、`--auth` 用法等），会误导使用者。
   → 重写为 fork 说明：fork 来源、相对上游的扩展点、保留的上游能力。
3. **许可文件缺失**：根目录与 `clients/windows-winfsp/` 均无 LICENSE 文件，而文档承诺 MIT OR Apache-2.0。
   → 复制上游 LICENSE-MIT / LICENSE-APACHE 到根目录与客户端目录（fork 衍生作品保留上游版权行）。
4. **Cargo.toml 元数据**：`server` 的 `repository` 指向上游 sigoden/dufs；三个 crate 均可被误发布。
   → 三个 crate 全部加 `publish = false`，server 的 repository 改为注释说明。
5. **调试脚本硬编码个人路径**：`scripts/ui_*.mjs` 内嵌 `C:/Users/note3510/...` 的 Chrome 路径与绝对输出目录，且与正式脚本混在一起。
   → 移入 `tests/ui/` 并附 README；Chrome 路径支持 `CHROME_BIN` 覆盖、服务端地址支持 `BASE_URL` 覆盖。
6. **vendor 遗留**：`clients/windows-winfsp/vendor/rclone.zip`、`rclone_tmp/` 为 rclone 方案遗留（已不参与构建打包）。
   → 经确认后删除，vendor 仅保留官方 WinFsp MSI。

## 3. 暂缓（已记录，不急于本次处理）

| # | 问题 | 建议方案 | 时机 |
| --- | --- | --- | --- |
| 1 | `server/src/server.rs` 近 3000 行，路由、DAV、Web、静态服务混在一起，M2 加功能会更臃肿 | 按职责拆分为 `dav.rs` / `web_handler.rs` / `static_files.rs` 等模块（行为不变的纯搬家） | M2 开工前 |
| 2 | 安装器用 `include_bytes!("../../../../dist/payload/...")` 相对路径耦合构建顺序 | 构建脚本通过环境变量把 payload 绝对路径传给 installer | 低收益，顺手时做 |
| 3 | 客户端文件句柄把整文件读入内存、关闭时整文件上传，大文件占内存且保存放大 | M2 做块级缓存 / 流式读写（与服务端分块续传一起设计） | M2 |
| 4 | 无 CI：没有自动构建、测试、`cargo-deny` 许可红线检查 | 建议先 GitHub Actions 或内部 CI 跑 `cargo test` + `cargo-deny`（禁 copyleft 依赖进入客户端） | 版本库稳定后 |
| 5 | 三个 crate 版本号都是 0.1.0，无统一发布机制 | 发布时统一 bump（可加脚本或约定），产物名可带版本号 | 首个对外版本 |
| 6 | `docs/webdav-extension-protocol-design.md` 已降级为"暂缓草稿"，与现行实现存在偏差风险 | M2 服务端功能定型后回填为正式契约，否则删除以免误用 | M2 中期 |

## 4. 保持不变的架构原则

- **服务端唯一权威**：所有业务语义（权限、配额、回收站、版本等）只在服务端实现；客户端只消费标准 WebDAV + 未来扩展接口。
- **客户端可插拔**：`clients/<name>/` 一目录一客户端，自包含依赖、构建与许可；相互不共享 crate。
- **许可红线**：客户端保持 MIT OR Apache-2.0；WinFsp 运行时用官方未修改 MSI（GPLv3 + FLOSS 例外）；CI 阶段用 `cargo-deny` 固化。
- **产物即验证**：`scripts/build.sh` 产出的 `dist/` 三件套（server / client / setup）与 `smoke-client.ps1` 是 MVP 的最小验收闭环。

## 5. 第二轮架构审查（2026-12-19）

> 范围：模块划分、职责边界、依赖方向、复用、过度设计与解耦。小问题本轮已修复，需取舍的列为待决策。

### 5.1 本轮已实施（不改变外部行为）

1. **Web 静态资源独立**：`server/src/web.rs` 承接 `/__web__/*` 内嵌资源与 `handle_web`；`api.rs` 只保留 JSON API，移除未使用参数/死代码。
2. **会话解析独立**：`server/src/session.rs` 统一 Cookie / Bearer / 会话 / Basic 解析与 Cookie 下发；`api.rs`、`server.rs` 共用，不再由 `server.rs` 反向引用 `api` 模块。
3. **鉴权热更新归位**：`build_access_control` 从 `main.rs` 移入 `auth.rs` 并集中 `refresh_auth`，`api.rs` 不再依赖 crate 根的构建函数。
4. **用户管理入口去重**：POST / PUT 按用户名 / PUT 按 id 三个入口统一 `UserBody` + `resolve_role` + `resolve_update_perms` + `apply_user_update`；删除 `PermsPayload` 与 `_unused*` 占位代码。
5. **小接口清理**：`read_json_body`、`api_login`、`handle_web` 去掉未使用参数。
6. **客户端清理**：移除未读字段 `FileHandle.core`、`DavEntry.href_path`；`config::data_dir()` 用 `OnceLock` 初始化，目录创建与旧数据迁移每进程只跑一次（不再随每条日志重复执行）。
7. **UI 调试脚本去个人化**：`tests/ui/env.mjs` 统一解析仓库路径与浏览器（`CHROME_BIN` 优先，自动探测常见 Chrome/Edge，找不到时明确报错）；移除硬编码个人路径与 cwd 相对输出；上传测试文件自动生成。
8. **文档/命名同步**：`clients/README.md` M1 状态、`README.md`（已于 2026-12-24 删除，总览并入 `AGENTS.md`）vendor 描述与 `tests/ui/` 目录项、`docs/install-deploy.md` vendor 说明、`gateways/smb/README.md` 启动命令（`share-server`→`cld-server`）与网关 CLI 帮助文案。

验证：`cargo check --all-targets` 零告警；`cargo test` 55/55 通过；debug 服务端冒烟（`/__web__` 资源、登录、建用户、按 id / 按用户名更新、缺用户名 400、改密重登）通过；`node --check` 全部 mjs 通过。

### 5.2 待决策（未改）

| # | 问题 | 建议 | 取舍 / 备注 |
| --- | --- | --- | --- |
| D1 | `server/src/server.rs` 近 3000 行，路由、WebDAV、目录页、zip、静态、日志混在一起 | 按职责纯搬家：`dav.rs`（PROPFIND/COPY/MOVE/LOCK 等）、`listing.rs`（目录/搜索/渲染数据）、`archive.rs`（zip）、`http_entry.rs`（call/handle 与日志） | 低风险但需完整 WebDAV 回归；也可只让 M2 新功能进子模块、旧逻辑不动 |
| D2 | `/__api__/files/*` 与 WebDAV 是**两套**文件操作：API 用 `safe_fs_path` 字面拼接、直接 `tokio::fs`，绕过 `resolve_fs_path`（Windows 大小写不敏感匹配）、`guard_root_contained`（符号链接越界）、保留名/短名检查；M2 的回收站/版本/配额需要双入口一致 | 抽出共享文件服务（路径解析 + 权限 + 原子写/回收站/版本），WebDAV 与 JSON API 都调用它 | 改动面中等、需补 API 文件操作回归；保守做法先让 API 复用 `resolve_fs_path` 与越界检查，语义仍可能分叉 |
| D3 | `Store::auth_rules()` 把用户/密码哈希/权限拼成 dufs 文本规则，再交 `AccessControl::new` 解析回来（内部边界走文本格式） | 给 `AccessControl` 增加结构化构造入口；`--auth` 文本解析只保留 CLI 兼容 | 触及上游 `auth.rs`（约 2400 行）但消除转义/格式耦合；保守做法保持现状并补转义测试 |
| D4 | 安装器用 `include_bytes!("../../../../dist/payload/...")` 相对路径耦合构建顺序与目录结构 | 安装器 `build.rs` 读 `CLD_PAYLOAD_DIR`（默认指仓库 `dist/payload`）并声明 `rerun-if-changed` | 仍需先产出 payload，但路径解耦、IDE/独立构建可理解；改动小 |
| D5 | 客户端整文件读入内存、cleanup 整文件 PUT（M1 已知取舍） | 与 M2 服务端分块上传/断点续传一起做流式或块级缓存 | 大文件内存占用与保存放大；D5 不阻塞当前功能 |
| D6 | SMB 网关 `smb_oracle/server.py` 约 900 行，协议回调、打开表/锁、spool、属性映射混在一起；`tests/corpus/run_corpus.py` 通过 `sys.path` 直接引网关模块并绑定 gateway venv | 若内嵌/产品化：拆 `transport`（impacket 回调）/`state`（打开表、锁、spool）/`translate`（语义映射）；否则明确保持“独立验证工具”定位 | 当前不影响主产品；拆分成本取决于是否内嵌 server |
| D7 | `server/src/args.rs` 1800 行，CLI、TOML、旧 YAML 兼容、帮助混杂 | 暂不动；若配置项扩张再拆 `config/` | 上游 fork 带来，改动收益低、回归成本高 |
| D8 | 数据层：SQLite 单连接 `Mutex<Connection>` 在 async 路由里同步调用；`logs` 表只写不清理 | 评估 `spawn_blocking`/连接池与日志清理/归档策略（纳入 M2 配额/运维） | 低并发 MVP 可接受；日志长期增长会拖慢查询与磁盘 |
| D9 | 两套 Web 界面共存：dufs 原生 `server/assets/index.*`（目录页/编辑页/noscript）与 Budding `assets/web/*` | **已决策：删除原生页**（见 §5.4） | 已移除 `index.*`、noscript 与目录页/编辑页/搜索渲染，仅保留 Budding Web；`?edit/?view/?simple/?json` 等能力不再提供 |

### 5.3 后续处理（2026-12-19，按建议落地）

1. **D2（采用保守方案）**：新增 `server/src/fs_path.rs`，把 `resolve_fs_path` / `guard_root_contained` / `is_root_contained` 抽为共享模块；`/__api__/files/*`（列表、mkdir、上传、重命名、删除）统一改用 `resolve_api_fs_path`，与 WebDAV 一致地拒绝 8.3 短名、NTFS 流与非法分量，Windows 下按真实目录项匹配并做符号链接越界防护；`api.rs` 删除 `safe_fs_path`。回归：API 文件操作冒烟（建目录/重复 409/上传/大小写变体列表/重命名/删除/ADS 文件名 400/路径穿越 400/删根 400）通过。仍待 M2：把权限、回收站、版本、配额收敛为双入口共用的文件服务层。（2026-12-19 M2 地基：`file_service.rs` 已统一原子写入 / 删除 / 移动 / 建目录，schema v2 与 `data-dir` 就绪，见 `docs/m2-foundation.md`；权限仍由入口校验，版本/回收站/配额在 M2 各功能中接入。）
2. **D3**：`Store::auth_accounts()` 输出结构化账号条目，`AccessControl::from_accounts()` 直接构建权限树（`AccessPaths::add_rule` 与文本 `merge` 共用同一校验）；`AccessControl::new`（`--auth` 文本）仅保留 CLI 兼容；`build_access_control` 与热更新全部走结构化路径，并补 `from_accounts` 与文本规则等价性单测。
3. **D4**：安装器 `build.rs` 统一解析负载目录（默认仓库 `dist/payload`，`CLD_PAYLOAD_DIR` 可覆盖），经 `cargo:rustc-env` 把绝对路径传给 `main.rs` 并声明 `rerun-if-changed`；`include_bytes!` 不再硬编码相对路径，缺负载时给出可操作报错。
4. **D6（明确工具定位，不拆分）**：`gateways/README.md` 与 `gateways/smb/README.md` 明确 SMB 网关当前是独立的验证/兼容工具、不随主产品构建；`server.py` 暂不做 transport/state/translate 拆分，若将来内嵌 `server/` 再重构。
5. **其余项**：D1 全量拆分 `server.rs`（已于同日完成，见 §5.5）；D5 与 M2 分块上传/断点续传一起设计；D7 维持不动；D8 纳入 M2 运维（日志清理/归档 + 评估 `spawn_blocking`/连接池）；D9 已按上文决策删除原生页（§5.4）。

### 5.4 原生 dufs 页面移除（2026-12-19，D9 决策落地）

- **删除资源与模块**：`server/assets/index.html`、`index.css`、`index.js`、`favicon.ico` 与 `server/src/noscript.rs`；`server/assets/` 仅保留 Budding 所需 `web/`。
- **收敛路由**：`server.rs` 去掉 `handle_ls_dir` / `handle_search_dir` / `handle_render_index` / `handle_file_json` / `handle_render_spa` / `send_index` / `handle_edit_file` / 错误页渲染 / 内置静态资源分支，仅保留 `__dufs__/health`。目录 GET/HEAD：`?zip` 仍打包下载；`Accept: text/html` 302 到 `/__web__/#/?path=/<目录>`；其它请求 404。文件 GET/HEAD 保留 `?hash` 与普通下载。WebDAV 方法不变。
- **参数与配置**：移除 `--allow-search`、`--render-index`、`--render-try-index`、`--render-spa`、`--assets` 及对应结构字段；高级项移除 `sort`/`order`/`upload-concurrency`/`edit-max-size`。为兼容旧配置文件，上述顶层键与 `[set]` 旧键仍可解析但被忽略；CLI `--set` 与旧旗标不再接受。`dist/config.toml.example` 同步更新。
- **数据层清理**：删除仅服务于原生页展示的 `AccessPaths::entry_access` / `EntryAccess`、`AuthHandle::{has_users, can_read, target_has_restricted_descendant}`、`join_within`、`PathItem` 排序与权限显示字段、`alphanumeric-sort` 依赖；`list_dir` 仅按可读性与链接目标可见性过滤。
- **验证**：`cargo check --all-targets` 零告警；`cargo test` 54/54（删除 2 个已移除接口的单测）；debug 服务端冒烟覆盖 `/__web__`、根与子目录跳转、目录 404、`?hash`、`?zip`、健康检查、用户/文件 API；`scripts/build.sh` 重建 `dist/` 三件套。

### 5.5 `server.rs` 拆分（2026-12-19，D1 落地）

- **背景**：D9 删除原生页后 `server.rs` 仍有 2076 行，HTTP 入口/日志、路由分发、WebDAV 方法、目录元数据、zip 打包、条件请求与响应辅助混在一起。
- **纯搬家拆分（不改路由/权限/响应语义，无新依赖）**：
  - `server.rs`（约 800 行）：`Request` / `Response` / `REQ_USER`、`Server` 结构、`call`（入口、日志、CORS、请求体收尾）、`handle`（路由、CHECKAUTH/LOGOUT/tokengen、single-file 模式、WebDAV 方法分发）、`auth_reject`、`extract_dest` / `resolve_path` / `resolve_fs_path`、根目录越界保护包装、`__dufs__/health` 与 CORS/查询辅助。
  - `dav.rs`（约 820 行）：文件与 WebDAV 方法（上传、断点 PATCH、下载与单/多段 Range、`?hash`、删除、tokengen、PROPFIND、MKCOL、COPY、MOVE、LOCK、PROPPATCH），以及条件请求（If-Match / If-None-Match / If-Modified-Since / If-Unmodified-Since）、Content-Disposition / Content-Type 与响应辅助。
  - `listing.rs`（约 270 行）：`PathItem` / `PathType` 与 DAV XML、`to_pathitem` / `list_dir`、隐藏项与符号链接/权限可见性过滤、ETag 与时间戳格式化。
  - `archive.rs`（约 240 行）：`handle_zip_dir`、`zip_dir`、`stream_dir_entries`。
- **边界**：各模块以 `impl Server` 分块挂载原方法，仅跨模块调用的项升为 `pub(crate)`（`running` 字段、`BUF_SIZE`、`HeadRequest`、`is_hidden`/`normalize_path`/`etag_from_metadata` 等）；`api.rs` / `web.rs` / `session.rs` 无需改动。
- **验证**：`cargo check --all-targets` 零告警；`cargo test` 54/54 通过；`cargo build` 启动 debug 服务端跑 27 项冒烟通过（health、根 HTML 跳转 `/__web__/`、未登录 401、404、PUT、GET、Range 206、`?hash`、PROPFIND depth 0/1、MKCOL、COPY、MOVE、LOCK、OPTIONS、`?zip` 内容校验、PATCH 续写、DELETE、API 登录与文件列表）；clippy 仅余既有 `manual_strip` 提示。

## 6. 第三轮架构审查（2026-12-19，覆盖 M2 功能 / URL 统一 / 内嵌 SMB / CLI）

> 范围：前两轮之后新增的代码——`file_service.rs`、`m2_api.rs`、`share.rs`、`data_layout.rs`、`server/src/smb/`、`clients/cli/`、`fs_path.rs`、路由统一。小问题本轮已修复，需取舍的见 §6.2（R1–R4 已按用户决策全部落地，见 §6.4）。

### 6.1 本轮已实施（不改外部行为）

1. **请求路径分量校验统一入口**：`server.rs::resolve_path` 原先内联 `contains_ntfs_stream_syntax` + `is_valid_new_component` 两次判断，改为直接调用 `fs_path::is_valid_request_component`（并保留反斜杠拒绝），与 API 侧同一规则、删去重复 import。
2. **顺手修复**：`smb/ntlm.rs` 单测中一处 `unused_mut` 告警（`let mut id` 未再变更）。
3. **确认非问题（记录备查）**：`tests/corpus/gaps.jsonl` 被 `.gitignore` 的 `*.jsonl` 忽略是**有意为之**（回放产物路径，README 已注明）；`proxy.rs` 保留 `/__client__` 分支是旧前缀显式 404 的兼容处理。

### 6.2 小问题记录（本轮未改，建议随后处理）

| # | 问题 | 建议 |
| --- | --- | --- |
| ~~S1~~ | `share.rs::path_within` 与 `fs_path` 越界判断重叠 | **已实施（§6.4-2）**：统一为 `fs_path::is_within_root` |
| S2 | `server.rs` / `api.rs` / `share.rs` 各有一套错误响应辅助（`json_error` / `fail` / `plain`），格式各异（JSON vs 文本） | 现状可接受；若收敛需先定义对外错误格式契约 |
| ~~S3~~ | `api.rs` 既是 dispatch 又是 `m2_api.rs` 的 helper 来源，两模块互相引用 | **已实施（§6.4-1）**：抽出 `api_common.rs` |
| ~~S4~~ | dufs 遗留 allow_* 操作开关为 always-true 死代码 | **已实施（§6.4-3）**：开关与 CLI 旗标移除，旧 config 键解析-忽略 |
| ~~S5~~ | PATCH 断点续传绕过 FileService | **已实施（§6.4-5）**：宣布为兼容保留并写入代码注释与 `docs/m2-features.md` |

### 6.3 待决策

| # | 问题 | 方案 A | 方案 B | 建议 |
| --- | --- | --- | --- | --- |
| ~~R1~~ | `auth.rs` 混权限树、HTTP 认证方案、路径身份解析三职责 | **已决策：方案 A，已实施（§6.4-4）** | — | — |
| ~~R2~~ | 双 SMB 网关共存 | **已决策：Python 网关冻结为测试 oracle，已实施（§6.4-6）** | — | — |
| ~~R3~~ | PATCH 与分块上传双轨 | **已决策：PATCH 标记兼容保留（deprecated），已实施（§6.4-5）** | — | — |
| ~~R4~~ | `api.rs` ↔ `m2_api.rs` helper 循环依赖 | **已决策：方案 A，已实施（§6.4-1）** | — | — |
| R5 | WinFsp 客户端同时持有 hyper（本地代理）与 reqwest（WebDAV 客户端）两套 HTTP 栈 | 统一到 hyper client | 维持 reqwest | **已决策：维持现状**；reqwest 体积代价小，待 M3 大改时再评估 |

### 6.4 决策落地（2026-12-19，R1–R4 全部实施）

1. **R4/S3**：新增 `api_common.rs`（186 行），`send_json/ok/fail/bad/internal/query_params/read_json_body/norm_rel/resolve_api_fs_path/url_for_rel/can/map_file_error/fmt_time/fmt_size` 集中于此；`api.rs` 只保留 dispatch 与用户管理辅助（805→637 行），`m2_api.rs`、`share.rs` 改引 `api_common`，互引消除。
2. **S1**：`fs_path.rs` 新增统一包含判断 `is_within_root`（root 与候选均 canonicalize + 最近已存在祖先回溯）；`is_root_contained`/`guard_root_contained` 委托它，`share.rs::path_within` 删除并改调（分享根边界保持独立于 `external_symlinks`，语义不变）。
3. **S4**：移除 dufs 遗留操作开关 `allow_all/allow_upload/allow_delete/allow_archive/allow_hash`（Args 字段、CLI `-A/--allow-*` 旗标、`handle()`/`dav.rs` 死分支、`error.rs` 四个失去构造点的错误码变体）；旧 config 键与 `DUFS_ALLOW_*` 环境变量按 legacy 模式解析-忽略；`tests/corpus/run_corpus.py` 与 SMB 文档示例命令同步清理。
4. **R1**：`auth.rs`（2325→1336 行）纯搬家拆分——路径身份解析（`resolve_target_rel/is_symlink_entry/resolve_missing_rel/path_identity/fs_folds_case/could_alias` 等）归 `fs_path.rs`（113→445 行），HTTP 认证方案原语（Basic/Digest 校验、nonce、`TokengenSecret`、`www_authenticate`/`get_auth_user`/`AuthResult`）归新模块 `auth_digest.rs`（719 行）；相关单测随迁，行为零变更。
5. **R3/S5**：`dav.rs` PATCH 分支加兼容保留注释；`docs/m2-features.md` §2.3 标注 PATCH 为 deprecated、语义差异（无快照/配额/变更日志）与新客户端指引。
6. **R2**：`gateways/README.md`、`gateways/smb/README.md`、`docs/smb-oracle-shim.md` §0 写入冻结决策——Python 网关只服务语料回放，不加功能、不修产品级 bug；内嵌网关稳定后评估删除。

验证：`cargo check --all-targets` 零告警；`cargo test` 95/95；debug 服务端 HTTP 冒烟（health、登录、mkdir、WebDAV PUT/GET/PROPFIND/MKCOL/MOVE/COPY/DELETE/PATCH/`?hash`/`?zip`、文件列表、recycle/versions/changes、保留名拒绝、未登录 401、根页 200）通过，变更日志与内容一致性核对无异常，无 `.cld-tmp-` 泄漏。

### 6.5 已知行为（本轮确认非回归，记录备查）

- **Cookie 会话下 WebDAV MOVE/COPY 返回 403**：`extract_dest` 对 Destination 的独立 guard 只识别 `Authorization` 头（`server.rs`，历史行为），Cookie/Bearer 会话不参与该分支；Web UI 与客户端不受影响（走 API 或 Basic）。如需支持，属功能增强而非缺陷修复。
- `tests/corpus/gaps.jsonl`、`report.json` 被 `.gitignore` 忽略是有意设计（回放产物，README 已注明）。

## 7. 第四轮架构审查（2026-12-23，M2 定稿 / RBAC / 数据层拆分之后）

> 范围：`server/`（不含 Web 前端静态资源与 SMB 协议细节）、`clients/`（`windows-winfsp`、`cli`）、`gateways/`、`tests/`、`scripts/`。本轮只处理不改变外部行为的结构性问题，需取舍的列为待决策。下文 `api.rs` / `m2_api.rs` 为拆分前文件名，分割结果见 §7.4。

### 7.1 本轮已实施（不改外部行为）

1. **配置类型下沉，消除低层→配置层的反向依赖**：`StorageSettings` / `SynchronousMode` / `TempStoreMode` 从 `args` 移到 `store/settings.rs`，`store` 不再引用 `args`；`RetentionSettings` 移到 `file_service.rs`，`file_service` 不再引用 `args`；`parse_size` / `deserialize_size` 移入 `utils` 共用；`data_layout::effective_data_dir` 改为显式参数 `(data_dir, db_path)`，不再依赖 `Args`；`args` 保留配置类型再导出，CLI/TOML 行为不变。
2. **JSON 响应写入单一出口**：`http_utils::{BoxResponse, json_reply, json_error}` 统一 `code/msg/data` 包裹、Content-Type 与 `no-store`；`api_common::{send_json, fail}` 与 `server.rs` 原 `json_error` 改为委托，`server::Response` 改为类型别名，删除重复实现。
3. **展示格式化归位**：`fmt_time` / `fmt_size` 从 `api_common` 移到 `utils`，`share.rs` 不再依赖 API 模块的格式化辅助。
4. **JSON 请求体解析去重**：`parse_json` 移入 `api_common`（去掉 `Default` 约束），`api.rs` 删除 `parse_user_body` 与 `mkdir`/`move` 两处手写解析。
5. **Basic 凭据解析去重**：`session.rs` 抽出 `basic_credentials`，`basic_user` 与 `device_basic_user` 共用。
6. **WebDAV 操作者显式传参**：`dav.rs` 的 `handle_upload / handle_delete / handle_mkcol / handle_copy / handle_move` 由 `server.rs` 显式传入 `actor`，删除 `Server::actor()`；task-local `REQ_USER` 仅保留给访问日志记录用户名。
7. **死代码清理**：删除未使用的 `FileService::data_dir()` / `retention()`；`Store::{open, schema_version, set_user_roles, update_user, add_log, get_object}` 与三个 `*_cached` 同步解析方法改为 `#[cfg(test)]`；`m2_api::upload_chunk_put` 去掉未使用的 `req` 参数。
8. **集成测试夹具复用**：新增 `server/tests/common/mod.rs`（`TestServer::start(label, prepare)`、`client()`、`cookie_from()`），`rbac_api.rs` 与 `data_layer_api.rs` 删除约 150 行重复代码；`data_layout` 测试补 `objects` 子目录断言并去掉 `Args` 依赖。
9. **格式瑕疵**：修正 `main.rs`、`server.rs`、`api.rs` 三处换行粘连。

验证：`cargo check --all-targets --offline` 零告警；`cargo test --offline --bin cld-server` 114 passed；集成测试 `rbac_api` / `data_layer_api` 2/2 passed。未触碰 `clients/`，客户端无需回归。

### 7.2 待决策（2026-12-23 已按建议全部落地，见 §7.4）

| # | 问题 | 方案 A | 方案 B | 建议 |
| --- | --- | --- | --- | --- |
| Q1 | `api.rs`（约 1050 行）混合登录/用户/角色/目录树/文件 API；`m2_api.rs`（约 1200 行）平铺 7 个 M2 域 | 按域纯搬家拆为 `api/{mod,users,roles,files}.rs` 与 `m2_api/{mod,recycle,versions,shares,uploads,quotas,devices,changes}.rs`；优：边界清晰、冲突面小；缺：一次大 diff，需完整 API 回归 | 保持现状，超 ~1500 行再拆；优：零风险；缺：边界继续模糊 | A（待当前未提交改动落地后再做） |
| Q2 | `file_service.rs`（约 1100 行）同时承载文件变更、版本、回收站、CAS 对象库、配额、归属索引与周期维护 | 拆 `file_service/` 子模块：`objects.rs`（对象库/迁移/清扫）+ `maintenance.rs`（保留裁剪与维护），`FileService` 仍为唯一入口；优：CAS/维护可独立演进与测试；缺：搬家+可见性调整 | 保持单文件按节分区；优：无改动；缺：对象库耦合在变更路径 | A（纯搬家为主，中等收益） |
| Q3 | `api.rs::store_err` 用中文文案子串（`不存在`/`已存在`）判 404/409/400，状态码与文案耦合 | 引入 `StoreError` 枚举（NotFound/Conflict/Invalid/Internal），API 按变体映射；优：契约稳定、文案可改；缺：改所有 Store 写方法签名，回归面大 | 保留 `anyhow` + 文案约定，集中常量/构造；优：改动小；缺：仍是字符串契约 | A（作为独立重构任务） |
| Q4 | 请求用户名经 task-local `REQ_USER` 传递：`server.rs` 与 `api.rs` 两处写入，仅 `call()` 日志读取 | `handle()` 返回 `(Response, Option<user>)` 或 `AuthContext`，删除 task-local，调用方显式记日志；优：无隐式状态、测试友好；缺：`handle()` 约 20 处 early-return 需改造 | 保留 task-local，收敛为单一 `set_request_user()` 入口并文档化；优：零风险；缺：隐式依赖仍在 | A（配合访问日志重构一起做） |
| Q5 | 内嵌 SMB `smb/conn.rs`（约 1140 行）混合会话/树/打开表/读写/目录信息 | 拆 `conn/` 子模块；优：产品化后易维护；缺：当前为功能验证级，无签名/加密，拆分收益低 | 维持现状，补齐安全/并发时再拆 | B |

### 7.3 其余记录（低优先级，2026-12-23 已处理）

- `store/mod.rs` 已拆出 `conn.rs`（打开/迁移、写连接、只读连接池）与 `log_queue.rs`（`AccessLogQueue`/`LogCountCache`），余 481 行（类型 + 鉴权缓存 + 指标/阻塞调度 + hash）。
- `clients/windows-winfsp` 新增 `vpath.rs` 统一 `parent_of`/`basename_of`，`fs.rs`/`cache.rs`/`webdav.rs` 改引共享实现。
- `web.rs` 改为静态资源表 `ASSETS`（新增页面/资源只登记一行），`handle_web` 查表分发。
- `routes::CLIENT_ROOT` 保留为跨端登记常量（服务端不用），与 `docs/http-url-plan` 记录一致。

### 7.4 建议落地（2026-12-23）

按 §7.2 建议逐项完成：Q1 拆为 `api/`（mod/users/roles/files/admin，最大 324 行）与 `m2_api/`（mod + 7 域，最大 340 行）；Q2 拆出 `file_service/{objects,maintenance}.rs`（入口 `file_service.rs` 保留写入/版本/回收站/配额）；Q3 新增 `store/error.rs::StoreError`，用户/角色写方法与 `restore_version` 改为分类错误，`api_common::map_file_error` 统一按变体映射（同时收敛 `RestoreConflict`），删除 `store_err` 子串匹配；Q4 删除 task-local `REQ_USER` 与 `Server::actor()`，`handle()`/`handle_api()` 显式返回 `(Response, Option<用户名>)`；Q5 采纳 B 维持现状。回归：`cargo check --all-targets` 零告警，单元 114 passed，集成 2/2 passed。低优先级记录（§7.3）未改。
