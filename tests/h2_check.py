"""HTTP/2 (h2c prior-knowledge) 冒烟检查：带 Microsoft-WebDAV-MiniRedir UA 的 PROPFIND。

用于验证 server/src/server.rs 中 `Connection: close` 只在 HTTP/1.1 注入：
旧实现会在 h2 响应里带非法 Connection 头；修复后 h2 请求应正常返回 207。

用法：python tests/h2_check.py http://127.0.0.1:5011 admin admin123
依赖：pip install h2（仅本检查脚本需要；可用 gateways/smb/.venv 的 Python 运行）
"""

from __future__ import annotations

import base64
import socket
import sys
import urllib.parse

import h2.connection
import h2.events


def main() -> int:
    base = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:5011"
    user = sys.argv[2] if len(sys.argv) > 2 else "admin"
    password = sys.argv[3] if len(sys.argv) > 3 else "admin123"
    u = urllib.parse.urlsplit(base)
    host, port = u.hostname or "127.0.0.1", u.port or 80

    body = (
        b'<?xml version="1.0" encoding="utf-8"?>'
        b'<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/></D:prop></D:propfind>'
    )
    auth = "Basic " + base64.b64encode(f"{user}:{password}".encode()).decode()

    sock = socket.create_connection((host, port), timeout=10)
    conn = h2.connection.H2Connection()
    conn.initiate_connection()
    sock.sendall(conn.data_to_send())

    headers = [
        (":method", "PROPFIND"),
        (":scheme", "http"),
        (":authority", f"{host}:{port}"),
        (":path", "/"),
        ("user-agent", "Microsoft-WebDAV-MiniRedir/10.0.19045"),
        ("authorization", auth),
        ("depth", "0"),
        ("content-type", "application/xml; charset=utf-8"),
        ("content-length", str(len(body))),
    ]
    conn.send_headers(1, headers)
    conn.send_data(1, body, end_stream=True)
    sock.sendall(conn.data_to_send())

    status = None
    resp_headers = []
    got_data = bytearray()
    ended = False
    while not ended:
        data = sock.recv(65535)
        if not data:
            break
        for ev in conn.receive_data(data):
            if isinstance(ev, h2.events.ResponseReceived):
                for k, v in ev.headers:
                    if k == b":status":
                        status = int(v)
                    else:
                        resp_headers.append((k.decode(), v.decode()))
            elif isinstance(ev, h2.events.DataReceived):
                got_data += ev.data
                conn.acknowledge_received_data(ev.flow_controlled_length, ev.stream_id)
            elif isinstance(ev, h2.events.StreamEnded):
                ended = True
        out = conn.data_to_send()
        if out:
            sock.sendall(out)
    sock.close()

    conn_names = [k for k, _ in resp_headers if k.lower() == "connection"]
    print(f"HTTP/2 status={status} bytes={len(got_data)} connection_headers={conn_names}")
    ok = status == 207 and not conn_names
    print("H2 CHECK", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
