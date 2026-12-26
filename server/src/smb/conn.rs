//! SMB 连接状态机与命令分发（每个 TCP 连接一个任务，单线程串行处理请求）。
//!
//! 数据面约定：
//! - 路径解析统一走 `fs_path::resolve_fs_path`（与 WebDAV / `/.cld/api/files/*` 同一入口）；
//! - 写入 / 删除 / 改名 / 建目录统一走 `FileService`（版本快照、回收站、配额、变更日志全部生效）；
//! - 权限按 SMB 登录账号（即服务端用户），经 `AccessControl::can_access` 裁决；
//! - 功能验证级限制：无 oplock/租约、无签名/加密、原地覆写不产生版本快照（仅记变更）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use hyper::Method;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::auth::AuthHandle;
use crate::file_service::{FileService, QuotaExceeded, ReservedPath};
use crate::fs_path::{
    is_temp_file_name, is_valid_request_component, resolve_fs_path, FsPathResolution,
};
use crate::smb::info::{self, DirEntryInfo, FileInfoTimes};
use crate::smb::ntlm;
use crate::smb::proto::{self, SmbHeader};
use crate::smb::SmbSettings;

/// 每连接固定会话 ID（SMB 会话随连接生灭，无需跨连接复用）。
const SESSION_ID: u64 = 1;

/// Close 一个不存在的句柄时返回的状态。
const STATUS_FILE_CLOSED: u32 = 0xC000_0010;

/// SMB 网关共享上下文（每个连接克隆一份引用数据）。
#[derive(Clone)]
pub struct SmbContext {
    pub root: PathBuf,
    pub files: FileService,
    pub auth: AuthHandle,
    pub settings: Arc<SmbSettings>,
}

#[derive(Debug, Clone)]
struct Session {
    /// 登录的服务端用户（权限 / 配额 / 归属裁决）。
    user: String,
    /// 建立会话时的 SMB 凭据版本；凭据变更（改密/删用户）后旧会话失效。
    epoch: u64,
}

#[derive(Debug)]
struct OpenEntry {
    path: PathBuf,
    /// 相对路径（`a/b/c`，根为空串）。
    rel: String,
    is_dir: bool,
    file: Option<tokio::fs::File>,
    writable: bool,
    wrote: bool,
    delete_pending: bool,
    actor: String,
    enum_state: Option<EnumState>,
}

#[derive(Debug)]
struct EnumState {
    pattern: String,
    entries: Vec<DirEntryInfo>,
    cursor: usize,
}

/// 单个 SMB 连接。
pub struct Connection {
    ctx: SmbContext,
    session: Option<Session>,
    pending_challenge: Option<[u8; 8]>,
    trees: std::collections::HashSet<u32>,
    next_tree_id: u32,
    opens: HashMap<u64, OpenEntry>,
    next_file_id: u64,
}

impl Connection {
    pub fn new(ctx: SmbContext) -> Connection {
        Connection {
            ctx,
            session: None,
            pending_challenge: None,
            trees: Default::default(),
            next_tree_id: 1,
            opens: HashMap::new(),
            next_file_id: 1,
        }
    }

    // ---------- 基础设施 ----------

    fn respond(
        &self,
        hdr: &SmbHeader,
        status: u32,
        body: &[u8],
        extra: &[u8],
        session_id: u64,
    ) -> Vec<u8> {
        let mut resp = proto::build_header(
            hdr.command,
            status,
            hdr.credit_charge,
            hdr.message_id,
            session_id,
            hdr.tree_id,
        )
        .to_vec();
        resp.extend_from_slice(body);
        resp.extend_from_slice(extra);
        resp
    }

    /// 仅头的错误响应（SMB2 错误响应规范形态）。
    fn error(&self, hdr: &SmbHeader, status: u32) -> Vec<u8> {
        self.respond(hdr, status, &[], &[], hdr.session_id)
    }

    /// 校验会话；错误时直接返回已构造的响应（凭据变更后旧会话返回 SESSION_DELETED）。
    fn session_for(&self, hdr: &SmbHeader) -> Result<Session, Vec<u8>> {
        match &self.session {
            Some(s) if s.epoch == self.ctx.auth.smb_epoch() => Ok(s.clone()),
            _ => Err(self.error(hdr, proto::STATUS_USER_SESSION_DELETED)),
        }
    }

    fn require_tree(&self, hdr: &SmbHeader) -> Result<(), Vec<u8>> {
        if tree_command(hdr.command) && !self.trees.contains(&hdr.tree_id) {
            return Err(self.error(hdr, proto::STATUS_INVALID_PARAMETER));
        }
        Ok(())
    }

    async fn can(&self, user: &str, rel: &str, method: &Method) -> bool {
        self.ctx
            .auth
            .can_access(Some(user), rel, method, &self.ctx.root)
            .await
    }

    // ---------- 连接入口 ----------

    /// 读取并处理一条 NBSS 连接上的全部请求，直到对端断开。
    pub async fn run(mut self, stream: TcpStream) -> anyhow::Result<()> {
        stream.set_nodelay(true).ok();
        let (mut reader, mut writer) = stream.into_split();
        loop {
            let mut nbss = [0u8; 4];
            reader.read_exact(&mut nbss).await?;
            let len = u32::from_be_bytes([0, nbss[1], nbss[2], nbss[3]]) as usize;
            if len < proto::HEADER_LEN || len > 8 * 1024 * 1024 {
                anyhow::bail!("SMB 帧长度非法: {len}");
            }
            let mut frame = vec![0u8; len];
            reader.read_exact(&mut frame).await?;

            let mut responses = Vec::new();
            let mut off = 0usize;
            while off < frame.len() {
                // SMB1 风格的多协议协商（老客户端 / impacket 先探测 "SMB 2.???"）
                if frame[off] == 0xFF && frame[off + 1..off + 4] == *b"SMB" {
                    if frame[off + 4] != 0x72 {
                        anyhow::bail!("不支持 SMB1 命令 0x{:02X}", frame[off + 4]);
                    }
                    match parse_smb1_negotiate_dialects(&frame[off..]) {
                        Some(_) => {
                            responses.push(self.negotiate_response(proto::DIALECT_2_0_2, hdrless_message_id(&frame[off..])));
                        }
                        None => anyhow::bail!("SMB1 协商不含 SMB2 方言"),
                    }
                    break; // wildcard 协商单独成帧
                }
                let hdr = match SmbHeader::parse(&frame[off..]) {
                    Some(h) => h,
                    None => anyhow::bail!("SMB2 头协议 ID 不匹配"),
                };
                let msg_end = if hdr.next_command == 0 {
                    frame.len()
                } else {
                    off + hdr.next_command as usize
                };
                let msg = &frame[off..msg_end];
                responses.push(self.dispatch(&hdr, msg).await);
                if hdr.next_command == 0 {
                    break;
                }
                off = msg_end;
            }
            for resp in responses {
                writer.write_all(&proto::nbss_frame(&resp)).await?;
            }
        }
    }

    // ---------- 命令分发 ----------

    async fn dispatch(&mut self, hdr: &SmbHeader, msg: &[u8]) -> Vec<u8> {
        let body = &msg[proto::HEADER_LEN..];

        match hdr.command {
            proto::CMD_NEGOTIATE => self.on_negotiate(hdr, body),
            proto::CMD_SESSION_SETUP => self.on_session_setup(hdr, msg, body).await,
            proto::CMD_LOGOFF => self.on_logoff(hdr),
            proto::CMD_TREE_CONNECT => self.on_tree_connect(hdr, msg, body).await,
            proto::CMD_TREE_DISCONNECT => {
                self.trees.remove(&hdr.tree_id);
                self.respond(hdr, proto::STATUS_SUCCESS, &[4, 0, 0, 0], &[], hdr.session_id)
            }
            proto::CMD_CREATE => self.on_create(hdr, msg, body).await,
            proto::CMD_CLOSE => self.on_close(hdr, body).await,
            proto::CMD_FLUSH => self.on_flush(hdr, body).await,
            proto::CMD_READ => self.on_read(hdr, body).await,
            proto::CMD_WRITE => self.on_write(hdr, msg, body).await,
            proto::CMD_LOCK => {
                self.respond(hdr, proto::STATUS_SUCCESS, &[4, 0, 0, 0], &[], hdr.session_id)
            }
            proto::CMD_IOCTL => self.error(hdr, proto::STATUS_NOT_SUPPORTED),
            proto::CMD_CANCEL => self.error(hdr, proto::STATUS_CANCELLED),
            proto::CMD_ECHO => self.respond(hdr, proto::STATUS_SUCCESS, &[4, 0, 0, 0], &[], 0),
            proto::CMD_QUERY_DIRECTORY => self.on_query_directory(hdr, msg, body).await,
            proto::CMD_CHANGE_NOTIFY => self.error(hdr, proto::STATUS_NOT_SUPPORTED),
            proto::CMD_QUERY_INFO => self.on_query_info(hdr, body).await,
            proto::CMD_SET_INFO => self.on_set_info(hdr, msg, body).await,
            proto::CMD_OPLOCK_BREAK => self.error(hdr, proto::STATUS_NOT_SUPPORTED),
            _ => self.error(hdr, proto::STATUS_NOT_SUPPORTED),
        }
    }

    fn on_negotiate(&mut self, hdr: &SmbHeader, body: &[u8]) -> Vec<u8> {
        if body.len() < 36 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let count = proto::u16le(body, 2) as usize;
        let mut dialect = proto::DIALECT_2_0_2;
        for i in 0..count {
            let off = 36 + i * 2;
            if off + 2 > body.len() {
                break;
            }
            let d = proto::u16le(body, off);
            if d > dialect && d <= proto::DIALECT_2_1_0 {
                dialect = d;
            }
        }
        let body_and_token = self.negotiate_response_body(dialect);
        self.respond(hdr, proto::STATUS_SUCCESS, &body_and_token.0, &body_and_token.1, hdr.session_id)
    }

    /// 构造 NEGOTIATE 响应（SMB2 与 SMB1 wildcard 协商共用）。
    fn negotiate_response(&self, dialect: u16, message_id: u64) -> Vec<u8> {
        let (body, token) = self.negotiate_response_body(dialect);
        let mut resp = proto::build_header(
            proto::CMD_NEGOTIATE,
            proto::STATUS_SUCCESS,
            1,
            message_id,
            0,
            0,
        )
        .to_vec();
        resp.extend_from_slice(&body);
        resp.extend_from_slice(&token);
        resp
    }

    fn negotiate_response_body(&self, dialect: u16) -> (Vec<u8>, Vec<u8>) {
        let guid = *uuid::Uuid::new_v4().as_bytes();
        let token = ntlm::spnego_mech_list();
        let max_io = 1u32 << 20;
        let mut b = vec![0u8; 64];
        proto::set_u16le(&mut b, 0, 65); // StructureSize
        proto::set_u16le(&mut b, 2, 0); // SecurityMode：不启用签名
        proto::set_u16le(&mut b, 4, dialect);
        b[8..24].copy_from_slice(&guid);
        proto::set_u32le(&mut b, 24, 0); // Capabilities
        proto::set_u32le(&mut b, 28, max_io); // MaxTransactionSize
        proto::set_u32le(&mut b, 32, max_io); // MaxReadSize
        proto::set_u32le(&mut b, 36, max_io); // MaxWriteSize
        proto::set_u64le(&mut b, 40, proto::filetime_now() as u64);
        proto::set_u64le(&mut b, 48, proto::filetime_now() as u64);
        proto::set_u16le(&mut b, 56, proto::HEADER_LEN as u16 + 64); // SecurityBufferOffset
        proto::set_u16le(&mut b, 58, token.len() as u16);
        (b, token)
    }

    async fn on_session_setup(&mut self, hdr: &SmbHeader, msg: &[u8], body: &[u8]) -> Vec<u8> {
        if body.len() < 32 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        // 字段序：StructureSize(2) Flags(1) SecurityMode(1) Capabilities(4) Channel(4)
        // SecurityBufferOffset@12 SecurityBufferLength@14 PreviousSessionId@16
        let buf_off = proto::u16le(body, 12) as usize;
        let buf_len = proto::u16le(body, 14) as usize;
        let token_area = if buf_off >= msg.len() || buf_off + buf_len > msg.len() {
            &[][..]
        } else {
            &msg[buf_off..buf_off + buf_len]
        };
        let token = ntlm::find_ntlmssp_token(token_area).unwrap_or(token_area);

        match ntlm::ntlm_message_type(token) {
            Some(1) => {
                // NTLM NEGOTIATE → 下发 Type2 挑战
                let mut challenge = [0u8; 8];
                challenge.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..8]);
                self.pending_challenge = Some(challenge);
                let tinfo = ntlm::build_target_info("CLD", "CLD");
                let wrapped = ntlm::wrap_challenge_spnego(&ntlm::build_type2(&challenge, &tinfo));
                let mut b = vec![0u8; 8];
                proto::set_u16le(&mut b, 0, 9); // StructureSize
                proto::set_u16le(&mut b, 2, 0); // SessionFlags
                proto::set_u16le(&mut b, 4, proto::HEADER_LEN as u16 + 8);
                proto::set_u16le(&mut b, 6, wrapped.len() as u16);
                self.respond(
                    hdr,
                    proto::STATUS_MORE_PROCESSING_REQUIRED,
                    &b,
                    &wrapped,
                    SESSION_ID,
                )
            }
            Some(3) => {
                let Some(auth) = ntlm::parse_type3(token) else {
                    warn!("SMB NTLM Type3 解析失败（len={}）", token.len());
                    return self.error(hdr, proto::STATUS_LOGON_FAILURE);
                };
                let Some(challenge) = self.pending_challenge else {
                    return self.error(hdr, proto::STATUS_LOGON_FAILURE);
                };
                let cred = self.ctx.auth.smb_lookup(&auth.user);
                let verified = match &cred {
                    Some(c) => {
                        ntlm::verify_ntlmv2_nt_hash(&auth.user, &c.nt_hash, &auth.domain, &challenge, &auth)
                    }
                    None => false,
                };
                self.pending_challenge = None;
                if !verified {
                    warn!("SMB 登录失败：用户 {}（账号不存在或密码错误）", auth.user);
                    return self.error(hdr, proto::STATUS_LOGON_FAILURE);
                }
                let c = cred.expect("checked");
                info!("SMB 登录成功：{}", c.username);
                self.session = Some(Session {
                    user: c.username,
                    epoch: self.ctx.auth.smb_epoch(),
                });
                let done = ntlm::wrap_accept_completed();
                let mut b = vec![0u8; 8];
                proto::set_u16le(&mut b, 0, 9);
                proto::set_u16le(&mut b, 2, 0);
                proto::set_u16le(&mut b, 4, proto::HEADER_LEN as u16 + 8);
                proto::set_u16le(&mut b, 6, done.len() as u16);
                self.respond(hdr, proto::STATUS_SUCCESS, &b, &done, SESSION_ID)
            }
            _ => self.error(hdr, proto::STATUS_LOGON_FAILURE),
        }
    }

    fn on_logoff(&mut self, hdr: &SmbHeader) -> Vec<u8> {
        self.session = None;
        self.trees.clear();
        self.opens.clear();
        self.respond(hdr, proto::STATUS_SUCCESS, &[4, 0, 0, 0], &[], hdr.session_id)
    }

    async fn on_tree_connect(&mut self, hdr: &SmbHeader, msg: &[u8], body: &[u8]) -> Vec<u8> {
        let session = match self.session_for(hdr) {
            Ok(s) => s,
            Err(resp) => return resp,
        };
        if body.len() < 8 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let path_off = proto::u16le(body, 4) as usize;
        let path_len = proto::u16le(body, 6) as usize;
        let path = if path_off + path_len <= msg.len() {
            proto::utf16_to_string(&msg[path_off..path_off + path_len])
        } else {
            String::new()
        };
        let share = path
            .rsplit(['\\', '/'])
            .find(|s| !s.is_empty())
            .unwrap_or("");
        if !share.eq_ignore_ascii_case(&self.ctx.settings.share) {
            warn!("SMB TreeConnect 拒绝未知共享: {path}");
            return self.error(hdr, proto::STATUS_OBJECT_PATH_NOT_FOUND);
        }
        let tree_id = self.next_tree_id;
        self.next_tree_id += 1;
        self.trees.insert(tree_id);
        let rw = self.can(&session.user, "", &Method::PUT).await;
        let max_access = if rw { 0x001F_01FFu32 } else { 0x0012_0089 };
        let mut b = vec![0u8; 16];
        proto::set_u16le(&mut b, 0, 16); // StructureSize
        b[2] = 0x01; // ShareType: disk
        proto::set_u32le(&mut b, 4, 0); // ShareFlags
        proto::set_u32le(&mut b, 8, 0); // Capabilities
        proto::set_u32le(&mut b, 12, max_access);
        let mut resp = self.respond(hdr, proto::STATUS_SUCCESS, &b, &[], hdr.session_id);
        // 新 TreeId 必须写在响应头里（TREE_CONNECT Response 的 TreeId 即分配结果）
        proto::set_u32le(&mut resp, 36, tree_id);
        resp
    }

    async fn on_create(&mut self, hdr: &SmbHeader, msg: &[u8], body: &[u8]) -> Vec<u8> {
        let session = match self.session_for(hdr) {
            Ok(s) => s,
            Err(resp) => return resp,
        };
        if let Err(resp) = self.require_tree(hdr) {
            return resp;
        }
        let actor = session.user.clone();
        if body.len() < 56 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let desired_access = proto::u32le(body, 24);
        let create_opts = proto::u32le(body, 40);
        let disposition = proto::u32le(body, 36);
        let name_off = proto::u16le(body, 44) as usize;
        let name_len = proto::u16le(body, 46) as usize;
        let name = if name_off + name_len <= msg.len() {
            proto::utf16_to_string(&msg[name_off..name_off + name_len])
        } else {
            String::new()
        };
        let rel = info::normalize_smb_rel(&name);
        if !rel.is_empty()
            && rel
                .split('/')
                .any(|p| p == ".." || !is_valid_request_component(p))
        {
            return self.error(hdr, proto::STATUS_ACCESS_DENIED);
        }
        let path = match resolve_fs_path(&self.ctx.root, &rel).await {
            FsPathResolution::Found(p) => p,
            FsPathResolution::Alias | FsPathResolution::Invalid => {
                return self.error(hdr, proto::STATUS_ACCESS_DENIED);
            }
        };

        let want_directory = create_opts & 0x0000_0001 != 0; // FILE_DIRECTORY_FILE
        let write_intent = matches!(
            disposition,
            proto::DISP_SUPERSEDE
                | proto::DISP_OVERWRITE
                | proto::DISP_OVERWRITE_IF
                | proto::DISP_CREATE
        ) || desired_access
            & (proto::ACCESS_FILE_WRITE_DATA
                | proto::ACCESS_FILE_APPEND_DATA
                | proto::ACCESS_DELETE
                | proto::ACCESS_GENERIC_WRITE
                | proto::ACCESS_GENERIC_ALL)
            != 0;
        let method = if write_intent || want_directory {
            &Method::PUT
        } else {
            &Method::GET
        };
        if !self.can(&actor, &rel, method).await {
            return self.error(hdr, proto::STATUS_ACCESS_DENIED);
        }

        let meta = fs::symlink_metadata(&path).await.ok();
        if let Err(st) = self
            .materialize(&path, &actor, disposition, want_directory, meta.as_ref())
            .await
        {
            return self.error(hdr, st);
        }
        let meta = fs::symlink_metadata(&path).await.ok();
        let (is_dir, size, attrs, times) = match &meta {
            Some(m) => (m.is_dir(), m.len(), map_attrs(m, &rel), file_times(m)),
            None => (false, 0, proto::FILE_ATTR_NORMAL, FileInfoTimes::default()),
        };

        let file = if is_dir {
            None
        } else {
            match fs::OpenOptions::new()
                .read(true)
                .write(write_intent)
                .open(&path)
                .await
            {
                Ok(f) => Some(f),
                Err(e) => return self.error(hdr, io_status(&e)),
            }
        };
        let file_id = self.next_file_id;
        self.next_file_id += 1;
        self.opens.insert(
            file_id,
            OpenEntry {
                path,
                rel,
                is_dir,
                file,
                writable: write_intent && !is_dir,
                // create/overwrite 已在 materialize 内经 FileService 记录变更，这里不再重复
                wrote: false,
                delete_pending: false,
                actor,
                enum_state: None,
            },
        );

        let action = match disposition {
            proto::DISP_CREATE => proto::ACTION_CREATED,
            proto::DISP_OVERWRITE | proto::DISP_SUPERSEDE => proto::ACTION_OVERWRITTEN,
            _ if meta.is_none() => proto::ACTION_CREATED,
            _ => proto::ACTION_OPENED,
        };
        let mut b = vec![0u8; 88];
        proto::set_u16le(&mut b, 0, 34); // StructureSize
        proto::set_u32le(&mut b, 4, action);
        proto::set_u64le(&mut b, 8, times.ctime as u64);
        proto::set_u64le(&mut b, 16, times.atime as u64);
        proto::set_u64le(&mut b, 24, times.mtime as u64);
        proto::set_u64le(&mut b, 32, times.mtime as u64);
        proto::set_u64le(&mut b, 40, if is_dir { 0 } else { size });
        proto::set_u64le(&mut b, 48, if is_dir { 0 } else { size });
        proto::set_u32le(&mut b, 56, attrs);
        proto::set_u64le(&mut b, 64, file_id); // FileId
        self.respond(hdr, proto::STATUS_SUCCESS, &b, &[], hdr.session_id)
    }

    /// 按 disposition 落实「存在性 + 截断/新建」语义，统一经 FileService。
    async fn materialize(
        &self,
        path: &std::path::Path,
        actor: &str,
        disposition: u32,
        want_directory: bool,
        meta: Option<&std::fs::Metadata>,
    ) -> Result<(), u32> {
        let exists = meta.is_some();
        let is_dir = meta.map(|m| m.is_dir()).unwrap_or(false);
        // 空写入：新建文件 / 截断覆盖；走 StagedWrite（配额、版本快照、变更记录）。
        let empty_write = || async {
            let sw = self
                .ctx
                .files
                .begin_write(path, actor)
                .await
                .map_err(|e| service_status(&e))?;
            sw.finish().await.map_err(|e| service_status(&e))
        };
        match disposition {
            proto::DISP_OPEN => {
                if !exists {
                    return Err(proto::STATUS_OBJECT_NAME_NOT_FOUND);
                }
                if want_directory && !is_dir {
                    return Err(proto::STATUS_NOT_A_DIRECTORY);
                }
                Ok(())
            }
            proto::DISP_CREATE => {
                if exists {
                    return Err(proto::STATUS_OBJECT_NAME_COLLISION);
                }
                if want_directory {
                    self.ctx
                        .files
                        .create_dir(path, actor)
                        .await
                        .map_err(|e| service_status(&e))
                } else {
                    empty_write().await
                }
            }
            proto::DISP_OPEN_IF => {
                if exists {
                    if want_directory && !is_dir {
                        return Err(proto::STATUS_NOT_A_DIRECTORY);
                    }
                    Ok(())
                } else if want_directory {
                    self.ctx
                        .files
                        .create_dir(path, actor)
                        .await
                        .map_err(|e| service_status(&e))
                } else {
                    empty_write().await
                }
            }
            proto::DISP_OVERWRITE | proto::DISP_OVERWRITE_IF | proto::DISP_SUPERSEDE => {
                if exists && is_dir {
                    return Err(proto::STATUS_FILE_IS_A_DIRECTORY);
                }
                if !exists && disposition == proto::DISP_OVERWRITE {
                    return Err(proto::STATUS_OBJECT_NAME_NOT_FOUND);
                }
                empty_write().await
            }
            _ => Err(proto::STATUS_INVALID_PARAMETER),
        }
    }

    async fn on_close(&mut self, hdr: &SmbHeader, body: &[u8]) -> Vec<u8> {
        if body.len() < 24 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let file_id = proto::u64le(body, 8);
        let Some(mut e) = self.opens.remove(&file_id) else {
            return self.error(hdr, STATUS_FILE_CLOSED);
        };
        if let Some(f) = e.file.take() {
            let _ = f.sync_all().await;
        }
        if e.wrote && !e.is_dir {
            self.ctx
                .files
                .record_change(&format!("/{}", e.rel), "put", &e.actor, "smb")
                .await;
        }
        let mut status = proto::STATUS_SUCCESS;
        if e.delete_pending {
            if let Err(err) = self
                .ctx
                .files
                .remove_entry(&e.path, e.is_dir, &e.actor)
                .await
            {
                warn!("SMB 删除失败 {}: {err:#}", e.rel);
                status = service_status(&err);
            }
        }
        self.respond(hdr, status, &[60, 0, 0, 0], &[], hdr.session_id)
    }

    async fn on_flush(&self, hdr: &SmbHeader, body: &[u8]) -> Vec<u8> {
        if body.len() < 24 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let file_id = proto::u64le(body, 8);
        if let Some(e) = self.opens.get(&file_id) {
            if let Some(f) = &e.file {
                let _ = f.sync_data().await;
            }
        }
        self.respond(hdr, proto::STATUS_SUCCESS, &[4, 0, 0, 0], &[], hdr.session_id)
    }

    async fn on_read(&mut self, hdr: &SmbHeader, body: &[u8]) -> Vec<u8> {
        if body.len() < 48 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let read_len = proto::u32le(body, 4) as usize;
        let offset = proto::u64le(body, 8);
        let file_id = proto::u64le(body, 16);
        let Some(e) = self.opens.get_mut(&file_id) else {
            return self.error(hdr, STATUS_FILE_CLOSED);
        };
        if e.is_dir || e.file.is_none() {
            return self.error(hdr, proto::STATUS_ACCESS_DENIED);
        }
        let read_len = read_len.min(8 * 1024 * 1024);
        let mut buf = vec![0u8; read_len];
        let f = e.file.as_mut().expect("checked");
        if let Err(err) = f.seek(std::io::SeekFrom::Start(offset)).await {
            return self.error(hdr, io_status(&err));
        }
        let n = match f.read(&mut buf).await {
            Ok(n) => n,
            Err(err) => return self.error(hdr, io_status(&err)),
        };
        buf.truncate(n);
        let mut b = vec![0u8; 16];
        proto::set_u16le(&mut b, 0, 17); // StructureSize（含 1 字节 buffer 标记）
        proto::set_u16le(&mut b, 2, proto::HEADER_LEN as u16 + 16); // DataOffset
        proto::set_u32le(&mut b, 4, n as u32);
        self.respond(hdr, proto::STATUS_SUCCESS, &b, &buf, hdr.session_id)
    }

    async fn on_write(&mut self, hdr: &SmbHeader, msg: &[u8], body: &[u8]) -> Vec<u8> {
        if body.len() < 48 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let data_off = proto::u16le(body, 2) as usize;
        let data_len = proto::u32le(body, 4) as usize;
        let offset = proto::u64le(body, 8);
        let file_id = proto::u64le(body, 16);
        let Some(e) = self.opens.get_mut(&file_id) else {
            return self.error(hdr, STATUS_FILE_CLOSED);
        };
        if !e.writable {
            return self.error(hdr, proto::STATUS_ACCESS_DENIED);
        }
        let data = if data_off + data_len <= msg.len() {
            &msg[data_off..data_off + data_len]
        } else {
            &[][..]
        };
        let write_result = {
            let Some(f) = e.file.as_mut() else {
                return self.error(hdr, proto::STATUS_ACCESS_DENIED);
            };
            match f.seek(std::io::SeekFrom::Start(offset)).await {
                Err(err) => Err(io_status(&err)),
                Ok(_) => match f.write_all(data).await {
                    Ok(_) => Ok(data.len()),
                    Err(err) => Err(io_status(&err)),
                },
            }
        };
        match write_result {
            Ok(n) => {
                e.wrote = true;
                let mut b = vec![0u8; 16];
                proto::set_u16le(&mut b, 0, 17); // StructureSize
                proto::set_u32le(&mut b, 4, n as u32); // Count
                self.respond(hdr, proto::STATUS_SUCCESS, &b, &[], hdr.session_id)
            }
            Err(status) => self.error(hdr, status),
        }
    }

    async fn on_query_directory(&mut self, hdr: &SmbHeader, msg: &[u8], body: &[u8]) -> Vec<u8> {
        if body.len() < 32 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let class = body[2];
        let flags = body[3];
        let out_max_raw = proto::u32le(body, 4) as usize;
        let file_id = proto::u64le(body, 8);
        let pat_off = proto::u16le(body, 24) as usize;
        let pat_len = proto::u16le(body, 26) as usize;

        if !matches!(class, 1 | 2 | 3 | 12 | 37 | 38) {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let Some(e) = self.opens.get_mut(&file_id) else {
            return self.error(hdr, STATUS_FILE_CLOSED);
        };
        if !e.is_dir {
            return self.error(hdr, proto::STATUS_NOT_A_DIRECTORY);
        }
        let new_pattern = if pat_len > 0 && pat_off + pat_len <= msg.len() {
            Some(info::normalize_smb_rel(&proto::utf16_to_string(
                &msg[pat_off..pat_off + pat_len],
            )))
        } else {
            None
        };
        let pattern = new_pattern
            .or_else(|| e.enum_state.as_ref().map(|s| s.pattern.clone()))
            .unwrap_or_else(|| "*".to_string());
        let restart = flags & 0x01 != 0;
        let need_rebuild = restart
            || e.enum_state
                .as_ref()
                .map(|s| s.pattern != pattern)
                .unwrap_or(true);
        if need_rebuild {
            let dir = e.path.clone();
            let entries = list_dir(&dir, &pattern).await;
            e.enum_state = Some(EnumState {
                pattern: pattern.clone(),
                entries,
                cursor: 0,
            });
        }
        let state = e.enum_state.as_mut().expect("just ensured");
        if state.cursor >= state.entries.len() {
            let mut b = vec![0u8; 8];
            proto::set_u16le(&mut b, 0, 9);
            return self.respond(
                hdr,
                proto::STATUS_NO_MORE_FILES,
                &b,
                &[],
                hdr.session_id,
            );
        }
        let max = if out_max_raw == 0 {
            65536
        } else {
            out_max_raw
        };
        let mut buf: Vec<u8> = Vec::with_capacity(max.min(1024 * 1024));
        let mut last_entry_base: Option<usize> = None;
        while state.cursor < state.entries.len() {
            let entry = state.entries[state.cursor].clone();
            let mut scratch = Vec::new();
            info::write_dir_entry(&mut scratch, class, &entry, false);
            if buf.len() + scratch.len() > max {
                break;
            }
            last_entry_base = Some(buf.len());
            buf.extend_from_slice(&scratch);
            state.cursor += 1;
            if flags & 0x02 != 0 {
                break; // single entry
            }
        }
        if buf.is_empty() {
            let mut b = vec![0u8; 8];
            proto::set_u16le(&mut b, 0, 9);
            return self.respond(hdr, proto::STATUS_NO_MORE_FILES, &b, &[], hdr.session_id);
        }
        // 最后一条条目的 NextEntryOffset 必须为 0（客户端靠它停止解析）
        if let Some(base) = last_entry_base {
            proto::set_u32le(&mut buf, base, 0);
        }
        let mut b = vec![0u8; 8];
        proto::set_u16le(&mut b, 0, 9);
        proto::set_u16le(&mut b, 2, proto::HEADER_LEN as u16 + 8); // FieldOffset
        proto::set_u32le(&mut b, 4, buf.len() as u32);
        self.respond(hdr, proto::STATUS_SUCCESS, &b, &buf, hdr.session_id)
    }

    async fn on_query_info(&mut self, hdr: &SmbHeader, body: &[u8]) -> Vec<u8> {
        if body.len() < 34 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let info_type = body[2];
        let class = body[3];
        // MS-SMB2：FileId@16（body 24 字节）；impacket 多了 AdditionalInformation/Flags，
        // FileId@24（body ≥40）。按 body 长度区分两种布局。
        let file_id = if body.len() >= 40 {
            proto::u64le(body, 24)
        } else {
            proto::u64le(body, 16)
        };
        let share = self.ctx.settings.share.clone();
        let session_ok = self
            .session
            .as_ref()
            .is_some_and(|s| s.epoch == self.ctx.auth.smb_epoch());
        if !session_ok {
            return self.error(hdr, proto::STATUS_USER_SESSION_DELETED);
        }

        if info_type == 2 {
            // 文件系统信息（无需打开句柄）
            let buf = match class {
                1 => info::build_fs_volume_info("cld", 0x434C_4431),
                3 => info::build_fs_size_info(1 << 40, 1 << 39),
                4 => info::build_fs_device_info(),
                5 => info::build_fs_attribute_info(),
                7 => info::build_fs_full_size_info(1 << 40, 1 << 39),
                _ => return self.error(hdr, proto::STATUS_INVALID_PARAMETER),
            };
            return finish_query_info(hdr, buf);
        }
        if info_type != 1 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let Some(e) = self.opens.get(&file_id) else {
            return self.error(hdr, STATUS_FILE_CLOSED);
        };
        let meta = fs::symlink_metadata(&e.path).await.ok();
        let (size, attrs, times) = match &meta {
            Some(m) => (m.len(), map_attrs(m, &e.rel), file_times(m)),
            None => (0, proto::FILE_ATTR_NORMAL, FileInfoTimes::default()),
        };
        let display = format!("\\{}\\{}", share, e.rel.replace('/', "\\"));
        let buf = match class {
            4 => info::build_file_basic_info(&times, attrs),
            5 => info::build_file_standard_info(size, e.is_dir, e.delete_pending),
            6 => vec![0u8; 8],                             // FileInternalInformation
            7 => vec![0u8; 4],                             // FileEaInformation
            8 => 0x0012_019Fu32.to_le_bytes().to_vec(),    // FileAccessInformation
            9 | 48 => info::build_file_name_info(&display), // File(Name)Information
            14 => vec![0u8; 8],                            // FilePositionInformation
            18 => info::build_file_all_info(
                &times,
                attrs,
                size,
                e.is_dir,
                e.delete_pending,
                &display,
            ),
            35 => {
                let mut b = Vec::with_capacity(8);
                b.extend_from_slice(&attrs.to_le_bytes());
                b.extend_from_slice(&0u32.to_le_bytes()); // ReparseTag
                b
            }
            _ => return self.error(hdr, proto::STATUS_INVALID_PARAMETER),
        };
        finish_query_info(hdr, buf)
    }

    async fn on_set_info(&mut self, hdr: &SmbHeader, msg: &[u8], body: &[u8]) -> Vec<u8> {
        if body.len() < 28 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        // 线上布局：body[2]=InfoType、body[3]=FileInfoClass（与 QUERY_INFO 一致）
        let info_type = body[2];
        let class = body[3];
        let buf_len = proto::u32le(body, 4) as usize;
        // 布局区分：MS-SMB2 2.2.39 固定部分 28 字节（BufferOffset@8 / FileId@12）；
        // impacket 多一个 AdditionalInformation@12，共 32 字节（BufferOffset@8 / FileId@16）。
        // 按实际 body 长度区分。
        let (buf_off, file_id) = if body.len() >= 32 {
            (proto::u16le(body, 8) as usize, proto::u64le(body, 16))
        } else {
            (proto::u16le(body, 8) as usize, proto::u64le(body, 12))
        };
        if info_type != 1 {
            return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
        }
        let buf: &[u8] = if buf_off + buf_len <= msg.len() {
            &msg[buf_off..buf_off + buf_len]
        } else {
            &[][..]
        };
        let Some(e) = self.opens.get(&file_id) else {
            return self.error(hdr, STATUS_FILE_CLOSED);
        };
        let (path, rel, actor) = (e.path.clone(), e.rel.clone(), e.actor.clone());
        match class {
            4 => {
                // FileBasicInformation：时间戳 + 只读位（无需打开句柄状态）
                if buf.len() >= 36 {
                    let mtime = proto::i64le(buf, 16);
                    let attrs = proto::u32le(buf, 32);
                    if let Some(st) = filetime_to_system_time(mtime) {
                        if let Ok(f) = std::fs::File::options().write(true).open(&path) {
                            let _ = f.set_times(std::fs::FileTimes::new().set_modified(st));
                        }
                    }
                    if attrs & proto::FILE_ATTR_READONLY != 0 {
                        if let Ok(meta) = std::fs::metadata(&path) {
                            let mut perms = meta.permissions();
                            perms.set_readonly(true);
                            let _ = std::fs::set_permissions(&path, perms);
                        }
                    }
                }
                self.respond(hdr, proto::STATUS_SUCCESS, &[2, 0], &[], hdr.session_id)
            }
            13 => {
                // FileDispositionInformation：标记删除，Close 时经 FileService 执行
                let delete = buf.first().map(|v| *v != 0).unwrap_or(false);
                if let Some(e) = self.opens.get_mut(&file_id) {
                    e.delete_pending = delete;
                }
                self.respond(hdr, proto::STATUS_SUCCESS, &[2, 0], &[], hdr.session_id)
            }
            19 | 20 => {
                // FileAllocationInformation / FileEndOfFileInformation：截断
                let mut status = proto::STATUS_SUCCESS;
                if let Some(e) = self.opens.get_mut(&file_id) {
                    if buf.len() >= 8 {
                        let size = proto::i64le(buf, 0).max(0) as u64;
                        match e.file.as_mut() {
                            Some(f) => match f.set_len(size).await {
                                Ok(_) => e.wrote = true,
                                Err(err) => status = io_status(&err),
                            },
                            None => status = proto::STATUS_ACCESS_DENIED,
                        }
                    }
                }
                if status == proto::STATUS_SUCCESS {
                    self.respond(hdr, status, &[2, 0], &[], hdr.session_id)
                } else {
                    self.error(hdr, status)
                }
            }
            10 => {
                // FileRenameInformation：先取快照，释放句柄后经 FileService 改名
                let Some(ri) = info::parse_rename_info(buf) else {
                    return self.error(hdr, proto::STATUS_INVALID_PARAMETER);
                };
                if !ri.new_rel.is_empty()
                    && ri
                        .new_rel
                        .split('/')
                        .any(|p| p == ".." || !is_valid_request_component(p))
                {
                    return self.error(hdr, proto::STATUS_ACCESS_DENIED);
                }
                if !self.can(&actor, &rel, &Method::DELETE).await
                    || !self.can(&actor, &ri.new_rel, &Method::PUT).await
                {
                    return self.error(hdr, proto::STATUS_ACCESS_DENIED);
                }
                let dst = match resolve_fs_path(&self.ctx.root, &ri.new_rel).await {
                    FsPathResolution::Found(p) => p,
                    FsPathResolution::Alias | FsPathResolution::Invalid => {
                        return self.error(hdr, proto::STATUS_ACCESS_DENIED);
                    }
                };
                let dst_meta = fs::symlink_metadata(&dst).await.ok();
                if dst_meta.is_some() {
                    if !ri.replace_if_exists {
                        return self.error(hdr, proto::STATUS_OBJECT_NAME_COLLISION);
                    }
                    if dst_meta.as_ref().map(|m| m.is_dir()).unwrap_or(false) {
                        return self.error(hdr, proto::STATUS_ACCESS_DENIED);
                    }
                    if let Err(err) = self.ctx.files.remove_entry(&dst, false, &actor).await {
                        return self.error(hdr, service_status(&err));
                    }
                }
                let had_file = match self.opens.get(&file_id) {
                    Some(e) => e.file.is_some(),
                    None => return self.error(hdr, STATUS_FILE_CLOSED),
                };
                if had_file {
                    if let Some(e) = self.opens.get_mut(&file_id) {
                        if let Some(f) = e.file.take() {
                            let _ = f.sync_all().await;
                        }
                    }
                }
                if let Err(err) = self.ctx.files.rename_entry(&path, &dst, &actor).await {
                    warn!("SMB 重命名失败 {rel} → {}: {err:#}", ri.new_rel);
                    return self.error(hdr, service_status(&err));
                }
                if let Some(e) = self.opens.get_mut(&file_id) {
                    e.path = dst;
                    e.rel = ri.new_rel;
                    e.wrote = false;
                }
                self.respond(hdr, proto::STATUS_SUCCESS, &[2, 0], &[], hdr.session_id)
            }
            14 => self.respond(hdr, proto::STATUS_SUCCESS, &[2, 0], &[], hdr.session_id),
            _ => self.error(hdr, proto::STATUS_INVALID_PARAMETER),
        }
    }
}

/// 解析 SMB1 wildcard NEGOTIATE（0x72）里的方言列表；
/// 含 SMB2 方言（"SMB 2.002" / "SMB 2.???"）时返回其消息 ID 供响应复用。
fn parse_smb1_negotiate_dialects(frame: &[u8]) -> Option<u64> {
    if frame.len() < 61 || frame[32] != 13 {
        return None;
    }
    let bcc = proto::u16le(frame, 59) as usize;
    let mut off = 61;
    let end = (off + bcc).min(frame.len());
    let mut has_smb2 = false;
    let message_id = proto::u64le(frame, 24);
    while off < end {
        let fmt = frame[off];
        off += 1;
        if fmt != 0x02 {
            break;
        }
        let start = off;
        while off < end && frame[off] != 0 {
            off += 1;
        }
        let dialect = String::from_utf8_lossy(&frame[start..off]);
        off += 1; // 终止符
        if dialect == "SMB 2.???" || dialect == "SMB 2.002" {
            has_smb2 = true;
        }
    }
    has_smb2.then_some(message_id)
}

/// 从 SMB1 头提取 MessageId 等价物（SMB1 无此字段，wildcard 响应按 0 回）。
fn hdrless_message_id(frame: &[u8]) -> u64 {
    if frame.len() >= proto::HEADER_LEN {
        proto::u64le(frame, 24)
    } else {
        0
    }
}

fn tree_command(cmd: u16) -> bool {
    matches!(
        cmd,
        proto::CMD_CREATE
            | proto::CMD_CLOSE
            | proto::CMD_FLUSH
            | proto::CMD_READ
            | proto::CMD_WRITE
            | proto::CMD_QUERY_DIRECTORY
            | proto::CMD_QUERY_INFO
            | proto::CMD_SET_INFO
    )
}

fn finish_query_info(hdr: &SmbHeader, buf: Vec<u8>) -> Vec<u8> {
    let mut b = vec![0u8; 8];
    proto::set_u16le(&mut b, 0, 9); // StructureSize
    proto::set_u16le(&mut b, 2, proto::HEADER_LEN as u16 + 8); // OutputBufferOffset
    proto::set_u32le(&mut b, 4, buf.len() as u32);
    let mut resp = proto::build_header(
        hdr.command,
        proto::STATUS_SUCCESS,
        hdr.credit_charge.max(1),
        hdr.message_id,
        hdr.session_id,
        hdr.tree_id,
    )
    .to_vec();
    resp.extend_from_slice(&b);
    resp.extend_from_slice(&buf);
    resp
}

/// 列举目录并按通配符过滤（跳过服务端临时文件）。
async fn list_dir(dir: &std::path::Path, pattern: &str) -> Vec<DirEntryInfo> {
    let mut entries = Vec::new();
    let Ok(mut rd) = fs::read_dir(dir).await else {
        return entries;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        if is_temp_file_name(&name) {
            continue;
        }
        if !proto::wildcard_match(pattern, &name) {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        let is_dir = meta.is_dir();
        entries.push(DirEntryInfo {
            name: name.clone(),
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            attrs: map_attrs(&meta, &name),
            ctime: proto::system_time_to_filetime(meta.created().ok()),
            atime: proto::system_time_to_filetime(meta.accessed().ok()),
            mtime: proto::system_time_to_filetime(meta.modified().ok()),
        });
    }
    entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    entries
}

/// std Metadata → 属性位。
fn map_attrs(meta: &std::fs::Metadata, rel: &str) -> u32 {
    if meta.is_dir() {
        return proto::FILE_ATTR_DIRECTORY;
    }
    let name = rel.rsplit('/').next().unwrap_or("");
    let mut attrs = proto::FILE_ATTR_ARCHIVE;
    if meta.permissions().readonly() {
        attrs |= proto::FILE_ATTR_READONLY;
    }
    if name.starts_with('.') {
        attrs |= proto::FILE_ATTR_HIDDEN;
    }
    attrs
}

fn file_times(meta: &std::fs::Metadata) -> FileInfoTimes {
    FileInfoTimes {
        ctime: proto::system_time_to_filetime(meta.created().ok()),
        atime: proto::system_time_to_filetime(meta.accessed().ok()),
        mtime: proto::system_time_to_filetime(meta.modified().ok()),
    }
}

fn filetime_to_system_time(ft: i64) -> Option<SystemTime> {
    if ft <= 0 {
        return None;
    }
    let secs = ft / 10_000_000 - 11_644_473_600;
    let nanos = (ft % 10_000_000) * 100;
    SystemTime::UNIX_EPOCH
        .checked_add(std::time::Duration::new(secs.max(0) as u64, nanos.max(0) as u32))
}

/// FileService / io 错误 → NTSTATUS。
fn service_status(err: &anyhow::Error) -> u32 {
    if err.downcast_ref::<QuotaExceeded>().is_some() {
        return proto::STATUS_QUOTA_EXCEEDED;
    }
    if err.downcast_ref::<ReservedPath>().is_some() {
        return proto::STATUS_ACCESS_DENIED;
    }
    if let Some(io) = err.downcast_ref::<std::io::Error>() {
        return io_status(io);
    }
    proto::STATUS_ACCESS_DENIED
}

fn io_status(err: &std::io::Error) -> u32 {
    match err.kind() {
        std::io::ErrorKind::NotFound => proto::STATUS_OBJECT_NAME_NOT_FOUND,
        std::io::ErrorKind::AlreadyExists => proto::STATUS_OBJECT_NAME_COLLISION,
        std::io::ErrorKind::PermissionDenied => proto::STATUS_ACCESS_DENIED,
        std::io::ErrorKind::DirectoryNotEmpty => proto::STATUS_DIRECTORY_NOT_EMPTY,
        _ => proto::STATUS_IO_DEVICE_ERROR,
    }
}
