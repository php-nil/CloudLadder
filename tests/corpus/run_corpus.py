"""SMB2 回放语料执行器（tests/corpus）。

进程内启动 gateways/smb 的 SMB2 → cld-server 公开 HTTP 契约翻译层，对
tests/corpus/cases.py 里的每条用例用 impacket 发起真实 SMB2 请求序列，
用 WebDAV 读回服务端真实状态做断言，并统计每条用例触发的缺口（gap）证据。

用法（先启动 cld-server，例如：
    dist/cld-server.exe <共享目录> -b 127.0.0.1 -p 5011 \
        --db <db> --admin-password admin123
）：
    gateways/smb/.venv/Scripts/python.exe tests/corpus/run_corpus.py --upstream http://127.0.0.1:5011
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import sys
import time
import traceback
from pathlib import Path

# 非 UTF-8 控制台（如 Windows cp1252 runner）下打印中文会 UnicodeEncodeError
for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        _stream.reconfigure(encoding="utf-8", errors="replace")

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[1]
GATEWAY_DIR = REPO / "gateways" / "smb"
sys.path.insert(0, str(GATEWAY_DIR))

from impacket.smbconnection import SMBConnection  # noqa: E402

from smb_oracle.dav import DAVError, Entry, WebDavClient  # noqa: E402
from smb_oracle.gaps import GapLog  # noqa: E402
from smb_oracle.server import create_server  # noqa: E402

CASES_FILE = ROOT / "cases.py"
CASE_PREFIX = "corpus"


def load_cases():
    spec = importlib.util.spec_from_file_location("smb_oracle_corpus_cases", CASES_FILE)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod.CASES


def dav_rmtree(dav: WebDavClient, path: str):
    entry = dav.stat(path)
    if entry is None:
        return
    if entry.is_dir:
        listed = dav.list_dir(path)
        for child in (listed[1] if listed else []):
            dav_rmtree(dav, child.path)
    dav.delete(path)


class Ctx:
    def __init__(self, name: str, port: int, share: str, user: str, password: str,
                 dav: WebDavClient, gaps: GapLog):
        self.name = name
        self.port = port
        self.share = share
        self.user = user
        self.password = password
        self.dav = dav
        self.gaps = gaps
        self.root = f"{CASE_PREFIX}/{name}"
        self.conns: list[SMBConnection] = []
        self.expected: set[str] = set()
        self.events_start = len(gaps.events)

    def p(self, rel: str) -> str:
        return f"{self.root}/{rel}" if rel else self.root

    def connect(self) -> SMBConnection:
        c = SMBConnection("SHAREORACLE", "127.0.0.1", sess_port=self.port)
        c.login(self.user, self.password)
        self.conns.append(c)
        return c

    def expect_gap(self, gap_id: str):
        self.expected.add(gap_id)

    def case_events(self) -> list[dict]:
        return self.gaps.events[self.events_start :]

    def close_all(self):
        for c in self.conns:
            try:
                c.close()
            except Exception:
                pass
        self.conns.clear()


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="SMB2 回放语料执行器（gateways/smb + cld-server）")
    p.add_argument("--upstream", default="http://127.0.0.1:5011", help="cld-server 基址")
    p.add_argument("--upstream-user", default="admin")
    p.add_argument("--upstream-password", default="admin123")
    p.add_argument("--user", default="admin", help="SMB 登录用户名")
    p.add_argument("--password", default="admin123", help="SMB 登录密码")
    p.add_argument("--share", default="share")
    p.add_argument("--port", type=int, default=0, help="oracle 监听端口（默认 0 = 临时空闲端口）")
    p.add_argument("--only", default="", help="逗号分隔的用例名，只跑这些")
    p.add_argument("--list", action="store_true", help="只列出用例")
    p.add_argument("--gap-log", default=str(ROOT / "gaps.jsonl"), help="gap 证据 JSONL 输出路径（默认 tests/corpus/gaps.jsonl）")
    p.add_argument("--report", default="", help="可选：把结果写成 JSON 报告")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    cases = load_cases()
    if args.list:
        for name, _ in cases:
            print(name)
        return 0
    if args.only:
        wanted = {s.strip() for s in args.only.split(",") if s.strip()}
        cases = [(n, f) for n, f in cases if n in wanted]
        if not cases:
            print(f"没有匹配的用例：{args.only}", file=sys.stderr)
            return 2

    dav = WebDavClient(args.upstream, args.upstream_user, args.upstream_password)
    try:
        root_entry = dav.stat("")
    except DAVError as e:
        print(f"无法访问 cld-server {args.upstream}: {e}", file=sys.stderr)
        print("请先启动 cld-server（示例）：", file=sys.stderr)
        print("  dist/cld-server.exe <共享目录> -b 127.0.0.1 -p 5011 --db <db> "
              "--admin-password admin123 -A --allow-upload --allow-delete", file=sys.stderr)
        return 2
    if root_entry is None:
        print(f"cld-server {args.upstream} 根路径不存在", file=sys.stderr)
        return 2

    gap_log_path = Path(args.gap_log)
    gap_log_path.parent.mkdir(parents=True, exist_ok=True)
    if gap_log_path.exists():
        gap_log_path.unlink()
    gaps = GapLog(path=str(gap_log_path), strict=False, quiet=True)

    srv = create_server("127.0.0.1", args.port, args.share, args.user, args.password, dav, gaps)
    port = srv.server_address[1]
    import threading

    threading.Thread(target=srv.serve_forever, daemon=True).start()

    print(f"=== smb-oracle corpus: {len(cases)} cases  (oracle :{port} -> {args.upstream}) ===", flush=True)
    results = []
    passed = 0
    try:
        for name, fn in cases:
            case_root = f"{CASE_PREFIX}/{name}"
            try:
                dav_rmtree(dav, case_root)
                if dav.stat(CASE_PREFIX) is None:
                    dav.mkcol(CASE_PREFIX)
                dav.mkcol(case_root)
            except DAVError as e:
                print(f"[FAIL] {name:<28} 准备目录失败: {e}", flush=True)
                results.append({"name": name, "status": "FAIL", "error": f"setup: {e}", "gaps": []})
                continue

            gaps.reset_seen()
            ctx = Ctx(name, port, args.share, args.user, args.password, dav, gaps)
            error = None
            detail = None
            started = time.time()
            try:
                fn(ctx)
                got = sorted({e["gap"] for e in ctx.case_events()})
                missing = sorted(ctx.expected - set(got))
                if missing:
                    raise AssertionError(f"期望触发缺口 {missing}，实际触发 {got}")
            except Exception as e:  # noqa: BLE001
                error = f"{type(e).__name__}: {e}"
                detail = traceback.format_exc()
            finally:
                ctx.close_all()
            elapsed = time.time() - started

            got = sorted({e["gap"] for e in ctx.case_events()})
            try:
                dav_rmtree(dav, case_root)
            except DAVError as e:
                if error is None:
                    error = f"cleanup: {e}"

            if error is None:
                passed += 1
                print(f"[PASS] {name:<28} {elapsed:5.2f}s  gaps={','.join(got) or '-'}", flush=True)
                results.append({"name": name, "status": "PASS", "gaps": got, "seconds": round(elapsed, 2)})
            else:
                print(f"[FAIL] {name:<28} {elapsed:5.2f}s  {error}", flush=True)
                print(detail or "", file=sys.stderr)
                results.append({"name": name, "status": "FAIL", "error": error, "gaps": got, "seconds": round(elapsed, 2)})

        # 清掉空的 corpus 根目录
        try:
            if dav.stat(CASE_PREFIX) is not None:
                listed = dav.list_dir(CASE_PREFIX)
                if listed and not listed[1]:
                    dav.delete(CASE_PREFIX)
        except DAVError:
            pass
    finally:
        gaps.close()
        try:
            srv.shutdown()
            srv.server_close()
        except Exception:
            pass

    total = len(cases)
    print(f"=== {passed}/{total} passed ===", flush=True)
    hit = sorted({e["gap"] for e in gaps.events})
    if hit:
        print("gap 证据（去重）：" + ", ".join(hit), flush=True)
    print(f"gap 日志：{gap_log_path}", flush=True)

    if args.report:
        Path(args.report).write_text(
            json.dumps({"passed": passed, "total": total, "cases": results, "gaps": hit}, ensure_ascii=False, indent=2),
            encoding="utf-8",
        )

    sys.stdout.flush()
    sys.stderr.flush()
    os._exit(0 if passed == total else 1)


if __name__ == "__main__":
    main()
