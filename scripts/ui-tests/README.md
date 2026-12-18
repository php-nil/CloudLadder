# scripts/ui-tests/

Web UI 的自动化冒烟脚本（无 npm 依赖，用 Node 22+ 内置 WebSocket 直连 Chrome DevTools Protocol）。这些是开发期的手动验证工具，不参与构建。

## 使用

1. 先启动服务端（默认假定 `http://127.0.0.1:5055`，Web 管理员 `admin`）。
2. 运行对应脚本（在 `scripts/ui-tests/` 目录内执行，截图输出到 `tmpshare/shots/`）：

| 脚本 | 用途 |
| --- | --- |
| `ui_test.mjs` | Web UI 基础冒烟（登录、页面渲染） |
| `ui_test_flows.mjs` | 完整交互流（建用户、上传、改名、删除、非管理员视角） |
| `ui_probe.mjs` | 调试探针（登录后转储弹层/对话框结构） |
| `ui_proxy_test.mjs` | 验证客户端本地免登录代理（假定代理端口 8678） |

## 环境变量

- `CHROME_BIN`：Chrome/Chromium 可执行文件路径（默认取本机 playwright 缓存路径，可覆盖）。
- `BASE_URL`：服务端地址（`ui_proxy_test.mjs` 固定连本地代理 8678）。
- `ui_test.mjs` 支持把输出目录作为第一个参数传入。
