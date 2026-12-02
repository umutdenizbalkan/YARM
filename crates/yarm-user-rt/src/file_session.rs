// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-SESSION1 — the client half of a delegated file session (`file_session_abi`).
//!
//! [`DirectFile::open`] asks VFS to open the file as a session: VFS resolves the path, checks the
//! mount's authority, has the backend open the file for this process, keeps a descriptor for it
//! (VFS's close and dead-owner reclaim end the session) and hands back the session's name and,
//! once per backend instance, the reach to the backend's endpoint. Every later read and write goes
//! from this process straight to the backend: one request, one completion, nothing through VFS.
//!
//! # Copies (inline)
//! * READ: the backend copies the file into its reply frame (1), the kernel copies the frame into
//!   this process's receive buffer (2), and [`DirectFile::read_at`] copies it into the caller's
//!   buffer (3, the wrapper copy).
//! * WRITE: the wrapper copies the caller's bytes into the request frame (1), the kernel copies
//!   the frame into the backend (2), the backend copies it into the file (3).
//!
//! # Registered windows
//! A [`Window`] is an NR 13 object-mode buffer this process owns and has registered with the
//! backend (`regio_abi`'s ticketed registration on the backend's admin endpoint). A transfer names
//! the session, the registration, a request id, the direction, the window offset, the length and
//! the file offset; the backend copies between the file and its own mapping of the window (the one
//! copy), and the request and completion carry no file byte.
//!
//! Access discipline: a transfer takes `&mut Window`, so this process cannot start a second
//! transfer on the same window, or read its bytes, while one is in flight; the call returns only
//! after the backend's completion, so the bytes are the backend's final ones and the window may be
//! reused at once. Dropping the registration ([`DirectFile::unregister`]) consumes the window.
//! Another thread of this process can still close the SESSION mid-transfer; the backend serves
//! one request at a time, so the close takes effect after the transfer completes (the transfer
//! sees the old session) or before it starts (the transfer is refused `STALE`), never in between,
//! and the backend's own mapping keeps the window's pages valid either way.
//!
//! # Threads and fork
//! A session belongs to the process (the kernel's thread group and incarnation), so every thread
//! of the opener may use it and they share its cursor. A forked child is another process: the
//! backend refuses its requests (`NOT_OWNER`); it must open its own session.

use crate::ipc::Message;
use crate::syscall as sys;
use yarm_ipc_abi::file_session_abi::{
    DIRECT_F_EXPLICIT_OFFSET, DIRECT_INLINE_READ_MAX, DIRECT_INLINE_WRITE_MAX, DIRECT_OP_READ,
    DIRECT_OP_READ_REG, DIRECT_OP_REG_BEGIN, DIRECT_OP_REG_COMMIT, DIRECT_OP_REG_UNREGISTER,
    DIRECT_OP_WRITE, DIRECT_OP_WRITE_REG, DirectIo, DirectRegIo, OPEN_F_WANT_REACH, SessionGrant,
    VFS_OP_OPEN_SESSION, VFS_OP_SESSION_ADMIN_REACH,
};
use yarm_ipc_abi::regio_abi::{
    RegBeginReply, RegBeginRequest, RegCommitRequest, RegReply, RegStatus, RegUnregisterRequest,
};
use yarm_ipc_abi::vfs_abi::{OpenAtInlinePath, ReadWriteArgs, VFS_OP_CLOSE, VfsCompletion};

/// Why a session call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    /// The kernel refused the call or the receive.
    Ipc,
    /// The reply did not decode as the operation's completion.
    Malformed,
    /// VFS or the backend answered with this status.
    Status(u32),
    /// A registration step answered with this `RegStatus`.
    Reg(u32),
    /// The request does not fit (inline length over the limit, window range).
    TooLarge,
}

/// One synchronous round trip on `send`, reply on `reply_ep`; returns the whole received message.
fn call(send: u64, reply_ep: u64, m: &Message) -> Result<sys::ReceivedMessage, SessionError> {
    // SAFETY: the caller's SEND capability and its own reply endpoint.
    unsafe { sys::ipc_call(send, reply_ep, m) }.map_err(|_| SessionError::Ipc)?;
    // SAFETY: the caller's own reply endpoint.
    match unsafe { sys::ipc_recv_v2(reply_ep) } {
        Ok(Some(r)) => Ok(r),
        _ => Err(SessionError::Ipc),
    }
}

fn request(op: u16, payload: &[u8]) -> Result<Message, SessionError> {
    Message::with_header(0, op, 0, None, payload).map_err(|_| SessionError::TooLarge)
}

/// What one transfer cost, as the witness reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferCost {
    /// Requests sent / completions received (each exactly 1 per operation).
    pub requests: u32,
    /// File bytes that travelled in IPC payloads (request or completion), either way.
    pub payload_bytes: u32,
    /// Bytes this wrapper copied between the caller's buffer and an IPC frame.
    pub wrapper_copy_bytes: u32,
}

/// An open delegated session: a VFS descriptor plus the backend's name for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectFile {
    pub vfs_send: u64,
    pub reply_ep: u64,
    /// VFS's descriptor (closing it ends the session).
    pub vfs_fd: u64,
    pub grant: SessionGrant,
    /// SEND capability to the backend's endpoint (the reach; shared by every session of this
    /// process on that backend instance).
    pub backend: u64,
    /// The file's length when it was opened.
    pub len_at_open: u64,
}

impl DirectFile {
    /// Open `path` through VFS as a delegated session with `rights` (`SESSION_RIGHT_*`). `reach`:
    /// this process's SEND capability for the backend instance when it already has one (VFS then
    /// transfers none), or `None` to ask for it.
    ///
    /// # Safety
    /// `vfs_send` and `reply_ep` are this process's VFS SEND capability and its own receive
    /// endpoint for replies; `reach`, when given, a SEND capability VFS gave this process for the
    /// same backend instance.
    pub unsafe fn open(
        vfs_send: u64,
        reply_ep: u64,
        path: &[u8],
        rights: u64,
        reach: Option<(u64, u64)>,
    ) -> Result<Self, SessionError> {
        let flags = rights
            | if reach.is_none() {
                OPEN_F_WANT_REACH
            } else {
                0
            };
        let (b, n) = OpenAtInlinePath {
            dirfd: 0,
            flags,
            mode: 0,
            path,
        }
        .encode()
        .ok_or(SessionError::TooLarge)?;
        let r = call(vfs_send, reply_ep, &request(VFS_OP_OPEN_SESSION, &b[..n])?)?;
        let (c, data) =
            VfsCompletion::decode(r.message.as_slice()).map_err(|_| SessionError::Malformed)?;
        if c.status != 0 {
            return Err(SessionError::Status(c.status));
        }
        let grant = SessionGrant::decode(data).ok_or(SessionError::Malformed)?;
        let backend = match (reach, r.transferred_cap) {
            (Some((instance, cap)), _) if instance == grant.instance => cap,
            (_, Some(cap)) => cap,
            _ => return Err(SessionError::Malformed),
        };
        Ok(Self {
            vfs_send,
            reply_ep,
            vfs_fd: c.value,
            grant,
            backend,
            len_at_open: 0,
        })
    }

    fn inline(
        &self,
        op: u16,
        offset: Option<u64>,
        len: usize,
        data: &[u8],
    ) -> Result<(u64, sys::ReceivedMessage), SessionError> {
        let io = DirectIo {
            session: self.grant.session,
            flags: if offset.is_some() {
                DIRECT_F_EXPLICIT_OFFSET
            } else {
                0
            },
            len: len as u32,
            offset: offset.unwrap_or(0),
        };
        let mut p = [0u8; 128];
        p[..24].copy_from_slice(&io.encode());
        p[24..24 + data.len()].copy_from_slice(data);
        let r = call(
            self.backend,
            self.reply_ep,
            &request(op, &p[..24 + data.len()])?,
        )?;
        let (c, _) =
            VfsCompletion::decode(r.message.as_slice()).map_err(|_| SessionError::Malformed)?;
        if c.status != 0 {
            return Err(SessionError::Status(c.status));
        }
        Ok((c.value, r))
    }

    /// One direct inline READ of at most [`DIRECT_INLINE_READ_MAX`] bytes at `offset` (`None`:
    /// at the session cursor, which advances). Returns the bytes read (short at the end of file).
    pub fn read_inline(
        &self,
        offset: Option<u64>,
        buf: &mut [u8],
        cost: &mut TransferCost,
    ) -> Result<usize, SessionError> {
        if buf.len() > DIRECT_INLINE_READ_MAX {
            return Err(SessionError::TooLarge);
        }
        let (n, r) = self.inline(DIRECT_OP_READ, offset, buf.len(), &[])?;
        let (_, data) =
            VfsCompletion::decode(r.message.as_slice()).map_err(|_| SessionError::Malformed)?;
        let n = n as usize;
        if n > buf.len() || data.len() != n {
            return Err(SessionError::Malformed);
        }
        buf[..n].copy_from_slice(data);
        cost.requests += 1;
        cost.payload_bytes += n as u32;
        cost.wrapper_copy_bytes += n as u32;
        Ok(n)
    }

    /// One direct inline WRITE of at most [`DIRECT_INLINE_WRITE_MAX`] bytes.
    pub fn write_inline(
        &self,
        offset: Option<u64>,
        data: &[u8],
        cost: &mut TransferCost,
    ) -> Result<usize, SessionError> {
        if data.len() > DIRECT_INLINE_WRITE_MAX {
            return Err(SessionError::TooLarge);
        }
        let (n, _) = self.inline(DIRECT_OP_WRITE, offset, data.len(), data)?;
        cost.requests += 1;
        cost.payload_bytes += data.len() as u32;
        cost.wrapper_copy_bytes += data.len() as u32;
        Ok(n as usize)
    }

    /// Ask VFS for the backend's admin SEND capability (where a window's region is sent).
    pub fn admin_reach(&self) -> Result<u64, SessionError> {
        let a = ReadWriteArgs {
            fd: self.vfs_fd,
            buf_ptr: 0,
            len: 0,
        };
        let r = call(
            self.vfs_send,
            self.reply_ep,
            &request(VFS_OP_SESSION_ADMIN_REACH, &a.encode())?,
        )?;
        let (c, _) =
            VfsCompletion::decode(r.message.as_slice()).map_err(|_| SessionError::Malformed)?;
        if c.status != 0 {
            return Err(SessionError::Status(c.status));
        }
        r.transferred_cap.ok_or(SessionError::Malformed)
    }

    /// Register this process's object-mode buffer `(va, len, cap)` with the backend: begin,
    /// write the ticket, send the region to the backend's admin endpoint, commit.
    ///
    /// # Safety
    /// `va..va + len` is mapped writable in this process and backed by the object `cap`, which
    /// this process owns; nothing else uses it until the window is unregistered.
    pub unsafe fn register(
        &self,
        admin: u64,
        va: usize,
        len: usize,
        cap: u64,
        direction: u32,
    ) -> Result<Window, SessionError> {
        let begin = RegBeginRequest {
            request_id: 1,
            direction,
            len: len as u64,
        };
        let r = call(
            self.backend,
            self.reply_ep,
            &request(DIRECT_OP_REG_BEGIN, &begin.encode())?,
        )?;
        let b = RegBeginReply::decode(r.message.as_slice()).ok_or(SessionError::Malformed)?;
        if b.status != RegStatus::Ok as u32 {
            return Err(SessionError::Reg(b.status));
        }
        // SAFETY: the caller's mapped buffer (at least one page).
        unsafe { core::ptr::write_volatile(va as *mut u64, b.ticket) };
        // SAFETY: the backend's admin SEND capability; the whole object.
        unsafe { sys::send_shared_region_large(admin, cap, 0, len) }
            .map_err(|_| SessionError::Ipc)?;
        let commit = RegCommitRequest {
            request_id: 2,
            _reserved0: 0,
            ticket: b.ticket,
        };
        let r = call(
            self.backend,
            self.reply_ep,
            &request(DIRECT_OP_REG_COMMIT, &commit.encode())?,
        )?;
        let c = RegReply::decode(r.message.as_slice()).ok_or(SessionError::Malformed)?;
        if c.status != RegStatus::Ok as u32 {
            return Err(SessionError::Reg(c.status));
        }
        Ok(Window {
            va,
            len,
            cap,
            reg_id: c.reg_id,
            generation: c.generation,
            next_request: 1,
        })
    }

    fn reg_io(
        &self,
        op: u16,
        direction: u32,
        win: &mut Window,
        buf_offset: usize,
        len: usize,
        file_offset: Option<u64>,
        cost: &mut TransferCost,
    ) -> Result<usize, SessionError> {
        if buf_offset.checked_add(len).is_none_or(|e| e > win.len) {
            return Err(SessionError::TooLarge);
        }
        let id = win.next_request;
        win.next_request = win.next_request.wrapping_add(1);
        let io = DirectRegIo {
            session: self.grant.session,
            reg_id: win.reg_id,
            reg_generation: win.generation,
            request_id: id,
            direction,
            flags: if file_offset.is_some() {
                DIRECT_F_EXPLICIT_OFFSET
            } else {
                0
            },
            buf_offset: buf_offset as u32,
            len: len as u32,
            file_offset: file_offset.unwrap_or(0),
        };
        let r = call(self.backend, self.reply_ep, &request(op, &io.encode())?)?;
        let (c, data) =
            VfsCompletion::decode(r.message.as_slice()).map_err(|_| SessionError::Malformed)?;
        if c.fd != id || !data.is_empty() {
            return Err(SessionError::Malformed);
        }
        if c.status != 0 {
            return Err(
                if c.status == yarm_ipc_abi::file_session_abi::DIRECT_STATUS_REG {
                    SessionError::Reg(c.value as u32)
                } else {
                    SessionError::Status(c.status)
                },
            );
        }
        cost.requests += 1;
        Ok(c.value as usize)
    }

    /// File → window: `len` bytes at `file_offset` (`None`: the cursor) into `win[buf_offset..]`.
    pub fn read_window(
        &self,
        win: &mut Window,
        buf_offset: usize,
        len: usize,
        file_offset: Option<u64>,
        cost: &mut TransferCost,
    ) -> Result<usize, SessionError> {
        self.reg_io(
            DIRECT_OP_READ_REG,
            yarm_ipc_abi::regio_abi::REG_DIR_READ_INTO,
            win,
            buf_offset,
            len,
            file_offset,
            cost,
        )
    }

    /// Window → file.
    pub fn write_window(
        &self,
        win: &mut Window,
        buf_offset: usize,
        len: usize,
        file_offset: Option<u64>,
        cost: &mut TransferCost,
    ) -> Result<usize, SessionError> {
        self.reg_io(
            DIRECT_OP_WRITE_REG,
            yarm_ipc_abi::regio_abi::REG_DIR_WRITE_FROM,
            win,
            buf_offset,
            len,
            file_offset,
            cost,
        )
    }

    /// Unregister `win` (the backend releases its mapping and capability). The buffer stays this
    /// process's; release it with NR 4 when no longer needed.
    pub fn unregister(&self, win: Window) -> Result<(usize, usize, u64), SessionError> {
        let u = RegUnregisterRequest {
            request_id: 3,
            reg_id: win.reg_id,
            generation: win.generation,
            _reserved0: 0,
        };
        let r = call(
            self.backend,
            self.reply_ep,
            &request(DIRECT_OP_REG_UNREGISTER, &u.encode())?,
        )?;
        let c = RegReply::decode(r.message.as_slice()).ok_or(SessionError::Malformed)?;
        if c.status != RegStatus::Ok as u32 {
            return Err(SessionError::Reg(c.status));
        }
        Ok((win.va, win.len, win.cap))
    }

    /// Close the session: VFS closes its descriptor and the backend ends the session.
    pub fn close(self) -> Result<(), SessionError> {
        let a = ReadWriteArgs {
            fd: self.vfs_fd,
            buf_ptr: 0,
            len: 0,
        };
        let r = call(
            self.vfs_send,
            self.reply_ep,
            &request(VFS_OP_CLOSE, &a.encode())?,
        )?;
        let (c, _) =
            VfsCompletion::decode(r.message.as_slice()).map_err(|_| SessionError::Malformed)?;
        if c.status != 0 {
            return Err(SessionError::Status(c.status));
        }
        Ok(())
    }
}

/// A registered window: owned by this process, registered with one backend instance.
#[derive(Debug, PartialEq, Eq)]
pub struct Window {
    pub va: usize,
    pub len: usize,
    pub cap: u64,
    pub reg_id: u32,
    pub generation: u32,
    next_request: u64,
}

impl Window {
    /// A window value that names `(reg_id, generation)` at `va..va + len` without a registration
    /// of this process behind it — for checking that a backend refuses a retired name. A transfer
    /// on it never touches `va` on this side; only the backend's own mapping could be written.
    #[doc(hidden)]
    pub fn forged(va: usize, len: usize, cap: u64, reg_id: u32, generation: u32) -> Self {
        Self {
            va,
            len,
            cap,
            reg_id,
            generation,
            next_request: 1,
        }
    }

    /// The window's bytes. Borrowing them needs `&self`, which a transfer (`&mut`) excludes.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the window is mapped in this process for its whole life, and no transfer is in
        // flight while this shared borrow exists (transfers take `&mut Window`).
        unsafe { core::slice::from_raw_parts(self.va as *const u8, self.len) }
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `bytes`, exclusively.
        unsafe { core::slice::from_raw_parts_mut(self.va as *mut u8, self.len) }
    }
}
