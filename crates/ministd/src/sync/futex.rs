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

#[cfg(not(target_os = "linux"))]
compile_error!("ministd::sync uses Linux futexes");

/// Block while `*a == expected` (may also return spuriously).
pub fn wait(a: &AtomicU32, expected: u32) {
    // SAFETY: FUTEX_WAIT reads the u32 at the given address (an AtomicU32
    // has the same layout and lives for the whole call); a null timeout
    // means "no timeout". PRIVATE: the futex isn't shared between processes,
    // which lets the kernel skip some work.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            a.as_ptr(),
            libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
            expected,
            std::ptr::null::<libc::timespec>(),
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
