// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
#[repr(align(64))]
struct CachePaddedFlag(AtomicBool);

/// QEMU-SMP3 witness only — acquisitions that found the lock HELD and waited for it, all locks,
/// all CPUs. This is contention actually measured, kept apart from operations that merely
/// overlapped in time. A spurious weak-CAS failure on a free lock is not counted: only an
/// observed holder is.
#[cfg(feature = "riscv64-smp3-witness")]
static WITNESS_CONTENDED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "riscv64-smp3-witness")]
pub fn witness_contended_acquisitions() -> u64 {
    WITNESS_CONTENDED.load(Ordering::Relaxed)
}

use crate::arch::irq_guard::{self, ArchIrqState};

/// VM-COPYOUT2A — a test learns that one of its threads waits for a lock somebody else holds.
#[cfg(test)]
pub(crate) mod wait_watch {
    extern crate std;
    type Hook = alloc::boxed::Box<dyn FnMut(usize)>;
    std::thread_local! {
        static HOOK: core::cell::RefCell<Option<Hook>> = const { core::cell::RefCell::new(None) };
    }
    /// The hook gets the address of each `SpinLockIrq` this thread has found held, once per look.
    pub(crate) fn watch(hook: Option<Hook>) {
        HOOK.with(|h| *h.borrow_mut() = hook);
    }
    pub(super) fn waits(lock: usize) {
        let Some(mut hook) = HOOK.with(|h| h.borrow_mut().take()) else {
            return;
        };
        hook(lock);
        HOOK.with(|h| *h.borrow_mut() = Some(hook));
    }
}

#[inline]
fn irq_save() -> ArchIrqState {
    irq_guard::irq_save()
}

#[inline]
fn irq_restore(state: ArchIrqState) {
    irq_guard::irq_restore(state)
}

/// A simple TTAS spin lock.
///
/// This lock does **not** disable interrupts. Callers must ensure they do not
/// acquire it from an interrupt context that can preempt a holder on the same
/// CPU, otherwise self-deadlock is possible.
#[derive(Debug)]
pub struct SpinLock<T> {
    held: CachePaddedFlag,
    value: UnsafeCell<T>,
}

#[derive(Debug)]
pub struct SpinLockIrq<T> {
    held: CachePaddedFlag,
    value: UnsafeCell<T>,
    // QEMU-LOCK1: a stable, non-zero identity for the ONE witnessed subdomain lock (the VM
    // address-space lock). Every other `SpinLockIrq` keeps id 0 and is never recorded. The field
    // exists only under the witness feature, so the plain build's layout and acquisition path are
    // byte-for-byte unchanged.
    #[cfg(feature = "lock-witness")]
    witness_id: u32,
}

unsafe impl<T: Send> Send for SpinLock<T> {}
unsafe impl<T: Send> Sync for SpinLock<T> {}
unsafe impl<T: Send> Send for SpinLockIrq<T> {}
unsafe impl<T: Send> Sync for SpinLockIrq<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            held: CachePaddedFlag(AtomicBool::new(false)),
            value: UnsafeCell::new(value),
        }
    }

    #[must_use = "if unused, the lock is immediately released when the guard is dropped"]
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        #[cfg(feature = "riscv64-smp3-witness")]
        let mut waited = false;
        // Use compare_exchange_weak in the retry loop: weak CAS may spuriously
        // fail on LL/SC architectures, but is typically cheaper than strong CAS.
        while self
            .held
            .0
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            while self.held.0.load(Ordering::Relaxed) {
                #[cfg(feature = "riscv64-smp3-witness")]
                {
                    waited = true;
                }
                spin_loop();
            }
            spin_loop();
        }
        #[cfg(feature = "riscv64-smp3-witness")]
        if waited {
            WITNESS_CONTENDED.fetch_add(1, Ordering::Relaxed);
        }
        SpinLockGuard {
            lock: self,
            on_kthread_stack: crate::kernel::kthread::plain_guard_taken(),
            _not_send: PhantomData,
        }
    }

    #[must_use = "if unused, the lock is immediately released when the guard is dropped"]
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        if self
            .held
            .0
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            Some(SpinLockGuard {
                lock: self,
                on_kthread_stack: crate::kernel::kthread::plain_guard_taken(),
                _not_send: PhantomData,
            })
        } else {
            None
        }
    }
}

impl<T> SpinLockIrq<T> {
    pub const fn new(value: T) -> Self {
        Self {
            held: CachePaddedFlag(AtomicBool::new(false)),
            value: UnsafeCell::new(value),
            #[cfg(feature = "lock-witness")]
            witness_id: 0,
        }
    }

    /// SCHED-LOCK1 witness only: is the lock held right now (by anyone)? An observation, never a
    /// decision.
    #[cfg(feature = "sched-lock1-witness")]
    pub fn is_locked(&self) -> bool {
        self.held.0.load(Ordering::Acquire)
    }

    /// Exclusive access needs no lock: `&mut self` proves no guard exists.
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    /// QEMU-LOCK1: construct the ONE witnessed subdomain lock, tagged with a stable non-zero id.
    /// The acquisition algorithm is identical to [`Self::new`]'s lock; the id only selects which
    /// instance the (default-off) witness records.
    #[cfg(feature = "lock-witness")]
    pub const fn new_witnessed(value: T, witness_id: u32) -> Self {
        Self {
            held: CachePaddedFlag(AtomicBool::new(false)),
            value: UnsafeCell::new(value),
            witness_id,
        }
    }

    /// QEMU-LOCK3: this instance's address — the identity a witness can check against the one
    /// instance it was told to expect (the id alone cannot tell two stamped instances apart).
    #[cfg(feature = "lock-witness")]
    fn instance(&self) -> usize {
        self as *const Self as usize
    }

    #[must_use = "if unused, the lock is immediately released when the guard is dropped"]
    pub fn lock(&self) -> SpinLockIrqGuard<'_, T> {
        // QEMU-LOCK1: `observed_held` becomes true the first time this acquisition sees the lock
        // already HELD by someone else — the actual failed acquisition the contention witness
        // records, derived from the atomic flag itself, not from elapsed time. Recorded once, and
        // only for the witnessed instance; the production algorithm below is unchanged.
        #[cfg(feature = "lock-witness")]
        let mut observed_held = false;
        loop {
            while self.held.0.load(Ordering::Relaxed) {
                #[cfg(test)]
                wait_watch::waits(self as *const Self as usize);
                #[cfg(feature = "lock-witness")]
                if self.witness_id != 0 && !observed_held {
                    observed_held = true;
                    crate::kernel::lock_witness::note_instance(self.witness_id, self.instance());
                    crate::kernel::lock_witness::note_contended(self.witness_id);
                }
                spin_loop();
            }

            let irq_state = irq_save();
            if self
                .held
                .0
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                // QEMU-LOCK1-SEAL: the acquisition's witness token (0 = not recorded) travels in
                // the guard so the release record names exactly this acquisition.
                #[cfg(feature = "lock-witness")]
                let witness_token = if self.witness_id != 0 {
                    crate::kernel::lock_witness::note_instance(self.witness_id, self.instance());
                    let token = crate::kernel::lock_witness::note_acquired(self.witness_id);
                    // The default-off, bounded hold hook runs here — holding the lock, with
                    // supervisor interrupts masked — before the guard is handed back.
                    crate::kernel::lock_witness::maybe_hold(self.witness_id, token);
                    token
                } else {
                    0
                };
                return SpinLockIrqGuard {
                    lock: self,
                    irq_state,
                    #[cfg(feature = "lock-witness")]
                    witness_token,
                    _not_send: PhantomData,
                };
            }
            irq_restore(irq_state);
            spin_loop();
        }
    }
}

impl<T> SpinLockIrq<T> {
    /// KTHREAD-CLOSURE1 §C: one acquisition attempt, for a fatal report that must not wait on a
    /// lock the faulting context may hold. Not recorded by the lock witness.
    pub fn try_lock(&self) -> Option<SpinLockIrqGuard<'_, T>> {
        let irq_state = irq_save();
        if self
            .held
            .0
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return Some(SpinLockIrqGuard {
                lock: self,
                irq_state,
                #[cfg(feature = "lock-witness")]
                witness_token: 0,
                _not_send: PhantomData,
            });
        }
        irq_restore(irq_state);
        None
    }
}

pub struct SpinLockIrqGuard<'a, T> {
    lock: &'a SpinLockIrq<T>,
    irq_state: ArchIrqState,
    // QEMU-LOCK1-SEAL: witness-only observation metadata (the recorded acquisition's token); absent
    // from the default build.
    #[cfg(feature = "lock-witness")]
    witness_token: u64,
    _not_send: PhantomData<*const UnsafeCell<()>>,
}

impl<T> core::fmt::Debug for SpinLockIrqGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SpinLockIrqGuard").finish_non_exhaustive()
    }
}

impl<T> core::ops::Deref for SpinLockIrqGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> core::ops::DerefMut for SpinLockIrqGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinLockIrqGuard<'_, T> {
    fn drop(&mut self) {
        // QEMU-LOCK1: record the release of the witnessed lock BEFORE the atomic store makes it
        // acquirable, so the holder's "released" event is causally before any waiter's subsequent
        // acquisition. The store and the IRQ restore below are the unchanged production release.
        #[cfg(feature = "lock-witness")]
        if self.lock.witness_id != 0 {
            crate::kernel::lock_witness::note_released(self.lock.witness_id, self.witness_token);
        }
        self.lock.held.0.store(false, Ordering::Release);
        irq_restore(self.irq_state);
    }
}

pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    /// KTHREAD-CLOSURE1 §B: the plain-lock counter of the kernel-thread stack this guard was taken
    /// on (`None` off every kernel-thread stack). A kernel thread cannot yield, block or exit while
    /// it is non-zero; the release decrements exactly this counter.
    on_kthread_stack: Option<core::ptr::NonNull<core::sync::atomic::AtomicU32>>,
    _not_send: PhantomData<*const UnsafeCell<()>>,
}

impl<T> core::fmt::Debug for SpinLockGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SpinLockGuard").finish_non_exhaustive()
    }
}

impl<T> core::ops::Deref for SpinLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        // SAFETY: Exclusive mutable access is serialized by `held`; successful
        // CAS establishes the only live guard for this lock and `held` stays
        // true for the guard lifetime. `UnsafeCell` provides interior
        // mutability behind `&SpinLock`.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> core::ops::DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: See deref safety note above. `&mut self` on the guard
        // guarantees unique access through this guard.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        crate::kernel::kthread::plain_guard_released(self.on_kthread_stack);
        self.lock.held.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn try_lock_reflects_lock_state() {
        let lock = SpinLock::new(7usize);
        let _guard = lock.lock();
        assert!(lock.try_lock().is_none());
    }

    #[test]
    fn try_lock_succeeds_when_unheld() {
        let lock = SpinLock::new(11usize);
        let guard = lock.try_lock();
        assert!(guard.is_some());
    }

    #[test]
    fn lock_is_released_when_guard_drops() {
        let lock = SpinLock::new(1usize);
        {
            let _guard = lock.lock();
            assert!(lock.try_lock().is_none());
        }
        assert!(lock.try_lock().is_some());
    }

    #[test]
    fn nested_try_lock_returns_none() {
        let lock = SpinLock::new(3usize);
        let _guard = lock.try_lock().expect("first acquire");
        assert!(lock.try_lock().is_none());
    }

    #[test]
    fn lock_allows_shared_counter_updates() {
        let lock = SpinLock::new(0usize);
        static TICKS: AtomicUsize = AtomicUsize::new(0);

        {
            let mut guard = lock.lock();
            *guard += 1;
            TICKS.fetch_add(1, Ordering::SeqCst);
        }

        {
            let mut guard = lock.lock();
            *guard += 1;
        }

        assert_eq!(*lock.lock(), 2);
        assert_eq!(TICKS.load(Ordering::SeqCst), 1);
    }
}
