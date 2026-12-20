//! NTLM 认证（MS-NLMP 子集）与最小 SPNEGO 包装。
//!
//! 认证模型：`[smb]` 配置段内的独立 SMB 账号（用户名/密码），映射到服务端用户身份。
//! 服务端用 MD4(密码) 推出 NT hash 并校验客户端的 NTLMv2 响应；不支持签名/密封。
//!
//! SPNEGO 只做最小 DER 编解码：请求方向在安全缓冲区中扫描 `NTLMSSP\0` 标记定位
//! NTLM 消息（对裸 NTLMSSP 与 negTokenInit 包装都有效），响应方向按 negTokenResp
//! 结构包装 Type2 / 最终 accept-completed。

use super::proto;
use md4::{Digest, Md4};

const NTLMSSP_SIGNATURE: &[u8; 8] = b"NTLMSSP\0";
#[allow(dead_code)]
const NTLMSSP_TYPE1: u32 = 1;
const NTLMSSP_TYPE2: u32 = 2;
const NTLMSSP_TYPE3: u32 = 3;

// NTLMSSP 协商标志（只保留功能验证级所需）。
const FLAG_UNICODE: u32 = 0x0004_0000;
const FLAG_TARGET_INFO: u32 = 0x0080_0000;
const FLAG_NTLM: u32 = 0x0020_0000;
const FLAG_VERSION: u32 = 0x0200_0000;
const FLAG_128: u32 = 0x2000_0000;
const FLAG_56: u32 = 0x8000_0000;

/// NT hash = MD4(UTF-16LE(password))。
pub fn nt_hash(password: &str) -> [u8; 16] {
    let utf16: Vec<u8> = proto::string_to_utf16(password);
    let mut hasher = Md4::new();
    hasher.update(&utf16);
    let out = hasher.finalize();
    let mut hash = [0u8; 16];
    hash.copy_from_slice(&out);
    hash
}

/// HMAC-MD5（NTLMv2 需要而服务端其他路径未用到的摘要组合）。
fn hmac_md5(key: &[u8], data: &[u8]) -> [u8; 16] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let mut ctx = md5::Context::new();
        ctx.consume(key);
        k[..16].copy_from_slice(&ctx.finalize().0);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = md5::Context::new();
    inner.consume(&ipad);
    inner.consume(data);
    let inner_digest = inner.finalize();
    let mut outer = md5::Context::new();
    outer.consume(&opad);
    outer.consume(inner_digest.0);
    outer.finalize().0
}

/// 解析认证请求数据（Type3 提取结果）。
#[derive(Debug, Clone)]
pub struct AuthRequest {
    pub user: String,
    pub domain: String,
    /// NT 响应前 16 字节 NTProofStr。
    pub nt_proof: [u8; 16],
    /// NT 响应去掉 proof 后的 blob（含客户端挑战、时间戳、AV 对）。
    pub blob: Vec<u8>,
}

/// 在安全缓冲区内定位 NTLMSSP 消息（裸消息或 SPNEGO 包装均可）。
pub fn find_ntlmssp_token(buf: &[u8]) -> Option<&[u8]> {
    let start = 0;
    while let Some(pos) = window_find(&buf[start..], NTLMSSP_SIGNATURE) {
        let s = start + pos;
        // 消息长度无法从标记得知；NTLM 消息最长约 64KB，按剩余部分处理即可。
        return Some(&buf[s..]);
    }
    None
}

/// 判断 NTLMSSP 消息类型（1 = Negotiate，2 = Challenge，3 = Authenticate）。
pub fn ntlm_message_type(token: &[u8]) -> Option<u32> {
    if token.len() < 12 || &token[0..8] != NTLMSSP_SIGNATURE {
        return None;
    }
    Some(proto::u32le(token, 8))
}

/// 构造 Type2 CHALLENGE 消息（MS-NLMP：name/offset 为 u32，flags@20，challenge@24）。
pub fn build_type2(challenge: &[u8; 8], target_info: &[u8]) -> Vec<u8> {
    let target_name = proto::string_to_utf16("cld");
    let flags = FLAG_UNICODE | FLAG_NTLM | FLAG_TARGET_INFO | FLAG_VERSION | FLAG_128 | FLAG_56;
    // 结构：sig(8) type(4) name(2+2+4) flags(4) challenge(8) reserved(8) info(2+2+4) version(8)
    let mut msg = Vec::with_capacity(56 + target_name.len() + target_info.len());
    msg.extend_from_slice(NTLMSSP_SIGNATURE);
    msg.extend_from_slice(&NTLMSSP_TYPE2.to_le_bytes());
    let name_off = 56u32;
    msg.extend_from_slice(&(target_name.len() as u16).to_le_bytes());
    msg.extend_from_slice(&(target_name.len() as u16).to_le_bytes());
    msg.extend_from_slice(&name_off.to_le_bytes());
    msg.extend_from_slice(&flags.to_le_bytes());
    msg.extend_from_slice(challenge);
    msg.extend_from_slice(&[0u8; 8]);
    let info_off = (56 + target_name.len()) as u32;
    msg.extend_from_slice(&(target_info.len() as u16).to_le_bytes());
    msg.extend_from_slice(&(target_info.len() as u16).to_le_bytes());
    msg.extend_from_slice(&info_off.to_le_bytes());
    // version 8 字节（10 00 00 00 + build 号，值无实际影响）
    msg.extend_from_slice(&[0x0A, 0x00, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00]);
    msg.extend_from_slice(&target_name);
    msg.extend_from_slice(target_info);
    msg
}

/// 解析 Type3 AUTHENTICATE 消息。
pub fn parse_type3(token: &[u8]) -> Option<AuthRequest> {
    if token.len() < 88 || &token[0..8] != NTLMSSP_SIGNATURE || proto::u32le(token, 8) != NTLMSSP_TYPE3 {
        return None;
    }
    // 字段均为 (len, max, offset) 三元组
    let lm_len = proto::u16le(token, 12) as usize;
    let lm_off = proto::u32le(token, 16) as usize;
    let nt_len = proto::u16le(token, 20) as usize;
    let nt_off = proto::u32le(token, 24) as usize;
    let domain_len = proto::u16le(token, 28) as usize;
    let domain_off = proto::u32le(token, 32) as usize;
    let user_len = proto::u16le(token, 36) as usize;
    let user_off = proto::u32le(token, 40) as usize;
    let _ws_len = proto::u16le(token, 44) as usize;
    let _ws_off = proto::u32le(token, 48) as usize;

    if user_off.checked_add(user_len)? > token.len() {
        return None;
    }
    if domain_off.checked_add(domain_len)? > token.len() {
        return None;
    }
    if nt_off.checked_add(nt_len)? > token.len() || nt_len < 16 {
        return None;
    }
    let _ = lm_off.checked_add(lm_len)?;
    let user = proto::utf16_to_string(&token[user_off..user_off + user_len]);
    let domain = proto::utf16_to_string(&token[domain_off..domain_off + domain_len]);
    let mut nt_proof = [0u8; 16];
    nt_proof.copy_from_slice(&token[nt_off..nt_off + 16]);
    let blob = token[nt_off + 16..nt_off + nt_len].to_vec();
    Some(AuthRequest {
        user,
        domain,
        nt_proof,
        blob,
    })
}

/// 校验 NTLMv2 响应。
///
/// NTLMv2Hash = HMAC-MD5(NTHash, UTF16LE(upper(user)) + UTF16LE(upper(domain)))
/// NTProofStr = HMAC-MD5(NTLMv2Hash, challenge || blob)
pub fn verify_ntlmv2(
    user: &str,
    password: &str,
    domain: &str,
    challenge: &[u8; 8],
    auth: &AuthRequest,
) -> bool {
    let mut id = proto::string_to_utf16(&user.to_uppercase());
    id.extend_from_slice(&proto::string_to_utf16(&domain.to_uppercase()));
    let v2_hash = hmac_md5(&nt_hash(password), &id);
    let mut input = Vec::with_capacity(8 + auth.blob.len());
    input.extend_from_slice(challenge);
    input.extend_from_slice(&auth.blob);
    hmac_md5(&v2_hash, &input) == auth.nt_proof
}

/// 构造目标信息（AV 对）：域名 / 主机名 / DNS 主机名 / 终止符。
pub fn build_target_info(domain: &str, computer: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for (attr, value) in [
        (1u16, domain),          // NbDomainName（impacket 编号，兼作 MsvAvNbDomainName）
        (2u16, computer),        // NbComputerName
        (3u16, "cld.internal"),  // impacket 的 NTLMSSP_AV_DNS_HOSTNAME
        (5u16, "cld.internal"),  // MsvAvDnsHostname（真实 MS-NLMP 编号）
    ] {
        let bytes = proto::string_to_utf16(value);
        out.extend_from_slice(&attr.to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&bytes);
    }
    out.extend_from_slice(&[0u8; 4]); // MsvAvEOL
    out
}

fn window_find<'a>(haystack: &'a [u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
}

// ---------- 最小 SPNEGO DER ----------

/// DER 长度编码。
fn der_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        vec![len as u8]
    } else {
        let bytes = len.to_be_bytes();
        let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len() - 1);
        let mut out = vec![0x80 | (bytes.len() - start) as u8];
        out.extend_from_slice(&bytes[start..]);
        out
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend_from_slice(&der_len(content.len()));
    out.extend_from_slice(content);
    out
}

const SPNEGO_OID: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x02]; // 1.3.6.1.5.5.2
const NTLMSSP_OID: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0A]; // 1.3.6.1.4.1.311.2.2.10

/// NEGOTIATE 响应安全缓冲区：列出 NTLMSSP 机制的 negTokenInit。
pub fn spnego_mech_list() -> Vec<u8> {
    let oid = der_tlv(0x06, SPNEGO_OID);
    let ntlm_oid = der_tlv(0x06, NTLMSSP_OID);
    let mech_types = der_tlv(0x30, &ntlm_oid);
    let mech_list = der_tlv(0xA0, &mech_types);
    let inner = der_tlv(0x30, &[oid.as_slice(), mech_list.as_slice()].concat());
    der_tlv(0xA0, &inner) // CHOICE [0] negTokenInit
}

/// 用 negTokenResp（accept-incomplete）包装 Type2 挑战。
pub fn wrap_challenge_spnego(type2: &[u8]) -> Vec<u8> {
    // negState [0] ENUMERATED accept-incomplete(1)
    let state = der_tlv(0xA0, &der_tlv(0x0A, &[0x01]));
    let token = der_tlv(0xA2, &der_tlv(0x04, type2));
    let inner = [state.as_slice(), token.as_slice()].concat();
    der_tlv(0xA1, &der_tlv(0x30, &inner))
}

/// 最终 accept-completed 响应。
pub fn wrap_accept_completed() -> Vec<u8> {
    let state = der_tlv(0xA0, &der_tlv(0x0A, &[0x00]));
    der_tlv(0xA1, &der_tlv(0x30, &state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntlm_hash_self_consistency() {
        // 同一密码的 NT hash 稳定
        assert_eq!(nt_hash("admin123"), nt_hash("admin123"));
        assert_ne!(nt_hash("admin123"), nt_hash("admin124"));
    }

    #[test]
    fn ntlmv2_roundtrip_via_mirror_client() {
        // 服务端验证与"镜像客户端"实现一致：同算法计算 proof 应相等
        let challenge = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let domain = "";
        let mut id = proto::string_to_utf16(&"admin".to_uppercase());
        id.extend_from_slice(&proto::string_to_utf16(&domain.to_uppercase()));
        let v2_hash = hmac_md5(&nt_hash("pass123"), &id);
        let blob = vec![1u8; 32];
        let mut input = Vec::new();
        input.extend_from_slice(&challenge);
        input.extend_from_slice(&blob);
        let proof = hmac_md5(&v2_hash, &input);
        let auth = AuthRequest {
            user: "admin".into(),
            domain: domain.into(),
            nt_proof: proof,
            blob,
        };
        assert!(verify_ntlmv2("admin", "pass123", "", &challenge, &auth));
        assert!(!verify_ntlmv2("admin", "wrong", "", &challenge, &auth));
    }

    #[test]
    fn spnego_wrapping_is_parseable() {
        let t2 = build_type2(&[9; 8], &build_target_info("CLD", "CLD"));
        let wrapped = wrap_challenge_spnego(&t2);
        // 包装后仍能在其中找到 NTLMSSP 消息
        assert!(find_ntlmssp_token(&wrapped).is_some());
        assert_eq!(
            ntlm_message_type(find_ntlmssp_token(&wrapped).unwrap()),
            Some(NTLMSSP_TYPE2)
        );
        let done = wrap_accept_completed();
        assert!(find_ntlmssp_token(&done).is_none());
    }

    #[test]
    fn type3_parse_roundtrip() {
        // 用镜像算法构造一个 Type3 形状的消息（字段三元组布局）
        let challenge = [7u8; 8];
        let blob = vec![9u8; 24];
        let id = proto::string_to_utf16(&"user1".to_uppercase());
        let v2 = hmac_md5(&nt_hash("pw"), &id);
        let mut input = Vec::new();
        input.extend_from_slice(&challenge);
        input.extend_from_slice(&blob);
        let proof = hmac_md5(&v2, &input);
        let mut nt = Vec::new();
        nt.extend_from_slice(&proof);
        nt.extend_from_slice(&blob);
        let user = proto::string_to_utf16("user1");
        let dom = vec![];
        let mut msg = Vec::new();
        msg.extend_from_slice(NTLMSSP_SIGNATURE);
        msg.extend_from_slice(&NTLMSSP_TYPE3.to_le_bytes());
        let mut put = |len: u16, off: u32| {
            msg.extend_from_slice(&len.to_le_bytes());
            msg.extend_from_slice(&len.to_le_bytes());
            msg.extend_from_slice(&off.to_le_bytes());
        };
        put(0, 88); // LM
        let nt_off = 88u32;
        put(nt.len() as u16, nt_off as u32); // NT
        let dom_off = (88 + nt.len()) as u32;
        put(dom.len() as u16, dom_off); // domain
        let user_off = dom_off + dom.len() as u32;
        put(user.len() as u16, user_off); // user
        put(0, user_off + user.len() as u32); // workstation
        put(0, 0); // session key
        msg.extend_from_slice(&[0u8; 8]); // neg flags
        while msg.len() < 88 {
            msg.push(0);
        }
        msg.extend_from_slice(&nt);
        msg.extend_from_slice(&dom);
        msg.extend_from_slice(&user);
        let auth = parse_type3(&msg).expect("parse");
        assert_eq!(auth.user, "user1");
        assert!(verify_ntlmv2("user1", "pw", "", &challenge, &auth));
    }
}
