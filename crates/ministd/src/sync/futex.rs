//! The Linux `futex(2)` system call: "fast userspace mutex".
//!
//! A futex is just an `AtomicU32` that the kernel can block on:
//!
//! - `wait(a, expected)`: sleep **if** `a` still equals `expected`. The
//!   check and the sleep are atomic in the kernel, so a wake-up between
//!   our check and our sleep can't be lost.
//! - `wake_one(a)` / `wake_all(a)`: wake threads sleeping on `a`.
//!
//! The uncontended path never enters the kernel: locking is a single
//! atomic instruction. Only waiting costs a syscall.

use std::sync::atomic::AtomicU32;
use std::time::Duration;

#[cfg(not(target_os = "linux"))]
compile_error!("ministd::sync uses Linux futexes");

/// Block while `*a == expected` (may also return spuriously).
pub fn wait(a: &AtomicU32, expected: u32) {
    wait_timeout(a, expected, None);
}

/// Like [`wait`], but give up after `timeout` (relative). `None` = forever.
pub fn wait_timeout(a: &AtomicU32, expected: u32, timeout: Option<Duration>) {
    let ts = timeout.map(|t| libc::timespec {
        tv_sec: t.as_secs().min(i64::MAX as u64) as libc::time_t,
        tv_nsec: libc::c_long::from(t.subsec_nanos() as i32),
    });
    let ts_ptr = ts
        .as_ref()
        .map_or(std::ptr::null(), |t| t as *const libc::timespec);
    // SAFETY: FUTEX_WAIT reads the u32 at the given address (an AtomicU32
    // has the same layout and lives for the whole call); the timeout is
    // either null ("no timeout") or points to a timespec on our stack that
    // outlives the call. PRIVATE: the futex isn't shared between
    // processes, which lets the kernel skip some work.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            a.as_ptr(),
            libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
            expected,
            ts_ptr,
        );
    }
}

/// Wake one thread blocked in `wait(a, _)`.
pub fn wake_one(a: &AtomicU32) {
    // SAFETY: FUTEX_WAKE only uses the address as a key; it doesn't access memory.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            a.as_ptr(),
            libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
            1,
        );
    }
}

/// Wake every thread blocked in `wait(a, _)`.
pub fn wake_all(a: &AtomicU32) {
    // SAFETY: as in `wake_one`.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            a.as_ptr(),
            libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
            i32::MAX,
        );
    }
}
