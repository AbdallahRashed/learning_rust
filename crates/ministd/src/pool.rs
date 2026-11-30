//! A thread pool built from this crate's own parts: `MyVec` (7a), `MyArc`
//! (7b), `Mutex` (7c), `channel` and `oneshot` (7d).
//!
//! ```text
//!  execute/spawn ──► Sender<Job> ──► MyArc<Mutex<Receiver<Job>>> ◄── worker 0..N loop:
//!                                                                     lock → recv → UNLOCK → run job
//! ```
//!
//! Jobs given to `execute`/`spawn` must be `'static`: the pool may run them
//! after the caller's stack frame is gone. This doesn't compile:
//!
//! ```compile_fail
//! let pool = ministd::pool::ThreadPool::new(2);
//! let local = vec![1, 2, 3];
//! pool.execute(|| println!("{local:?}")); // error[E0373]: closure may outlive the current function
//! ```
//!
//! [`ThreadPool::scope`] lifts that restriction safely, by guaranteeing that
//! every scoped job finishes before `scope` returns.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use crate::arc::MyArc;
use crate::channel::{Receiver, Sender, channel};
use crate::oneshot::{OneshotReceiver, oneshot};
use crate::sync::{Condvar, Mutex};
use crate::vec::MyVec;

/// A type-erased unit of work.
///
/// `Box<dyn FnOnce() + Send + 'static>` reads: a heap-allocated closure, of
/// any concrete type, that can be called once, moved to another thread, and
/// borrows nothing that might die before it runs.
type Job = Box<dyn FnOnce() + Send + 'static>;

pub struct ThreadPool {
    /// `Option` so `Drop` can drop the sender *before* joining the workers.
    sender: Option<Sender<Job>>,
    workers: MyVec<JoinHandle<()>>,
}

impl ThreadPool {
    pub fn new(threads: usize) -> Self {
        assert!(threads > 0, "a pool needs at least one thread");
        let (sender, receiver) = channel::<Job>();
        // `Receiver` is !Sync (single consumer), so the workers can't share
        // it directly. A Mutex makes it shareable: `Mutex<T>: Sync` only needs
        // `T: Send`. Exactly one worker receives at a time.
        let receiver = MyArc::new(Mutex::new(receiver));
        let workers = (0..threads)
            .map(|id| {
                let receiver = receiver.clone();
                thread::Builder::new()
                    .name(format!("pool-worker-{id}"))
                    .spawn(move || worker_loop(&receiver))
                    .expect("failed to spawn a worker thread")
            })
            .collect();
        Self {
            sender: Some(sender),
            workers,
        }
    }

    pub fn threads(&self) -> usize {
        self.workers.len()
    }

    fn submit(&self, job: Job) {
        self.sender
            .as_ref()
            .expect("only None during drop")
            .send(job)
            .unwrap_or_else(|_| unreachable!("workers live as long as the pool"));
    }

    /// Run `f` on some worker. Fire and forget.
    pub fn execute<F: FnOnce() + Send + 'static>(&self, f: F) {
        self.submit(Box::new(f));
    }

    /// Run `f` on some worker and get its result through a [`JobHandle`].
    pub fn spawn<F, R>(&self, f: F) -> JobHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let (tx, rx) = oneshot();
        self.execute(move || {
            // A panic is caught and sent back as an error, instead of
            // killing the worker thread.
            tx.send(panic::catch_unwind(AssertUnwindSafe(f)));
        });
        JobHandle { rx }
    }

    /// Run jobs that **borrow local data**; returns after all of them finished.
    ///
    /// ```
    /// let pool = ministd::pool::ThreadPool::new(4);
    /// let mut data = vec![1, 2, 3, 4, 5, 6, 7, 8];
    /// pool.scope(|s| {
    ///     for chunk in data.chunks_mut(2) {
    ///         s.spawn(move || chunk.iter_mut().for_each(|x| *x *= 10));
    ///     }
    /// });
    /// assert_eq!(data, [10, 20, 30, 40, 50, 60, 70, 80]);
    /// ```
    pub fn scope<'env, F, T>(&self, f: F) -> T
    where
        F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> T,
    {
        let scope = Scope {
            pool: self,
            state: MyArc::new(ScopeState {
                running: Mutex::new(0),
                done: Condvar::new(),
                panicked: AtomicBool::new(false),
            }),
            _scope: PhantomData,
            _env: PhantomData,
        };
        // Wait for all jobs even if `f` itself panics: otherwise jobs could
        // still be using data that unwinding is about to free.
        let result = panic::catch_unwind(AssertUnwindSafe(|| f(&scope)));
        scope.wait_all();
        match result {
            Err(payload) => panic::resume_unwind(payload),
            Ok(_) if scope.state.panicked.load(Ordering::Relaxed) => {
                panic!("a scoped job panicked")
            }
            Ok(value) => value,
        }
    }
}

fn worker_loop(receiver: &Mutex<Receiver<Job>>) {
    loop {
        // The temporary guard from `lock()` is dropped at the end of this
        // statement, so the lock is NOT held while the job runs. Writing
        // `while let Ok(job) = receiver.lock().recv() { job() }` would keep
        // the guard alive for the whole loop body and serialise all jobs.
        let job = receiver.lock().recv();
        match job {
            // `execute` jobs have no handle to report a panic to: keep the
            // worker alive and let the panic hook print the message.
            Ok(job) => {
                let _ = panic::catch_unwind(AssertUnwindSafe(job));
            }
            Err(_) => return, // the pool was dropped: no more jobs
        }
    }
}

impl Drop for ThreadPool {
    /// Graceful shutdown: close the channel, let workers finish the queued
    /// jobs, join them.
    fn drop(&mut self) {
        drop(self.sender.take());
        for worker in std::mem::take(&mut self.workers) {
            let _ = worker.join();
        }
    }
}

impl fmt::Debug for ThreadPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadPool")
            .field("threads", &self.threads())
            .finish()
    }
}

/// The result of a [`ThreadPool::spawn`]ed job.
pub struct JobHandle<R> {
    rx: OneshotReceiver<Result<R, Box<dyn Any + Send>>>,
}

/// The job panicked; holds the panic message if it was a string.
#[derive(Debug)]
pub struct JobPanicked(pub String);

impl<R> JobHandle<R> {
    /// Wait for the job.
    pub fn join(self) -> Result<R, JobPanicked> {
        let result = self.rx.recv().expect("workers always send a result");
        result.map_err(|payload| {
            // Panic payloads are `Box<dyn Any>`: downcast to the usual types.
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".into());
            JobPanicked(message)
        })
    }
}

impl<R> fmt::Debug for JobHandle<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JobHandle { .. }")
    }
}

struct ScopeState {
    running: Mutex<usize>,
    done: Condvar,
    panicked: AtomicBool,
}

/// Handle for spawning borrowing jobs inside [`ThreadPool::scope`].
///
/// Two lifetimes, like `std::thread::Scope`:
/// - `'env`: the borrowed environment (outlives the whole scope call),
/// - `'scope`: the scope itself. Jobs may borrow anything that lives at
///   least that long.
pub struct Scope<'scope, 'env: 'scope> {
    pool: &'scope ThreadPool,
    state: MyArc<ScopeState>,
    /// Invariant in 'scope: the compiler may not shrink or grow it.
    _scope: PhantomData<&'scope mut &'scope ()>,
    /// Invariant in 'env.
    _env: PhantomData<&'env mut &'env ()>,
}

impl<'scope> Scope<'scope, '_> {
    /// Run `f` on the pool. `f` may borrow anything that outlives the scope.
    pub fn spawn<F: FnOnce() + Send + 'scope>(&'scope self, f: F) {
        *self.state.running.lock() += 1;
        let state = self.state.clone();
        let job: Box<dyn FnOnce() + Send + 'scope> = Box::new(move || {
            if panic::catch_unwind(AssertUnwindSafe(f)).is_err() {
                state.panicked.store(true, Ordering::Relaxed);
            }
            let mut running = state.running.lock();
            *running -= 1;
            if *running == 0 {
                state.done.notify_all();
            }
        });
        // SAFETY: the pool requires 'static jobs; this one only lives for
        // 'scope. Extending the lifetime is sound because `ThreadPool::scope`
        // does not return (normally *or* by unwinding) before `wait_all` has
        // seen this job finish, so everything the job borrows outlives its
        // execution. The user can't skip that wait: they only ever get a
        // `&Scope`, never an owned value they could `mem::forget` (that's the
        // hole that made the original `std::thread::scoped` unsound).
        let job: Job =
            unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + 'scope>, Job>(job) };
        self.pool.submit(job);
    }

    fn wait_all(&self) {
        drop(
            self.state
                .done
                .wait_while(self.state.running.lock(), |running| *running > 0),
        );
    }
}

impl fmt::Debug for Scope<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Scope { .. }")
    }
}
