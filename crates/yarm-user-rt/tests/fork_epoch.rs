// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-FORK1 — the runtime fork epoch around NR 12, in its own process (these tests move the
//! process-wide epoch, which the library's in-process tests must not).
//!
//! There is no real fork on the host: `fork_bracket` stands for what `syscall::fork` and
//! `syscall::fork_raw` do around the syscall (one epoch advance before entering it, one after it
//! returns — also when it fails). The transport only counts: a call that reaches it is an
//! operation the runtime let through to the backend.
//!
//! J: a failed fork and repeated forks; K: a fork racing a sibling thread's I/O.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use yarm_ipc_abi::file_session_abi::{SessionGrant, SessionRef};
use yarm_user_rt::file_ring::{BufPool, LeaseError};
use yarm_user_rt::file_session::{
    DirectCall, DirectFile, RegBuf, SessionError, TransferCost, Window,
};
use yarm_user_rt::ipc::Message;
use yarm_user_rt::syscall::{self as sys, ReceivedMessage};

/// Every test here moves the process-wide epoch: one at a time.
static EPOCH: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    EPOCH.lock().unwrap_or_else(|p| p.into_inner())
}

/// What `fork` / `fork_raw` do around NR 12; `during` runs while the "syscall" is in progress.
fn fork_bracket(during: impl FnOnce()) {
    sys::note_fork_boundary();
    during();
    sys::note_fork_boundary();
}

struct Count<'a> {
    reached: &'a AtomicU32,
    /// Runs inside the first call, i.e. after the runtime's check and before the backend.
    inside: Option<Box<dyn FnOnce() + 'a>>,
}

impl DirectCall for Count<'_> {
    fn call(&mut self, _s: u64, _r: u64, _m: &Message) -> Result<ReceivedMessage, SessionError> {
        self.reached.fetch_add(1, Ordering::SeqCst);
        if let Some(f) = self.inside.take() {
            f();
        }
        Err(SessionError::Ipc)
    }
    fn send_region(&mut self, _a: u64, _c: u64, _l: usize) -> Result<(), SessionError> {
        self.reached.fetch_add(1, Ordering::SeqCst);
        Err(SessionError::Ipc)
    }
}

fn file() -> DirectFile {
    DirectFile {
        vfs_send: 0,
        reply_ep: 0,
        vfs_fd: 0,
        grant: SessionGrant {
            session: SessionRef {
                id: 1,
                generation: 1,
            },
            epoch: 1,
            instance: 1,
        },
        backend: 0,
        len_at_open: 0,
    }
}

fn mem() -> usize {
    Box::leak(vec![0u8; 8192].into_boxed_slice()).as_mut_ptr() as usize
}

/// A window registered "now" (stamped with the current epoch), without a backend.
fn window() -> Window {
    Window::forged(mem(), 4096, 9, 1, 1)
}

/// A transfer on `w`: (`Forked`, or how many calls reached the backend).
fn io(w: &mut Window, write: bool) -> Result<u32, SessionError> {
    let reached = AtomicU32::new(0);
    let mut t = Count {
        reached: &reached,
        inside: None,
    };
    let mut cost = TransferCost::default();
    let r = if write {
        file().write_window_via(&mut t, w, 0, 64, Some(0), &mut cost)
    } else {
        file().read_window_via(&mut t, w, 0, 64, None, &mut cost)
    };
    match r {
        Err(SessionError::Forked) => {
            assert_eq!(reached.load(Ordering::SeqCst), 0, "refused before any call");
            Err(SessionError::Forked)
        }
        _ => Ok(reached.load(Ordering::SeqCst)),
    }
}

#[test]
fn fork_j_a_failed_fork_and_repeated_forks_each_stale_everything_older() {
    let _g = lock();
    let mut w0 = window();
    assert_eq!(
        io(&mut w0, true),
        Ok(1),
        "a current window reaches the backend"
    );
    let mut b0 = unsafe { RegBuf::adopt(mem(), 4096, 8, sys::fork_epoch()) };
    let mut pool = BufPool::new(1);
    let i = pool.add(window()).unwrap();
    let held = pool.lease(i, 0, 64, true).unwrap();
    // A failed NR 12 moves the epoch all the same (no error lane on AArch64 / RISC-V).
    fork_bracket(|| {});
    assert_eq!(io(&mut w0, true), Err(SessionError::Forked));
    assert_eq!(io(&mut w0, false), Err(SessionError::Forked));
    assert!(!b0.is_current());
    let reached = AtomicU32::new(0);
    let mut t = Count {
        reached: &reached,
        inside: None,
    };
    let (e, back) = unsafe { file().register_via(&mut t, 0, b0, 3) }
        .map(|_| ())
        .unwrap_err();
    assert_eq!(
        (e, reached.load(Ordering::SeqCst)),
        (SessionError::Forked, 0)
    );
    b0 = back;
    assert!(!b0.is_current(), "refusal never refreshes");
    assert_eq!(pool.lease(i, 64, 64, true), Err(LeaseError::Forked));
    let (e, _) = pool.add(window_stale()).unwrap_err();
    assert_eq!(e, LeaseError::Forked);
    let taken = pool
        .take_window(i)
        .expect("stale: back despite the held lease");
    assert!(pool.release(held).is_err());
    assert_eq!(pool.outstanding(), 0);
    assert!(!taken.is_current());
    // Repeated forks: each fresh window works until the next fork; none ever comes back.
    let mut old = vec![w0];
    for _ in 0..4 {
        let mut fresh = window();
        assert_eq!(io(&mut fresh, false), Ok(1));
        fork_bracket(|| {});
        assert_eq!(io(&mut fresh, false), Err(SessionError::Forked));
        old.push(fresh);
        for w in old.iter_mut() {
            assert_eq!(io(w, true), Err(SessionError::Forked));
        }
    }
    assert!(!b0.is_current());
    let mut after = window();
    assert_eq!(
        io(&mut after, true),
        Ok(1),
        "memory mapped after the last fork works"
    );
}

/// A window stamped one fork ago.
fn window_stale() -> Window {
    let mut w = window();
    w.simulate_fork();
    w
}

#[test]
fn fork_k_a_fork_racing_a_sibling_threads_io() {
    let _g = lock();
    // K1 — check-to-use: an operation already past its check when the fork happens is let
    // through (it holds the window exclusively, so no write of this process COW-breaks its pages
    // meanwhile); the very next one is refused.
    let mut w = window();
    let reached = AtomicU32::new(0);
    let mut t = Count {
        reached: &reached,
        inside: Some(Box::new(|| fork_bracket(|| {}))),
    };
    let mut cost = TransferCost::default();
    let r = file().write_window_via(&mut t, &mut w, 0, 64, Some(0), &mut cost);
    assert_eq!(
        (r, reached.load(Ordering::SeqCst)),
        (Err(SessionError::Ipc), 1)
    );
    assert_eq!(io(&mut w, true), Err(SessionError::Forked));
    // K2 — a sibling checking while a fork is in progress (after the advance before NR 12) is
    // refused at once; memory mapped during the fork is stale once it returns.
    let mut w = window();
    let mut during = None;
    fork_bracket(|| {
        assert_eq!(io(&mut w, false), Err(SessionError::Forked));
        during = Some(window());
    });
    let mut during = during.unwrap();
    assert_eq!(io(&mut during, true), Err(SessionError::Forked));
    assert_eq!(io(&mut window(), true), Ok(1));
    // K3 — real threads: siblings keep doing I/O, mapping fresh windows when refused, while one
    // thread forks repeatedly. A sibling that has seen the epoch move past its window's stamp
    // before it starts an operation is always refused (the epoch only grows; the check reads it
    // after that), and a window is never current again once refused.
    let stop = AtomicBool::new(false);
    let violations = AtomicU32::new(0);
    let let_through = AtomicU32::new(0);
    let refused = AtomicU32::new(0);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                let mut w = window();
                while !stop.load(Ordering::SeqCst) {
                    let seen = sys::fork_epoch();
                    match io(&mut w, true) {
                        Ok(_) => {
                            let_through.fetch_add(1, Ordering::SeqCst);
                            if seen != w.fork_epoch() {
                                violations.fetch_add(1, Ordering::SeqCst);
                            }
                        }
                        Err(_) => {
                            refused.fetch_add(1, Ordering::SeqCst);
                            if io(&mut w, false).is_ok() {
                                violations.fetch_add(1, Ordering::SeqCst);
                            }
                            w = window();
                        }
                    }
                }
            });
        }
        s.spawn(|| {
            for _ in 0..200 {
                fork_bracket(std::thread::yield_now);
                std::thread::yield_now();
            }
            stop.store(true, Ordering::SeqCst);
        });
    });
    assert_eq!(violations.load(Ordering::SeqCst), 0);
    assert!(
        let_through.load(Ordering::SeqCst) > 0,
        "siblings did run I/O"
    );
    assert!(refused.load(Ordering::SeqCst) > 0, "and met forks");
}

/// VM-SHARED2: every way NR 12 returns, on ports with and without an error lane.
#[test]
fn a_refused_fork_is_not_a_child() {
    use sys::{FORK_CHILD_TID_MIN, decode_fork_return};
    assert_eq!(decode_fork_return(0, 0), Some(0), "the child");
    for tid in [FORK_CHILD_TID_MIN, FORK_CHILD_TID_MIN + 1, u32::MAX as u64] {
        assert_eq!(decode_fork_return(tid, 0), Some(tid), "the parent");
    }
    for code in (1..=11).chain([255]) {
        assert_eq!(decode_fork_return(code, 0), None, "AArch64, RISC-V: {code}");
        assert_eq!(decode_fork_return(0, code), None, "x86_64: {code}");
        assert_eq!(decode_fork_return(code, code), None);
    }
}
