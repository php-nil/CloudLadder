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
8. **文档/命名同步**：`clients/README.md` M1 状态、`README.md` vendor 描述与 `tests/ui/` 目录项、`docs/install-deploy.md` vendor 说明、`gateways/smb/README.md` 启动命令（`share-server`→`cld-server`）与网关 CLI 帮助文案。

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
