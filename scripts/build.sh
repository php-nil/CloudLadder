#!/usr/bin/env bash
# 一键构建全部产物：
#   dist/share-server.exe      服务端（dufs + SQLite + Budding Web）
#   dist/ShareClient.exe       客户端（本地免登录代理 + 盘符挂载）
#   dist/ShareClient-Setup.exe 安装程序（内嵌客户端 / WinFsp MSI，双击安装）
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

echo "==> [1/4] 构建服务端 share-server"
(cd server && cargo build --release)
cp server/target/release/share-server.exe dist/share-server.exe
cp server/config.toml.example dist/config.toml.example

echo "==> [2/4] 构建客户端 clients/windows-winfsp"
(cd clients/windows-winfsp && cargo build --release)
cp clients/windows-winfsp/target/release/ShareClient.exe dist/ShareClient.exe

echo "==> [3/4] 准备安装包负载"
python scripts/prepare_payload.py

echo "==> [4/4] 构建安装程序 ShareClient-Setup"
(cd clients/windows-winfsp/installer && cargo build --release)
cp clients/windows-winfsp/installer/target/release/ShareClient-Setup.exe dist/ShareClient-Setup.exe

echo "==> 构建完成，产物位于 dist/："
ls -la dist
