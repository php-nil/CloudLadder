//! SMB 信息查询/设置结构（MS-FSCC 子集）：目录列举、文件/卷信息、SetInfo 请求解析。

use super::proto;

/// 目录列举快照中的一个条目。
#[derive(Debug, Clone)]
pub struct DirEntryInfo {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub attrs: u32,
    pub ctime: i64,
    pub atime: i64,
    pub mtime: i64,
}

/// 把一个条目按 FILE_*_DIRECTORY_INFORMATION 布局写入输出缓冲。
///
/// 返回本条目的总长度（8 字节对齐，含 NextEntryOffset 占位）。
/// MS-FSCC 目录信息类：1 目录 / 2 全量 / 3 Both / 12 仅名字 / 37 IdBoth / 38 IdFull。
pub fn write_dir_entry(out: &mut Vec<u8>, class: u8, e: &DirEntryInfo, is_last: bool) -> usize {
    let base = out.len();
    // NextEntryOffset 占位，长度确定后回填
    out.extend_from_slice(&[0u8; 4]);
    let name_utf16 = proto::string_to_utf16(&e.name);
    let name_len = name_utf16.len();
    let push64 = |out: &mut Vec<u8>, v: i64| out.extend_from_slice(&v.to_le_bytes());

    if class == 12 {
        // FILE_NAMES_INFORMATION：NextEntryOffset / FileIndex / FileNameLength / Name
        out.extend_from_slice(&0u32.to_le_bytes()); // FileIndex
        out.extend_from_slice(&(name_len as u32).to_le_bytes());
        out.extend_from_slice(&name_utf16);
    } else {
        let ea_size_field = matches!(class, 2 | 3 | 37 | 38);
        let short_name_field = matches!(class, 3 | 37);
        let file_id_field = matches!(class, 37 | 38);
        // 公共部分：FileIndex + 4 个时间戳 + EndOfFile + AllocationSize + FileAttributes
        out.extend_from_slice(&0u32.to_le_bytes()); // FileIndex
        push64(out, e.ctime);
        push64(out, e.atime);
        push64(out, e.mtime);
        push64(out, e.mtime); // ChangeTime
        push64(out, if e.is_dir { 0 } else { e.size as i64 });
        push64(out, if e.is_dir { 0 } else { e.size as i64 }); // AllocationSize
        out.extend_from_slice(&e.attrs.to_le_bytes());
        // MS-FSCC：FileNameLength 紧跟 FileAttributes，EaSize 在其后
        out.extend_from_slice(&(name_len as u32).to_le_bytes()); // FileNameLength
        if ea_size_field {
            out.extend_from_slice(&0u32.to_le_bytes()); // EaSize
        }
        if short_name_field {
            // ShortNameLength(1) + 固定 24 字节 8.3 短名（不支持，填零）
            out.push(0);
            out.extend_from_slice(&[0u8; 23]);
        }
        if file_id_field {
            out.extend_from_slice(&0u64.to_le_bytes()); // FileId
        }
        out.extend_from_slice(&name_utf16);
    }

    let total = out.len() - base;
    let padded = (total + 7) & !7;
    out.extend(std::iter::repeat(0u8).take(padded - total));
    if !is_last {
        proto::set_u32le(out, base, padded as u32);
    }
    padded
}

/// 文件基本属性集合（供 CREATE 响应 / QUERY_INFO 使用）。
#[derive(Debug, Clone, Default)]
pub struct FileInfoTimes {
    pub ctime: i64,
    pub atime: i64,
    pub mtime: i64,
}

/// FILE_BASIC_INFORMATION（信息类 4）：4 个时间戳 + 属性 + 保留。
pub fn build_file_basic_info(times: &FileInfoTimes, attrs: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(40);
    b.extend_from_slice(&times.ctime.to_le_bytes());
    b.extend_from_slice(&times.atime.to_le_bytes());
    b.extend_from_slice(&times.mtime.to_le_bytes());
    b.extend_from_slice(&times.mtime.to_le_bytes());
    b.extend_from_slice(&attrs.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b
}

/// FILE_STANDARD_INFORMATION（信息类 5）。
pub fn build_file_standard_info(size: u64, is_dir: bool, delete_pending: bool) -> Vec<u8> {
    let mut b = Vec::with_capacity(24);
    b.extend_from_slice(&0i64.to_le_bytes()); // AllocationSize
    b.extend_from_slice(&(if is_dir { 0 } else { size as i64 }).to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes()); // NumberOfLinks
    b.push(u8::from(delete_pending));
    b.push(u8::from(is_dir));
    b.extend_from_slice(&[0u8; 2]);
    b
}

/// FILE_NAME_INFORMATION（信息类 9）。
pub fn build_file_name_info(display: &str) -> Vec<u8> {
    let name = proto::string_to_utf16(display);
    let mut b = Vec::with_capacity(4 + name.len());
    b.extend_from_slice(&(name.len() as u32).to_le_bytes());
    b.extend_from_slice(&name);
    b
}

/// FILE_ALL_INFORMATION（信息类 18）。
pub fn build_file_all_info(
    times: &FileInfoTimes,
    attrs: u32,
    size: u64,
    is_dir: bool,
    delete_pending: bool,
    display: &str,
) -> Vec<u8> {
    let mut b = build_file_basic_info(times, attrs);
    b.extend_from_slice(&build_file_standard_info(size, is_dir, delete_pending));
    b.extend_from_slice(&0i64.to_le_bytes()); // FileInternalInformation.IndexNumber
    b.extend_from_slice(&0u32.to_le_bytes()); // FileEaInformation.EaSize
    b.extend_from_slice(&0x0012_019Fu32.to_le_bytes()); // FileAccessInformation（读写属性）
    b.extend_from_slice(&0i64.to_le_bytes()); // FilePositionInformation
    b.extend_from_slice(&0u32.to_le_bytes()); // FileModeInformation
    b.extend_from_slice(&0u32.to_le_bytes()); // AlignmentRequirement
    b.extend_from_slice(&build_file_name_info(display));
    b
}

/// FILE_FS_VOLUME_INFORMATION（信息类 1）。
pub fn build_fs_volume_info(label: &str, serial: u32) -> Vec<u8> {
    let label16 = proto::string_to_utf16(label);
    let mut b = Vec::with_capacity(17 + label16.len());
    b.extend_from_slice(&0i64.to_le_bytes()); // VolumeCreationTime
    b.extend_from_slice(&serial.to_le_bytes());
    b.extend_from_slice(&(label16.len() as u32).to_le_bytes());
    b.push(1); // SupportsObjects
    b.extend_from_slice(&[0u8; 3]); // Reserved
    b.extend_from_slice(&label16);
    b
}

/// FILE_FS_SIZE_INFORMATION（信息类 3）。
pub fn build_fs_size_info(total: u64, free: u64) -> Vec<u8> {
    let mut b = Vec::with_capacity(24);
    b.extend_from_slice(&total.to_le_bytes());
    b.extend_from_slice(&free.to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes()); // SectorsPerAllocationUnit
    b.extend_from_slice(&512u32.to_le_bytes()); // BytesPerSector
    b
}

/// FILE_FS_ATTRIBUTE_INFORMATION（信息类 5）。
pub fn build_fs_attribute_info() -> Vec<u8> {
    let name = proto::string_to_utf16("CldFS");
    let mut b = Vec::with_capacity(12 + name.len());
    // 大小写保留 + Unicode + 区分大小写查找（不含 persistent ACL）
    b.extend_from_slice(&0x0000_0007u32.to_le_bytes());
    b.extend_from_slice(&255u32.to_le_bytes());
    b.extend_from_slice(&(name.len() as u32).to_le_bytes());
    b.extend_from_slice(&name);
    b
}

/// FILE_FS_DEVICE_INFORMATION（信息类 4）。
pub fn build_fs_device_info() -> Vec<u8> {
    let mut b = Vec::with_capacity(8);
    b.extend_from_slice(&0x0000_001Du32.to_le_bytes()); // FILE_DEVICE_NETWORK_FILESYSTEM
    b.extend_from_slice(&0x0000_0010u32.to_le_bytes()); // FILE_REMOTE_DEVICE
    b
}

/// FILE_FS_FULL_SIZE_INFORMATION（信息类 7）。
pub fn build_fs_full_size_info(total: u64, free: u64) -> Vec<u8> {
    let mut b = Vec::with_capacity(32);
    b.extend_from_slice(&total.to_le_bytes());
    b.extend_from_slice(&free.to_le_bytes());
    b.extend_from_slice(&free.to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes());
    b.extend_from_slice(&512u32.to_le_bytes());
    b
}

/// 解析 SET_INFO / FileRenameInformation（信息类 10）缓冲。
pub struct RenameInfo {
    pub replace_if_exists: bool,
    pub new_rel: String,
}

pub fn parse_rename_info(buf: &[u8]) -> Option<RenameInfo> {
    if buf.len() < 20 {
        return None;
    }
    let replace = buf[0] != 0;
    let name_len = proto::u32le(buf, 16) as usize;
    let end = 20usize.checked_add(name_len)?;
    if end > buf.len() {
        return None;
    }
    let name = proto::utf16_to_string(&buf[20..end]);
    Some(RenameInfo {
        replace_if_exists: replace,
        new_rel: normalize_smb_rel(&name),
    })
}

/// 把 SMB 名（共享内相对路径，如 `\dir\file` 或 `dir\file`）规整为 `dir/file`。
pub fn normalize_smb_rel(name: &str) -> String {
    let mut name = name.replace('\\', "/");
    while name.starts_with('/') {
        name.remove(0);
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_entry_layouts() {
        let e = DirEntryInfo {
            name: "a.txt".into(),
            is_dir: false,
            size: 12,
            attrs: proto::FILE_ATTR_ARCHIVE,
            ctime: 1,
            atime: 2,
            mtime: 3,
        };
        for class in [1u8, 2, 3, 12, 37, 38] {
            let mut out = Vec::new();
            let len = write_dir_entry(&mut out, class, &e, true);
            assert_eq!(len, out.len(), "class {class} 长度应与缓冲一致");
            assert_eq!(len % 8, 0, "class {class} 应 8 字节对齐");
            // 名字 UTF-16 应出现在缓冲中（可能有 8 字节对齐 padding）
            let name16 = proto::string_to_utf16("a.txt");
            assert!(out.windows(name16.len()).any(|w| w == name16));
        }
        // 两条目时第一条 NextEntryOffset 指向第二条
        let mut out = Vec::new();
        let l1 = write_dir_entry(&mut out, 1, &e, false);
        let l2 = write_dir_entry(&mut out, 1, &e, true);
        assert_eq!(proto::u32le(&out, 0), l1 as u32);
        assert_eq!(out.len(), l1 + l2);
    }

    #[test]
    fn normalize_names() {
        assert_eq!(normalize_smb_rel("\\a\\b.txt"), "a/b.txt");
        assert_eq!(normalize_smb_rel("\\a\\b.txt"), "a/b.txt");
        assert_eq!(normalize_smb_rel("a/b.txt"), "a/b.txt");
        assert_eq!(normalize_smb_rel(""), "");
    }

    #[test]
    fn rename_info_parse() {
        let name = proto::string_to_utf16("\\new\\name.txt");
        let mut buf = vec![1u8];
        buf.extend_from_slice(&[0u8; 15]);
        buf.extend_from_slice(&(name.len() as u32).to_le_bytes());
        buf.extend_from_slice(&name);
        let info = parse_rename_info(&buf).unwrap();
        assert!(info.replace_if_exists);
        assert_eq!(info.new_rel, "new/name.txt");
    }
}
