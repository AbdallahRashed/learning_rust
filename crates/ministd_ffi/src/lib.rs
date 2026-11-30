//! A C ABI for `ministd`'s channel and thread pool.
//!
//! Rust types never cross the boundary. C sees **opaque pointers**
//! (`MsSender*`, `MsPool*`) created by `*_new` and released by `*_free`,
//! plain integers, and function pointers. The header is
//! `include/ministd.h`; a C++ program using it is in `cpp/main.cpp`.
//!
//! The compiler can't check C callers, so every function here:
//! - accepts NULL without crashing (returns `MS_NULL_POINTER` / does nothing),
//! - never lets a Rust panic unwind into C (`catch_unwind` → `MS_PANIC`),
//! - stays sound even if C misuses thread-safety (the single-consumer
//!   `Receiver` is wrapped in a `Mutex`).

use std::ffi::{CStr, c_char, c_void};
use std::panic::{self, AssertUnwindSafe};

use ministd::channel::{Receiver, Sender, channel, sync_channel};
use ministd::pool::ThreadPool;
use ministd::sync::Mutex;

/// Result codes. `#[repr(C)]` gives it the same layout as a C enum (an `int`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsStatus {
    Ok = 0,
    /// The other side of the channel is gone.
    Disconnected = 1,
    NullPointer = 2,
    /// A Rust panic was caught at the boundary (it must not unwind into C).
    Panic = 3,
}

/// Opaque to C: only ever handled through pointers.
#[derive(Debug)]
pub struct MsSender(Sender<i64>);
/// Opaque to C. A Rust `Receiver` is `!Sync` (single consumer), but nothing
/// stops C++ from calling recv on it from two threads, so it's wrapped in a
/// `Mutex` to keep the library sound even then.
#[derive(Debug)]
pub struct MsReceiver(Mutex<Receiver<i64>>);
/// Opaque to C.
#[derive(Debug)]
pub struct MsPool(ThreadPool);

/// Run `f`, turning a panic into `MsStatus::Panic`. Since Rust 1.81 a panic
/// escaping an `extern "C"` function aborts the process; this keeps it a
/// recoverable error code instead.
fn guarded(f: impl FnOnce() -> MsStatus) -> MsStatus {
    panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(MsStatus::Panic)
}

/// The library version, as a static C string.
///
/// `#[unsafe(no_mangle)]` keeps the symbol name `ms_version` (instead of a
/// Rust-mangled one). Edition 2024 requires the `unsafe(...)` wrapper:
/// exporting a symbol can clash with another symbol of the same name.
#[unsafe(no_mangle)]
pub extern "C" fn ms_version() -> *const c_char {
    // A C string literal: NUL-terminated, `'static`, no allocation.
    const VERSION: &CStr = c"ministd 0.1.0";
    VERSION.as_ptr()
}

// ───────────────────────────── channel ─────────────────────────────

/// Create a channel of `int64_t`. `capacity == 0` means unbounded.
///
/// # Safety
/// `out_tx` and `out_rx` must be NULL or valid pointers to writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ms_channel_new(
    capacity: usize,
    out_tx: *mut *mut MsSender,
    out_rx: *mut *mut MsReceiver,
) -> MsStatus {
    if out_tx.is_null() || out_rx.is_null() {
        return MsStatus::NullPointer;
    }
    guarded(|| {
        let (tx, rx) = if capacity == 0 {
            channel()
        } else {
            sync_channel(capacity)
        };
        // `Box::into_raw` hands ownership to C; `*_free` takes it back with
        // `Box::from_raw`. Exactly like `new` / `delete` across the boundary.
        // SAFETY: both out-pointers are non-null and valid per the contract.
        unsafe {
            *out_tx = Box::into_raw(Box::new(MsSender(tx)));
            *out_rx = Box::into_raw(Box::new(MsReceiver(Mutex::new(rx))));
        }
        MsStatus::Ok
    })
}

/// Another sender for the same channel (for another producer thread).
/// Returns NULL if `tx` is NULL.
///
/// # Safety
/// `tx` must be NULL or a live pointer from `ms_channel_new`/`ms_sender_clone`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ms_sender_clone(tx: *const MsSender) -> *mut MsSender {
    // SAFETY: per the contract, non-null means valid. `as_ref` turns the
    // raw pointer into an Option<&T>, handling NULL.
    match unsafe { tx.as_ref() } {
        Some(tx) => Box::into_raw(Box::new(MsSender(tx.0.clone()))),
        None => std::ptr::null_mut(),
    }
}

/// Send a value. Blocks if the channel is bounded and full.
///
/// # Safety
/// `tx` must be NULL or a live sender. Senders may be used from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ms_sender_send(tx: *const MsSender, value: i64) -> MsStatus {
    // SAFETY: as in `ms_sender_clone`.
    let Some(tx) = (unsafe { tx.as_ref() }) else {
        return MsStatus::NullPointer;
    };
    guarded(|| match tx.0.send(value) {
        Ok(()) => MsStatus::Ok,
        Err(_) => MsStatus::Disconnected,
    })
}

/// Free a sender. When the last sender is freed, the receiver sees
/// `MS_DISCONNECTED` after draining. NULL is ignored (like `free(NULL)`).
///
/// # Safety
/// `tx` must be NULL or a live sender, and must not be used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ms_sender_free(tx: *mut MsSender) {
    if !tx.is_null() {
        // SAFETY: it came from Box::into_raw and is freed exactly once.
        drop(unsafe { Box::from_raw(tx) });
    }
}

/// Receive a value into `*out`. Blocks until a value arrives; returns
/// `MS_DISCONNECTED` once every sender is freed and the queue is empty.
///
/// # Safety
/// `rx` must be NULL or a live receiver; `out` must be NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ms_receiver_recv(rx: *const MsReceiver, out: *mut i64) -> MsStatus {
    // SAFETY: per the contract.
    let (Some(rx), false) = (unsafe { rx.as_ref() }, out.is_null()) else {
        return MsStatus::NullPointer;
    };
    guarded(|| match rx.0.lock().recv() {
        Ok(value) => {
            // SAFETY: `out` is non-null and writable per the contract.
            unsafe { out.write(value) };
            MsStatus::Ok
        }
        Err(_) => MsStatus::Disconnected,
    })
}

/// Free the receiver; later sends return `MS_DISCONNECTED`. NULL is ignored.
///
/// # Safety
/// `rx` must be NULL or a live receiver, not used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ms_receiver_free(rx: *mut MsReceiver) {
    if !rx.is_null() {
        // SAFETY: from Box::into_raw, freed once.
        drop(unsafe { Box::from_raw(rx) });
    }
}

// ───────────────────────────── thread pool ─────────────────────────────

/// A C callback: `void callback(void* arg)`. `Option<fn>` is how Rust spells
/// a *nullable* function pointer, with the same size as a plain pointer.
///
/// The callback must not throw a C++ exception: unwinding a foreign
/// exception through Rust frames is undefined behaviour (mark it `noexcept`).
pub type MsCallback = Option<unsafe extern "C" fn(arg: *mut c_void)>;

/// Moves the C `void*` to a worker thread. Raw pointers aren't `Send`; the
/// C caller promises (documented in the header) that `arg` may be used from
/// another thread.
struct SendPtr(*mut c_void);
// SAFETY: see above; the responsibility is the C caller's, as in pthreads.
unsafe impl Send for SendPtr {}

/// A pool of `threads` workers, or NULL if `threads == 0`.
#[unsafe(no_mangle)]
pub extern "C" fn ms_pool_new(threads: usize) -> *mut MsPool {
    if threads == 0 {
        return std::ptr::null_mut();
    }
    match panic::catch_unwind(|| ThreadPool::new(threads)) {
        Ok(pool) => Box::into_raw(Box::new(MsPool(pool))),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Run `callback(arg)` on a worker thread.
///
/// # Safety
/// `pool` must be NULL or live; `callback` must be safe to call with `arg`
/// from another thread, and must not unwind.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ms_pool_execute(
    pool: *const MsPool,
    callback: MsCallback,
    arg: *mut c_void,
) -> MsStatus {
    // SAFETY: per the contract.
    let (Some(pool), Some(callback)) = (unsafe { pool.as_ref() }, callback) else {
        return MsStatus::NullPointer;
    };
    let arg = SendPtr(arg);
    guarded(|| {
        pool.0.execute(move || {
            // Edition 2021+ closures capture disjoint fields: `arg.0` alone
            // would be captured (a bare `*mut c_void`, not Send). Binding the
            // whole wrapper first makes the closure capture `SendPtr`.
            let arg = arg;
            // SAFETY: the caller guarantees the callback/arg contract.
            unsafe { callback(arg.0) }
        });
        MsStatus::Ok
    })
}

/// Wait for all queued jobs, stop the workers and free the pool. NULL is
/// ignored.
///
/// # Safety
/// `pool` must be NULL or live, and not used afterwards (also not from a
/// job running on this pool).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ms_pool_free(pool: *mut MsPool) {
    if !pool.is_null() {
        // SAFETY: from Box::into_raw, freed once. Dropping joins the workers.
        drop(unsafe { Box::from_raw(pool) });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;

    #[test]
    fn channel_round_trip_through_the_c_api() {
        let (mut tx, mut rx) = (std::ptr::null_mut(), std::ptr::null_mut());
        unsafe {
            assert_eq!(ms_channel_new(0, &mut tx, &mut rx), MsStatus::Ok);
            let tx2 = ms_sender_clone(tx);
            assert_eq!(ms_sender_send(tx, 40), MsStatus::Ok);
            assert_eq!(ms_sender_send(tx2, 2), MsStatus::Ok);
            ms_sender_free(tx);
            ms_sender_free(tx2);
            let (mut a, mut b, mut c) = (0, 0, 0);
            assert_eq!(ms_receiver_recv(rx, &mut a), MsStatus::Ok);
            assert_eq!(ms_receiver_recv(rx, &mut b), MsStatus::Ok);
            assert_eq!(ms_receiver_recv(rx, &mut c), MsStatus::Disconnected);
            assert_eq!(a + b, 42);
            ms_receiver_free(rx);
        }
    }

    #[test]
    fn null_pointers_are_rejected_not_dereferenced() {
        unsafe {
            assert_eq!(ms_sender_send(std::ptr::null(), 1), MsStatus::NullPointer);
            assert_eq!(
                ms_receiver_recv(std::ptr::null(), std::ptr::null_mut()),
                MsStatus::NullPointer
            );
            assert!(ms_sender_clone(std::ptr::null()).is_null());
            ms_sender_free(std::ptr::null_mut()); // no-op, like free(NULL)
            assert_eq!(
                ms_pool_execute(std::ptr::null(), None, std::ptr::null_mut()),
                MsStatus::NullPointer
            );
        }
        assert!(ms_pool_new(0).is_null());
    }

    #[test]
    fn pool_runs_c_callbacks() {
        static SUM: AtomicI64 = AtomicI64::new(0);
        unsafe extern "C" fn add(arg: *mut c_void) {
            SUM.fetch_add(arg as i64, Ordering::Relaxed); // arg used as an integer
        }
        let pool = ms_pool_new(3);
        for i in 1..=10 {
            assert_eq!(
                unsafe { ms_pool_execute(pool, Some(add), i as *mut c_void) },
                MsStatus::Ok
            );
        }
        unsafe { ms_pool_free(pool) }; // joins: all callbacks done
        assert_eq!(SUM.load(Ordering::Relaxed), 55);
    }

    #[test]
    fn version_is_a_c_string() {
        let v = unsafe { CStr::from_ptr(ms_version()) };
        assert_eq!(v.to_str().unwrap(), "ministd 0.1.0");
    }
}
