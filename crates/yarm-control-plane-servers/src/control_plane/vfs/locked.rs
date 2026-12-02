// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-SESSION1 — one piece of VFS state shared by the dispatcher and the lanes, behind a
//! process-private futex mutex (`yarm_user_rt::futex_sync`). The closure passed to
//! [`Locked::with`] is the whole critical section: it may make non-blocking system calls (NR 21,
//! NR 22) but never an IPC that can wait, and never takes another `Locked`. An uncontended lock
//! is one compare-exchange and makes no system call, so single-threaded (hosted) use costs
//! nothing.

use core::cell::UnsafeCell;
use yarm_user_rt::futex_sync::FutexMutex;
use yarm_user_rt::syscall::FutexScope;

pub(crate) struct Locked<T> {
    mutex: FutexMutex,
    value: UnsafeCell<T>,
}

// SAFETY: every access to `value` goes through `with`, which holds `mutex` for exactly the
// closure's duration, and the closure cannot keep the borrow.
unsafe impl<T: Send> Sync for Locked<T> {}

impl<T> Locked<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self {
            mutex: FutexMutex::new(FutexScope::Private),
            value: UnsafeCell::new(value),
        }
    }

    pub(crate) fn with_lock<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        self.mutex.lock();
        // SAFETY: the mutex is held until after `f` returns; see the type's contract.
        let r = f(unsafe { &mut *self.value.get() });
        self.mutex.unlock();
        r
    }
}
