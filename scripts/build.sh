#!/usr/bin/env bash
# 一键构建全部产物：
#   dist/cld-server.exe      服务端（dufs + SQLite + Budding Web）
#   dist/cld.exe       客户端（本地免登录代理 + 盘符挂载）
#   dist/cld-cli.exe   跨平台命令行客户端（文件/版本/回收站/分享/分块续传/增量同步）
#   dist/CloudLadder-Setup.exe 安装程序（内嵌客户端 / WinFsp MSI，双击安装）
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

echo "==> [1/5] 构建服务端 cld-server"
(cd server && cargo build --release)
cp server/target/release/cld-server.exe dist/cld-server.exe
cp server/config.toml.example dist/config.toml.example

echo "==> [2/5] 构建客户端 clients/windows-winfsp"
(cd clients/windows-winfsp && cargo build --release)
cp clients/windows-winfsp/target/release/cld.exe dist/cld.exe

echo "==> [3/5] 构建命令行客户端 clients/cli"
(cd clients/cli && cargo build --release)
cp clients/cli/target/release/cld-cli.exe dist/cld-cli.exe

echo "==> [4/5] 准备安装包负载"
python scripts/prepare_payload.py

echo "==> [5/5] 构建安装程序 CloudLadder-Setup"
(cd clients/windows-winfsp/installer && cargo build --release)
cp clients/windows-winfsp/installer/target/release/CloudLadder-Setup.exe dist/CloudLadder-Setup.exe

echo "==> 构建完成，产物位于 dist/："
ls -la dist
