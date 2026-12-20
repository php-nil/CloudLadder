"""WebDAV / HTTP 客户端：smb 网关（原 smb-oracle）只经公开 HTTP 契约访问 cld-server。

不引用 server/ 的任何内部实现，也不读服务端磁盘。路径均为相对共享根的
POSIX 风格相对路径（``''`` 表示共享根）。
"""

from __future__ import annotations

import base64
import http.client
import urllib.parse
import xml.etree.ElementTree as ET
from dataclasses import dataclass
from email.utils import parsedate_to_datetime

DAV = "DAV:"

PROPFIND_BODY = (
    b'<?xml version="1.0" encoding="utf-8"?>'
    b'<D:propfind xmlns:D="DAV:"><D:prop>'
    b"<D:resourcetype/><D:displayname/><D:getcontentlength/>"
    b"<D:getlastmodified/><D:getetag/>"
    b"</D:prop></D:propfind>"
)


class DAVError(Exception):
    """服务端返回了非预期的 HTTP 状态。"""

    def __init__(self, status: int, message: str = "", code: str = "", path: str = ""):
        super().__init__(f"HTTP {status}{' [' + code + ']' if code else ''} {message}".strip())
        self.status = status
        self.message = message
        self.code = code
        self.path = path


@dataclass
class Entry:
    path: str  # 相对共享根的路径，无首尾斜杠；根为 ''
    name: str
    is_dir: bool
    size: int
    mtime: float  # Unix 秒
    etag: str = ""


def normalize_rel(path: str) -> str:
    """规范化相对路径：去掉首尾斜杠、合并重复斜杠、解析 . / ..。"""
    parts: list[str] = []
    for seg in path.replace("\\", "/").split("/"):
        if seg in ("", "."):
            continue
        if seg == "..":
            if parts:
                parts.pop()
            continue
        parts.append(seg)
    return "/".join(parts)


class WebDavClient:
    def __init__(self, base_url: str, user: str | None = None, password: str | None = None, timeout: float = 30.0):
        self.base = base_url.rstrip("/")
        self.timeout = timeout
        self.auth = None
        if user:
            token = base64.b64encode(f"{user}:{password or ''}".encode("utf-8")).decode("ascii")
            self.auth = f"Basic {token}"

    # -- 底层 -------------------------------------------------------------
    def url_for(self, path: str) -> str:
        rel = normalize_rel(path)
        return self.base + "/" + urllib.parse.quote(rel, safe="/")

    def _request(self, method: str, path: str, body: bytes | None = None, headers: dict | None = None):
        url = urllib.parse.urlsplit(self.url_for(path))
        h = {"User-Agent": "smb-oracle/0.1", "Accept": "*/*"}
        if self.auth:
            h["Authorization"] = self.auth
        if headers:
            h.update(headers)
        target = url.path or "/"
        if url.query:
            target += "?" + url.query
        cls = http.client.HTTPSConnection if url.scheme == "https" else http.client.HTTPConnection
        conn = cls(url.hostname, url.port, timeout=self.timeout)
        try:
            conn.request(method, target, body=body, headers=h)
            resp = conn.getresponse()
            data = resp.read()
            hdrs = {k.lower(): v for k, v in resp.getheaders()}
            return resp.status, hdrs, data
        finally:
            conn.close()

    # -- WebDAV 语义 ------------------------------------------------------
    def propfind(self, path: str, depth: int) -> list[Entry]:
        r, hdrs, data = self._request(
            "PROPFIND",
            path,
            PROPFIND_BODY,
            {"Depth": str(depth), "Content-Type": "application/xml; charset=utf-8"},
        )
        if r == 404:
            raise DAVError(404, hdrs.get("x-dufs-error-code", ""), hdrs.get("x-dufs-error-code", ""), path)
        if r != 207:
            raise DAVError(r, data.decode("utf-8", "replace")[:200], hdrs.get("x-dufs-error-code", ""), path)
        try:
            root = ET.fromstring(data)
        except ET.ParseError as e:
            raise DAVError(502, f"bad multistatus XML: {e}", path=path) from e
        out: list[Entry] = []
        for resp in root.findall(f"{{{DAV}}}response"):
            href = resp.findtext(f"{{{DAV}}}href") or ""
            p = normalize_rel(urllib.parse.unquote(urllib.parse.urlsplit(href).path))
            name = ""
            is_dir = False
            size = 0
            mtime = 0.0
            etag = ""
            for ps in resp.findall(f"{{{DAV}}}propstat"):
                status = ps.findtext(f"{{{DAV}}}status") or ""
                if " 200 " not in status:
                    continue
                prop = ps.find(f"{{{DAV}}}prop")
                if prop is None:
                    continue
                dn = prop.findtext(f"{{{DAV}}}displayname")
                if dn:
                    name = dn
                rt = prop.find(f"{{{DAV}}}resourcetype")
                if rt is not None and rt.find(f"{{{DAV}}}collection") is not None:
                    is_dir = True
                cl = prop.findtext(f"{{{DAV}}}getcontentlength")
                if cl:
                    try:
                        size = int(cl)
                    except ValueError:
                        pass
                lm = prop.findtext(f"{{{DAV}}}getlastmodified")
                if lm:
                    try:
                        mtime = parsedate_to_datetime(lm).timestamp()
                    except (TypeError, ValueError):
                        mtime = 0.0
                et = prop.findtext(f"{{{DAV}}}getetag")
                if et:
                    etag = et
            if not name:
                name = p.rsplit("/", 1)[-1]
            out.append(Entry(path=p, name=name, is_dir=is_dir, size=size, mtime=mtime, etag=etag))
        return out

    def stat(self, path: str) -> Entry | None:
        path = normalize_rel(path)
        try:
            entries = self.propfind(path, 0)
        except DAVError as e:
            if e.status == 404:
                return None
            raise
        for e in entries:
            if e.path == path:
                return e
        return entries[0] if entries else None

    def list_dir(self, path: str) -> tuple[Entry, list[Entry]] | None:
        """返回 (目录自身, 子项列表)；不存在返回 None。对文件调用返回 (自身, [])。"""
        path = normalize_rel(path)
        try:
            entries = self.propfind(path, 1)
        except DAVError as e:
            if e.status == 404:
                return None
            raise
        self_entry = None
        children: list[Entry] = []
        for e in entries:
            if e.path == path:
                self_entry = e
            else:
                children.append(e)
        if self_entry is None:
            return None
        if not self_entry.is_dir:
            return self_entry, []
        return self_entry, children

    # -- 内容读写 ---------------------------------------------------------
    def get_range(self, path: str, start: int, length: int) -> bytes:
        if length <= 0:
            return b""
        r, hdrs, data = self._request(
            "GET", path, headers={"Range": f"bytes={start}-{start + length - 1}"}
        )
        if r == 206:
            return data
        if r == 200:
            return data[start : start + length]
        if r == 416:
            return b""
        if r == 404:
            raise FileNotFoundError(path)
        raise DAVError(r, hdrs.get("x-dufs-error-code", ""), hdrs.get("x-dufs-error-code", ""), path)

    def get(self, path: str) -> bytes:
        r, hdrs, data = self._request("GET", path)
        if r in (200, 206):
            return data
        if r == 404:
            raise FileNotFoundError(path)
        raise DAVError(r, hdrs.get("x-dufs-error-code", ""), hdrs.get("x-dufs-error-code", ""), path)

    def put(self, path: str, data: bytes) -> dict:
        r, hdrs, body = self._request(
            "PUT", path, body=data, headers={"Content-Type": "application/octet-stream"}
        )
        if r not in (200, 201, 204):
            code = hdrs.get("x-dufs-error-code", "")
            raise DAVError(r, body.decode("utf-8", "replace")[:200] or code, code, path)
        return hdrs

    def delete(self, path: str) -> None:
        r, hdrs, body = self._request("DELETE", path)
        if r in (200, 204) and not hdrs.get("x-dufs-error-code"):
            return
        code = hdrs.get("x-dufs-error-code", "")
        raise DAVError(r, body.decode("utf-8", "replace")[:200] or code, code, path)

    def mkcol(self, path: str) -> None:
        r, hdrs, body = self._request("MKCOL", path)
        if r in (200, 201, 204):
            return
        code = hdrs.get("x-dufs-error-code", "")
        raise DAVError(r, body.decode("utf-8", "replace")[:200] or code, code, path)

    def move(self, src: str, dst: str, overwrite: bool) -> dict:
        headers = {
            "Destination": self.url_for(dst),
            "Overwrite": "T" if overwrite else "F",
        }
        r, hdrs, body = self._request("MOVE", src, headers=headers)
        if r in (200, 201, 204):
            return hdrs
        code = hdrs.get("x-dufs-error-code", "")
        raise DAVError(r, body.decode("utf-8", "replace")[:200] or code, code, src)
