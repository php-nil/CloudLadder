//! SMB2 线格式常量与基础编解码工具（功能验证级，SMB 2.0.2 / 2.1 子集）。
//!
//! 本模块只做协议编码：头解析/构造、NTSTATUS、文件属性、FILETIME 与通配符匹配。
//! 连接状态机与命令分发见 [`super::conn`]，NTLM 认证见 [`super::ntlm`]。

/// SMB2 头长度（MS-SMB2 2.2 Message Header）。
pub const HEADER_LEN: usize = 64;

/// 命令码。
pub const CMD_NEGOTIATE: u16 = 0x0000;
pub const CMD_SESSION_SETUP: u16 = 0x0001;
pub const CMD_LOGOFF: u16 = 0x0002;
pub const CMD_TREE_CONNECT: u16 = 0x0003;
pub const CMD_TREE_DISCONNECT: u16 = 0x0004;
pub const CMD_CREATE: u16 = 0x0005;
pub const CMD_CLOSE: u16 = 0x0006;
pub const CMD_FLUSH: u16 = 0x0007;
pub const CMD_READ: u16 = 0x0008;
pub const CMD_WRITE: u16 = 0x0009;
pub const CMD_LOCK: u16 = 0x000A;
pub const CMD_IOCTL: u16 = 0x000B;
pub const CMD_CANCEL: u16 = 0x000C;
pub const CMD_ECHO: u16 = 0x000D;
pub const CMD_QUERY_DIRECTORY: u16 = 0x000E;
pub const CMD_CHANGE_NOTIFY: u16 = 0x000F;
pub const CMD_QUERY_INFO: u16 = 0x0010;
pub const CMD_SET_INFO: u16 = 0x0011;
pub const CMD_OPLOCK_BREAK: u16 = 0x0012;

/// 常用 NTSTATUS（部分常量预留给后续 SMB3 扩展，允许暂未使用）。
pub const STATUS_SUCCESS: u32 = 0x0000_0000;
#[allow(dead_code)]
pub const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;
#[allow(dead_code)]
pub const STATUS_END_OF_FILE: u32 = 0xC000_0011;
pub const STATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
pub const STATUS_MORE_PROCESSING_REQUIRED: u32 = 0xC000_0016;
pub const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
pub const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
pub const STATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
pub const STATUS_OBJECT_PATH_NOT_FOUND: u32 = 0xC000_003A;
#[allow(dead_code)]
pub const STATUS_SHARING_VIOLATION: u32 = 0xC000_0043;
pub const STATUS_QUOTA_EXCEEDED: u32 = 0xC000_0044;
pub const STATUS_LOGON_FAILURE: u32 = 0xC000_006D;
pub const STATUS_DIRECTORY_NOT_EMPTY: u32 = 0xC000_0101;
pub const STATUS_NOT_A_DIRECTORY: u32 = 0xC000_0103;
pub const STATUS_FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;
pub const STATUS_NOT_SUPPORTED: u32 = 0xC000_00BB;
pub const STATUS_IO_DEVICE_ERROR: u32 = 0xC000_0185;
pub const STATUS_CANCELLED: u32 = 0xC000_0120;
pub const STATUS_USER_SESSION_DELETED: u32 = 0xC000_0203;

/// 支持的最大 SMB 方言（SMB 2.1）。
pub const DIALECT_2_0_2: u16 = 0x0202;
pub const DIALECT_2_1_0: u16 = 0x0210;

/// 文件属性位。
pub const FILE_ATTR_READONLY: u32 = 0x0000_0001;
pub const FILE_ATTR_HIDDEN: u32 = 0x0000_0002;
#[allow(dead_code)]
pub const FILE_ATTR_SYSTEM: u32 = 0x0000_0004;
pub const FILE_ATTR_DIRECTORY: u32 = 0x0000_0010;
pub const FILE_ATTR_ARCHIVE: u32 = 0x0000_0020;
pub const FILE_ATTR_NORMAL: u32 = 0x0000_0080;

/// Create disposition。
pub const DISP_SUPERSEDE: u32 = 0;
pub const DISP_OPEN: u32 = 1;
pub const DISP_CREATE: u32 = 2;
pub const DISP_OPEN_IF: u32 = 3;
pub const DISP_OVERWRITE: u32 = 4;
pub const DISP_OVERWRITE_IF: u32 = 5;

/// Create action（响应）。
#[allow(dead_code)]
pub const ACTION_SUPERSEDED: u32 = 0;
pub const ACTION_OPENED: u32 = 1;
pub const ACTION_CREATED: u32 = 2;
pub const ACTION_OVERWRITTEN: u32 = 3;

/// DesiredAccess 关键位。
pub const ACCESS_FILE_WRITE_DATA: u32 = 0x0000_0002;
pub const ACCESS_FILE_APPEND_DATA: u32 = 0x0000_0004;
pub const ACCESS_DELETE: u32 = 0x0001_0000;
pub const ACCESS_GENERIC_ALL: u32 = 0x1000_0000;
pub const ACCESS_GENERIC_WRITE: u32 = 0x4000_0000;
#[allow(dead_code)]
pub const ACCESS_GENERIC_READ: u32 = 0x8000_0000;

/// 从 SMB2 头提取的分发所需字段。
#[derive(Debug, Clone)]
pub struct SmbHeader {
    pub command: u16,
    pub credit_charge: u16,
    pub message_id: u64,
    pub tree_id: u32,
    pub session_id: u64,
    pub next_command: u32,
}

impl SmbHeader {
    /// 解析 64 字节 SMB2 头；协议 ID 不匹配时返回 None。
    pub fn parse(buf: &[u8]) -> Option<SmbHeader> {
        if buf.len() < HEADER_LEN || buf[0..4] != [0xFE, 0x53, 0x4D, 0x42] {
            return None;
        }
        Some(SmbHeader {
            credit_charge: u16le(buf, 6),
            command: u16le(buf, 12),
            next_command: u32le(buf, 20),
            message_id: u64le(buf, 24),
            tree_id: u32le(buf, 36),
            session_id: u64le(buf, 40),
        })
    }
}

/// 构造响应头（无签名；flags = SERVER_TO_REDACTED）。
pub fn build_header(
    command: u16,
    status: u32,
    credits: u16,
    message_id: u64,
    session_id: u64,
    tree_id: u32,
) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[0..4].copy_from_slice(&[0xFE, 0x53, 0x4D, 0x42]);
    set_u16le(&mut h, 4, HEADER_LEN as u16);
    set_u16le(&mut h, 6, credits.max(1));
    set_u32le(&mut h, 8, status);
    set_u16le(&mut h, 12, command);
    set_u32le(&mut h, 16, 0x0000_0001);
    set_u64le(&mut h, 24, message_id);
    set_u32le(&mut h, 36, tree_id);
    set_u64le(&mut h, 40, session_id);
    h
}

/// 用 NBSS（NetBIOS Session Service）头封装一条 SMB 报文。
pub fn nbss_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.push(0x00);
    let len = payload.len() as u32;
    out.extend_from_slice(&len.to_be_bytes()[1..4]);
    out.extend_from_slice(payload);
    out
}

/// 小端读取助手。
pub fn u16le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}
pub fn u32le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}
pub fn u64le(buf: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[off..off + 8]);
    u64::from_le_bytes(b)
}
pub fn i64le(buf: &[u8], off: usize) -> i64 {
    u64le(buf, off) as i64
}
pub fn set_u16le(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
pub fn set_u32le(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
pub fn set_u64le(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// Unix 时间 → Windows FILETIME（100ns 自 1601-01-01）。
pub fn to_filetime(secs: i64, nanos: u32) -> i64 {
    (secs + 11_644_473_600) * 10_000_000 + (nanos / 100) as i64
}

/// SystemTime → FILETIME；None 视为纪元 0。
pub fn system_time_to_filetime(t: Option<std::time::SystemTime>) -> i64 {
    match t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) {
        Some(d) => to_filetime(d.as_secs() as i64, d.subsec_nanos()),
        None => 0,
    }
}

/// 当前时间的 FILETIME。
pub fn filetime_now() -> i64 {
    system_time_to_filetime(Some(std::time::SystemTime::now()))
}

/// 文件名通配符匹配（`*` / `?`，大小写不敏感，逐字符动态规划）。
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    // dp[i] = pattern[..i] 匹配到 name[..j] 的可行位置集合
    let mut matched = vec![false; n.len() + 1];
    matched[0] = true;
    for &pc in &p {
        let mut next = vec![false; n.len() + 1];
        if pc == '*' {
            let mut any = false;
            for j in 0..=n.len() {
                any = any || matched[j];
                next[j] = any;
            }
        } else {
            for j in 0..n.len() {
                if matched[j] && (pc == '?' || pc == n[j]) {
                    next[j + 1] = true;
                }
            }
        }
        matched = next;
    }
    matched[n.len()]
}

/// 将 UTF-16LE 字节切片解码为 String（非法项按替换字符处理）。
pub fn utf16_to_string(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// 将字符串编码为 UTF-16LE 字节。
pub fn string_to_utf16(s: &str) -> Vec<u8> {
    let units: Vec<u16> = s.encode_utf16().collect();
    units.iter().flat_map(|u| u.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_patterns() {
        assert!(wildcard_match("*", "anything.txt"));
        assert!(wildcard_match("*.txt", "a.TXT"));
        assert!(wildcard_match("a?c", "abc"));
        assert!(!wildcard_match("a?c", "abbc"));
        assert!(wildcard_match("a*c", "abbbc"));
        assert!(!wildcard_match("abc*", "ab"));
    }

    #[test]
    fn filetime_roundtrip() {
        // 1970-01-01 对应 11644473600 秒
        assert_eq!(to_filetime(0, 0), 116_444_736_000_000_000);
        let now = filetime_now();
        assert!(now > to_filetime(1_700_000_000, 0));
    }

    #[test]
    fn header_roundtrip() {
        let h = build_header(CMD_READ, STATUS_SUCCESS, 4, 42, 7, 3);
        let parsed = SmbHeader::parse(&h).unwrap();
        assert_eq!(parsed.command, CMD_READ);
        assert_eq!(parsed.message_id, 42);
        assert_eq!(parsed.session_id, 7);
        assert_eq!(parsed.tree_id, 3);
        assert_eq!(parsed.credit_charge, 4);
    }

    #[test]
    fn utf16_roundtrip() {
        let s = "目录/文件.txt";
        assert_eq!(utf16_to_string(&string_to_utf16(s)), s);
    }
}
