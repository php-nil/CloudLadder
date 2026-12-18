#!/usr/bin/env python3
"""准备安装包负载：把 ShareClient.exe / winfsp.msi 压缩为 .gz 放入 dist/payload。

用法：python scripts/prepare_payload.py
依赖（均位于 clients/windows-winfsp/vendor/）：
  - winfsp-*.msi（WinFsp 安装包，未修改的官方 MSI）
  - dist/ShareClient.exe（先构建客户端得到）
"""
import glob
import gzip
import os
import shutil
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VENDOR = os.path.join(ROOT, "clients", "windows-winfsp", "vendor")
DIST = os.path.join(ROOT, "dist")
PAYLOAD = os.path.join(DIST, "payload")


def gzip_file(src: str, dst: str, level: int = 6) -> None:
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    with open(src, "rb") as f, gzip.open(dst, "wb", compresslevel=level) as g:
        shutil.copyfileobj(f, g, 1024 * 1024)


def main() -> None:
    os.makedirs(PAYLOAD, exist_ok=True)

    # 清理旧版本留在 payload 里的 rclone（M1 起挂载由内嵌 WinFsp FS 完成）
    legacy_rclone = os.path.join(PAYLOAD, "rclone.exe.gz")
    if os.path.isfile(legacy_rclone):
        os.remove(legacy_rclone)

    client = os.path.join(DIST, "ShareClient.exe")
    if not os.path.isfile(client):
        sys.exit("未找到 dist/ShareClient.exe，请先构建客户端")
    gzip_file(client, os.path.join(PAYLOAD, "ShareClient.exe.gz"), 9)
    print("payload: ShareClient.exe.gz")

    msis = sorted(glob.glob(os.path.join(VENDOR, "winfsp-*.msi")))
    if not msis:
        sys.exit("未找到 clients/windows-winfsp/vendor/winfsp-*.msi，请先下载 WinFsp 安装包")
    gzip_file(msis[-1], os.path.join(PAYLOAD, "winfsp.msi.gz"), 9)
    print("payload: winfsp.msi.gz")


if __name__ == "__main__":
    main()
