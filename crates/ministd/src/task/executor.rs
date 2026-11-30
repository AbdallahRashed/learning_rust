//! A single-threaded, multi-task executor.
//!
//! ```text
//!   spawn(future) ──► MyArc<Task> ──send──► ready queue (our channel) ──recv──► run(): poll it
//!                        ▲                                                            │
//!                        └──── waker.wake(): send the task again ◄── timer thread ◄───┘ Pending
//! ```
//!
//! While no task is ready, `run` blocks in the channel's `recv`: the
//! executor sleeps until some waker sends a task. Thousands of tasks share one
//! thread; a task only costs its state machine's size.
//!
//! Spawned futures must be `Send` (so the design could later use several
//! worker threads). Holding an `Rc` across an `.await` makes the future
//! `!Send`, and that's a compile error, not a data race:
//!
//! ```compile_fail
//! use std::rc::Rc;
//! use std::time::Duration;
//! let ex = ministd::task::Executor::new();
//! ex.spawn(async {
//!     let rc = Rc::new(1);
//!     ministd::task::sleep(Duration::from_millis(1)).await; // `rc` is alive across this await
//!     println!("{rc}");
//! }); // error: future cannot be sent between threads safely
//! ```

use std::fmt;
use std::future::Future;
use std::mem::ManuallyDrop;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use super::timer::Timer;
use crate::arc::MyArc;
use crate::channel::{Receiver, Sender, channel};
use crate::sync::Mutex;

/// A boxed, pinned, type-erased future: the uniform type for all tasks.
type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

struct Task {
    /// `None` once completed. A Mutex because a waker may be called (and the
    /// task re-queued) from another thread, even while it's being polled.
    future: Mutex<Option<BoxFuture>>,
    /// Re-queue this task.
    ready: Sender<MyArc<Task>>,
    /// Already in the ready queue? Avoids queuing it many times when woken
    /// repeatedly before it runs.
    queued: AtomicBool,
}

impl Task {
    fn schedule(this: MyArc<Task>) {
        if !this.queued.swap(true, Ordering::AcqRel) {
            // Err only if the executor was dropped: then nobody will run it.
            let _ = this.ready.clone().send(this);
        }
    }
}

// ─────────────── a Waker built by hand from a vtable ───────────────
//
// `Waker` is a fat pointer: (data pointer, vtable of 4 functions), the same
// as a C++ object with virtual functions, but spelled out. The data pointer
// is a `MyArc<Task>` turned into a raw pointer; each function converts it
// back. (`std::task::Wake`, used by `block_on`, generates this for std's Arc.)

static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_waker, wake, wake_by_ref, drop_waker);

fn waker_for(task: MyArc<Task>) -> Waker {
    let raw = RawWaker::new(MyArc::into_raw(task), &VTABLE);
    // SAFETY: the vtable functions below uphold the RawWaker contract: the
    // data pointer is an owned `MyArc<Task>` reference, which is `Send + Sync`
    // (Task: Send + Sync), so the waker may be used from any thread.
    unsafe { Waker::from_raw(raw) }
}

/// Borrow the task behind `ptr` without taking ownership.
///
/// # Safety
/// `ptr` must be a live pointer from `MyArc::<Task>::into_raw`.
unsafe fn borrow_task(ptr: *const ()) -> ManuallyDrop<MyArc<Task>> {
    // ManuallyDrop: don't decrement the count the waker still owns.
    ManuallyDrop::new(unsafe { MyArc::from_raw(ptr) })
}

unsafe fn clone_waker(ptr: *const ()) -> RawWaker {
    // SAFETY: called by Waker::clone with our data pointer.
    let task = unsafe { borrow_task(ptr) };
    RawWaker::new(MyArc::into_raw(MyArc::clone(&task)), &VTABLE)
}

unsafe fn wake(ptr: *const ()) {
    // SAFETY: `wake` consumes the waker, so it consumes the reference too.
    Task::schedule(unsafe { MyArc::from_raw(ptr) });
}

unsafe fn wake_by_ref(ptr: *const ()) {
    // SAFETY: borrowed; scheduling needs its own reference, hence the clone.
    let task = unsafe { borrow_task(ptr) };
    Task::schedule(MyArc::clone(&task));
}

unsafe fn drop_waker(ptr: *const ()) {
    // SAFETY: the waker owned one reference; release it.
    drop(unsafe { MyArc::<Task>::from_raw(ptr) });
}

// ─────────────── the executor ───────────────

pub struct Executor {
    ready_tx: Sender<MyArc<Task>>,
    ready_rx: Receiver<MyArc<Task>>,
    /// Spawned but not completed. `run` returns when it reaches 0.
    live: MyArc<AtomicUsize>,
    /// The reactor for `sleep()`; its thread stops when the executor drops.
    timer: Timer,
}

impl Executor {
    pub fn new() -> Self {
        let (ready_tx, ready_rx) = channel();
        Self {
            ready_tx,
            ready_rx,
            live: MyArc::new(AtomicUsize::new(0)),
            timer: Timer::new(),
        }
    }

    /// Start a task. It runs when [`run`](Self::run) is called.
    pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let result = MyArc::new(Mutex::new(JoinState {
            output: None,
            waker: None,
        }));
        let slot = result.clone();
        let live = self.live.clone();
        // Wrap the user's future: store its output and wake whoever awaits
        // the JoinHandle. `async move` makes this wrapper a future too.
        let wrapper = async move {
            let output = future.await;
            let waker = {
                let mut state = slot.lock();
                state.output = Some(output);
                state.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
            live.fetch_sub(1, Ordering::Release);
        };
        self.live.fetch_add(1, Ordering::Relaxed);
        let task = MyArc::new(Task {
            future: Mutex::new(Some(Box::pin(wrapper))),
            ready: self.ready_tx.clone(),
            queued: AtomicBool::new(false),
        });
        Task::schedule(task);
        JoinHandle { state: result }
    }

    /// Poll ready tasks until every spawned task has completed.
    pub fn run(&self) {
        let _context = self.timer.enter(); // `sleep()` registers with our timer
        while self.live.load(Ordering::Acquire) > 0 {
            // Blocks (the thread sleeps) until a task is woken.
            let task = self.ready_rx.recv().expect("the executor holds a sender");
            // Clear before polling: a wake during the poll must re-queue it.
            task.queued.store(false, Ordering::Release);
            let waker = waker_for(task.clone());
            let mut cx = Context::from_waker(&waker);
            let mut slot = task.future.lock();
            if let Some(future) = slot.as_mut()
                && future.as_mut().poll(&mut cx).is_ready()
            {
                *slot = None; // drop the finished future now, not when the last waker goes
            }
        }
    }

    /// Spawn `future`, run everything to completion, return its output.
    pub fn block_on<F>(&self, future: F) -> F::Output
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let handle = self.spawn(future);
        self.run();
        handle
            .try_take()
            .expect("run() returns only after every task completed")
    }
}

impl Default for Executor {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Executor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Executor")
            .field("live_tasks", &self.live.load(Ordering::Relaxed))
            .finish()
    }
}

struct JoinState<T> {
    output: Option<T>,
    /// Whoever awaits the handle, to wake when the output arrives.
    waker: Option<Waker>,
}

/// Await a spawned task's output: `let v = handle.await;`
pub struct JoinHandle<T> {
    state: MyArc<Mutex<JoinState<T>>>,
}

impl<T> JoinHandle<T> {
    fn try_take(&self) -> Option<T> {
        self.state.lock().output.take()
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut state = self.state.lock();
        match state.output.take() {
            Some(output) => Poll::Ready(output),
            None => {
                // Not done: remember who to wake. The check and the store
                // happen under the same lock as the task's "store output +
                // take waker", so the wake-up can't be lost.
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

impl<T> fmt::Debug for JoinHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JoinHandle { .. }")
    }
}
