//! A one-shot channel: exactly one value, sent once, received once,
//! **without a lock**. Used by the thread pool (7e) to return results.
//!
//! ```text
//!  OneshotSender ──┐                                  ┌── OneshotReceiver
//!                  └─► MyArc<Inner { state, slot }> ◄─┘
//!
//! state: EMPTY ──send──► READY ──recv──► TAKEN
//!          └──sender dropped──► CLOSED
//! ```
//!
//! "Send at most once" isn't a runtime check: `send(self, ..)` **consumes**
//! the sender, so a second call doesn't compile:
//!
//! ```compile_fail
//! let (tx, _rx) = ministd::oneshot::oneshot::<i32>();
//! tx.send(1);
//! tx.send(2); // error[E0382]: use of moved value: `tx`
//! ```

use std::cell::UnsafeCell;
use std::fmt;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::arc::MyArc;
use crate::sync::futex;

const EMPTY: u32 = 0;
const READY: u32 = 1;
const TAKEN: u32 = 2;
const CLOSED: u32 = 3;

struct Inner<T> {
    /// Also the futex the receiver sleeps on.
    state: AtomicU32,
    /// `MaybeUninit<T>`: memory for a T that may or may not be initialised.
    /// Unlike `Option<T>` there's no runtime flag. `state` *is* the flag,
    /// and Rust won't drop a `MaybeUninit` automatically.
    slot: UnsafeCell<MaybeUninit<T>>,
}

// SAFETY: the value is written by exactly one thread (the sender, before the
// Release store of READY) and read by exactly one thread (the receiver, after
// the Acquire load of READY), so it is never accessed concurrently. Moving it
// between threads requires T: Send.
unsafe impl<T: Send> Sync for Inner<T> {}

impl<T> Drop for Inner<T> {
    fn drop(&mut self) {
        // Sent but never received: we must drop the value ourselves.
        // `get_mut`: we have &mut self, so no atomic operation is needed.
        if *self.state.get_mut() == READY {
            // SAFETY: READY means the slot was initialised and not taken.
            unsafe { self.slot.get_mut().assume_init_drop() }
        }
    }
}

pub struct OneshotSender<T> {
    /// `Option`, so `send` can take the Arc and leave `None` for `Drop`.
    inner: Option<MyArc<Inner<T>>>,
}

pub struct OneshotReceiver<T> {
    inner: MyArc<Inner<T>>,
}

pub fn oneshot<T>() -> (OneshotSender<T>, OneshotReceiver<T>) {
    let inner = MyArc::new(Inner {
        state: AtomicU32::new(EMPTY),
        slot: UnsafeCell::new(MaybeUninit::uninit()),
    });
    (
        OneshotSender {
            inner: Some(inner.clone()),
        },
        OneshotReceiver { inner },
    )
}

impl<T> OneshotSender<T> {
    /// Send the value. Takes `self`: there is no second send.
    pub fn send(mut self, value: T) {
        let inner = self.inner.take().expect("only `send` takes it");
        // SAFETY: we're the only sender (self is consumed) and state is
        // EMPTY, so the receiver doesn't touch the slot yet.
        unsafe { (*inner.slot.get()).write(value) };
        // Release: the write above happens-before the receiver's Acquire load.
        inner.state.store(READY, Ordering::Release);
        futex::wake_one(&inner.state);
    }
}

impl<T> Drop for OneshotSender<T> {
    fn drop(&mut self) {
        // Dropped without sending: tell the receiver not to wait forever.
        if let Some(inner) = self.inner.take() {
            inner.state.store(CLOSED, Ordering::Release);
            futex::wake_one(&inner.state);
        }
    }
}

/// The sender was dropped without sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Canceled;

impl fmt::Display for Canceled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the oneshot sender was dropped without sending")
    }
}

impl std::error::Error for Canceled {}

impl<T> OneshotReceiver<T> {
    /// Block until the value arrives. Takes `self`: there's one value.
    pub fn recv(self) -> Result<T, Canceled> {
        loop {
            match self.inner.state.load(Ordering::Acquire) {
                READY => {
                    self.inner.state.store(TAKEN, Ordering::Relaxed);
                    // SAFETY: READY (seen with Acquire) means the slot is
                    // initialised and fully written. Setting TAKEN first
                    // means Inner's Drop won't drop it a second time.
                    return Ok(unsafe { (*self.inner.slot.get()).assume_init_read() });
                }
                CLOSED => return Err(Canceled),
                // EMPTY: sleep until the state changes (a spurious wake-up
                // just loops).
                state => futex::wait(&self.inner.state, state),
            }
        }
    }

    /// Non-blocking check.
    pub fn is_ready(&self) -> bool {
        self.inner.state.load(Ordering::Relaxed) == READY
    }
}

impl<T> fmt::Debug for OneshotSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OneshotSender { .. }")
    }
}

impl<T> fmt::Debug for OneshotReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OneshotReceiver { .. }")
    }
}
