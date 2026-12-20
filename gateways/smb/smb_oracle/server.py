"""SMB2 → HTTP 翻译层（SMB 网关核心，gateways/smb）。

基于 impacket 的 SMBSERVER 骨架：NEGOTIATE / SESSION_SETUP(NTLMv2) / TREE_CONNECT
等传输与会话命令沿用 impacket；所有文件语义命令被 hook 成对 cld-server 公开
HTTP 契约（WebDAV + 既有端点）的调用。翻译不了的地方调用 GapLog 记缺口，不偷偷
假装支持（strict 模式下直接返回错误）。

本组件已冻结为测试 oracle；产品化的零安装 SMB 访问由服务端内嵌网关
server/src/smb/ 提供。
"""

from __future__ import annotations

import configparser
import fnmatch
import logging
import os
import struct
import tempfile
import threading
import time

from impacket import ntlm, smb
from impacket import smb3structs as smb2
from impacket.nt_errors import (
    STATUS_ACCESS_DENIED,
    STATUS_DELETE_PENDING,
    STATUS_DIRECTORY_NOT_EMPTY,
    STATUS_DISK_FULL,
    STATUS_END_OF_FILE,
    STATUS_FILE_IS_A_DIRECTORY,
    STATUS_INVALID_DEVICE_REQUEST,
    STATUS_INVALID_HANDLE,
    STATUS_INVALID_INFO_CLASS,
    STATUS_INVALID_PARAMETER,
    STATUS_LOCK_NOT_GRANTED,
    STATUS_NOT_A_DIRECTORY,
    STATUS_NOT_SUPPORTED,
    STATUS_NO_MORE_FILES,
    STATUS_NO_SUCH_FILE,
    STATUS_OBJECT_NAME_COLLISION,
    STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_OBJECT_PATH_NOT_FOUND,
    STATUS_OBJECT_PATH_SYNTAX_BAD,
    STATUS_RANGE_NOT_LOCKED,
    STATUS_SHARING_VIOLATION,
    STATUS_SUCCESS,
)
from impacket.smbserver import SMBSERVER, STATUS_SMB_BAD_TID

from . import info
from .dav import DAVError, Entry, WebDavClient, normalize_rel
from .gaps import GapLog

LOG = logging.getLogger("smb_oracle")

# 访问掩码位（MS-SMB2 2.2.13.1）
FILE_READ_DATA = 0x00000001
FILE_WRITE_DATA = 0x00000002
FILE_APPEND_DATA = 0x00000004
FILE_WRITE_ATTRIBUTES = 0x00000100
DELETE_ACCESS = 0x00010000
SYNCHRONIZE = 0x00100000
GENERIC_ALL = 0x10000000
GENERIC_WRITE = 0x40000000
GENERIC_READ = 0x80000000

READ_MASK = FILE_READ_DATA | GENERIC_READ | GENERIC_ALL
WRITE_MASK = FILE_WRITE_DATA | FILE_APPEND_DATA | GENERIC_WRITE | GENERIC_ALL

FILE_OPENED = 1
FILE_CREATED = 2
FILE_OVERWRITTEN = 3
FILE_SUPERSEDED = 0

ALL_FF = b"\xff" * 16


def _base_name(path: str) -> str:
    return path.rsplit("/", 1)[-1] if path else ""


def _parent_of(path: str) -> str:
    return path.rsplit("/", 1)[0] if "/" in path else ""


class OpenRecord:
    __slots__ = (
        "fid", "owner_conn", "tree_id", "path", "name", "is_dir", "desired_access",
        "share_access", "attributes", "writable", "delete_pending", "spool_path",
        "spool_fh", "dirty", "size", "mtime", "etag", "created", "enum_entries",
        "enum_pos", "enum_pattern", "enum_started", "locks",
    )

    def __init__(self, **kw):
        for k in self.__slots__:
            setattr(self, k, kw.get(k))


class OpenRegistry:
    """进程内打开表：共享模式冲突、删除阻止、字节范围锁都只能在这里仲裁。

    这是缺口 G-OPEN-SHARE / G-LOCK-LOCAL 的体现——服务端没有这些状态。
    """

    def __init__(self):
        self._lock = threading.Lock()
        self._records: dict[int, OpenRecord] = {}

    def add(self, rec: OpenRecord):
        with self._lock:
            self._records[id(rec)] = rec

    def remove(self, rec: OpenRecord):
        with self._lock:
            self._records.pop(id(rec), None)

    def all(self) -> list[OpenRecord]:
        with self._lock:
            return list(self._records.values())

    def find_by_path(self, path: str) -> list[OpenRecord]:
        key = path.casefold()
        with self._lock:
            return [r for r in self._records.values() if r.path.casefold() == key]

    def share_conflict(self, path: str, desired_access: int, share_access: int) -> bool:
        key = path.casefold()
        with self._lock:
            recs = [r for r in self._records.values() if r.path.casefold() == key]
        for r in recs:
            if r.delete_pending:
                return True
            if (r.desired_access & READ_MASK) and not (share_access & smb2.FILE_SHARE_READ):
                return True
            if (r.desired_access & WRITE_MASK) and not (share_access & smb2.FILE_SHARE_WRITE):
                return True
            if (r.desired_access & DELETE_ACCESS) and not (share_access & smb2.FILE_SHARE_DELETE):
                return True
            if (desired_access & READ_MASK) and not (r.share_access & smb2.FILE_SHARE_READ):
                return True
            if (desired_access & WRITE_MASK) and not (r.share_access & smb2.FILE_SHARE_WRITE):
                return True
            if (desired_access & DELETE_ACCESS) and not (r.share_access & smb2.FILE_SHARE_DELETE):
                return True
        return False

    def delete_pending(self, path: str) -> bool:
        key = path.casefold()
        with self._lock:
            return any(r.path.casefold() == key and r.delete_pending for r in self._records.values())

    def lock_conflict(self, rec: OpenRecord, offset: int, length: int, exclusive: bool) -> bool:
        def overlaps(a_off, a_len, b_off, b_len):
            a_end = a_off + (a_len or (1 << 63))
            b_end = b_off + (b_len or (1 << 63))
            return a_off < b_end and b_off < a_end

        with self._lock:
            recs = list(self._records.values())
        for r in recs:
            if r.is_dir or r.path.casefold() != rec.path.casefold():
                continue
            for (o, ln, ex) in r.locks:
                if overlaps(offset, length, o, ln):
                    if r is rec and ex == exclusive:
                        continue
                    if ex or exclusive:
                        return True
        return False


def _parse_create_contexts(data: bytes) -> list[str]:
    names: list[str] = []
    off = 0
    while off + 16 <= len(data) and len(names) < 8:
        try:
            nxt, name_off, name_len, _res, data_off, data_len = struct.unpack_from("<IHHHHI", data, off)
        except struct.error:
            break
        try:
            nm = data[off + name_off : off + name_off + name_len].decode("utf-16le")
        except Exception:
            nm = "?"
        names.append(nm)
        if nxt == 0 or nxt < 16:
            break
        off += nxt
    return names


class OracleSMBServer(SMBSERVER):
    def __init__(self, server_address, config_parser=None, *, dav: WebDavClient, gaps: GapLog,
                 share_name: str = "share", ipv6: bool = False):
        self.dav = dav
        self.gaps = gaps
        self.share_name = share_name
        self.registry = OpenRegistry()
        self._spool_dir = tempfile.mkdtemp(prefix="smb-oracle-")
        self._orig_handlers = {}
        super().__init__(server_address, config_parser=config_parser, ipv6=ipv6)
        self._install_hooks()

    # -- 基础设施 ---------------------------------------------------------
    def _install_hooks(self):
        hooks = {
            smb2.SMB2_CREATE: self._h_create,
            smb2.SMB2_CLOSE: self._h_close,
            smb2.SMB2_FLUSH: self._h_flush,
            smb2.SMB2_READ: self._h_read,
            smb2.SMB2_WRITE: self._h_write,
            smb2.SMB2_QUERY_DIRECTORY: self._h_query_directory,
            smb2.SMB2_QUERY_INFO: self._h_query_info,
            smb2.SMB2_SET_INFO: self._h_set_info,
            smb2.SMB2_LOCK: self._h_lock,
            smb2.SMB2_CHANGE_NOTIFY: self._h_change_notify,
            smb2.SMB2_TREE_DISCONNECT: self._h_tree_disconnect,
        }
        for cmd, fn in hooks.items():
            self._orig_handlers[cmd] = self.hookSmb2Command(cmd, fn)

    def removeConnection(self, name):
        self._cleanup_conn(name)
        super().removeConnection(name)

    def _cleanup_conn(self, conn_name):
        for rec in self.registry.all():
            if rec.owner_conn == conn_name:
                self._drop_record(rec)

    def _drop_record(self, rec: OpenRecord):
        if rec.spool_fh is not None:
            try:
                rec.spool_fh.close()
            except OSError:
                pass
            rec.spool_fh = None
        if rec.spool_path:
            try:
                os.unlink(rec.spool_path)
            except OSError:
                pass
            rec.spool_path = ""
        self.registry.remove(rec)

    def _register_record(self, connData, rec: OpenRecord):
        connData["OpenedFiles"][rec.fid] = rec
        self.registry.add(rec)

    def _resolve_fid(self, connData, raw_fid: bytes) -> bytes:
        if raw_fid == ALL_FF:
            create_resp = connData.get("LastRequest", {}).get("SMB2_CREATE")
            if create_resp is not None:
                fid = create_resp["FileID"]
                return fid.getData() if hasattr(fid, "getData") else bytes(fid)
        return raw_fid

    def _lookup(self, connData, raw_fid: bytes):
        fid = self._resolve_fid(connData, raw_fid)
        return connData["OpenedFiles"].get(fid)

    def _smb_status_for(self, e: DAVError) -> int:
        st, code = e.status, e.code
        if st in (401, 403):
            return STATUS_ACCESS_DENIED
        if st == 404:
            return STATUS_OBJECT_PATH_NOT_FOUND if "parent" in (e.message or "") else STATUS_OBJECT_NAME_NOT_FOUND
        if st == 405:
            if code == "already-exists":
                return STATUS_OBJECT_NAME_COLLISION
            return STATUS_NOT_SUPPORTED
        if st == 412:
            return STATUS_OBJECT_NAME_COLLISION
        if st == 400:
            return STATUS_INVALID_PARAMETER
        if st == 507:
            return STATUS_DISK_FULL
        return STATUS_ACCESS_DENIED

    def _stat(self, path: str) -> Entry | None:
        return self.dav.stat(path)

    # -- spool（写打开的本地工作副本） --------------------------------------
    def _spool_open(self, rec: OpenRecord, initial: bytes | None):
        fd, path = tempfile.mkstemp(prefix="open-", dir=self._spool_dir)
        fh = os.fdopen(fd, "w+b")
        if initial:
            fh.write(initial)
            fh.flush()
        rec.spool_path = path
        rec.spool_fh = fh
        rec.size = len(initial or b"")

    def _spool_write(self, rec: OpenRecord, offset: int, data: bytes):
        fh = rec.spool_fh
        fh.seek(offset)
        fh.write(data)
        fh.flush()
        rec.size = max(rec.size, offset + len(data))
        if fh.tell() < rec.size:
            fh.truncate(rec.size)
        rec.dirty = True

    def _spool_truncate(self, rec: OpenRecord, new_size: int):
        fh = rec.spool_fh
        fh.truncate(new_size)
        fh.flush()
        rec.size = new_size
        rec.dirty = True

    def _flush(self, rec: OpenRecord):
        """把 dirty 的工作副本整文件 PUT 回去（缺口 G-PARTIAL-WRITE）。"""
        if rec.is_dir or not rec.dirty or rec.spool_fh is None:
            return
        fh = rec.spool_fh
        fh.seek(0)
        data = fh.read()
        self.gaps.note(
            "G-PARTIAL-WRITE",
            "WRITE/FLUSH",
            "写入先落在本地 spool，FLUSH/CLOSE 时整文件 PUT；没有服务端局部写/租约",
            path=rec.path,
        )
        self.dav.put(rec.path, data)
        rec.dirty = False
        rec.size = len(data)
        rec.mtime = time.time()

    def _meta(self, rec: OpenRecord) -> info.NodeMeta:
        return info.NodeMeta(
            path=rec.path,
            name=rec.name,
            is_dir=rec.is_dir,
            size=rec.size,
            mtime=rec.mtime,
            delete_pending=rec.delete_pending,
        )

    def _dir_is_empty(self, path: str) -> bool:
        listed = self.dav.list_dir(path)
        return bool(listed) and not listed[1]

    # -- SMB2 handlers ----------------------------------------------------
    def _h_create(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        resp = smb2.SMB2Create_Response()
        resp["Buffer"] = b"\x00"
        if recvPacket["TreeID"] not in connData["ConnectedShares"]:
            return [smb2.SMB2Error()], None, STATUS_SMB_BAD_TID
        try:
            return self._create_impl(connId, smbServer, connData, recvPacket, resp)
        except DAVError as e:
            LOG.info("CREATE DAV error: %s", e)
            return [smb2.SMB2Error()], None, self._smb_status_for(e)
        except Exception as e:  # 翻译层 bug 不要静默成成功
            LOG.exception("CREATE failed: %s", e)
            return [smb2.SMB2Error()], None, STATUS_ACCESS_DENIED

    def _create_impl(self, connId, smbServer, connData, recvPacket, resp):
        req = smb2.SMB2Create(recvPacket["Data"])
        raw_name = req["Buffer"][: req["NameLength"]].decode("utf-16le", "replace")
        contexts = _parse_create_contexts(req["Buffer"][req["NameLength"] :])
        req_oplock = req["RequestedOplockLevel"]
        if req_oplock:
            self.gaps.note("G-LEASE", "CREATE", f"客户端请求 oplock level={req_oplock}，服务端无租约/oplock")
        for ctx in contexts:
            if ctx == "RqLs":
                self.gaps.note("G-LEASE", "CREATE", "create context RqLs（lease）被忽略")
            elif ctx in ("DHnQ", "DH2Q", "DHnC"):
                self.gaps.note("G-DURABLE", "CREATE", f"create context {ctx}（durable handle）被忽略")
            else:
                self.gaps.note(f"G-CTX-{ctx}", "CREATE", f"create context {ctx} 被忽略", degraded=False)

        raw_posix = raw_name.replace("\\", "/")
        if ":" in raw_posix:
            self.gaps.note("G-ADS", "CREATE", f"流名/ADS 不支持：{raw_name}")
            return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_NOT_FOUND
        if ".." in raw_posix.split("/"):
            return [smb2.SMB2Error()], None, STATUS_OBJECT_PATH_SYNTAX_BAD
        path = normalize_rel(raw_posix)
        desired = req["DesiredAccess"]
        disposition = req["CreateDisposition"]
        options = req["CreateOptions"]
        share_access = req["ShareAccess"]
        file_attrs = req["FileAttributes"]
        if file_attrs & (smb.ATTR_READONLY | smb.ATTR_HIDDEN | smb.ATTR_SYSTEM):
            self.gaps.note(
                "G-SET-ATTR", "CREATE",
                f"CREATE 请求文件属性 0x{file_attrs:x}（只读/隐藏/系统）无法持久化，服务端只存内容",
                path=path,
            )
        want_dir = bool(options & smb2.FILE_DIRECTORY_FILE) or bool(file_attrs & smb.ATTR_DIRECTORY)
        if want_dir and (options & smb2.FILE_NON_DIRECTORY_FILE):
            return [smb2.SMB2Error()], None, STATUS_INVALID_PARAMETER
        writable = not want_dir and bool(desired & WRITE_MASK)

        entry = self._stat(path)
        exists = entry is not None
        is_dir = exists and entry.is_dir

        # ---- 先做冲突/存在性校验，再产生副作用 ----
        if self.registry.delete_pending(path) or self.registry.share_conflict(path, desired, share_access):
            self.gaps.note("G-OPEN-SHARE", "CREATE", "共享模式/delete-pending 只在 smb-oracle 进程内仲裁，服务端不感知")
            return [smb2.SMB2Error()], None, STATUS_DELETE_PENDING if self.registry.delete_pending(path) else STATUS_SHARING_VIOLATION

        action = None
        created_now = False
        truncated = False

        if want_dir:
            if exists:
                if not is_dir:
                    return [smb2.SMB2Error()], None, STATUS_NOT_A_DIRECTORY
                if disposition == smb2.FILE_CREATE:
                    return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_COLLISION
                if disposition in (smb2.FILE_OVERWRITE, smb2.FILE_OVERWRITE_IF, smb2.FILE_SUPERSEDE):
                    return [smb2.SMB2Error()], None, STATUS_INVALID_PARAMETER
                action = FILE_OPENED
            else:
                if path == "":
                    return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_NOT_FOUND
                if disposition in (smb2.FILE_OPEN, smb2.FILE_OVERWRITE):
                    return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_NOT_FOUND
                if disposition == smb2.FILE_SUPERSEDE:
                    return [smb2.SMB2Error()], None, STATUS_INVALID_PARAMETER
                parent = self._stat(_parent_of(path))
                if parent is None or not parent.is_dir:
                    return [smb2.SMB2Error()], None, STATUS_OBJECT_PATH_NOT_FOUND
                self.dav.mkcol(path)
                created_now = True
                action = FILE_CREATED
                entry = self._stat(path)
                if entry is None:
                    entry = Entry(path=path, name=_base_name(path), is_dir=True, size=0, mtime=time.time())
        else:
            if exists and is_dir:
                return [smb2.SMB2Error()], None, STATUS_FILE_IS_A_DIRECTORY
            if not exists:
                if path == "":
                    return [smb2.SMB2Error()], None, STATUS_INVALID_PARAMETER
                if disposition in (smb2.FILE_OPEN, smb2.FILE_OVERWRITE):
                    return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_NOT_FOUND
                parent = self._stat(_parent_of(path))
                if parent is None or not parent.is_dir:
                    return [smb2.SMB2Error()], None, STATUS_OBJECT_PATH_NOT_FOUND
                self.dav.put(path, b"")
                created_now = True
                truncated = True
                action = FILE_CREATED
                entry = Entry(path=path, name=_base_name(path), is_dir=False, size=0, mtime=time.time())
            else:
                if disposition == smb2.FILE_CREATE:
                    return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_COLLISION
                if disposition in (smb2.FILE_OPEN, smb2.FILE_OPEN_IF):
                    action = FILE_OPENED
                else:
                    # SUPERSEDE / OVERWRITE / OVERWRITE_IF：立即截断（PUT 空文件）
                    self.dav.put(path, b"")
                    truncated = True
                    action = FILE_SUPERSEDED if disposition == smb2.FILE_SUPERSEDE else FILE_OVERWRITTEN
                    entry = Entry(path=path, name=_base_name(path), is_dir=False, size=0, mtime=time.time())

        if entry is None:
            entry = Entry(path=path, name=_base_name(path), is_dir=want_dir, size=0, mtime=time.time())

        fid = os.urandom(16)
        rec = OpenRecord(
            fid=fid,
            owner_conn=connId,
            tree_id=recvPacket["TreeID"],
            path=path,
            name=_base_name(path),
            is_dir=want_dir,
            desired_access=desired,
            share_access=share_access,
            attributes=file_attrs,
            writable=writable,
            delete_pending=bool(options & smb2.FILE_DELETE_ON_CLOSE),
            spool_path="",
            spool_fh=None,
            dirty=False,
            size=entry.size,
            mtime=entry.mtime or time.time(),
            etag=entry.etag,
            created=created_now,
            enum_entries=None,
            enum_pos=0,
            enum_pattern="",
            enum_started=False,
            locks=[],
        )

        if writable and not want_dir:
            initial = None if truncated or created_now else self.dav.get(path)
            self._spool_open(rec, initial)

        self._register_record(connData, rec)

        ft = info.posix_to_ft(rec.mtime)
        resp["OplockLevel"] = 0
        resp["Flags"] = 0
        resp["CreateAction"] = action
        resp["CreationTime"] = ft
        resp["LastAccessTime"] = ft
        resp["LastWriteTime"] = ft
        resp["ChangeTime"] = ft
        resp["AllocationSize"] = rec.size
        resp["EndOfFile"] = rec.size
        resp["FileAttributes"] = info.attributes(rec.is_dir)
        resp["FileID"] = fid
        resp["CreateContextsOffset"] = 0
        resp["CreateContextsLength"] = 0
        connData["LastRequest"]["SMB2_CREATE"] = resp
        smbServer.setConnectionData(connId, connData)
        return [resp], None, STATUS_SUCCESS

    def _h_close(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        req = smb2.SMB2Close(recvPacket["Data"])
        rec = self._lookup(connData, req["FileID"].getData())
        if rec is None:
            return [smb2.SMB2Error()], None, STATUS_INVALID_HANDLE
        resp = smb2.SMB2Close_Response()
        status = STATUS_SUCCESS
        try:
            if rec.delete_pending:
                if rec.is_dir and not self._dir_is_empty(rec.path):
                    status = STATUS_DIRECTORY_NOT_EMPTY
                else:
                    self.dav.delete(rec.path)
            elif rec.dirty:
                self._flush(rec)
        except DAVError as e:
            status = self._smb_status_for(e)
        ft = info.posix_to_ft(rec.mtime)
        resp["Flags"] = 0
        resp["CreationTime"] = ft
        resp["LastAccessTime"] = ft
        resp["LastWriteTime"] = ft
        resp["ChangeTime"] = ft
        resp["AllocationSize"] = rec.size
        resp["EndofFile"] = rec.size
        resp["FileAttributes"] = info.attributes(rec.is_dir)
        self._drop_record(rec)
        connData["OpenedFiles"].pop(rec.fid, None)
        smbServer.setConnectionData(connId, connData)
        return [resp], None, status

    def _h_flush(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        req = smb2.SMB2Flush(recvPacket["Data"])
        rec = self._lookup(connData, req["FileID"].getData())
        resp = smb2.SMB2Flush_Response()
        if rec is None:
            return [smb2.SMB2Error()], None, STATUS_INVALID_HANDLE
        try:
            self._flush(rec)
        except DAVError as e:
            return [smb2.SMB2Error()], None, self._smb_status_for(e)
        return [resp], None, STATUS_SUCCESS

    def _h_read(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        req = smb2.SMB2Read(recvPacket["Data"])
        rec = self._lookup(connData, req["FileID"].getData())
        resp = smb2.SMB2Read_Response()
        resp["Buffer"] = b"\x00"
        if rec is None:
            return [smb2.SMB2Error()], None, STATUS_INVALID_HANDLE
        if rec.is_dir:
            return [smb2.SMB2Error()], None, STATUS_INVALID_DEVICE_REQUEST
        offset = req["Offset"]
        length = req["Length"]
        data = b""
        try:
            if length and offset < rec.size:
                if rec.spool_fh is not None:
                    fh = rec.spool_fh
                    fh.seek(offset)
                    data = fh.read(min(length, rec.size - offset))
                else:
                    data = self.dav.get_range(rec.path, offset, min(length, rec.size - offset))
        except FileNotFoundError:
            return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_NOT_FOUND
        except DAVError as e:
            return [smb2.SMB2Error()], None, self._smb_status_for(e)
        resp["DataOffset"] = 0x50
        resp["DataLength"] = len(data)
        resp["DataRemaining"] = 0
        resp["Buffer"] = data
        status = STATUS_END_OF_FILE if (not data and length) else STATUS_SUCCESS
        return [resp], None, status

    def _h_write(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        req = smb2.SMB2Write(recvPacket["Data"])
        rec = self._lookup(connData, req["FileID"].getData())
        resp = smb2.SMB2Write_Response()
        if rec is None:
            return [smb2.SMB2Error()], None, STATUS_INVALID_HANDLE
        if rec.is_dir or not rec.writable or rec.spool_fh is None:
            return [smb2.SMB2Error()], None, STATUS_ACCESS_DENIED
        data = req["Buffer"]
        try:
            self._spool_write(rec, req["Offset"], data)
        except OSError:
            return [smb2.SMB2Error()], None, STATUS_DISK_FULL
        resp["Count"] = len(data)
        resp["Remaining"] = 0
        return [resp], None, STATUS_SUCCESS

    def _h_query_directory(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        q = smb2.SMB2QueryDirectory(recvPacket["Data"])
        rec = self._lookup(connData, q["FileID"].getData())
        if rec is None:
            return [smb2.SMB2Error()], None, STATUS_INVALID_HANDLE
        if not rec.is_dir:
            return [smb2.SMB2Error()], None, STATUS_INVALID_PARAMETER
        level = q["FileInformationClass"]
        if level not in info._DIR_LEVELS:
            return [smb2.SMB2Error()], None, STATUS_INVALID_INFO_CLASS
        flags = q["Flags"]
        if flags & (smb2.SMB2_REOPEN | smb2.SMB2_RESTART_SCANS):
            rec.enum_entries = None
            rec.enum_pos = 0
            rec.enum_pattern = ""
            rec.enum_started = False

        resp = smb2.SMB2QueryDirectory_Response()
        resp["Buffer"] = b"\x00"

        if rec.enum_entries is None:
            listed = self.dav.list_dir(rec.path)
            if listed is None:
                return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_NOT_FOUND
            if not listed[0].is_dir:
                return [smb2.SMB2Error()], None, STATUS_NOT_A_DIRECTORY
            children = listed[1]
            pattern = ""
            if q["FileNameLength"]:
                pattern = q["Buffer"][: q["FileNameLength"]].decode("utf-16le", "replace").strip("\x00")
            pat = pattern or "*"
            if pat != "*":
                self.gaps.note("G-DIR-PATTERN", "QUERY_DIRECTORY", "服务端无谓词/分页：一次 PROPFIND 全量列目录后在本地过滤 pattern")
            rec.enum_pattern = pat
            rec.enum_pos = 0
            rec.enum_entries = sorted(
                (c for c in children if fnmatch.fnmatch(c.name.casefold(), pat.casefold())),
                key=lambda e: e.name.casefold(),
            )
            rec.enum_started = False

        entries = rec.enum_entries
        if not entries:
            if not rec.enum_started:
                rec.enum_started = True
                return [smb2.SMB2Error()], None, STATUS_NO_SUCH_FILE
            return [smb2.SMB2Error()], None, STATUS_NO_MORE_FILES
        if rec.enum_pos >= len(entries):
            return [smb2.SMB2Error()], None, STATUS_NO_MORE_FILES

        limit = q["OutputBufferLength"] or 65536
        single = bool(flags & smb2.SMB2_RETURN_SINGLE_ENTRY)
        chunks: list[bytes] = []
        used = 0
        while rec.enum_pos < len(entries):
            e = entries[rec.enum_pos]
            item = info.build_dir_entry(level, e.name, e.is_dir, e.size, e.mtime, info.file_index(e.path))
            item["NextEntryOffset"] = 0
            raw = item.getData()
            pad = (8 - (len(raw) % 8)) % 8
            step = len(raw) + pad
            if chunks and used + step > limit:
                break
            chunks.append(raw + b"\x00" * pad)
            used += step
            rec.enum_pos += 1
            if single:
                break

        out = bytearray()
        for i, c in enumerate(chunks):
            b = bytearray(c)
            struct.pack_into("<I", b, 0, len(b) if i + 1 < len(chunks) else 0)
            out += b
        rec.enum_started = True
        resp["OutputBufferOffset"] = 0x48
        resp["OutputBufferLength"] = len(out)
        resp["Buffer"] = bytes(out)
        return [resp], None, STATUS_SUCCESS

    def _h_query_info(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        q = smb2.SMB2QueryInfo(recvPacket["Data"])
        rec = self._lookup(connData, q["FileID"].getData())
        resp = smb2.SMB2QueryInfo_Response()
        resp["Buffer"] = b"\x00"
        if rec is None:
            return [smb2.SMB2Error()], None, STATUS_INVALID_HANDLE
        info_type = q["InfoType"]
        level = q["FileInfoClass"]
        data = None
        status = STATUS_SUCCESS
        if info_type == smb2.SMB2_0_INFO_FILE:
            data, status = info.query_file_info(self._meta(rec), level)
        elif info_type == smb2.SMB2_0_INFO_FILESYSTEM:
            if level in (smb2.SMB2_FILESYSTEM_SIZE_INFO, smb2.SMB2_FILESYSTEM_FULL_SIZE_INFO):
                self.gaps.note("G-QUOTA", "QUERY_INFO", "文件系统容量为占位值（服务端未暴露配额/容量）")
            elif level == smb2.SMB2_FILESYSTEM_ATTRIBUTE_INFO:
                self.gaps.note("G-FS-ATTR", "QUERY_INFO", "文件系统属性/大小写敏感标记为占位（无对应 HTTP 契约）")
            data, status = info.query_fs_info(level)
        elif info_type == smb2.SMB2_0_INFO_SECURITY:
            self.gaps.note("G-ACL", "QUERY_INFO", "不支持安全描述符/ACL 查询（返回 ACCESS_DENIED）")
            data, status = None, STATUS_ACCESS_DENIED
        elif info_type == smb2.SMB2_0_INFO_QUOTA:
            self.gaps.note("G-QUOTA", "QUERY_INFO", "不支持配额查询")
            data, status = None, STATUS_NOT_SUPPORTED
        else:
            data, status = None, STATUS_NOT_SUPPORTED
        if data is None:
            return [smb2.SMB2Error()], None, status
        resp["OutputBufferOffset"] = 0x48
        resp["OutputBufferLength"] = len(data)
        resp["Buffer"] = data
        return [resp], None, status

    def _h_set_info(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        s = smb2.SMB2SetInfo(recvPacket["Data"])
        rec = self._lookup(connData, s["FileID"].getData())
        resp = smb2.SMB2SetInfo_Response()
        if rec is None:
            return [smb2.SMB2Error()], None, STATUS_INVALID_HANDLE
        info_type = s["InfoType"]
        level = s["FileInfoClass"]
        buf = s["Buffer"]
        strict = self.gaps.strict
        status = STATUS_SUCCESS

        if info_type == smb2.SMB2_0_INFO_SECURITY:
            self.gaps.note("G-ACL", "SET_INFO", "不支持设置安全描述符/ACL")
            return [smb2.SMB2Error()], None, STATUS_ACCESS_DENIED
        if info_type == smb2.SMB2_0_INFO_FILESYSTEM:
            self.gaps.note("G-QUOTA", "SET_INFO", "不支持设置文件系统配额")
            return [smb2.SMB2Error()], None, STATUS_NOT_SUPPORTED
        if info_type != smb2.SMB2_0_INFO_FILE:
            return [smb2.SMB2Error()], None, STATUS_NOT_SUPPORTED

        if level == smb2.SMB2_FILE_DISPOSITION_INFO:
            pending = bool(buf and buf[0])
            if pending and rec.is_dir and not self._dir_is_empty(rec.path):
                return [smb2.SMB2Error()], None, STATUS_DIRECTORY_NOT_EMPTY
            rec.delete_pending = pending
        elif level == smb2.SMB2_FILE_BASIC_INFO:
            if len(buf) >= 36:
                creation, atime, mtime, ctime, attrs = struct.unpack_from("<qqqqI", buf, 0)
                if creation or atime or mtime or ctime:
                    self.gaps.note("G-SET-TIMES", "SET_INFO", "设置文件时间戳无法持久化（服务端 PROPPATCH 返回 403）")
                    if strict:
                        status = STATUS_NOT_SUPPORTED
                if attrs and attrs != info.attributes(rec.is_dir):
                    self.gaps.note("G-SET-ATTR", "SET_INFO", "设置 DOS 属性（只读/隐藏/系统/存档）无法持久化")
                    if strict:
                        status = STATUS_NOT_SUPPORTED
        elif level == smb2.SMB2_FILE_END_OF_FILE_INFO:
            if rec.is_dir or not rec.writable or rec.spool_fh is None:
                return [smb2.SMB2Error()], None, STATUS_ACCESS_DENIED
            new_size = struct.unpack_from("<q", buf, 0)[0]
            if new_size < 0:
                return [smb2.SMB2Error()], None, STATUS_INVALID_PARAMETER
            self._spool_truncate(rec, new_size)
        elif level == smb2.SMB2_FILE_ALLOCATION_INFO:
            pass  # 分配大小仅为建议值，不落库
        elif level == smb2.SMB2_FILE_POSITION_INFO:
            pass  # 句柄读写位置由客户端维护
        elif level in (smb2.SMB2_FILE_MODE_INFO, smb2.SMB2_FILE_ACCESS_INFO, smb2.SMB2_FILE_ALIGNMENT_INFO):
            pass
        elif level == smb2.SMB2_FILE_RENAME_INFO:
            try:
                ri = smb2.FILE_RENAME_INFORMATION_TYPE_2(buf)
            except Exception:
                return [smb2.SMB2Error()], None, STATUS_INVALID_PARAMETER
            replace = bool(ri["ReplaceIfExists"])
            new_raw = ri["FileName"].decode("utf-16le", "replace")
            if ":" in new_raw:
                self.gaps.note("G-ADS", "SET_INFO", f"流名/ADS 不支持：{new_raw}")
                return [smb2.SMB2Error()], None, STATUS_OBJECT_NAME_NOT_FOUND
            new_path = normalize_rel(new_raw.replace("\\", "/"))
            if ".." in new_raw.replace("\\", "/").split("/"):
                return [smb2.SMB2Error()], None, STATUS_OBJECT_PATH_SYNTAX_BAD
            if new_path != rec.path:
                parent = self._stat(_parent_of(new_path))
                if parent is None or not parent.is_dir:
                    return [smb2.SMB2Error()], None, STATUS_OBJECT_PATH_NOT_FOUND
                old_path = rec.path
                try:
                    self.dav.move(old_path, new_path, overwrite=replace)
                except DAVError as e:
                    return [smb2.SMB2Error()], None, self._smb_status_for(e)
                base = _base_name(new_path)
                followers = 0
                for r in self.registry.find_by_path(old_path):
                    r.path = new_path
                    r.name = base
                    followers += 1
                if followers > 1:
                    self.gaps.note("G-RENAME-HANDLE", "SET_INFO", "MOVE 按路径执行；同路径其他打开句柄由 smb-oracle 进程内跟随，跨客户端不保证")
        else:
            self.gaps.note(f"G-SET-{level:#x}", "SET_INFO", f"不支持的 SetInfo class=0x{level:x}")
            status = STATUS_NOT_SUPPORTED
        return [resp], None, status

    def _h_lock(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        req = smb2.SMB2Lock(recvPacket["Data"])
        rec = self._lookup(connData, req["FileID"].getData())
        resp = smb2.SMB2Lock_Response()
        if rec is None:
            return [smb2.SMB2Error()], None, STATUS_INVALID_HANDLE
        self.gaps.note("G-LOCK-LOCAL", "LOCK", "字节范围锁只在 smb-oracle 进程内仲裁，服务端无锁语义")
        raw = req["Locks"]
        status = STATUS_SUCCESS
        for i in range(req["LockCount"]):
            try:
                off, length, flags, _ = struct.unpack_from("<qqII", raw, i * 24)
            except struct.error:
                return [smb2.SMB2Error()], None, STATUS_INVALID_PARAMETER
            if flags & smb2.SMB2_LOCKFLAG_UNLOCK:
                hit = None
                for idx, item in enumerate(rec.locks):
                    if item[0] == off and item[1] == length:
                        hit = idx
                        break
                if hit is None:
                    status = STATUS_RANGE_NOT_LOCKED
                    break
                rec.locks.pop(hit)
            else:
                exclusive = bool(flags & smb2.SMB2_LOCKFLAG_EXCLUSIVE_LOCK)
                if not (flags & (smb2.SMB2_LOCKFLAG_SHARED_LOCK | smb2.SMB2_LOCKFLAG_EXCLUSIVE_LOCK)):
                    status = STATUS_INVALID_PARAMETER
                    break
                if self.registry.lock_conflict(rec, off, length, exclusive):
                    status = STATUS_LOCK_NOT_GRANTED
                    break
                rec.locks.append((off, length, exclusive))
        if status != STATUS_SUCCESS:
            return [smb2.SMB2Error()], None, status
        return [resp], None, STATUS_SUCCESS

    def _h_change_notify(self, connId, smbServer, recvPacket):
        self.gaps.note("G-CHANGE-NOTIFY", "CHANGE_NOTIFY", "异步目录通知未实现，返回 NOT_SUPPORTED（Explorer 会退化为手动刷新）")
        return [smb2.SMB2Error()], None, STATUS_NOT_SUPPORTED

    def _h_tree_disconnect(self, connId, smbServer, recvPacket):
        connData = smbServer.getConnectionData(connId, False)
        tid = recvPacket["TreeID"]
        for rec in [r for r in connData["OpenedFiles"].values() if r.tree_id == tid]:
            connData["OpenedFiles"].pop(rec.fid, None)
            self._drop_record(rec)
        return self._orig_handlers[smb2.SMB2_TREE_DISCONNECT](connId, smbServer, recvPacket)


def make_config(share_name: str, share_path_dummy: str) -> configparser.ConfigParser:
    cfg = configparser.ConfigParser()
    cfg.add_section("global")
    cfg.set("global", "server_name", "SHAREORACLE")
    cfg.set("global", "server_os", "ShareServer")
    cfg.set("global", "server_domain", "WORKGROUP")
    cfg.set("global", "log_file", "None")
    cfg.set("global", "rpc_apis", "yes")
    cfg.set("global", "credentials_file", "")
    cfg.set("global", "challenge", "0123456789abcdef")
    cfg.set("global", "SMB2Support", "True")
    cfg.set("global", "NTLMSupport", "True")
    cfg.set("global", "KerberosSupport", "False")
    cfg.set("global", "anonymous_logon", "False")
    cfg.add_section("IPC$")
    cfg.set("IPC$", "comment", "")
    cfg.set("IPC$", "read only", "yes")
    cfg.set("IPC$", "share type", "3")
    cfg.set("IPC$", "path", "")
    sec = share_name.upper()
    cfg.add_section(sec)
    cfg.set(sec, "comment", "cld-server SMB gateway")
    cfg.set(sec, "read only", "no")
    cfg.set(sec, "share type", "0")
    cfg.set(sec, "path", share_path_dummy)
    return cfg


def create_server(host: str, port: int, share: str, user: str, password: str,
                  dav: WebDavClient, gaps: GapLog) -> OracleSMBServer:
    cfg = make_config(share, dav.base)
    srv = OracleSMBServer((host, port), config_parser=cfg, dav=dav, gaps=gaps, share_name=share)
    srv.processConfigFile()
    srv.addCredential(user, 1000, ntlm.compute_lmhash(password).hex(), ntlm.compute_nthash(password).hex())
    return srv
