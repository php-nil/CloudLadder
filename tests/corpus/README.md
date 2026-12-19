# SMB 回放语料（tests/corpus）

`cases.py` 是 Windows 资源管理器 / Office 常见文件操作的 SMB2 请求序列回放，
由同目录的 `run_corpus.py` 驱动：进程内启动 `gateways/smb` 的 SMB 网关翻译层
（SMB2 → cld-server 公开 HTTP 契约），逐条执行用例并用 WebDAV 读回服务端
真实状态做断言，同时统计触发的缺口证据（gap id 定义见 `docs/smb-gap-matrix.md`，
网关说明见 `gateways/smb/README.md`，设计见 `docs/smb-oracle-shim.md`）。

## 运行

```powershell
# 先启动测试 cld-server（示例见 gateways/smb/README.md）
# 在仓库根目录：
gateways\smb\.venv\Scripts\python.exe tests\corpus\run_corpus.py `
  --upstream http://127.0.0.1:5011 --gap-log tests\corpus\gaps.jsonl --report tests\corpus\report.json
# 或只跑某几条：
gateways\smb\.venv\Scripts\python.exe tests\corpus\run_corpus.py `
  --upstream http://127.0.0.1:5011 --only office_open_save,byte_range_locks
```

默认 `--gap-log` 为 `tests/corpus/gaps.jsonl`（已被 `.gitignore` 忽略）；`--report` 产物 `tests/corpus/report.json` 同样已被忽略。

## 用例约定

- 每个 `case_*` 只通过 runner 注入的 `ctx` 工作：
  - `ctx.p(rel)`：本用例隔离目录（`corpus/<case>/...`）下的路径；
  - `ctx.dav`：直连 cld-server 的 WebDAV 客户端，用于布置初始文件与读回断言；
  - `ctx.connect()`：新建一个已登录的 impacket SMB 连接；
  - `ctx.expect_gap("G-XXX")`：声明本用例必须触发的 gap（未触发则用例失败）。
- 用例之间通过独立目录与独立 SMB 连接隔离，结束后由 runner 清理。
- 新增用例：写一个 `case_xxx(ctx)` 并加入文件末尾的 `CASES` 列表即可。

当前 12 条用例与对应 Windows 场景见 `gateways/smb/README.md` 的语料表。

> 说明：原 `tools/smb-oracle/` 已迁为 `gateways/smb/`（可选协议网关），本目录的 `run_corpus.py` 通过 `sys.path` 引用 `gateways/smb/smb_oracle`；`tools/` 不再保留。
