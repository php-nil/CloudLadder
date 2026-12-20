#!/usr/bin/env python3
"""最小 HTTP 基准压测脚本（仅标准库，无第三方依赖）。

场景（各自以并发 worker 持续请求指定秒数）：
  get       GET 小文件下载（64 KiB）
  put       PUT 小文件写入（4 KiB，每请求新文件名）
  propfind  PROPFIND Depth:1 列目录
  changes   GET /.cld/api/changes?cursor=0&limit=100（并发轮询）
  logs      GET /.cld/api/admin/logs?page=1&pageSize=50（日志页翻页）

用法（先启动服务端，例如默认 http://127.0.0.1:5055 admin/admin123）：
  python tests/bench-http.py --base http://127.0.0.1:5055 --user admin --password admin123
  python tests/bench-http.py --concurrency 16 --duration 5 --json

结束时调用 `/.cld/api/admin/metrics` 打印服务端 DB 指标增量（blocking 调用/锁等待/缓存命中/日志队列）；
若存在错误请求，退出码为 1。脚本创建的临时目录与文件会在结束时清理。
"""
from __future__ import annotations

import argparse
import base64
import http.client
import json
import statistics
import sys
import threading
import time
import urllib.parse
import uuid


class Stats:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.latencies: list[float] = []
        self.errors = 0
        self.first_error = ""

    def record(self, seconds: float) -> None:
        with self.lock:
            self.latencies.append(seconds)

    def error(self, msg: str) -> None:
        with self.lock:
            self.errors += 1
            if not self.first_error:
                self.first_error = msg


def percentile(sorted_vals: list[float], pct: float) -> float:
    if not sorted_vals:
        return 0.0
    idx = min(len(sorted_vals) - 1, max(0, int(round((pct / 100.0) * (len(sorted_vals) - 1)))))
    return sorted_vals[idx]


class Client:
    def __init__(self, base: str, auth: str, timeout: float) -> None:
        parsed = urllib.parse.urlsplit(base)
        self.scheme = parsed.scheme or "http"
        self.host = parsed.hostname or "127.0.0.1"
        self.port = parsed.port or (443 if self.scheme == "https" else 80)
        self.prefix = parsed.path.rstrip("/")
        self.auth = auth
        self.timeout = timeout

    def new_conn(self) -> http.client.HTTPConnection:
        cls = http.client.HTTPSConnection if self.scheme == "https" else http.client.HTTPConnection
        return cls(self.host, self.port, timeout=self.timeout)

    def request(
        self,
        conn: http.client.HTTPConnection,
        method: str,
        path: str,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
    ) -> tuple[int, bytes]:
        hdrs = {"Authorization": self.auth, "Connection": "keep-alive"}
        if headers:
            hdrs.update(headers)
        if body is not None:
            hdrs["Content-Length"] = str(len(body))
        conn.request(method, self.prefix + path, body=body, headers=hdrs)
        resp = conn.getresponse()
        data = resp.read()
        return resp.status, data


def request_json(client: Client, conn: http.client.HTTPConnection, method: str, path: str, body=None):
    payload = json.dumps(body).encode() if body is not None else None
    headers = {"Content-Type": "application/json"} if payload is not None else None
    status, data = client.request(conn, method, path, payload, headers)
    if status < 200 or status >= 300:
        raise RuntimeError(f"{method} {path} -> HTTP {status}: {data[:160]!r}")
    return json.loads(data.decode("utf-8"))


def run_scenario(
    name: str,
    client: Client,
    concurrency: int,
    duration: float,
    worker,
) -> dict:
    stats = Stats()
    stop_at = time.perf_counter() + duration
    barrier = threading.Barrier(concurrency + 1)

    def loop(idx: int) -> None:
        conn = client.new_conn()
        barrier.wait()
        try:
            while time.perf_counter() < stop_at:
                started = time.perf_counter()
                try:
                    worker(client, conn, idx)
                    stats.record(time.perf_counter() - started)
                except Exception as exc:  # noqa: BLE001 - 压测统计所有失败
                    stats.error(f"{type(exc).__name__}: {exc}")
                    try:
                        conn.close()
                    except Exception:
                        pass
                    conn = client.new_conn()
        finally:
            try:
                conn.close()
            except Exception:
                pass

    threads = [threading.Thread(target=loop, args=(i,), daemon=True) for i in range(concurrency)]
    for t in threads:
        t.start()
    barrier.wait()
    started = time.perf_counter()
    for t in threads:
        t.join()
    elapsed = max(time.perf_counter() - started, 1e-6)
    lat = sorted(stats.latencies)
    total = len(lat)
    result = {
        "scenario": name,
        "requests": total,
        "errors": stats.errors,
        "rps": round(total / elapsed, 1),
        "p50_ms": round(percentile(lat, 50) * 1000, 2),
        "p95_ms": round(percentile(lat, 95) * 1000, 2),
        "p99_ms": round(percentile(lat, 99) * 1000, 2),
        "avg_ms": round(statistics.fmean(lat) * 1000, 2) if lat else 0.0,
        "max_ms": round(lat[-1] * 1000, 2) if lat else 0.0,
        "first_error": stats.first_error,
    }
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description="CloudLadder HTTP 最小基准压测（标准库）")
    parser.add_argument("--base", default="http://127.0.0.1:5055", help="服务端地址（含 path-prefix，如有）")
    parser.add_argument("--user", default="admin")
    parser.add_argument("--password", default="admin123")
    parser.add_argument("--concurrency", type=int, default=8, help="每个场景的并发连接数")
    parser.add_argument("--duration", type=float, default=3.0, help="每个场景持续秒数")
    parser.add_argument("--timeout", type=float, default=10.0, help="单请求超时秒数")
    parser.add_argument(
        "--scenarios",
        default="get,put,propfind,changes,logs",
        help="逗号分隔的场景列表：get,put,propfind,changes,logs",
    )
    parser.add_argument("--dir", default="", help="临时压测目录（默认在共享根下创建 bench-<随机>）")
    parser.add_argument("--skip-cleanup", action="store_true", help="结束时保留压测文件，便于排查")
    parser.add_argument("--json", action="store_true", help="以 JSON 输出结果")
    args = parser.parse_args()

    token = base64.b64encode(f"{args.user}:{args.password}".encode()).decode()
    auth = f"Basic {token}"
    client = Client(args.base, auth, args.timeout)
    setup_conn = client.new_conn()

    bench_dir = args.dir.strip("/") or f"bench-{uuid.uuid4().hex[:8]}"
    bench_path = f"/{urllib.parse.quote(bench_dir)}"
    seed_path = f"{bench_path}/seed.bin"
    seed_body = b"x" * (64 * 1024)
    created: list[str] = []

    def cleanup() -> None:
        if args.skip_cleanup:
            return
        for rel in created:
            try:
                client.request(setup_conn, "DELETE", urllib.parse.quote(rel))
            except Exception:
                pass
        try:
            client.request(setup_conn, "DELETE", bench_path)
        except Exception:
            pass

    # 准备：建目录、放种子文件
    status, data = client.request(setup_conn, "MKCOL", bench_path)
    if status not in (200, 201):
        # 服务端不支持 MKCOL 递归创建时，尝试逐段创建（共享根通常存在）
        raise SystemExit(f"MKCOL {bench_path} 失败: HTTP {status} {data[:120]!r}")
    status, data = client.request(setup_conn, "PUT", urllib.parse.quote(seed_path), seed_body)
    if status not in (200, 201, 204):
        raise SystemExit(f"PUT {seed_path} 失败: HTTP {status} {data[:120]!r}")
    created.append(seed_path)

    def fetch_metrics() -> dict:
        body = request_json(client, setup_conn, "GET", "/.cld/api/admin/metrics")
        payload = body.get("data", body)
        if not isinstance(payload, dict) or "db" not in payload:
            raise RuntimeError(f"metrics 返回缺少 db: {body!r}")
        return payload

    try:
        metrics_before = fetch_metrics()
    except Exception as exc:  # metrics 依赖管理员 Basic 认证
        print(f"[warn] 读取 /api/admin/metrics 失败: {exc}", file=sys.stderr)
        metrics_before = None

    put_counter = [0]
    put_lock = threading.Lock()

    def worker_get(c: Client, conn, idx: int) -> None:
        status, _ = c.request(conn, "GET", urllib.parse.quote(seed_path))
        if status != 200:
            raise RuntimeError(f"GET -> HTTP {status}")

    def worker_put(c: Client, conn, idx: int) -> None:
        with put_lock:
            put_counter[0] += 1
            n = put_counter[0]
        rel = f"{bench_path}/w{idx}-{n}.bin"
        body = b"p" * 4096
        status, _ = c.request(conn, "PUT", urllib.parse.quote(rel), body)
        if status not in (200, 201, 204):
            raise RuntimeError(f"PUT -> HTTP {status}")
        with put_lock:
            if len(created) < 50000:
                created.append(rel)

    propfind_body = (
        b'<?xml version="1.0" encoding="utf-8"?>'
        b'<propfind xmlns="DAV:"><allprop/></propfind>'
    )

    def worker_propfind(c: Client, conn, idx: int) -> None:
        status, _ = c.request(
            conn,
            "PROPFIND",
            bench_path + "/",
            propfind_body,
            {"Depth": "1", "Content-Type": "application/xml; charset=utf-8"},
        )
        if status not in (200, 207):
            raise RuntimeError(f"PROPFIND -> HTTP {status}")

    def worker_changes(c: Client, conn, idx: int) -> None:
        data = request_json(c, conn, "GET", "/.cld/api/changes?cursor=0&limit=100")
        if data.get("code") != 0:
            raise RuntimeError(f"changes code={data.get('code')}")

    def worker_logs(c: Client, conn, idx: int) -> None:
        data = request_json(c, conn, "GET", "/.cld/api/admin/logs?page=1&pageSize=50")
        if data.get("code") != 0:
            raise RuntimeError(f"logs code={data.get('code')}")

    workers = {
        "get": worker_get,
        "put": worker_put,
        "propfind": worker_propfind,
        "changes": worker_changes,
        "logs": worker_logs,
    }
    wanted = [s.strip() for s in args.scenarios.split(",") if s.strip()]
    for name in wanted:
        if name not in workers:
            raise SystemExit(f"未知场景: {name}（可选: {', '.join(workers)}）")

    results = []
    for name in wanted:
        if not args.json:
            print(f"== {name} (并发 {args.concurrency}，持续 {args.duration}s) ==", flush=True)
        res = run_scenario(name, client, args.concurrency, args.duration, workers[name])
        results.append(res)
        if not args.json:
            print(
                f"  req={res['requests']} err={res['errors']} rps={res['rps']} "
                f"p50={res['p50_ms']}ms p95={res['p95_ms']}ms p99={res['p99_ms']}ms",
                flush=True,
            )
            if res["errors"]:
                print(f"  first_error: {res['first_error']}", flush=True)

    # 等异步日志队列刷完再取指标差
    time.sleep(0.4)
    metrics_after = None
    try:
        metrics_after = fetch_metrics()
    except Exception as exc:  # noqa: BLE001
        if not args.json:
            print(f"[warn] 读取结束指标失败: {exc}", file=sys.stderr)

    delta = None
    if metrics_before and metrics_after:
        def diff_num(a: dict, b: dict, *path: str):
            x = a
            y = b
            for key in path:
                x = x.get(key, {}) if isinstance(x, dict) else {}
                y = y.get(key, {}) if isinstance(y, dict) else {}
            if isinstance(x, (int, float)) and isinstance(y, (int, float)):
                return y - x
            return None

        delta = {
            "db_blocking_calls": diff_num(metrics_before, metrics_after, "db", "blocking_calls"),
            "db_blocking_micros": diff_num(metrics_before, metrics_after, "db", "blocking_micros"),
            "db_writer_locks": diff_num(metrics_before, metrics_after, "db", "writer_locks"),
            "db_writer_wait_micros": diff_num(metrics_before, metrics_after, "db", "writer_wait_micros"),
            "db_writer_wait_max_micros": metrics_after["db"]["writer_wait_max_micros"],
            "session_cache_hits": diff_num(metrics_before, metrics_after, "db", "session_cache_hits"),
            "password_cache_hits": diff_num(metrics_before, metrics_after, "db", "password_cache_hits"),
            "basic_hash_cache_hits": diff_num(metrics_before, metrics_after, "basic_hash_cache", "hits"),
            "access_log_enqueued": diff_num(metrics_before, metrics_after, "access_log", "enqueued"),
            "access_log_inserted": diff_num(metrics_before, metrics_after, "access_log", "inserted"),
            "access_log_dropped": diff_num(metrics_before, metrics_after, "access_log", "dropped"),
            "access_log_batches": diff_num(metrics_before, metrics_after, "access_log", "batches"),
        }

    if args.json:
        print(json.dumps({"results": results, "metrics_delta": delta, "metrics_after": metrics_after}, ensure_ascii=False, indent=2))
    elif delta is not None:
        print("== 服务端指标增量 ==")
        for k, v in delta.items():
            print(f"  {k}: {v}")

    if not args.skip_cleanup:
        cleanup()
    try:
        setup_conn.close()
    except Exception:
        pass

    failed = any(r["errors"] > 0 for r in results)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
