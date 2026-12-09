// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::super::common::service::FsService;
use super::super::common::vfs_ipc::{openat_inline_message, statx_inline_message};
use super::fs::EXT4_DEMO_PATH;
use super::fs::Ext4Backend;
use yarm_srv_common::vfs_reply::VfsReply;

pub type Ext4Service = FsService<Ext4Backend>;

fn run_demo_smoke(svc: &mut Ext4Service) {
    let open = openat_inline_message(0, EXT4_DEMO_PATH, 0, 0).expect("open");
    let open_rep = svc.handle(open).expect("open rep");

    let fd = VfsReply::from_opcode_payload_checked(open_rep.opcode, open_rep.as_slice())
        .expect("decode open")
        .as_u64();

    let stat = statx_inline_message(0, EXT4_DEMO_PATH, 0, 0).expect("stat");
    let stat_rep = svc.handle(stat).expect("stat rep");

    let file_len = VfsReply::from_opcode_payload_checked(stat_rep.opcode, stat_rep.as_slice())
        .expect("decode stat")
        .as_u64();

    yarm_user_rt::user_log!(
        "ext4.srv demo: fd={}, file_len={}, handled={}",
        fd,
        file_len,
        svc.handled_count()
    );
}

/// One received request: executed once, then its reply settled (VFS-RING1 recovery).
///
/// qual-1's W_1b RISC-V boot hung here: the reply raced its caller's block on the other hart,
/// NR 7 answered the non-mutating `WouldBlock`, and the single attempt dropped it. The reply now
/// goes through [`yarm_user_rt::syscall::settle_reply`]: only `WouldBlock` is retried, with the
/// same capability and message, and a live caller's reply is held rather than dropped.
/// `None`: the request carried no reply capability.
fn serve_received<P: yarm_user_rt::syscall::ReplyPort>(
    svc: &mut Ext4Service,
    received: yarm_user_rt::syscall::ReceivedMessage,
    kernel: &mut P,
) -> Option<Result<(), yarm_user_rt::syscall::SyscallError>> {
    let reply_cap = received.reply_cap?;
    // VFS-CORRECT1A: router-forwarded operations are answered with a payload completion.
    let response = svc.handle_completion(received.message);
    Some(yarm_user_rt::syscall::settle_reply(
        kernel,
        reply_cap,
        &response,
        yarm_user_rt::syscall::REPLY_SETTLE_ATTEMPTS,
    ))
}

fn run_resident_service_loop(svc: &mut Ext4Service) {
    let ctx = yarm_user_rt::runtime::startup_context();
    if let Some(recv_cap) = ctx.process_manager_service_recv_ep {
        yarm_user_rt::user_log!("EXT4_SRV_RECV_CAP cap={}", recv_cap);
        yarm_user_rt::user_log!("EXT4_SRV_BLOCKING_RECV_LOOP");
        loop {
            // SAFETY: ext4_srv owns its startup-provided service recv endpoint.
            match unsafe { yarm_user_rt::syscall::ipc_recv_v2(recv_cap) } {
                Ok(Some(received)) => {
                    let mut kernel = yarm_user_rt::syscall::SyscallReplyPort;
                    if let Some(Err(err)) = serve_received(svc, received, &mut kernel) {
                        yarm_user_rt::user_log!("EXT4_SRV_REPLY_REFUSED err={:?}", err);
                    }
                }
                _ => {
                    let _ = yarm_user_rt::syscall::yield_now();
                }
            }
        }
    } else {
        yarm_user_rt::user_log!("EXT4_SRV_NO_RECV_CAP_RESIDENT_YIELD");
        loop {
            let _ = yarm_user_rt::syscall::yield_now();
        }
    }
}

pub fn run() {
    let mut svc = Ext4Service::with_backend(Ext4Backend::new());
    run_demo_smoke(&mut svc);
    yarm_user_rt::user_log!("EXT4_SRV_READY");
    run_resident_service_loop(&mut svc);
}

#[cfg(test)]
mod tests {
    use super::super::super::common::vfs_ipc::{
        ReadWriteRequest, VfsBackend, VfsError, write_message,
    };
    use super::super::{EXT4_OVERSIZE_PATH, EXT4_SERVICE_PATH};
    use super::*;
    use alloc::collections::VecDeque;
    use alloc::vec::Vec;
    use yarm_ipc_abi::vfs_abi::{OpenAtInlinePath, StatxInlinePath};
    use yarm_user_rt::ipc::Message;
    use yarm_user_rt::syscall::{REPLY_SETTLE_ATTEMPTS, ReceivedMessage, ReplyPort, SyscallError};

    /// VFS-RING1 recovery — a kernel stand-in for ext4_srv's reply: NR 7 answers come from a
    /// script, every attempt is recorded, and a second commit is impossible.
    struct ScriptedKernel {
        answers: VecDeque<Result<(), SyscallError>>,
        live: VecDeque<bool>,
        attempts: Vec<(u64, Vec<u8>)>,
        committed: Vec<(u64, Message)>,
    }

    impl ScriptedKernel {
        fn new(answers: impl IntoIterator<Item = Result<(), SyscallError>>) -> Self {
            Self {
                answers: answers.into_iter().collect(),
                live: Default::default(),
                attempts: Vec::new(),
                committed: Vec::new(),
            }
        }
    }

    impl ReplyPort for ScriptedKernel {
        fn reply(&mut self, reply_cap: u64, msg: &Message) -> Result<(), SyscallError> {
            assert!(
                self.committed.is_empty(),
                "a second reply after one committed"
            );
            self.attempts.push((reply_cap, msg.as_slice().to_vec()));
            let answer = self
                .answers
                .pop_front()
                .expect("an unscripted NR 7 attempt");
            if answer.is_ok() {
                self.committed.push((reply_cap, *msg));
            }
            answer
        }
        fn caller_live(&mut self, _reply_cap: u64) -> bool {
            self.live.pop_front().expect("an unscripted liveness query")
        }
        fn pause(&mut self) {}
    }

    const REPLY_CAP: u64 = 4_295_032_834;

    fn open_request() -> ReceivedMessage {
        ReceivedMessage {
            message: openat_inline_message(0, EXT4_SERVICE_PATH, 0, 0).expect("open"),
            reply_cap: Some(REPLY_CAP),
            transferred_cap: None,
            sender_tid: 10_007,
        }
    }

    /// What one execution of the request answers, from a service of its own.
    fn one_execution_reply() -> Message {
        Ext4Service::with_backend(Ext4Backend::new()).handle_completion(open_request().message)
    }

    /// The W_1b RISC-V hang, forced: the first NR 7 lands while the caller is still blocking
    /// (`WouldBlock`), the next one commits. The request runs once, one reply commits — the one
    /// that single execution produced, through the request's own capability — and the caller
    /// completes with it.
    #[test]
    fn a_reply_that_races_its_callers_block_is_retried_and_delivered_once() {
        let mut svc = Ext4Service::with_backend(Ext4Backend::new());
        let mut kernel = ScriptedKernel::new([Err(SyscallError::WouldBlock), Ok(())]);
        assert_eq!(
            serve_received(&mut svc, open_request(), &mut kernel),
            Some(Ok(()))
        );
        assert_eq!(svc.handled_count(), 1, "the request executed once");
        assert_eq!(kernel.attempts.len(), 2);
        assert!(
            kernel
                .attempts
                .iter()
                .all(|a| a.0 == REPLY_CAP && a.1 == kernel.attempts[0].1)
        );
        assert_eq!(kernel.committed.len(), 1, "one committed reply");
        let (cap, delivered) = kernel.committed[0];
        let expected = one_execution_reply();
        assert_eq!(cap, REPLY_CAP);
        assert_eq!(
            (delivered.opcode, delivered.as_slice()),
            (expected.opcode, expected.as_slice()),
            "the caller completes with the one execution's reply"
        );
    }

    /// A whole round of `WouldBlock` with the caller still live: the reply is held and delivered
    /// once the caller has blocked, and the request still ran once.
    #[test]
    fn an_exhausted_round_holds_the_reply_for_a_live_caller() {
        let round = REPLY_SETTLE_ATTEMPTS as usize;
        let mut svc = Ext4Service::with_backend(Ext4Backend::new());
        let mut kernel = ScriptedKernel::new(
            core::iter::repeat_n(Err(SyscallError::WouldBlock), round + 1).chain([Ok(())]),
        );
        kernel.live.push_back(true);
        assert_eq!(
            serve_received(&mut svc, open_request(), &mut kernel),
            Some(Ok(()))
        );
        assert_eq!(svc.handled_count(), 1);
        assert_eq!(kernel.attempts.len(), round + 2);
        assert_eq!(kernel.committed.len(), 1);
    }

    /// A permanent refusal (the caller is gone) is final: one attempt, no retry, nothing
    /// committed, the request ran once, and the refusal is returned to the loop.
    #[test]
    fn a_permanent_refusal_is_not_retried() {
        let mut svc = Ext4Service::with_backend(Ext4Backend::new());
        let mut kernel = ScriptedKernel::new([Err(SyscallError::WrongObject)]);
        assert_eq!(
            serve_received(&mut svc, open_request(), &mut kernel),
            Some(Err(SyscallError::WrongObject))
        );
        assert_eq!(svc.handled_count(), 1);
        assert_eq!(kernel.attempts.len(), 1);
        assert!(kernel.committed.is_empty());
    }

    /// No reply capability: nothing is executed or replied (the loop's existing behaviour).
    #[test]
    fn a_request_without_a_reply_capability_is_not_executed() {
        let mut svc = Ext4Service::with_backend(Ext4Backend::new());
        let mut kernel = ScriptedKernel::new([]);
        let mut request = open_request();
        request.reply_cap = None;
        assert_eq!(serve_received(&mut svc, request, &mut kernel), None);
        assert_eq!(svc.handled_count(), 0);
        assert!(kernel.attempts.is_empty());
    }

    #[test]
    fn ext4_service_rejects_write_and_preserves_stat() {
        let mut svc = Ext4Service::with_backend(Ext4Backend::new());
        let open = openat_inline_message(0, EXT4_SERVICE_PATH, 0, 0).expect("open");
        let decoded_open = OpenAtInlinePath::decode(open.as_slice()).expect("decode open");
        assert_eq!(decoded_open.path, EXT4_SERVICE_PATH);
        let open_rep = svc.handle(open).expect("open rep");
        let fd = VfsReply::from_opcode_payload_checked(open_rep.opcode, open_rep.as_slice())
            .expect("decode open")
            .as_u64();

        let write = write_message(ReadWriteRequest {
            fd,
            buf_ptr: 0,
            len: 4096,
        })
        .expect("write");
        assert_eq!(svc.handle(write), Err(VfsError::Unsupported));

        let stat = statx_inline_message(0, EXT4_SERVICE_PATH, 0, 0).expect("stat");
        let decoded_stat = StatxInlinePath::decode(stat.as_slice()).expect("decode stat");
        assert_eq!(decoded_stat.path, EXT4_SERVICE_PATH);
        let stat_rep = svc.handle(stat).expect("stat rep");
        assert_eq!(
            VfsReply::from_opcode_payload_checked(stat_rep.opcode, stat_rep.as_slice())
                .expect("decode stat")
                .as_u64(),
            0
        );
    }

    #[test]
    fn ext4_backend_rejects_all_writes() {
        let mut backend = Ext4Backend::new();
        let fd = backend.openat_path(EXT4_OVERSIZE_PATH).expect("open");
        assert_eq!(
            backend.write(fd, (16 * 1024 * 1024) + 1),
            Err(VfsError::Unsupported)
        );
    }

    #[test]
    fn ext4_byte_path_open_and_statx_work() {
        let mut backend = Ext4Backend::new();
        let fd = backend.openat_path(EXT4_SERVICE_PATH).expect("open path");
        assert_eq!(backend.write(fd, 512), Err(VfsError::Unsupported));
        assert_eq!(backend.statx_path(EXT4_SERVICE_PATH), Ok(0));
    }

    #[test]
    fn ext4_byte_path_rejects_unknown_path() {
        let mut backend = Ext4Backend::new();
        assert_eq!(
            backend.openat_path(b"/ext4/missing"),
            Err(VfsError::InvalidPath)
        );
        assert_eq!(
            backend.statx_path(b"/ext4/missing"),
            Err(VfsError::InvalidPath)
        );
    }
}
