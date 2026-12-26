# gateways/ — 可选协议网关

服务端只有一个（`../server/`），是所有业务功能与对外协议的**唯一实现方**。
本目录放**可选的对外协议入口/适配层**：部署在服务端侧（同机或独立主机），把其它协议翻译成服务端已公开的 HTTP 契约，让对应生态的客户端**零安装**接入。

| 目录 | 说明 | 状态 |
| --- | --- | --- |
| `smb/` | SMB 网关（原 `tools/smb-oracle`，Python + impacket）：把 SMB2 翻译为 cld-server 公开 HTTP（标准 WebDAV），Windows/macOS 直接用系统 SMB 访问，无需安装通云梯客户端 | **已冻结为测试 oracle**（2026-12-19）：只服务语料回放与兼容验证，不加功能、不修产品级 bug；产品化能力由服务端内嵌网关（`server/src/smb/`）承担 |

## 与 server / clients 的边界

- **不是客户端**：不装在用户机器上，不进客户端安装包；与 `clients/` 是并列的接入形态（零安装 SMB vs WinFsp 盘符客户端）。
- **不是业务实现方**：网关只做协议翻译，不裁决权限/回收站/版本/配额等业务语义——这些只在 `server/` 实现一次，网关只调用服务端**公开**的 HTTP 接口，不引用 `server/` 内部实现、不直接读写服务端数据目录。
- **测试 oracle（冻结）**：`tools/` 已移除；2026-12-19 第三轮架构审查决策将 SMB 网关冻结为测试 oracle——不随 `scripts/build.sh` 构建、不进主产品安装包、不再新增功能或修复产品级问题，只服务语料回放（`tests/corpus/run_corpus.py`）与兼容验证；缺口证据与矩阵在 `docs/smb-gap-matrix.md`，服务端 HTTP/2 冒烟在 `tests/h2_check.py`。
- **产品化 SMB 接入在服务端内嵌网关**：`server/src/smb/`（Rust 原生 SMB2 功能验证级子集，config `[smb]` 默认关闭，见 `docs/smb-oracle-shim.md` §0）；内嵌网关稳定后评估是否删除本目录。

## 现状与演进（内嵌网关已落地）

2026-12-19 起服务端已内嵌 SMB 网关（`server/src/smb/`，Rust 原生，SMB 登录账号即服务端用户、密码与 Web 登录密码一致，文件语义统一经 `FileService`）；本目录 Python 网关随之冻结为测试 oracle。内嵌网关稳定后评估删除本目录；仍待补齐的产品化事项（传输安全、并发语义、端口约束等）见 `docs/smb-oracle-shim.md` §9。

## 约定

1. **目录自包含**：网关各自维护依赖清单（如 `requirements.txt`）、venv、构建/启动说明与第三方许可声明。
2. **只消费公开契约**：协议翻译不得读取服务端磁盘或引用 `server/` 内部代码；服务端功能变更通过公开接口文档同步。
3. **新增网关**：建 `gateways/<name>/`，写清“协议 / 依赖 / 如何启动 / 对接服务端哪些接口 / 生产化限制”，并在上表登记。
