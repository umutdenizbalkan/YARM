// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-RING1 recovery — the settled-reply policy (`syscall::settle_reply`), driven by a scripted
//! kernel.
//!
//! qual-1's W_1b RISC-V boot hung because ext4_srv answered NR 7's `WouldBlock` (its caller was
//! still blocking on the other hart) by dropping the reply. These tests pin what replaces that:
//! only `WouldBlock` is retried, with the same capability and message; a permanent answer is
//! final at once; after a full round of `WouldBlock` a live caller's reply is held, never
//! dropped, and a gone caller's reply takes the kernel's permanent answer.

use std::collections::VecDeque;
use yarm_user_rt::ipc::Message;
use yarm_user_rt::syscall::{REPLY_SETTLE_ATTEMPTS, ReplyPort, SyscallError, settle_reply};

const CAP: u64 = 0x1_0000_0042;

/// A kernel stand-in: answers NR 7 attempts from a script, records each attempt, and refuses to
/// let a reply commit twice.
struct ScriptedKernel {
    answers: VecDeque<Result<(), SyscallError>>,
    /// Answer for attempts past the script.
    otherwise: Result<(), SyscallError>,
    live: VecDeque<bool>,
    attempts: Vec<(u64, u16, Vec<u8>)>,
    committed: Vec<(u64, u16, Vec<u8>)>,
    liveness_queries: usize,
    pauses: usize,
}

impl ScriptedKernel {
    fn new(answers: impl IntoIterator<Item = Result<(), SyscallError>>) -> Self {
        Self {
            answers: answers.into_iter().collect(),
            otherwise: Err(SyscallError::WouldBlock),
            live: VecDeque::new(),
            attempts: Vec::new(),
            committed: Vec::new(),
            liveness_queries: 0,
            pauses: 0,
        }
    }
}

impl ReplyPort for ScriptedKernel {
    fn reply(&mut self, reply_cap: u64, msg: &Message) -> Result<(), SyscallError> {
        let seen = (reply_cap, msg.opcode, msg.as_slice().to_vec());
        self.attempts.push(seen.clone());
        assert!(
            self.committed.is_empty(),
            "a reply was attempted after one had committed"
        );
        let answer = self.answers.pop_front().unwrap_or(self.otherwise);
        if answer.is_ok() {
            self.committed.push(seen);
        }
        answer
    }
    fn caller_live(&mut self, _reply_cap: u64) -> bool {
        self.liveness_queries += 1;
        self.live.pop_front().expect("an unscripted liveness query")
    }
    fn pause(&mut self) {
        self.pauses += 1;
    }
}

fn reply() -> Message {
    Message::with_header(0, 7, 0, None, b"statx:ok").expect("a small reply")
}

fn wouldblock(n: usize) -> impl Iterator<Item = Result<(), SyscallError>> {
    std::iter::repeat_n(Err(SyscallError::WouldBlock), n)
}

fn assert_every_attempt_is_the_same_reply(k: &ScriptedKernel, msg: &Message) {
    for (i, (cap, opcode, bytes)) in k.attempts.iter().enumerate() {
        assert_eq!(*cap, CAP, "attempt {i} used another capability");
        assert_eq!(*opcode, msg.opcode, "attempt {i} changed the opcode");
        assert_eq!(
            bytes.as_slice(),
            msg.as_slice(),
            "attempt {i} changed the payload"
        );
    }
}

#[test]
fn a_wouldblock_then_success_commits_exactly_one_reply_with_the_same_capability_and_payload() {
    let msg = reply();
    let mut k = ScriptedKernel::new([Err(SyscallError::WouldBlock), Ok(())]);
    assert_eq!(
        settle_reply(&mut k, CAP, &msg, REPLY_SETTLE_ATTEMPTS),
        Ok(())
    );
    assert_eq!(k.attempts.len(), 2);
    assert_eq!(k.committed.len(), 1);
    assert_every_attempt_is_the_same_reply(&k, &msg);
    assert_eq!(k.pauses, 1, "one yield between the two attempts");
    assert_eq!(k.liveness_queries, 0, "the round never ran out");
}

#[test]
fn a_permanent_refusal_is_final_at_once_and_never_retried() {
    for err in [
        SyscallError::InvalidCapability,
        SyscallError::ServerDied,
        SyscallError::WrongObject,
        SyscallError::MissingRight,
    ] {
        let msg = reply();
        let mut k = ScriptedKernel::new([Err(err), Ok(())]);
        assert_eq!(
            settle_reply(&mut k, CAP, &msg, REPLY_SETTLE_ATTEMPTS),
            Err(err)
        );
        assert_eq!(k.attempts.len(), 1, "{err:?} was retried");
        assert!(k.committed.is_empty());
        assert_eq!((k.pauses, k.liveness_queries), (0, 0));
    }
}

#[test]
fn a_permanent_refusal_after_wouldblocks_is_final() {
    let msg = reply();
    let mut k = ScriptedKernel::new(wouldblock(3).chain([Err(SyscallError::WrongObject), Ok(())]));
    assert_eq!(
        settle_reply(&mut k, CAP, &msg, REPLY_SETTLE_ATTEMPTS),
        Err(SyscallError::WrongObject)
    );
    assert_eq!(k.attempts.len(), 4);
    assert!(k.committed.is_empty());
    assert_every_attempt_is_the_same_reply(&k, &msg);
}

#[test]
fn exhausting_a_round_with_the_caller_live_holds_the_reply_and_delivers_it_later() {
    let round = REPLY_SETTLE_ATTEMPTS as usize;
    let msg = reply();
    // Two full rounds of WouldBlock, the caller live after each, then the caller blocks.
    let mut k = ScriptedKernel::new(wouldblock(2 * round + 5).chain([Ok(())]));
    k.live.extend([true, true]);
    assert_eq!(
        settle_reply(&mut k, CAP, &msg, REPLY_SETTLE_ATTEMPTS),
        Ok(())
    );
    assert_eq!(k.attempts.len(), 2 * round + 6);
    assert_eq!(k.committed.len(), 1, "delivered once, later");
    assert_eq!(k.liveness_queries, 2, "asked once per exhausted round");
    assert_every_attempt_is_the_same_reply(&k, &msg);
}

#[test]
fn exhausting_a_round_with_the_caller_gone_takes_the_kernels_permanent_answer() {
    let round = REPLY_SETTLE_ATTEMPTS as usize;
    let msg = reply();
    let mut k = ScriptedKernel::new(wouldblock(round).chain([Err(SyscallError::WrongObject)]));
    k.live.push_back(false);
    assert_eq!(
        settle_reply(&mut k, CAP, &msg, REPLY_SETTLE_ATTEMPTS),
        Err(SyscallError::WrongObject)
    );
    assert_eq!(
        k.attempts.len(),
        round + 1,
        "one last attempt after the round"
    );
    assert!(k.committed.is_empty());
    assert_eq!(k.liveness_queries, 1);
}

#[test]
fn a_zero_round_is_treated_as_one_attempt_per_round() {
    let msg = reply();
    let mut k = ScriptedKernel::new([Err(SyscallError::WouldBlock), Ok(())]);
    k.live.push_back(true);
    assert_eq!(settle_reply(&mut k, CAP, &msg, 0), Ok(()));
    assert_eq!(
        (k.attempts.len(), k.committed.len(), k.liveness_queries),
        (2, 1, 1)
    );
}
