//! A futex-based mutex (the design of std's Linux `Mutex`; Mara Bos,
//! *Rust Atomics and Locks*, ch. 9).
//!
//! ```text
//! state: 0 = unlocked
//!        1 = locked, nobody waiting      ← fast path: never calls the kernel
//!        2 = locked, maybe someone waiting → unlock must wake one
//! ```
//!
//! # Why the guard needs a hand-written `Sync` impl
//!
//! A `MutexGuard<T>` only contains `&Mutex<T>`. The *automatic* `Sync` impl
//! would require just `Mutex<T>: Sync`, i.e. `T: Send`. But sharing a
//! `&MutexGuard<T>` between threads lets all of them call `deref()` and get
//! `&T` at the same time, which is only OK if `T: Sync`. With `T = Cell<i32>`
//! (Send but not Sync), two threads could `set()` the same Cell at once.
//! std had exactly this soundness bug once
//! ([rust-lang/rust#41622](https://github.com/rust-lang/rust/issues/41622)).
//! So `MutexGuard` opts out of the auto impl and states the correct bound,
//! and this must not compile:
//!
//! ```compile_fail
//! use std::cell::Cell;
//! use ministd::sync::{Mutex, MutexGuard};
//! fn require_sync<T: Sync>(_: &T) {}
//! let m = Mutex::new(Cell::new(1));
//! let guard: MutexGuard<'_, Cell<i32>> = m.lock();
//! require_sync(&guard); // error: `Cell<i32>` cannot be shared between threads safely
//! ```

use std::cell::UnsafeCell;
use std::fmt;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU32, Ordering};

use super::futex;

pub struct Mutex<T> {
    state: AtomicU32,
    value: UnsafeCell<T>,
}

// SAFETY: the lock gives one thread at a time exclusive access, so T only
// needs to be movable between threads (Send), not shareable (Sync).
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            state: AtomicU32::new(0),
            value: UnsafeCell::new(value),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        // Fast path: 0 → 1. Acquire pairs with the Release in unlock.
        if self
            .state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            self.lock_contended();
        }
        MutexGuard {
            mutex: self,
            _not_auto_sync: PhantomData,
        }
    }

    #[cold] // keep the fast path small enough to inline
    fn lock_contended(&self) {
        // Spin a little first: if the holder unlocks very soon, that's
        // cheaper than two syscalls (sleep + wake).
        let mut spins = 0;
        while self.state.load(Ordering::Relaxed) == 1 && spins < 100 {
            spins += 1;
            std::hint::spin_loop();
        }
        if self
            .state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return;
        }
        // Mark "locked, with waiters" (2) and sleep until it's 0 when we
        // swap. We set 2 even if we're the only waiter: we can't know, and
        // a spurious wake-up is cheap compared to a lost one.
        while self.state.swap(2, Ordering::Acquire) != 0 {
            futex::wait(&self.state, 2);
        }
    }

    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| MutexGuard {
                mutex: self,
                _not_auto_sync: PhantomData,
            })
    }

    /// `&mut self` proves no one else can hold the lock: no locking needed.
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }

    fn unlock(&self) {
        // Release: our writes happen-before the next lock(). Only enter the
        // kernel if someone might be sleeping.
        if self.state.swap(0, Ordering::Release) == 2 {
            futex::wake_one(&self.state);
        }
    }
}

/// Access to the locked value; unlocks when dropped.
pub struct MutexGuard<'a, T> {
    pub(super) mutex: &'a Mutex<T>,
    /// `*const ()` is neither Send nor Sync, which turns off the auto
    /// impls; the correct bounds are written below.
    _not_auto_sync: PhantomData<*const ()>,
}

// SAFETY: moving the guard to another thread lets that thread use &mut T and
// unlock: fine for futexes (unlike some pthread mutexes), if T: Send.
unsafe impl<T: Send> Send for MutexGuard<'_, T> {}
// SAFETY: shared &Guard hands out &T to several threads: requires T: Sync.
unsafe impl<T: Sync> Sync for MutexGuard<'_, T> {}

impl<'a, T> MutexGuard<'a, T> {
    /// Unlock and return the mutex without running `Drop` (for Condvar).
    pub(super) fn into_mutex(self) -> &'a Mutex<T> {
        let mutex = self.mutex;
        std::mem::forget(self);
        mutex.unlock();
        mutex
    }
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard proves we hold the lock.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: we hold the lock, and `&mut self` makes this access unique.
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.unlock();
    }
}

impl<T> fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.state.load(Ordering::Relaxed) {
            0 => "unlocked",
            1 => "locked",
            _ => "locked (contended)",
        };
        f.debug_struct("Mutex")
            .field("state", &state)
            .finish_non_exhaustive()
    }
}

impl<T: fmt::Debug> fmt::Debug for MutexGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}
