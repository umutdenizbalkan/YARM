// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VR1-F2 (VFS-RING1 recovery) — the directed live interleaving for NR 6's queued-lane
//! settlement. Default-off: built only with `nr6-settle-witness`. It changes no decision of the
//! lane; it only WAITS, bounded, so that the two states the settlement exists for are reached on
//! purpose rather than by placement luck (VFS-RING1 Z2 reached them by timing alone, with VFS's
//! `/ram` lane on the other CPU).
//!
//! * **Claimed receiver** (`kind=claimed`). An NR 6 caller whose admission read finds the
//!   receiver's waiter record present but its blocked receive already taken — another CPU's
//!   delivery has claimed it — announces that ([`note_claim_seen`]). The delivery's completion,
//!   about to clear that waiter record, then holds ([`before_waiter_clear`]) until the caller has
//!   settled ([`note_settled`]) or the bound expires, so the caller's publication and its
//!   settlement both find the claimed record (`found=receiver_not_claimable`). Every completion on
//!   a contended endpoint (one on which an NR 6 caller has reached the queued lane) also lingers
//!   briefly before the clear (bounded in number), widening the claim window.
//! * **Receiver blocking** (`kind=blocked`). An NR 6 caller whose admission read finds no waiter,
//!   while that endpoint's last-seen receiver ([`note_receiver`]) is current on, or queued on,
//!   another CPU — holds ([`before_publication`]) until a
//!   receiver has published itself on the endpoint, or the bound expires, so its publication
//!   finds the receiver (`WaiterAppeared`) and the settlement finds it blocked
//!   (`found=receiver_blocked`). A receiver blocked elsewhere, or placed on this CPU, cannot
//!   publish while the caller spins, so no hold is taken then.
//!
//! * **Directed placement.** Both states need two CPUs: a caller and the receiver (or two
//!   callers) in the kernel at once. A balanced first placement chosen by load put every NR 6
//!   participant of an x86_64 boot on CPU 0 (dev boot dev3), where neither state can arise. The
//!   witness image therefore rotates balanced placement strictly over the eligible CPUs, ignoring
//!   load (`SchedDomain::balanced_choice_and_note`), so participants are spread by construction;
//!   each boot's actual placement is read from its log, not assumed.
//!
//! Both holds are spins on atomics with no lock held, bounded in iterations and in number
//! (`MAX_HOLDS` each per boot). Each prints one `NR6_SETTLE_WITNESS_HOLD` line with its outcome;
//! the settlement's own `IPCCALL_QUEUED_SPLIT_SETTLED` lines say what each settled call found.

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Holds of each kind per boot.
const MAX_HOLDS: u32 = 64;
/// The bound of one hold, in spin iterations.
const HOLD_SPINS: u64 = 4_000_000;
/// The brief linger of a completion on a contended endpoint, in spin iterations, and how many
/// lingers a boot takes.
const LINGER_SPINS: u64 = 50_000;
const MAX_LINGERS: u32 = 4096;
/// Endpoints tracked (by index); the witness ignores endpoints beyond.
const ENDPOINTS: usize = 128;

/// Contended endpoints: an NR 6 caller reached the queued lane on endpoint `i` (bit `i % 64` of
/// word `i / 64`).
static CONTENDED: [AtomicU64; ENDPOINTS / 64] = [const { AtomicU64::new(0) }; ENDPOINTS / 64];
static LINGERS: AtomicU32 = AtomicU32::new(0);
/// The endpoint (plus one) on which a caller saw a claimed receiver, and the settlement count it
/// saw then; cleared by the hold that consumes it.
static CLAIM_SEEN_ENDPOINT: AtomicUsize = AtomicUsize::new(0);
static CLAIM_SEEN_AT: AtomicU64 = AtomicU64::new(0);
/// Per endpoint, the latest receiver an NR 6 admission read found there: `tid << 16 | asid`,
/// plus one (0: none seen).
static RECEIVER: [AtomicU64; ENDPOINTS] = [const { AtomicU64::new(0) }; ENDPOINTS];
/// Settlements so far (every `WaiterAppeared` settlement, whatever it found).
static SETTLED: AtomicU64 = AtomicU64::new(0);
static CLAIMED_HOLDS: AtomicU32 = AtomicU32::new(0);
static BLOCKED_HOLDS: AtomicU32 = AtomicU32::new(0);

fn take_hold(budget: &AtomicU32) -> Option<u32> {
    let n = budget.fetch_add(1, Ordering::Relaxed);
    (n < MAX_HOLDS).then_some(n)
}

/// `tid` (in `asid`) is a receiver of `endpoint_idx`: it published itself as the endpoint's
/// waiter, or an NR 6 admission read found it waiting there.
pub(crate) fn note_receiver(endpoint_idx: usize, tid: u64, asid: u16) {
    if let Some(cell) = RECEIVER.get(endpoint_idx) {
        cell.store(((tid << 16) | u64::from(asid)) + 1, Ordering::Relaxed);
    }
}

fn mark_contended(endpoint_idx: usize) {
    if endpoint_idx < ENDPOINTS {
        CONTENDED[endpoint_idx / 64].fetch_or(1 << (endpoint_idx % 64), Ordering::Relaxed);
    }
}

fn contended(endpoint_idx: usize) -> bool {
    endpoint_idx < ENDPOINTS
        && CONTENDED[endpoint_idx / 64].load(Ordering::Relaxed) & (1 << (endpoint_idx % 64)) != 0
}

/// A caller's admission read found the endpoint's receiver claimed by another delivery.
pub(crate) fn note_claim_seen(endpoint_idx: usize) {
    mark_contended(endpoint_idx);
    CLAIM_SEEN_AT.store(SETTLED.load(Ordering::Acquire), Ordering::Relaxed);
    CLAIM_SEEN_ENDPOINT.store(endpoint_idx + 1, Ordering::Release);
}

/// A `WaiterAppeared` settlement completed.
pub(crate) fn note_settled() {
    SETTLED.fetch_add(1, Ordering::AcqRel);
}

/// A blocked-waiter delivery's completion is about to clear the waiter record on `endpoint_idx`.
pub(crate) fn before_waiter_clear(endpoint_idx: usize) {
    if !contended(endpoint_idx) {
        return;
    }
    if CLAIMED_HOLDS.load(Ordering::Relaxed) < MAX_HOLDS
        && LINGERS.fetch_add(1, Ordering::Relaxed) < MAX_LINGERS
    {
        for _ in 0..LINGER_SPINS {
            core::hint::spin_loop();
        }
    }
    if CLAIM_SEEN_ENDPOINT.load(Ordering::Acquire) != endpoint_idx + 1 {
        return;
    }
    let Some(n) = take_hold(&CLAIMED_HOLDS) else {
        return;
    };
    let base = CLAIM_SEEN_AT.load(Ordering::Relaxed);
    let mut spins = 0u64;
    let caught = loop {
        if SETTLED.load(Ordering::Acquire) > base {
            break true;
        }
        if spins >= HOLD_SPINS {
            break false;
        }
        spins += 1;
        core::hint::spin_loop();
    };
    let _ = CLAIM_SEEN_ENDPOINT.compare_exchange(
        endpoint_idx + 1,
        0,
        Ordering::AcqRel,
        Ordering::Relaxed,
    );
    crate::yarm_log!(
        "NR6_SETTLE_WITNESS_HOLD kind=claimed n={} endpoint={} result={}",
        n,
        endpoint_idx,
        if caught { "caught" } else { "timeout" }
    );
}

/// A caller's admission read found no waiter (and did not deliver): if the endpoint's last-seen
/// receiver is placed on another CPU (`receiver_running(tid, asid)`), hold until a receiver has published
/// itself on `endpoint_idx` (`receiver_published` reads the live admission).
pub(crate) fn before_publication(
    endpoint_idx: usize,
    receiver_running: impl Fn(u64, u16) -> bool,
    receiver_published: impl Fn() -> bool,
) {
    mark_contended(endpoint_idx);
    let seen = RECEIVER
        .get(endpoint_idx)
        .map_or(0, |cell| cell.load(Ordering::Relaxed));
    if seen == 0 || BLOCKED_HOLDS.load(Ordering::Relaxed) >= MAX_HOLDS {
        return;
    }
    let (tid, asid) = ((seen - 1) >> 16, (seen - 1) as u16);
    if !receiver_running(tid, asid) {
        return;
    }
    let Some(n) = take_hold(&BLOCKED_HOLDS) else {
        return;
    };
    // The admission read takes the IPC lock the receiver needs to publish, so it is asked only
    // every 64 spins.
    let mut spins = 0u64;
    let caught = loop {
        if spins % 64 == 0 && receiver_published() {
            break true;
        }
        if spins >= HOLD_SPINS {
            break false;
        }
        spins += 1;
        core::hint::spin_loop();
    };
    crate::yarm_log!(
        "NR6_SETTLE_WITNESS_HOLD kind=blocked n={} endpoint={} receiver={} result={}",
        n,
        endpoint_idx,
        tid,
        if caught { "caught" } else { "timeout" }
    );
}
