// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-RING1 recovery — evidence for the supervisor's startup lifecycle query that survives the
//! quiet benchmark console.
//!
//! At startup the bootstrap supervisor asks the process manager for its own lifecycle record with
//! a short bounded receive. Where the PM answers after that deadline (every riscv64 boot measured),
//! the kernel ends the record with Timeout and refuses the PM's late reply pre-lock. The graders
//! accept that one late reply only with the kernel's own links: the record's single Timeout
//! commit, and the PM's pre-lock refusal of the SAME record index and generation, with zero
//! copies, wakes and mutations and no competing terminal claim (`scripts/lib/pm-late-reply.py`).
//! Those are ordinary `yarm_log!` lines, which the quiet console (`console-quiet`) suppresses, so
//! a quiet boot could never show them (qual-3's P1_quiet on riscv64).
//!
//! This module tracks exactly ONE record, the supervisor's startup query, and only its evidence
//! reaches the quiet console:
//! * [`track_on_arm`]: the FIRST reply wait with a finite deadline armed by the bootstrap
//!   supervisor (TID 2) becomes the tracked record, inside the arming scope (so before any
//!   terminal claim on it is possible), and is named once by
//!   `STARTUP_QUERY_RECORD_TRACKED caller_tid record_index record_generation` (always printed).
//!   No other record is ever tracked, so ordinary timed operations stay quiet.
//! * [`print_always`]: the tracked record's existing Timeout-commit, pre-lock-refusal and
//!   reply-terminal lines print on the quiet console too (the `startup_query_log!` macro), word
//!   for word as in a verbose boot.
//! * [`note_claim`] / [`note_terminal`]: EVERY terminal claim aimed at the tracked record, by any
//!   claimant (reply, timeout, peer death, caller exit, endpoint destruction) and whether it won
//!   or lost, and every commit and retryable release of it, prints
//!   `STARTUP_QUERY_TERMINAL record_index record_generation claimant phase result` (always). The
//!   hooks sit in `TerminalCell` itself, so no claim path can bypass them, and a duplicate or
//!   competing event is visible whenever it happens, including long after the chain.
//!
//! Nothing here changes what the kernel does: tracking is two atomics written once, and the
//! checks are loads of them. Verbose boots print exactly what they printed before, plus the
//! tracked line and the terminal lines.

use core::sync::atomic::{AtomicU64, Ordering};

/// The bootstrap supervisor's TID (as `boot::exec_state` and `syscall::spawn_txn` name it).
const BOOTSTRAP_SUPERVISOR_TID: u64 = 2;

/// 0 until tracking is claimed; the claim is taken once.
static CLAIMED: AtomicU64 = AtomicU64::new(0);
/// The tracked record's index plus one (0: none yet), published after [`GENERATION`].
static INDEX_PLUS_ONE: AtomicU64 = AtomicU64::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The tracked record, if any.
pub fn tracked() -> Option<(usize, u64)> {
    match INDEX_PLUS_ONE.load(Ordering::Acquire) {
        0 => None,
        i => Some(((i - 1) as usize, GENERATION.load(Ordering::Acquire))),
    }
}

/// Whether `(index, generation)` is the tracked record.
#[inline]
pub fn is_tracked(index: usize, generation: u64) -> bool {
    tracked() == Some((index, generation))
}

/// The tracking rule: the bootstrap supervisor's finite-deadline wait.
const fn should_track(caller_tid: u64, finite_deadline: bool) -> bool {
    caller_tid == BOOTSTRAP_SUPERVISOR_TID && finite_deadline
}

/// Whether a line about `(index, generation)` must reach the console even when quiet.
#[inline]
pub fn print_always(index: usize, generation: u64) -> bool {
    crate::kernel::printk::CONSOLE_QUIET && is_tracked(index, generation)
}

/// A reply wait was armed (the arming policy's one caller, inside its IPC-state scope): track it
/// if it is the supervisor's first finite-deadline wait. Atomics only, so it is safe under the
/// lock; returns whether THIS call named the record, in which case the caller logs it with
/// [`log_tracked`] once the scope has ended.
pub fn track_on_arm(caller_tid: u64, finite_deadline: bool, index: usize, generation: u64) -> bool {
    if !should_track(caller_tid, finite_deadline) {
        return false;
    }
    if CLAIMED.swap(1, Ordering::AcqRel) != 0 {
        return false;
    }
    GENERATION.store(generation, Ordering::Release);
    INDEX_PLUS_ONE.store(index as u64 + 1, Ordering::Release);
    true
}

/// Name the tracked record on the console (always printed).
pub fn log_tracked(caller_tid: u64, index: usize, generation: u64) {
    crate::yarm_log_always!(
        "STARTUP_QUERY_RECORD_TRACKED caller_tid={} record_index={} record_generation={}",
        caller_tid,
        index,
        generation
    );
}

/// A terminal claim aimed at `(index, generation)` by `claimant`, won or lost.
#[inline]
pub fn note_claim(index: usize, generation: u64, claimant: &'static str, won: bool) {
    note_terminal(
        index,
        generation,
        claimant,
        "claim",
        if won { "won" } else { "lost" },
    );
}

/// A terminal-state event (`claim`, `commit` or `release`) on `(index, generation)`; printed
/// (always) only for the tracked record.
#[inline]
pub fn note_terminal(
    index: usize,
    generation: u64,
    claimant: &'static str,
    phase: &'static str,
    result: &'static str,
) {
    if is_tracked(index, generation) {
        crate::yarm_log_always!(
            "STARTUP_QUERY_TERMINAL record_index={} record_generation={} claimant={} phase={} result={}",
            index,
            generation,
            claimant,
            phase,
            result
        );
    }
}

/// Log a line about record `(index, generation)`: always for the tracked record on a quiet
/// console, otherwise as an ordinary diagnostic. The text is the caller's, unchanged.
#[macro_export]
macro_rules! startup_query_log {
    ($index:expr, $generation:expr, $($arg:tt)*) => {{
        if $crate::kernel::startup_query_evidence::print_always(
            $index as usize,
            $generation as u64,
        ) {
            $crate::yarm_log_always!($($arg)*);
        } else {
            $crate::yarm_log!($($arg)*);
        }
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    // The statics are process-wide and other hosted tests arm reply waits, so these tests check
    // the rule, not the statics' history.
    #[test]
    fn only_the_supervisors_finite_waits_qualify() {
        assert!(should_track(2, true));
        assert!(!should_track(2, false));
        assert!(!should_track(1, true));
        assert!(!should_track(3, true));
    }

    #[test]
    fn the_tracked_record_never_changes_once_named() {
        let _ = track_on_arm(2, true, 0, 1);
        let first = tracked().expect("a supervisor finite wait is tracked");
        assert!(!track_on_arm(2, true, first.0 + 1, first.1 + 1));
        assert_eq!(tracked(), Some(first));
        assert!(is_tracked(first.0, first.1));
        assert!(!is_tracked(first.0, first.1 + 1));
        assert!(!is_tracked(first.0 + 1, first.1));
    }
}
