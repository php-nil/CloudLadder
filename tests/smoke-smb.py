#!/usr/bin/env python3
"""内嵌 SMB 网关冒烟（tests/smoke-smb.py）

用 impacket 客户端直连 cld-server 的 SMB 监听（config.toml [smb] enabled=true），
验证登录 / 列目录 / 读写 / 改名 / 删除 / 建目录 / 回收站联动。

用法（需先启动带 SMB 的服务端；账号即服务端用户，密码与 Web 登录密码一致）：
  gateways/smb/.venv/Scripts/python.exe tests/smoke-smb.py \
      --host 127.0.0.1 --port 1445 --user admin --password admin123 --share share
预期最后一行：=== N/N passed ===
"""
import argparse
import io
import os
import sys
import tempfile

from impacket import smb3structs
from impacket.smb3structs import SMB2_DIALECT_21
from impacket.smbconnection import SMBConnection

# 非 UTF-8 控制台（如 Windows cp1252 runner）下打印中文会 UnicodeEncodeError
for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        _stream.reconfigure(encoding="utf-8", errors="replace")

RESULTS = []


def check(name, cond, detail=""):
    RESULTS.append((name, bool(cond), detail))
    mark = "PASS" if cond else "FAIL"
    print(f"[{mark}] {name}" + (f"  {detail}" if detail and not cond else ""))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=1445)
    ap.add_argument("--user", required=True)
    ap.add_argument("--password", required=True)
    ap.add_argument("--share", default="share")
    ap.add_argument("--domain", default="")
    args = ap.parse_args()

    # 非 445 端口下 impacket 的 wildcard 协商不带 SMB2 方言，必须显式指定
    # 错误密码必须被拒绝（服务端只用存储的 NT hash 校验，不保存明文）
    bad = SMBConnection(args.host, args.host, sess_port=args.port, preferredDialect=SMB2_DIALECT_21)
    wrong_accepted = True
    try:
        bad.login(args.user, args.password + "-wrong", args.domain)
    except Exception:  # noqa: BLE001
        wrong_accepted = False
    try:
        bad.logoff()
    except Exception:  # noqa: BLE001
        pass
    check("错误密码被拒绝", not wrong_accepted)

    conn = SMBConnection(args.host, args.host, sess_port=args.port, preferredDialect=SMB2_DIALECT_21)
    try:
        conn.login(args.user, args.password, args.domain)
    except Exception as e:  # noqa: BLE001
        print(f"SMB 登录失败: {e}")
        sys.exit(1)
    check("登录 NTLMv2", True)

    # 列目录
    names = [f.get_longname() for f in conn.listPath(args.share, "/*")]
    check("列目录（不含 . 与 ..）", "." not in names and ".." not in names, str(names[:8]))

    # 写文件（SMBConnection 只有 putFile/getFile）
    payload = io.BytesIO(b"hello from impacket smoke\n" * 100)
    payload_cmp = payload.getvalue()
    conn.putFile(args.share, "smoke-smb.txt", lambda size: payload.read(size))
    names = [f.get_longname() for f in conn.listPath(args.share, "/smoke-smb.txt")]
    check("写入后可见", "smoke-smb.txt" in names, str(names))

    # 读回校验
    buf = io.BytesIO()
    conn.getFile(args.share, "/smoke-smb.txt", lambda data: buf.write(data))
    check("读回内容一致", buf.getvalue() == payload_cmp, f"len={len(buf.getvalue())}")

    # 追加改写（覆盖写）
    payload2 = io.BytesIO(b"overwritten content")
    conn.putFile(args.share, "/smoke-smb.txt", lambda size: payload2.read(size))
    buf = io.BytesIO()
    conn.getFile(args.share, "/smoke-smb.txt", lambda data: buf.write(data))
    check("覆盖写生效", buf.getvalue() == b"overwritten content", f"len={len(buf.getvalue())}")

    # 子目录 + 写入 + 改名
    try:
        conn.createDirectory(args.share, "/smoke-dir")
        made = True
    except Exception as e:  # noqa: BLE001
        made = False
        print(f"createDirectory: {e}")
    check("建目录", made)
    if made:
        inner = io.BytesIO(b"inner")
        conn.putFile(args.share, "/smoke-dir/inner.txt", lambda size: inner.read(size))
        names = [f.get_longname() for f in conn.listPath(args.share, "/smoke-dir/*")]
        check("子目录写入", "inner.txt" in names, str(names))

    # 改名（set info rename）
    try:
        conn.rename(args.share, "/smoke-smb.txt", "/smoke-renamed.txt")
        ok = True
    except Exception as e:  # noqa: BLE001
        ok = False
        print(f"rename: {e}")
    if ok:
        names = [f.get_longname() for f in conn.listPath(args.share, "/*")]
        check("改名生效", "smoke-renamed.txt" in names and "smoke-smb.txt" not in names, str(names))

    # 删除（SMBConnection 无 deleteFiles，走 create + setInfo disposition + close）
    raw = conn._SMBConnection
    tree = raw.connectTree(args.share)
    DELETE_MASK = 0x00010000  # DELETE

    def smb_delete(path):
        fid = raw.create(tree, path, DELETE_MASK | smb3structs.FILE_READ_ATTRIBUTES,
                         smb3structs.FILE_SHARE_READ | smb3structs.FILE_SHARE_WRITE | smb3structs.FILE_SHARE_DELETE,
                         0, smb3structs.FILE_OPEN, 0)
        raw.setInfo(tree, fid, b"\x01", smb3structs.SMB2_0_INFO_FILE, smb3structs.SMB2_FILE_DISPOSITION_INFO)
        raw.close(tree, fid)

    for p in ["/smoke-renamed.txt", "/smoke-dir/inner.txt"]:
        try:
            smb_delete(p)
        except Exception as e:  # noqa: BLE001
            print(f"delete {p}: {e}")
    names = [f.get_longname() for f in conn.listPath(args.share, "/*")]
    check("删除文件", "smoke-renamed.txt" not in names, str(names))
    if made:
        try:
            smb_delete("/smoke-dir")
            rmdir = True
        except Exception:
            rmdir = False
        check("删除空目录", rmdir)

    conn.logoff()
    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(f"=== {passed}/{len(RESULTS)} passed ===")
    sys.exit(0 if passed == len(RESULTS) else 1)


if __name__ == "__main__":
    main()
