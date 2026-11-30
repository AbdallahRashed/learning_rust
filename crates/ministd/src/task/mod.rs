//! Async from scratch: futures, wakers, executors and a timer reactor.
//!
//! ```text
//!   async fn / async block ──compiles to──► a state machine implementing Future
//!
//!   executor ──poll(cx)──► future ── Pending: "I stored cx.waker(); call me later"
//!       ▲                    │       Ready(v): done
//!       └──── waker.wake() ◄─┘ called by whoever can make progress (the timer thread)
//! ```
//!
//! - [`block_on`]: run one future on the current thread (simplest executor).
//! - [`Executor`]: many tasks on one thread, rescheduled via our channel.
//! - [`sleep`]: a leaf future backed by a timer thread (the *reactor*).
//! - [`join`]: run two futures concurrently (hand-written `Pin` projection).

mod executor;
mod join;
mod timer;

pub use executor::{Executor, JoinHandle};
pub use join::{Join, join};
pub use timer::{Sleep, sleep};

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

/// Wakes a parked thread. The safe way to make a waker: implement
/// `std::task::Wake` for a type in an `std::sync::Arc`. (The `Executor`
/// builds one by hand with a vtable to show what this does underneath.)
struct ThreadWaker(Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Run a future to completion on this thread, sleeping (parked) whenever
/// it's `Pending` until its waker is called.
///
/// ```
/// use std::time::Duration;
/// use ministd::task::{block_on, sleep};
/// let answer = block_on(async {
///     sleep(Duration::from_millis(1)).await;
///     6 * 7
/// });
/// assert_eq!(answer, 42);
/// ```
pub fn block_on<F: Future>(future: F) -> F::Output {
    // This call is a tiny runtime: it owns a timer for `sleep()`, installed
    // as the thread's current context while we poll.
    let timer = timer::Timer::new();
    let _context = timer.enter();
    // `pin!` pins the future on the stack: from now on it can't move, which
    // async state machines need (they may hold references into themselves).
    let mut future = pin!(future);
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            // A wake before we park makes `park` return immediately (the
            // unpark "token"), so no wake-up is lost.
            Poll::Pending => thread::park(),
        }
    }
}
