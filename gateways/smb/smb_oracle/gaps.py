"""缺口日志：翻译层只有走到 HTTP 契约无能为力的地方才记一条。

每条记录带稳定的 gap id，与 docs/smb-gap-matrix.md 一一对应，默认同一 gap 只记首次，
把一条条 SMB 操作的“不可翻译之处”变成可引用的证据。
"""

from __future__ import annotations

import json
import threading
import time
from collections import Counter


class GapLog:
    def __init__(self, path: str | None = None, strict: bool = False, quiet: bool = False):
        self.path = path
        self.strict = strict
        self.quiet = quiet
        self._lock = threading.Lock()
        self._seen: set[str] = set()
        self.counts: Counter[str] = Counter()
        self.events: list[dict] = []
        self._fh = open(path, "a", encoding="utf-8") if path else None

    def reset_seen(self):
        """允许执行器按用例重新统计（每条用例都能看到首次触发点）。"""
        with self._lock:
            self._seen.clear()

    def note(self, gap_id: str, op: str, detail: str = "", path: str = "", degraded: bool = True):
        """记一条缺口事件；degraded=False 仅信息性（如已忽略的 create context）。

        默认同一 gap_id 只写一次（首次触发点最有代表性）。
        """
        with self._lock:
            if gap_id in self._seen:
                return
            self._seen.add(gap_id)
            self.counts[gap_id] += 1
            rec = {
                "ts": time.strftime("%Y-%m-%dT%H:%M:%S"),
                "gap": gap_id,
                "op": op,
                "degraded": degraded,
            }
            if path:
                rec["path"] = path
            if detail:
                rec["detail"] = detail
            self.events.append(rec)
            if self._fh:
                self._fh.write(json.dumps(rec, ensure_ascii=False) + "\n")
                self._fh.flush()
            if not self.quiet:
                tag = "gap" if degraded else "note"
                extra = f" {detail}" if detail else ""
                where = f" path={path}" if path else ""
                print(f"[{tag} {gap_id}] {op}{extra}{where}", flush=True)

    def summary(self) -> dict:
        with self._lock:
            return dict(self.counts)

    def close(self):
        with self._lock:
            if self._fh:
                self._fh.close()
                self._fh = None
