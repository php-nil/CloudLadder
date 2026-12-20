"""Windows 常见文件操作在 SMB 网关（gateways/smb，原 smb-oracle）上的回放语料。

每条 `case_*` 函数用 impacket 的 SMB2 客户端发出真实的 SMB2 请求序列（等价于
Windows 资源管理器 / Office 的对应操作），由 gateways/smb 的 SMB 网关翻译到
cld-server 的公开 HTTP 契约，再用 WebDAV 读回服务端真实状态做断言。

用例只依赖 Ctx（runner 注入）与公开的 HTTP 契约，不触碰服务端内部实现。
"""

from __future__ import annotations

from impacket import smb
from impacket import nt_errors, smb3structs
from impacket import smb3structs as smb2
from impacket.smb3structs import FILE_RENAME_INFORMATION_TYPE_2, SMB2_LOCK_ELEMENT

SHARE = "share"

# 访问掩码 / 共享模式 / 创建处置 / 属性（MS-SMB2 2.2.13.1 / MS-FSCC）
FILE_READ_DATA = 0x00000001
FILE_WRITE_DATA = 0x00000002
FILE_READ_ATTRIBUTES = 0x00000080
FILE_WRITE_ATTRIBUTES = 0x00000100
DELETE_ACCESS = 0x00010000
SYNCHRONIZE = 0x00100000
GENERIC_READ = 0x80000000
GENERIC_WRITE = 0x40000000
GENERIC_ALL = 0x10000000

SHARE_READ = 0x1
SHARE_WRITE = 0x2
SHARE_DELETE = 0x4

FILE_DIRECTORY_FILE = 0x1
FILE_NON_DIRECTORY_FILE = 0x40

FILE_OPEN = 1
FILE_CREATE = 2
FILE_OPEN_IF = 3
FILE_OVERWRITE = 4
FILE_OVERWRITE_IF = 5

ATTR_READONLY = 0x1
ATTR_HIDDEN = 0x2
ATTR_SYSTEM = 0x4
ATTR_ARCHIVE = 0x20

from impacket.smbconnection import SessionError


# ---------------------------------------------------------------------------
# 通用 SMB 操作辅助
# ---------------------------------------------------------------------------

def expect_error(fn, code: int, label: str = ""):
    try:
        fn()
    except SessionError as e:
        got = e.getErrorCode() if hasattr(e, "getErrorCode") else e.get_error_code()
        assert got == code, f"{label}: 期望错误 {code:#x}，实际 {got:#x}"
        return
    raise AssertionError(f"{label}: 期望错误 {code:#x}，但调用成功了")


def read_all(conn, tid, fid, size: int, chunk: int = 65536) -> bytes:
    out = bytearray()
    while len(out) < size:
        data = conn.readFile(tid, fid, len(out), min(chunk, size - len(out)))
        if not data:
            break
        out += data
    return bytes(out)


def write_all(conn, tid, fid, data: bytes, offset: int = 0, chunk: int = 65536):
    pos = 0
    while pos < len(data):
        part = data[pos : pos + chunk]
        conn.writeFile(tid, fid, part, offset + pos)
        pos += len(part)


def list_names(conn, pattern_path: str) -> list[str]:
    return sorted(f.get_longname() for f in conn.listPath(SHARE, pattern_path))


def open_rw(conn, tid, path, share=SHARE_READ | SHARE_WRITE | SHARE_DELETE):
    return conn.openFile(
        tid,
        path,
        desiredAccess=GENERIC_READ | GENERIC_WRITE,
        shareMode=share,
        creationOption=FILE_NON_DIRECTORY_FILE,
        creationDisposition=FILE_OPEN,
    )


def create_file(conn, tid, path, access=GENERIC_READ | GENERIC_WRITE, share=0, attrs=ATTR_ARCHIVE):
    return conn.createFile(
        tid,
        path,
        desiredAccess=access,
        shareMode=share,
        creationOption=FILE_NON_DIRECTORY_FILE,
        creationDisposition=FILE_CREATE,
        fileAttributes=attrs,
    )


def raw_rename(conn, tid, fid, new_path: str, replace: bool):
    req = FILE_RENAME_INFORMATION_TYPE_2()
    req["ReplaceIfExists"] = 1 if replace else 0
    req["RootDirectory"] = b"\x00" * 8
    req["FileName"] = new_path.encode("utf-16le")
    req["FileNameLength"] = len(req["FileName"])
    conn.setInfo(tid, fid, smb2.SMB2_FILE_RENAME_INFO, req)


def set_delete_pending(conn, tid, fid, pending: bool = True):
    conn.setInfo(tid, fid, smb2.SMB2_FILE_DISPOSITION_INFO, b"\x01" if pending else b"\x00")


def lock_element(offset: int, length: int, flags: int) -> SMB2_LOCK_ELEMENT:
    e = SMB2_LOCK_ELEMENT()
    e["Offset"] = offset
    e["Length"] = length
    e["Flags"] = flags
    e["Reserved"] = 0
    return e


def smb_lock(conn, tid, fid, elements):
    """发送 SMB2 LOCK。

    绕开 impacket 0.13 `SMB3.lock` 的序列化 bug（它用 str(element) 拼 Locks，
    发出的是 ASCII hex 文本而不是 24 字节二进制锁项），这里直接按原始字节组包。
    """
    from impacket.smbconnection import SessionError as PublicSessionError

    s3 = conn._SMBConnection
    packet = s3.SMB_PACKET()
    packet["Command"] = smb2.SMB2_LOCK
    packet["TreeID"] = tid
    body = smb2.SMB2Lock()
    body["FileID"] = fid
    body["LockCount"] = len(elements)
    body["LockSequence"] = 0
    body["Locks"] = b"".join(e.getData() for e in elements)
    packet["Data"] = body
    ans = s3.recvSMB(s3.sendSMB(packet))
    try:
        ans.isValidAnswer(nt_errors.STATUS_SUCCESS)
    except Exception as e:  # smb3.SessionError
        code = e.get_error_code() if hasattr(e, "get_error_code") else e.getErrorCode()
        raise PublicSessionError(code, None) from None
    return True


# ---------------------------------------------------------------------------
# 用例：Office 打开 → 原地保存 → 另存为
# ---------------------------------------------------------------------------

def case_office_open_save(ctx):
    p = ctx.p("report.docx")
    original = b"ORIGINAL-CONTENT-" * 300  # 5100 字节
    ctx.dav.put(p, original)

    conn = ctx.connect()
    tid = conn.connectTree(SHARE)
    fid = open_rw(conn, tid, p, SHARE_READ | SHARE_WRITE)
    got = read_all(conn, tid, fid, len(original))
    assert got == original, "Office 打开后读回的内容应与服务端一致"
    edited = b"SAVED!" + original[6:]
    conn.writeFile(tid, fid, edited[:6], 0)
    conn.closeFile(tid, fid)

    assert ctx.dav.get(p) == edited, "关闭后服务端内容应反映原地保存"
    ctx.expect_gap("G-PARTIAL-WRITE")

    newp = ctx.p("report-saved-as.docx")
    fid = create_file(conn, tid, newp, access=GENERIC_WRITE)
    write_all(conn, tid, fid, edited)
    conn.closeFile(tid, fid)
    assert ctx.dav.get(newp) == edited, "另存为的新文件应落到服务端"


# ---------------------------------------------------------------------------
# 用例：Word 的 ~$ 锁文件（只读/隐藏/系统属性 + 删除）
# ---------------------------------------------------------------------------

def case_office_lock_file(ctx):
    p = ctx.p("~$report.docx")
    conn = ctx.connect()
    tid = conn.connectTree(SHARE)
    fid = create_file(
        conn, tid, p,
        access=GENERIC_READ | GENERIC_WRITE,
        share=0,
        attrs=ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE,
    )
    conn.writeFile(tid, fid, b"admin", 0)
    conn.closeFile(tid, fid)

    assert ctx.dav.get(p) == b"admin", "~$ 锁文件内容应可见"
    ctx.expect_gap("G-SET-ATTR")

    conn.deleteFile(SHARE, p)
    assert ctx.dav.stat(p) is None, "deleteFile（FILE_DELETE_ON_CLOSE）关闭后文件应被删除"


# ---------------------------------------------------------------------------
# 用例：重命名遇到同名目标（覆盖 / 不覆盖）与同路径多句柄
# ---------------------------------------------------------------------------

def case_rename_conflict(ctx):
    a, b, c = ctx.p("a.txt"), ctx.p("b.txt"), ctx.p("c.txt")
    ctx.dav.put(a, b"AAA")
    ctx.dav.put(b, b"BBB")
    ctx.dav.put(c, b"CCC")

    conn = ctx.connect()
    tid = conn.connectTree(SHARE)

    # 1) 资源管理器覆盖式重命名（ReplaceIfExists=1）
    conn.rename(SHARE, a, b)
    assert ctx.dav.stat(a) is None and ctx.dav.get(b) == b"AAA", "覆盖式重命名应替换目标内容"

    # 2) ReplaceIfExists=0 遇到已存在目标 → 冲突且目标不变
    fid = open_rw(conn, tid, c)
    expect_error(lambda: raw_rename(conn, tid, fid, b, replace=False), nt_errors.STATUS_OBJECT_NAME_COLLISION, "重命名不覆盖")
    conn.closeFile(tid, fid)
    assert ctx.dav.get(b) == b"AAA" and ctx.dav.get(c) == b"CCC", "冲突失败后源和目标都应保持原样"

    # 3) 同一文件被两个客户端同时打开时重命名：另一个句柄跟随到新路径
    #    （用两个连接，避免 impacket 客户端自身的 GlobalFileTable 同路径冲突）
    c1 = ctx.connect()
    t1 = c1.connectTree(SHARE)
    f1 = open_rw(c1, t1, c)
    c2 = ctx.connect()
    t2 = c2.connectTree(SHARE)
    f2 = open_rw(c2, t2, c)
    newc = ctx.p("c-renamed.txt")
    raw_rename(c1, t1, f1, newc, replace=True)
    c2.closeFile(t2, f2)
    c1.closeFile(t1, f1)
    assert ctx.dav.stat(c) is None and ctx.dav.get(newc) == b"CCC", "重命名后应只有新路径"
    ctx.expect_gap("G-RENAME-HANDLE")


# ---------------------------------------------------------------------------
# 用例：资源管理器拖拽复制（读源 → 写目标）
# ---------------------------------------------------------------------------

def case_explorer_drag_copy(ctx):
    src, dst = ctx.p("source.bin"), ctx.p("copied.bin")
    payload = bytes((i * 31 + 7) % 256 for i in range(20000))
    ctx.dav.put(src, payload)

    conn = ctx.connect()
    tid = conn.connectTree(SHARE)
    fsrc = conn.openFile(tid, src, desiredAccess=GENERIC_READ, shareMode=SHARE_READ,
                         creationOption=FILE_NON_DIRECTORY_FILE, creationDisposition=FILE_OPEN)
    fdst = create_file(conn, tid, dst, access=GENERIC_WRITE)

    copied = bytearray()
    offset = 0
    while offset < len(payload):
        chunk = conn.readFile(tid, fsrc, offset, 8192)
        assert chunk, "读源文件不应提前结束"
        conn.writeFile(tid, fdst, chunk, offset)
        copied += chunk
        offset += len(chunk)
    conn.closeFile(tid, fdst)
    conn.closeFile(tid, fsrc)

    assert bytes(copied) == payload and ctx.dav.get(dst) == payload, "复制出的目标文件内容应与源一致"
    assert ctx.dav.get(src) == payload, "复制不应改动源文件"
    ctx.expect_gap("G-PARTIAL-WRITE")


# ---------------------------------------------------------------------------
# 用例：打开句柄 + delete-pending（Word 重新保存时的典型删除）
# ---------------------------------------------------------------------------

def case_delete_pending(ctx):
    p = ctx.p("doc.txt")
    ctx.dav.put(p, b"DOC")

    c1 = ctx.connect()
    t1 = c1.connectTree(SHARE)
    f1 = c1.openFile(t1, p, desiredAccess=DELETE_ACCESS | SYNCHRONIZE | FILE_READ_ATTRIBUTES,
                     shareMode=SHARE_READ | SHARE_WRITE,
                     creationOption=FILE_NON_DIRECTORY_FILE, creationDisposition=FILE_OPEN)
    set_delete_pending(c1, t1, f1, True)
    assert ctx.dav.get(p) == b"DOC", "delete-pending 在句柄关闭前不应真正删除"

    c2 = ctx.connect()
    t2 = c2.connectTree(SHARE)
    expect_error(
        lambda: c2.openFile(t2, p, desiredAccess=GENERIC_READ, shareMode=SHARE_READ | SHARE_WRITE | SHARE_DELETE,
                            creationOption=FILE_NON_DIRECTORY_FILE, creationDisposition=FILE_OPEN),
        nt_errors.STATUS_DELETE_PENDING,
        "delete-pending 期间其他打开",
    )
    c2.close()
    ctx.expect_gap("G-OPEN-SHARE")

    c1.closeFile(t1, f1)
    assert ctx.dav.stat(p) is None, "最后一个句柄关闭后应执行删除"


# ---------------------------------------------------------------------------
# 用例：只读/隐藏属性与时间戳（设置成功但无法持久化）+ 截断（可翻译）
# ---------------------------------------------------------------------------

def case_attrs_times_and_truncate(ctx):
    p = ctx.p("attrs.txt")
    ctx.dav.put(p, b"0123456789" * 10)

    conn = ctx.connect()
    tid = conn.connectTree(SHARE)
    fid = open_rw(conn, tid, p, SHARE_READ | SHARE_WRITE | SHARE_DELETE)
    import struct
    basic = struct.pack("<qqqqI", 0, 0, 0, 0, ATTR_READONLY | ATTR_HIDDEN | ATTR_ARCHIVE)
    conn.setInfo(tid, fid, smb2.SMB2_FILE_BASIC_INFO, basic)
    ctx.expect_gap("G-SET-ATTR")

    raw = conn.queryInfo(tid, fid, smb2.SMB2_FILE_BASIC_INFO)
    attrs = struct.unpack_from("<I", raw, 32)[0]
    assert attrs == (smb.ATTR_NORMAL | smb.ATTR_ARCHIVE), f"只读/隐藏属性不应被持久化（实际 {attrs:#x}）"

    # FILE_END_OF_FILE_INFO 截断：可完整翻译
    conn.setInfo(tid, fid, smb2.SMB2_FILE_END_OF_FILE_INFO, struct.pack("<q", 10))
    conn.closeFile(tid, fid)
    assert ctx.dav.get(p) == b"0123456789", "截断后服务端应只剩前 10 字节"


# ---------------------------------------------------------------------------
# 用例：大文件分段写入 + 局部覆盖写
# ---------------------------------------------------------------------------

def case_large_file_chunked_write(ctx):
    p = ctx.p("big.bin")
    payload = bytes((i * 131 + i // 251) % 256 for i in range(2 * 1024 * 1024))
    conn = ctx.connect()
    tid = conn.connectTree(SHARE)
    fid = create_file(conn, tid, p, access=GENERIC_WRITE)
    write_all(conn, tid, fid, payload, chunk=65536)
    conn.closeFile(tid, fid)
    assert ctx.dav.get(p) == payload, "2MiB 分块写入后内容应完整"
    ctx.expect_gap("G-PARTIAL-WRITE")

    # 打开 → 局部覆盖写 4 字节 → 关闭：整个文件被重新 PUT（oracle 的降级方式）
    fid = open_rw(conn, tid, p)
    conn.writeFile(tid, fid, b"PATCH", 1000)
    conn.closeFile(tid, fid)
    patched = payload[:1000] + b"PATCH" + payload[1005:]
    assert ctx.dav.get(p) == patched, "局部覆盖写后内容应正确"


# ---------------------------------------------------------------------------
# 用例：两个客户端共享模式冲突（进程内打开表仲裁）
# ---------------------------------------------------------------------------

def case_two_clients_share_modes(ctx):
    p = ctx.p("shared.txt")
    ctx.dav.put(p, b"SHARED-BODY")

    c1 = ctx.connect()
    t1 = c1.connectTree(SHARE)
    f1 = c1.openFile(t1, p, desiredAccess=GENERIC_READ, shareMode=SHARE_READ,
                     creationOption=FILE_NON_DIRECTORY_FILE, creationDisposition=FILE_OPEN)

    c2 = ctx.connect()
    t2 = c2.connectTree(SHARE)
    expect_error(
        lambda: c2.openFile(t2, p, desiredAccess=GENERIC_WRITE, shareMode=SHARE_READ | SHARE_WRITE,
                            creationOption=FILE_NON_DIRECTORY_FILE, creationDisposition=FILE_OPEN),
        nt_errors.STATUS_SHARING_VIOLATION,
        "第一个句柄只共享读时第二个写打开",
    )
    ctx.expect_gap("G-OPEN-SHARE")

    f2 = c2.openFile(t2, p, desiredAccess=GENERIC_READ, shareMode=SHARE_READ,
                     creationOption=FILE_NON_DIRECTORY_FILE, creationDisposition=FILE_OPEN)
    assert read_all(c2, t2, f2, 11) == b"SHARED-BODY", "共享读应允许并发读取"
    c2.closeFile(t2, f2)
    c2.close()

    c1.closeFile(t1, f1)
    c3 = ctx.connect()
    t3 = c3.connectTree(SHARE)
    f3 = c3.openFile(t3, p, desiredAccess=GENERIC_WRITE, shareMode=SHARE_READ | SHARE_WRITE,
                     creationOption=FILE_NON_DIRECTORY_FILE, creationDisposition=FILE_OPEN)
    c3.writeFile(t3, f3, b"NEW!", 0)
    c3.closeFile(t3, f3)
    assert ctx.dav.get(p) == b"NEW!ED-BODY", "首个句柄释放后写打开应能成功"


# ---------------------------------------------------------------------------
# 用例：目录枚举通配符（*.txt）与子目录
# ---------------------------------------------------------------------------

def case_directory_enum_pattern(ctx):
    d = ctx.p("docs")
    ctx.dav.mkcol(d)
    for name, body in (("a.txt", b"a"), ("b.log", b"b"), ("c.txt", b"c")):
        ctx.dav.put(f"{d}/{name}", body)
    ctx.dav.mkcol(f"{d}/sub")

    conn = ctx.connect()
    tid = conn.connectTree(SHARE)

    txt = list_names(conn, f"{d}/*.txt")
    assert txt == ["a.txt", "c.txt"], f"通配过滤结果不对：{txt}"
    ctx.expect_gap("G-DIR-PATTERN")

    all_items = {f.get_longname(): bool(f.is_directory()) for f in conn.listPath(SHARE, f"{d}/*")}
    assert all_items == {"a.txt": False, "b.log": False, "c.txt": False, "sub": True}, f"全量枚举不对：{all_items}"
    conn.disconnectTree(tid)


# ---------------------------------------------------------------------------
# 用例：字节范围锁（独占冲突 / 解锁后可加锁）
# ---------------------------------------------------------------------------

def case_byte_range_locks(ctx):
    p = ctx.p("lock.bin")
    ctx.dav.put(p, b"0123456789")

    c1 = ctx.connect()
    t1 = c1.connectTree(SHARE)
    f1 = open_rw(c1, t1, p)
    smb_lock(c1, t1, f1, [lock_element(0, 4, smb2.SMB2_LOCKFLAG_EXCLUSIVE_LOCK)])

    c2 = ctx.connect()
    t2 = c2.connectTree(SHARE)
    f2 = open_rw(c2, t2, p)
    expect_error(
        lambda: smb_lock(c2, t2, f2, [lock_element(2, 4, smb2.SMB2_LOCKFLAG_SHARED_LOCK)]),
        nt_errors.STATUS_LOCK_NOT_GRANTED,
        "重叠范围加锁",
    )
    ctx.expect_gap("G-LOCK-LOCAL")
    # 不重叠的范围可以加锁
    smb_lock(c2, t2, f2, [lock_element(4, 2, smb2.SMB2_LOCKFLAG_EXCLUSIVE_LOCK)])
    smb_lock(c2, t2, f2, [lock_element(4, 2, smb2.SMB2_LOCKFLAG_UNLOCK)])

    # 解锁不存在的范围 → RANGE_NOT_LOCKED
    expect_error(
        lambda: smb_lock(c2, t2, f2, [lock_element(50, 2, smb2.SMB2_LOCKFLAG_UNLOCK)]),
        nt_errors.STATUS_RANGE_NOT_LOCKED,
        "解锁未持有的范围",
    )

    smb_lock(c1, t1, f1, [lock_element(0, 4, smb2.SMB2_LOCKFLAG_UNLOCK)])
    smb_lock(c2, t2, f2, [lock_element(2, 4, smb2.SMB2_LOCKFLAG_SHARED_LOCK)])
    c2.closeFile(t2, f2)
    c1.closeFile(t1, f1)


# ---------------------------------------------------------------------------
# 用例：新建目录、删除非空目录（被拒）、清空后删除
# ---------------------------------------------------------------------------

def case_mkdir_rmdir(ctx):
    d = ctx.p("newdir")
    conn = ctx.connect()
    conn.createDirectory(SHARE, d)
    assert ctx.dav.stat(d).is_dir is True, "createDirectory 后服务端应有目录"

    f = ctx.p("newdir/inner.txt")
    ctx.dav.put(f, b"inner")

    expect_error(lambda: conn.deleteDirectory(SHARE, d), nt_errors.STATUS_DIRECTORY_NOT_EMPTY, "删除非空目录")
    assert ctx.dav.stat(f) is not None, "删除失败后目录内容应原样保留"

    conn.deleteFile(SHARE, f)
    conn.deleteDirectory(SHARE, d)
    assert ctx.dav.stat(d) is None, "清空后删除目录应成功"


# ---------------------------------------------------------------------------
# 用例：NTFS 备用数据流（ADS）被拒绝并记缺口
# ---------------------------------------------------------------------------

def case_ads_denied(ctx):
    p = ctx.p("plain.txt")
    ctx.dav.put(p, b"PLAIN")

    conn = ctx.connect()
    tid = conn.connectTree(SHARE)
    expect_error(
        lambda: conn.openFile(tid, p + ":Zone.Identifier", desiredAccess=GENERIC_READ,
                              shareMode=SHARE_READ,
                              creationOption=FILE_NON_DIRECTORY_FILE, creationDisposition=FILE_OPEN),
        nt_errors.STATUS_OBJECT_NAME_NOT_FOUND,
        "打开 ADS 流",
    )
    ctx.expect_gap("G-ADS")
    assert ctx.dav.get(p) == b"PLAIN", "ADS 请求不应破坏宿主文件"


CASES = [
    ("office_open_save", case_office_open_save),
    ("office_lock_file", case_office_lock_file),
    ("rename_conflict", case_rename_conflict),
    ("explorer_drag_copy", case_explorer_drag_copy),
    ("delete_pending", case_delete_pending),
    ("attrs_times_and_truncate", case_attrs_times_and_truncate),
    ("large_file_chunked_write", case_large_file_chunked_write),
    ("two_clients_share_modes", case_two_clients_share_modes),
    ("directory_enum_pattern", case_directory_enum_pattern),
    ("byte_range_locks", case_byte_range_locks),
    ("mkdir_rmdir", case_mkdir_rmdir),
    ("ads_denied", case_ads_denied),
]
