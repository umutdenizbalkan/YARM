// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COPYOUT3 — a hosted build answers an empty receive and NR 1 without their production routes.
//! A test that opens this for its thread gets the production routes instead: the same functions,
//! in the same order, from the same dispatcher.

use super::*;
extern crate std;

std::thread_local! {
    static OPEN: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

pub(crate) fn open(yes: bool) {
    OPEN.with(|o| o.set(yes));
}

pub(super) fn route(
    shared: &SharedKernel,
    cpu: CpuId,
    frame: &mut TrapFrame,
    authority: crate::runtime::DispatchAuthority,
) -> Option<SplitDispatchDisposition> {
    if !OPEN.with(|o| o.get()) {
        return None;
    }
    match Syscall::decode(frame.syscall_num()) {
        Ok(Syscall::IpcSend) => {
            Some(try_split_ipc_send_recognized(shared, cpu, frame).into_dispatch())
        }
        Ok(Syscall::IpcCall) => Some(try_split_ipccall_direct_into_frame(shared, cpu, frame)),
        Ok(Syscall::IpcReply) => Some(SplitDispatchDisposition::Complete(
            try_split_ipcreply_direct_into_frame(shared, cpu, frame),
        )),
        Ok(Syscall::IpcRecv | Syscall::IpcRecvTimeout) => {
            let tid = shared.current_tid_authoritative(cpu)?;
            match try_split_recv_immediate_lane(shared, cpu, frame) {
                RecvImmediateOutcome::Answered(result) => {
                    Some(SplitDispatchDisposition::Complete(result))
                }
                RecvImmediateOutcome::NoTakeAttempted(reason) => panic!("{reason}"),
                RecvImmediateOutcome::EmptyAwaitingPark => {
                    match try_split_blocking_ipc_recv_into_frame(
                        shared,
                        cpu,
                        cpu.0 as usize,
                        tid,
                        frame,
                        authority,
                    ) {
                        BlockingLaneOutcome::Settled(settled) => Some(settled.into_dispatch()),
                        BlockingLaneOutcome::CannotPark(why) => panic!("{why:?}"),
                    }
                }
            }
        }
        _ => None,
    }
}
