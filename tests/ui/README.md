# tests/ui/

Web UI 的自动化冒烟脚本（无 npm 依赖，用 Node 22+ 内置 WebSocket 直连 Chrome DevTools Protocol）。这些是开发期的手动验证工具，不参与构建。

## 使用

1. 先启动服务端（默认假定 `http://127.0.0.1:5055`，Web 管理员 `admin`）。
2. 在仓库根目录运行对应脚本（任意工作目录均可，公共路径解析在 `env.mjs`；截图输出到 `<仓库根>/tmpshare/shots/`）：

| 脚本 | 用途 |
| --- | --- |
| `ui_test.mjs` | Web UI 基础冒烟（登录、页面渲染） |
| `ui_test_flows.mjs` | 完整交互流（角色页目录树多选/手动路径校验/成员穿梭框/复制删除、用户多角色预览/个人附加权限/最后管理员保护、设备令牌弹窗、历史版本恢复、分块上传与上传会话取消、普通上传/改名/删除、非管理员视角）；用随机后缀，可在同一服务端重复运行 |
| `ui_probe.mjs` | 调试探针（登录后转储弹层/对话框结构） |
| `ui_proxy_test.mjs` | 验证客户端本地免登录代理（假定代理端口 8678） |

```powershell
node tests/ui/ui_test.mjs
node tests/ui/ui_test_flows.mjs
```

## 环境变量

- `CHROME_BIN`：Chrome/Chromium/Edge 可执行文件路径（未设置时自动探测系统常见安装位置，找不到则退出并提示）。
- `BASE_URL`：服务端地址（`ui_proxy_test.mjs` 固定连本地代理 8678）。
- `ui_test.mjs` 支持把输出目录作为第一个参数传入（默认 `<仓库根>/tmpshare/shots`）。
