"""命令行入口：python -m smb_oracle --port 1445 --upstream http://127.0.0.1:5011。"""

from __future__ import annotations

import argparse
import os
import sys

from .dav import WebDavClient
from .gaps import GapLog
from .server import create_server


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="smb_oracle",
        description="SMB2 -> share-server HTTP 网关（gateways/smb）",
    )
    p.add_argument("--listen-host", default="127.0.0.1", help="监听地址（默认 127.0.0.1）")
    p.add_argument("--port", type=int, default=1445, help="SMB 监听端口（默认 1445；445 常被系统占用）")
    p.add_argument("--share", default="share", help="导出共享名（默认 share）")
    p.add_argument("--user", default="admin", help="SMB 登录用户名（默认 admin）")
    p.add_argument("--password", default="admin123", help="SMB 登录密码（默认 admin123）")
    p.add_argument("--upstream", default="http://127.0.0.1:5011", help="share-server 基址")
    p.add_argument("--upstream-user", default=None, help="share-server Basic 用户名（默认同 --user）")
    p.add_argument("--upstream-password", default=None, help="share-server Basic 密码（默认同 --password）")
    p.add_argument("--gap-log", default="gaps.jsonl", help="缺口日志 JSONL 路径（默认 gaps.jsonl）")
    p.add_argument("--strict", action="store_true", help="缺口处直接返回 NOT_SUPPORTED 而不是降级继续")
    p.add_argument("--quiet", action="store_true", help="不在控制台逐条打印 gap")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    up_user = args.upstream_user if args.upstream_user is not None else args.user
    up_pass = args.upstream_password if args.upstream_password is not None else args.password
    dav = WebDavClient(args.upstream, up_user, up_pass)
    gaps = GapLog(path=args.gap_log, strict=args.strict, quiet=args.quiet)
    srv = create_server(args.listen_host, args.port, args.share, args.user, args.password, dav, gaps)
    print(f"smb-oracle {args.share!r} on //{args.listen_host}:{args.port}  ->  {args.upstream}", flush=True)
    print(f"Windows 访问: \\\\{args.listen_host}@{args.port}\\{args.share}   (用户 {args.user})", flush=True)
    print(f"gap 日志: {os.path.abspath(args.gap_log)}  strict={args.strict}", flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        print("\nbye", flush=True)
    finally:
        gaps.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
