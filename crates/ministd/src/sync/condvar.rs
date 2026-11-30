//! A futex-based condition variable (Mara Bos, *Rust Atomics and Locks*,
//! ch. 9).
//!
//! `wait` must not miss a `notify` that happens between "unlock the mutex"
//! and "go to sleep". The trick: read a **counter** *before* unlocking,
//! and sleep only if it still has that value. Every notify increments the
//! counter, so a notify in that window changes it and `futex::wait`
//! returns immediately.

use std::fmt;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use super::futex;
use super::mutex::MutexGuard;

pub struct Condvar {
    counter: AtomicU32,
    /// Lets notify skip the syscall when nobody is waiting.
    waiters: AtomicUsize,
}

impl Condvar {
    pub const fn new() -> Self {
        Self {
            counter: AtomicU32::new(0),
            waiters: AtomicUsize::new(0),
        }
    }

    /// Unlock, sleep until notified (or spuriously), re-lock.
    ///
    /// Takes the guard **by value** and returns a new one: you must hold
    /// the lock to wait, and you hold it again afterwards. The types enforce
    /// both.
    pub fn wait<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        self.waiters.fetch_add(1, Ordering::Relaxed);
        let seen = self.counter.load(Ordering::Relaxed);
        let mutex = guard.into_mutex(); // unlock
        futex::wait(&self.counter, seen); // sleep only if no notify since `seen`
        self.waiters.fetch_sub(1, Ordering::Relaxed);
        mutex.lock()
    }

    /// Like [`wait`](Self::wait), but returns after at most `timeout`
    /// (plus scheduling delay). Callers re-check their condition anyway, so
    /// "timed out" and "notified" don't need to be told apart.
    pub fn wait_timeout<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        timeout: Duration,
    ) -> MutexGuard<'a, T> {
        self.waiters.fetch_add(1, Ordering::Relaxed);
        let seen = self.counter.load(Ordering::Relaxed);
        let mutex = guard.into_mutex();
        futex::wait_timeout(&self.counter, seen, Some(timeout));
        self.waiters.fetch_sub(1, Ordering::Relaxed);
        mutex.lock()
    }

    /// Wait until `condition` is false. Handles spurious wake-ups, which
    /// is why raw `wait` should almost always be used in a loop.
    pub fn wait_while<'a, T>(
        &self,
        mut guard: MutexGuard<'a, T>,
        mut condition: impl FnMut(&mut T) -> bool,
    ) -> MutexGuard<'a, T> {
        while condition(&mut guard) {
            guard = self.wait(guard);
        }
        guard
    }

    pub fn notify_one(&self) {
        if self.waiters.load(Ordering::Relaxed) > 0 {
            self.counter.fetch_add(1, Ordering::Relaxed);
            futex::wake_one(&self.counter);
        }
    }

    pub fn notify_all(&self) {
        if self.waiters.load(Ordering::Relaxed) > 0 {
            self.counter.fetch_add(1, Ordering::Relaxed);
            futex::wake_all(&self.counter);
        }
    }
}

impl Default for Condvar {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Condvar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Condvar").finish_non_exhaustive()
    }
}
