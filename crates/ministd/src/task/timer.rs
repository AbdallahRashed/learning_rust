//! A timer *reactor*: a background thread that wakes futures when their
//! deadline passes. Built with our own `Mutex` and `Condvar::wait_timeout`.
//!
//! The reactor belongs to a *runtime* (an [`Executor`](super::Executor) or a
//! [`block_on`](super::block_on) call), not to the whole process. While the
//! runtime polls futures, it installs its timer as the thread's **current
//! context** (a thread-local), which is how `sleep()` finds it without
//! being passed a handle. That's how tokio does it too. When the runtime is
//! dropped, the timer thread is told to stop and is joined: no thread
//! outlives its runtime.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::arc::MyArc;
use crate::sync::{Condvar, Mutex};

/// A future that completes at a point in time.
///
/// A *leaf* future: it doesn't await anything. It registers its waker with
/// the timer thread, which calls `wake()` when the time has come.
#[derive(Debug)]
pub struct Sleep {
    deadline: Instant,
}

/// Wait for `duration` without blocking the thread. Must be awaited inside
/// [`block_on`](super::block_on) or an [`Executor`](super::Executor).
pub fn sleep(duration: Duration) -> Sleep {
    Sleep {
        deadline: Instant::now() + duration,
    }
}

impl Future for Sleep {
    type Output = ();

    // `Sleep` is `Unpin` (it holds just an `Instant`), so the `Pin` costs nothing here.
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if Instant::now() >= self.deadline {
            return Poll::Ready(());
        }
        // Register on every Pending poll: the task may have been given a
        // different waker since the last poll. A duplicate wake is harmless.
        CURRENT.with(|current| {
            current
                .borrow()
                .as_ref()
                .expect("sleep() must be awaited inside ministd::task::block_on or an Executor")
                .register(self.deadline, cx.waker().clone());
        });
        Poll::Pending
    }
}

thread_local! {
    /// The timer of the runtime currently polling on this thread.
    static CURRENT: RefCell<Option<MyArc<Shared>>> = const { RefCell::new(None) };
}

/// Restores the previous context when dropped (RAII), even on panic.
pub(super) struct ContextGuard {
    previous: Option<MyArc<Shared>>,
}

impl Drop for ContextGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

/// One pending wake-up, ordered by deadline (`seq` breaks ties, because
/// `Waker` itself has no ordering).
struct Entry {
    deadline: Instant,
    seq: u64,
    waker: Waker,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        (self.deadline, self.seq) == (other.deadline, other.seq)
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Entry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.deadline, self.seq).cmp(&(other.deadline, other.seq))
    }
}

struct State {
    /// `Reverse`: BinaryHeap is a max-heap; we want the *earliest* deadline.
    heap: BinaryHeap<Reverse<Entry>>,
    next_seq: u64,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

/// Owns the timer thread. Dropping it stops and joins the thread.
pub(super) struct Timer {
    shared: MyArc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Timer {
    pub(super) fn new() -> Self {
        let shared = MyArc::new(Shared {
            state: Mutex::new(State {
                heap: BinaryHeap::new(),
                next_seq: 0,
                shutdown: false,
            }),
            changed: Condvar::new(),
        });
        let thread = thread::Builder::new()
            .name("ministd-timer".into())
            .spawn({
                let shared = shared.clone();
                move || shared.run()
            })
            .expect("failed to spawn the timer thread");
        Self {
            shared,
            thread: Some(thread),
        }
    }

    /// Make this the current timer for `sleep()` on this thread, until the
    /// guard is dropped.
    pub(super) fn enter(&self) -> ContextGuard {
        let previous = CURRENT.with(|current| current.borrow_mut().replace(self.shared.clone()));
        ContextGuard { previous }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.shared.state.lock().shutdown = true;
        self.shared.changed.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shared {
    fn register(&self, deadline: Instant, waker: Waker) {
        let mut state = self.state.lock();
        let seq = state.next_seq;
        state.next_seq += 1;
        state.heap.push(Reverse(Entry {
            deadline,
            seq,
            waker,
        }));
        drop(state);
        // The new deadline may be earlier than what the thread sleeps until.
        self.changed.notify_one();
    }

    fn run(&self) {
        let mut state = self.state.lock();
        while !state.shutdown {
            let now = Instant::now();
            // Wake everything that's due. Collect first and wake after
            // unlocking: a waker may run arbitrary code (ours sends on a
            // channel), which must not happen while holding this lock.
            let mut due = Vec::new();
            while state
                .heap
                .peek()
                .is_some_and(|Reverse(e)| e.deadline <= now)
            {
                due.push(state.heap.pop().expect("peeked").0.waker);
            }
            if !due.is_empty() {
                drop(state);
                due.into_iter().for_each(Waker::wake);
                state = self.state.lock();
                continue;
            }
            // Sleep until the next deadline, a new registration, or shutdown.
            let next = state.heap.peek().map(|Reverse(e)| e.deadline);
            state = match next {
                Some(deadline) => self.changed.wait_timeout(state, deadline - now),
                None => self.changed.wait(state),
            };
        }
    }
}
