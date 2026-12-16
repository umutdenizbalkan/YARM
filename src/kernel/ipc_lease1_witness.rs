// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! IPC-LEASE1 — the directed LIVE witness for acknowledgement ownership across consecutive
//! blocked receives. Default-off: built only with the `ipc-lease1-witness` feature, armed only by
//! `yarm.ipc_lease1_witness=1`, and acting only on an NR 6 request whose application opcode is
//! [`STALE_OPCODE`] or [`DONE_OPCODE`]. It changes no decision of any IPC path: it WAITS,
//! bounded, with no lock held, and it reads. Every IPC operation it observes is a real syscall
//! through the production owners.
//!
//! The shape (init's cell, `ipc-lease1-witness`, over the direct-IpcCall oracle's two endpoints):
//!
//! ```text
//! S (server, CPU 1)   recv-v2 into buffer A on E       -> blocks; A's acknowledgement published
//! C (caller, CPU 0)   NR 6 request X to E              -> the trap gate consumes A's ack; the
//!                                                          drain is HELD here (the window)
//! T (sender, CPU 1)   NR 1 send PLAIN to E             -> wins receive A; A's waiter is removed
//!   window, phase 1:  A is no longer E's waiter        -> A's publication state is read (it must
//!                                                          be `retired`), and the delayed restore
//!                                                          of A's publication is attempted, as the
//!                                                          drain's settle would — it must refuse
//! S                   recv-v2 into buffer B on E       -> blocks; B's acknowledgement published
//!   window, phase 2:  E's waiter is S in a LATER receive, with a committed lease for it
//! C                   the drain resumes with A's descriptor -> must decline before any write
//!                                                          and leave B's lease untouched; X then
//!                                                          takes the production queued lane
//! ```
//!
//! S checks its buffers byte-for-byte (A holds exactly PLAIN, B exactly X, guards untouched),
//! answers X, and C checks the reply. A final [`DONE_OPCODE`] request is observed AFTER its own
//! production drain and reports the fuses, the release-anomaly classes and both censuses
//! (`IPC_LEASE1_WITNESS_SEAL`).
//!
//! Placement is directed, not assumed: init's first three NR 11 threads are homed by
//! [`place_thread`] (server on CPU 1, caller on CPU 0, sender on CPU 1) at their first placement,
//! and a window whose server shares the caller's CPU is skipped rather than held (it could never
//! close). Every line carries the window id; the grader correlates them with the cell's own lines.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

/// The stale request's application opcode ("L1").
pub(crate) const STALE_OPCODE: u16 = 0x4C31;
/// The final request's application opcode ("L?"): report the seal after its drain.
pub(crate) const DONE_OPCODE: u16 = 0x4C3F;
/// The bound of each phase of a window, in polls of the live state.
const HOLD_POLLS: u64 = 20_000_000;
/// Homes of init's first three NR 11 threads: server, caller, sender.
const PLAN: [u8; 3] = [1, 0, 1];
/// Init's TID on every port.
const INIT_TID: u64 = 1;

static NEXT_WINDOW: AtomicU64 = AtomicU64::new(1);
static PLACED: AtomicU32 = AtomicU32::new(0);

fn armed() -> bool {
    crate::kernel::boot::ipc_lease1_witness_enabled()
}

/// The application opcode of an NR 6 request frame (`[opcode_le(2)] ++ data`).
fn opcode_of(payload: &[u8]) -> Option<u16> {
    (payload.len() >= 2).then(|| u16::from_le_bytes([payload[0], payload[1]]))
}

/// NR 11: home init's first three threads by [`PLAN`]. A home is never rewritten.
pub(crate) fn place_thread(shared: &crate::runtime::SharedKernel, parent_tid: u64, tid: u64) {
    if !armed() || parent_tid != INIT_TID {
        return;
    }
    let n = PLACED.fetch_add(1, SeqCst) as usize;
    let Some(&want) = PLAN.get(n) else {
        return;
    };
    let home = shared.fix_home_cpu_split(tid, crate::kernel::scheduler::CpuId(want));
    crate::yarm_log!(
        "IPC_LEASE1_WITNESS_PLACE n={} tid={} want={} home={} result={}",
        n,
        tid,
        want,
        home.0,
        if home.0 == want { "ok" } else { "off_target" }
    );
}

/// What a held window observed, for the line after the drain.
#[derive(Clone, Copy)]
pub(crate) struct Window {
    id: u64,
    seq_a: u64,
    seq_b: u64,
    rgen_b: u64,
}

/// NR 6, after the trap gate consumed `ack` (publication `seq`) and before the drain: hold the
/// window when this is a witness request. `None` when nothing was held.
pub(crate) fn before_drain(
    shared: &crate::runtime::SharedKernel,
    cpu: crate::kernel::scheduler::CpuId,
    ack: &crate::kernel::ipccall_direct::BlockedServerAck,
    seq: u64,
    caller_tid: u64,
    payload: &[u8],
) -> Option<Window> {
    if !armed() || opcode_of(payload) != Some(STALE_OPCODE) {
        return None;
    }
    let store = crate::kernel::boot::ipccall_direct_ack::store();
    let (ep, egen) = (ack.endpoint_index, ack.endpoint_generation);
    let server = ack.server;
    let rgen = ack.receive_generation;
    let id = NEXT_WINDOW.fetch_add(1, SeqCst);
    // The server was homed by `place_thread` at its first placement, so this only reads it.
    let server_home = shared.home_cpu_split(server.tid.0, cpu);
    crate::yarm_log!(
        "IPC_LEASE1_WITNESS_WINDOW_OPEN window={} cpu={} caller={} ep={} egen={} server={} server_home={} rgen_a={} seq_a={} payload_a={:#x} meta_a={:#x}",
        id,
        cpu.0,
        caller_tid,
        ep,
        egen,
        server.tid.0,
        server_home.0,
        rgen,
        seq,
        ack.payload_user_ptr,
        ack.meta_user_ptr
    );
    if server_home == cpu {
        crate::yarm_log!(
            "IPC_LEASE1_WITNESS_WINDOW_SKIPPED window={} reason=server_colocated",
            id
        );
        return None;
    }
    let receive_a_live =
        || shared.endpoint_waiter_receive_split_read(ep, egen) == Some((server, rgen));
    // Phase 1: a competing delivery ends receive A.
    let mut polls = 0u64;
    while receive_a_live() && polls < HOLD_POLLS {
        core::hint::spin_loop();
        polls += 1;
    }
    if receive_a_live() {
        crate::yarm_log!(
            "IPC_LEASE1_WITNESS_WINDOW_CLOSE window={} end=bound phase=a_ended polls={}",
            id,
            polls
        );
        return None;
    }
    let a_state = store.publication_state(ep, seq);
    // The delayed restore of A's publication, exactly as the drain's settle issues it.
    let rearmed = store.restore(seq);
    crate::yarm_log!(
        "IPC_LEASE1_WITNESS_A_ENDED window={} a_state={} delayed_restore={} polls={}",
        id,
        a_state,
        if rearmed { "rearmed" } else { "refused" },
        polls
    );
    // Phase 2: the server blocks in its NEXT receive and publishes that receive's lease.
    let refusals_before = store.endpoint_live_refusal_count();
    let b_published = || -> Option<(u64, u64)> {
        let (who, g) = shared.endpoint_waiter_receive_split_read(ep, egen)?;
        if who != server || g == rgen {
            return None;
        }
        let seq_b = crate::kernel::boot::ipccall_direct_ack::commit_seq(ep, egen);
        let (_, _, lease_g) = store.live_lease_receive_at(ep)?;
        (seq_b != 0 && seq_b != seq && lease_g == g).then_some((seq_b, g))
    };
    let mut polls = 0u64;
    let mut published = b_published();
    while published.is_none() && polls < HOLD_POLLS {
        core::hint::spin_loop();
        polls += 1;
        published = b_published();
    }
    let Some((seq_b, rgen_b)) = published else {
        crate::yarm_log!(
            "IPC_LEASE1_WITNESS_WINDOW_CLOSE window={} end=bound phase=b_published polls={} endpoint_live_refusals={}",
            id,
            polls,
            store.endpoint_live_refusal_count() - refusals_before
        );
        return Some(Window {
            id,
            seq_a: seq,
            seq_b: 0,
            rgen_b: 0,
        });
    };
    let snap = crate::kernel::boot::ipccall_direct_ack::snapshot(ep, egen);
    crate::yarm_log!(
        "IPC_LEASE1_WITNESS_B_PUBLISHED window={} rgen_b={} seq_b={} payload_b={:#x} meta_b={:#x} endpoint_live_refusals={} polls={}",
        id,
        rgen_b,
        seq_b,
        snap.map_or(0, |s| s.payload_user_ptr),
        snap.map_or(0, |s| s.meta_user_ptr),
        store.endpoint_live_refusal_count() - refusals_before,
        polls
    );
    Some(Window {
        id,
        seq_a: seq,
        seq_b,
        rgen_b,
    })
}

/// NR 6, after the drain of a held window: what the stale operation did, and what it left.
pub(crate) fn after_drain(
    shared: &crate::runtime::SharedKernel,
    window: Window,
    ack: &crate::kernel::ipccall_direct::BlockedServerAck,
    delivered: bool,
    outcome: &dyn core::fmt::Debug,
) {
    let store = crate::kernel::boot::ipccall_direct_ack::store();
    let (ep, egen) = (ack.endpoint_index, ack.endpoint_generation);
    let seq_now = crate::kernel::boot::ipccall_direct_ack::commit_seq(ep, egen);
    let still_b =
        shared.endpoint_waiter_receive_split_read(ep, egen) == Some((ack.server, window.rgen_b));
    crate::yarm_log!(
        "IPC_LEASE1_WITNESS_STALE_RESULT window={} delivered={} outcome={:?} seq_a_state={} seq_b={} b_lease_intact={} b_still_waiting={}",
        window.id,
        delivered as u8,
        outcome,
        store.publication_state(ep, window.seq_a),
        window.seq_b,
        (window.seq_b != 0
            && seq_now == window.seq_b
            && crate::kernel::boot::ipccall_direct_ack::is_claimable(ep, egen)) as u8,
        still_b as u8
    );
}

/// NR 6, after the drain of a [`DONE_OPCODE`] request: the witness's closing report.
pub(crate) fn after_done(
    shared: &crate::runtime::SharedKernel,
    ack: &crate::kernel::ipccall_direct::BlockedServerAck,
    delivered: bool,
    payload: &[u8],
) {
    if !armed() || opcode_of(payload) != Some(DONE_OPCODE) {
        return;
    }
    use crate::kernel::direct_ack_store::ReleaseAnomalyClass as C;
    let req = crate::kernel::boot::ipccall_direct_ack::store();
    let rep = crate::kernel::boot::ipcreply_direct_ack::store();
    let census_req = shared.direct_ack_lease_bijection(
        req,
        crate::kernel::boot::ipccall_direct_request_endpoint_admitted,
    );
    let census_rep = shared.direct_ack_lease_bijection(
        rep,
        crate::kernel::boot::ipccall_direct_reply_endpoint_admitted,
    );
    crate::yarm_log!(
        "IPC_LEASE1_WITNESS_SEAL delivered={} ep={} ep_live={} endpoint_live={} duplicate_release={} not_committed={} capacity={} req_live={} rep_live={} census_req={} census_rep={} receive_mismatch={}",
        delivered as u8,
        ack.endpoint_index,
        req.live_lease_receive_at(ack.endpoint_index).is_some() as u8,
        req.endpoint_live_refusal_count() + rep.endpoint_live_refusal_count(),
        req.duplicate_release_rejection_count() + rep.duplicate_release_rejection_count(),
        req.not_committed_rejection_count() + rep.not_committed_rejection_count(),
        req.capacity_refusal_count() + rep.capacity_refusal_count(),
        req.live_pair_count(),
        rep.live_pair_count(),
        if census_req.ok() { "ok" } else { "fail" },
        if census_rep.ok() { "ok" } else { "fail" },
        census_req.receive_mismatches + census_rep.receive_mismatches
    );
    let classes = |s: &crate::kernel::direct_ack_store::DirectAckStore| {
        [
            s.release_anomaly_count(C::CommittedOtherReceive),
            s.release_anomaly_count(C::SpentOtherReceive),
            s.release_anomaly_count(C::DuplicateSameReceive),
            s.release_anomaly_count(C::DuplicateOtherReceive),
            s.release_anomaly_count(C::NotCommitted),
        ]
    };
    let (a, b) = (classes(req), classes(rep));
    crate::yarm_log!(
        "IPC_LEASE1_WITNESS_ANOMALIES committed_other={} spent_other={} dup_same={} dup_other={} not_committed={} releases_after_consume={}",
        a[0] + b[0],
        a[1] + b[1],
        a[2] + b[2],
        a[3] + b[3],
        a[4] + b[4],
        req.release_after_consume_count() + rep.release_after_consume_count()
    );
}
