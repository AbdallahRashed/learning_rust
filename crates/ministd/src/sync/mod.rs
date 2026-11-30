//! Locks and condition variables built from atomics and Linux futexes.
//!
//! - [`SpinLock`]: busy-waits. Simple, but burns CPU while waiting.
//! - [`Mutex`]: spins briefly, then *sleeps in the kernel* (futex) until
//!   woken. The design std uses on Linux.
//! - [`Condvar`]: wait until another thread signals, without busy-waiting.

mod condvar;
pub(crate) mod futex;
mod mutex;
mod spin;

pub use condvar::Condvar;
pub use mutex::{Mutex, MutexGuard};
pub use spin::{SpinLock, SpinLockGuard};
