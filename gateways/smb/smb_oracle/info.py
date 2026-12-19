"""把 WebDAV 侧元数据编码成 SMB2 信息记录（QueryDirectory / QueryInfo / QueryFsInfo）。

只做格式编码：字段语义来自 docs/smb-gap-matrix.md。服务端能提供的只有
displayname / getcontentlength / getlastmodified / resourcetype / getetag
四类属性，其余（创建时间、DOS 属性、配额、ACL）用占位并在 server 侧记缺口。
"""

from __future__ import annotations

import hashlib
from dataclasses import dataclass

from impacket import smb
from impacket import smb3structs as smb2
from impacket.nt_errors import STATUS_INVALID_INFO_CLASS, STATUS_NOT_SUPPORTED, STATUS_SUCCESS

FLAGS = smb.SMB.FLAGS2_UNICODE


@dataclass
class NodeMeta:
    path: str  # 相对共享根
    name: str
    is_dir: bool
    size: int
    mtime: float
    delete_pending: bool = False


def posix_to_ft(ts: float) -> int:
    if not ts or ts <= 0:
        return 0
    return smb.POSIXtoFT(int(ts))


def file_index(path: str) -> int:
    return int(hashlib.md5(path.encode("utf-8")).hexdigest()[:15], 16)


def attributes(is_dir: bool) -> int:
    return smb.ATTR_DIRECTORY if is_dir else (smb.ATTR_NORMAL | smb.ATTR_ARCHIVE)


# ---------------------------------------------------------------------------
# QUERY_DIRECTORY 条目
# ---------------------------------------------------------------------------

# QUERY_DIRECTORY FileInformationClass（MS-SMB2 2.2.33；直接写字面值避免 impacket 命名差异）
L_DIRECTORY = 0x1
L_FULL_DIRECTORY = 0x2
L_BOTH_DIRECTORY = 0x3
L_NAMES = 0xC
L_ID_FULL_DIRECTORY = 0x26
L_ID_BOTH_DIRECTORY = 0x25

_DIR_LEVELS = {
    L_DIRECTORY: smb.SMBFindFileDirectoryInfo,
    L_FULL_DIRECTORY: smb.SMBFindFileFullDirectoryInfo,
    L_BOTH_DIRECTORY: smb.SMBFindFileBothDirectoryInfo,
    L_ID_FULL_DIRECTORY: smb.SMBFindFileIdFullDirectoryInfo,
    L_ID_BOTH_DIRECTORY: smb.SMBFindFileIdBothDirectoryInfo,
    L_NAMES: smb.SMBFindFileNamesInfo,
}


def build_dir_entry(level: int, name: str, is_dir: bool, size: int, mtime: float, index: int = 0):
    cls = _DIR_LEVELS[level]
    item = cls(flags=FLAGS)
    item["NextEntryOffset"] = 0
    item["FileIndex"] = index & 0xFFFFFFFF
    if level == L_NAMES:
        item["FileName"] = name.encode("utf-16le")
        return item
    ft = posix_to_ft(mtime)
    item["CreationTime"] = ft
    item["LastAccessTime"] = ft
    item["LastWriteTime"] = ft
    item["LastChangeTime"] = ft
    item["EndOfFile"] = size
    item["AllocationSize"] = size
    item["ExtFileAttributes"] = attributes(is_dir)
    if level in (L_FULL_DIRECTORY, L_ID_FULL_DIRECTORY):
        item["EaSize"] = 0
    if level in (L_BOTH_DIRECTORY, L_ID_BOTH_DIRECTORY):
        item["EaSize"] = 0
        item["ShortNameLength"] = 0
        item["ShortName"] = b"\x00" * 24
    if level == L_ID_BOTH_DIRECTORY:
        item["FileID"] = index
    item["FileName"] = name.encode("utf-16le")
    return item


# ---------------------------------------------------------------------------
# QUERY_INFO：文件信息
# ---------------------------------------------------------------------------


def query_file_info(meta: NodeMeta, level: int):
    """返回 (bytes | None, status)。"""
    ft = posix_to_ft(meta.mtime)
    attrs = attributes(meta.is_dir)
    idx = file_index(meta.path)

    if level == smb2.SMB2_FILE_BASIC_INFO:
        r = smb2.FILE_BASIC_INFORMATION()
        r["CreationTime"] = ft
        r["LastAccessTime"] = ft
        r["LastWriteTime"] = ft
        r["ChangeTime"] = ft
        r["FileAttributes"] = attrs
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_STANDARD_INFO:
        r = smb2.FILE_STANDARD_INFORMATION()
        r["AllocationSize"] = meta.size
        r["EndOfFile"] = meta.size
        r["NumberOfLinks"] = 1
        r["DeletePending"] = 1 if meta.delete_pending else 0
        r["Directory"] = 1 if meta.is_dir else 0
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_INTERNAL_INFO:
        r = smb2.FILE_INTERNAL_INFORMATION()
        r["IndexNumber"] = idx
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_EA_INFO:
        r = smb2.FILE_EA_INFORMATION()
        r["EaSize"] = 0
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_ACCESS_INFO:
        r = smb2.FILE_ACCESS_INFORMATION()
        r["AccessFlags"] = 0
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_POSITION_INFO:
        r = smb2.FILE_POSITION_INFORMATION()
        r["CurrentByteOffset"] = 0
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_MODE_INFO:
        r = smb2.FILE_MODE_INFORMATION()
        r["mode"] = 0
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_ALIGNMENT_INFO:
        r = smb2.FILE_ALIGNMENT_INFORMATION()
        r["AlignmentRequirement"] = 0
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_NAME_INFO:
        r = smb2.FILE_NAME_INFORMATION()
        r["FileNameLength"] = len(meta.name.encode("utf-16le"))
        r["FileName"] = meta.name.encode("utf-16le")
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_ALL_INFO:
        r = smb2.FILE_ALL_INFORMATION()
        b = smb2.FILE_BASIC_INFORMATION()
        b["CreationTime"] = ft
        b["LastAccessTime"] = ft
        b["LastWriteTime"] = ft
        b["ChangeTime"] = ft
        b["FileAttributes"] = attrs
        s = smb2.FILE_STANDARD_INFORMATION()
        s["AllocationSize"] = meta.size
        s["EndOfFile"] = meta.size
        s["NumberOfLinks"] = 1
        s["DeletePending"] = 1 if meta.delete_pending else 0
        s["Directory"] = 1 if meta.is_dir else 0
        i = smb2.FILE_INTERNAL_INFORMATION()
        i["IndexNumber"] = idx
        ea = smb2.FILE_EA_INFORMATION()
        ea["EaSize"] = 0
        ac = smb2.FILE_ACCESS_INFORMATION()
        ac["AccessFlags"] = 0
        po = smb2.FILE_POSITION_INFORMATION()
        po["CurrentByteOffset"] = 0
        mo = smb2.FILE_MODE_INFORMATION()
        mo["mode"] = 0
        al = smb2.FILE_ALIGNMENT_INFORMATION()
        al["AlignmentRequirement"] = 0
        nm = smb2.FILE_NAME_INFORMATION()
        nm["FileNameLength"] = len(meta.name.encode("utf-16le"))
        nm["FileName"] = meta.name.encode("utf-16le")
        r["BasicInformation"] = b
        r["StandardInformation"] = s
        r["InternalInformation"] = i
        r["EaInformation"] = ea
        r["AccessInformation"] = ac
        r["PositionInformation"] = po
        r["ModeInformation"] = mo
        r["AlignmentInformation"] = al
        r["NameInformation"] = nm
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_NETWORK_OPEN_INFO:
        r = smb.SMBFileNetworkOpenInfo()
        r["CreationTime"] = ft
        r["LastAccessTime"] = ft
        r["LastWriteTime"] = ft
        r["ChangeTime"] = ft
        r["AllocationSize"] = meta.size
        r["EndOfFile"] = meta.size
        r["FileAttributes"] = attrs
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_ATTRIBUTE_TAG_INFO:
        r = smb2.FILE_ATTRIBUTE_TAG_INFORMATION()
        r["FileAttributes"] = attrs
        r["ReparseTag"] = 0
        return r.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILE_STREAM_INFO:
        # 无 ADS：返回空流列表
        return b"", STATUS_SUCCESS

    if level == smb2.SMB2_FILE_COMPRESSION_INFO:
        return None, STATUS_NOT_SUPPORTED

    if level in (smb2.SMB2_FILE_OBJECT_ID_INFO, smb2.SMB2_FILE_ALTERNATE_NAME_INFO):
        return None, STATUS_NOT_SUPPORTED

    return None, STATUS_INVALID_INFO_CLASS


# ---------------------------------------------------------------------------
# QUERY_INFO：文件系统信息
# ---------------------------------------------------------------------------

FS_PLACEHOLDER_BYTES = 1 << 40  # 1 TiB 占位


def query_fs_info(level: int):
    if level == smb2.SMB2_FILESYSTEM_ATTRIBUTE_INFO:
        d = smb.SMBQueryFsAttributeInfo()
        d["FileSystemAttributes"] = smb.FILE_CASE_PRESERVED_NAMES | smb.FILE_UNICODE_ON_DISK
        d["MaxFilenNameLengthInBytes"] = 255 * 2
        d["FileSystemName"] = "ShareFS".encode("utf-16le")
        return d.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILESYSTEM_VOLUME_INFO:
        d = smb.SMBQueryFsVolumeInfo()
        d["VolumeCreationTime"] = posix_to_ft(0)
        d["VolumeLabel"] = "SHARE".encode("utf-16le")
        return d.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILESYSTEM_SIZE_INFO:
        d = smb.SMBQueryFsSizeInfo()
        units = FS_PLACEHOLDER_BYTES // 4096
        d["TotalAllocationUnits"] = units
        d["TotalFreeAllocationUnits"] = units
        d["SectorsPerAllocationUnit"] = 8
        d["BytesPerSector"] = 512
        return d.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILESYSTEM_FULL_SIZE_INFO:
        d = smb.SMBFileFsFullSizeInformation()
        units = FS_PLACEHOLDER_BYTES // 4096
        d["TotalAllocationUnits"] = units
        d["CallerAvailableAllocationUnits"] = units
        d["ActualAvailableAllocationUnits"] = units
        d["SectorsPerAllocationUnit"] = 8
        d["BytesPerSector"] = 512
        return d.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILESYSTEM_DEVICE_INFO:
        d = smb.SMBQueryFsDeviceInfo()
        d["DeviceType"] = smb.FILE_DEVICE_DISK
        d["DeviceCharacteristics"] = 0
        return d.getData(), STATUS_SUCCESS

    if level == smb2.SMB2_FILESYSTEM_SECTOR_SIZE_INFO:
        # FILE_FS_SECTOR_SIZE_INFORMATION: logical/physical 512 bytes
        return (512).to_bytes(4, "little") * 2 + (0).to_bytes(4, "little") * 2 + (512).to_bytes(4, "little") * 3, STATUS_SUCCESS

    return None, STATUS_NOT_SUPPORTED
