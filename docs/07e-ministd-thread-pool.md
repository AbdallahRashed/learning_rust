# Step 7e — A thread pool with scoped jobs

## Goal

A thread pool, the core of rayon or of a server's worker pool, built
from this crate's own `MyVec`, `MyArc`, `Mutex`, `channel` and `oneshot`.
It teaches trait objects for closures, panic safety, graceful shutdown,
and the most interesting lifetime problem in concurrent Rust: **letting
jobs borrow local data**.

```rust
let pool = ThreadPool::new(8);
pool.execute(|| println!("fire and forget"));             // 'static job
let h = pool.spawn(|| expensive());  h.join()?;            // result via oneshot
let mut data = vec![..];
pool.scope(|s| for chunk in data.chunks_mut(100) {          // jobs BORROW `data`
    s.spawn(move || process(chunk));
});                                                         // all done here
```

`examples/pool.rs` counts primes below 3M: **437 ms → 64 ms (6.8×)** on
16 threads.

## Design

```text
execute/spawn ──► Sender<Job> ──► MyArc<Mutex<Receiver<Job>>> ◄── N workers:
                                                                   loop { let job = rx.lock().recv();  ← guard dropped here
                                                                          catch_unwind(job) }
type Job = Box<dyn FnOnce() + Send + 'static>;
```

- **`Mutex<Receiver>`**: our `Receiver` is `!Sync` (single consumer), so
  workers can't share it. `Mutex<T>: Sync` only needs `T: Send`, so the
  mutex turns a single-consumer channel into a work queue. Each worker
  holds the lock only for `recv`.
- **Drop = graceful shutdown**: drop the `Sender` → workers drain the queue,
  `recv` returns `Err` → join every worker.
- **Panic safety**: every job runs inside `catch_unwind`. A panicking job
  doesn't kill its worker; `spawn`'s `JobHandle::join` returns
  `Err(JobPanicked(message))` (the payload is a `Box<dyn Any>`, downcast to
  `&str`/`String`).

### A classic bug avoided: holding the lock while running the job

```rust
while let Ok(job) = receiver.lock().recv() { job(); }   // WRONG
let job = receiver.lock().recv();                       // right: guard dies at `;`
```

In `while let`, the temporary `MutexGuard` lives for the **whole loop
body**, so jobs run one at a time while holding the lock. The test
`jobs_run_in_parallel` (4 × 100 ms sleeps must finish in < 300 ms) guards
against it. The same temporary-lifetime rule exists in C++ ("lifetime of a
temporary in a range-for initialiser").

## Scoped jobs: borrowing safely across threads

`execute` requires `'static` because the pool may run the job after the
caller returns:

```text
error[E0373]: closure may outlive the current function, but it borrows `local`
```

(a `compile_fail` doctest; I checked it fails for this reason). `scope`
lifts the restriction:

```rust
pub fn scope<'env, F, T>(&self, f: F) -> T
where F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> T
impl<'scope> Scope<'scope, '_> {
    pub fn spawn<F: FnOnce() + Send + 'scope>(&'scope self, f: F)
}
```

Inside, the job's type is `Box<dyn FnOnce() + Send + 'scope>` but the pool
needs `'static`, so one `unsafe { mem::transmute(..) }` extends the
lifetime. It's sound only because **`scope` never returns, normally or by
unwinding, before every job has finished**:

1. jobs increment and decrement a counter in `MyArc<ScopeState>`;
2. `scope` runs `f` inside `catch_unwind`, then `wait_all()`s on a `Condvar`,
   *then* resumes a panic or checks if a job panicked.

Removing `wait_all()` (an experiment, not committed) shows what happens
otherwise:

```text
--- normal test:  panicked: assertion failed (jobs hadn't finished)
--- miri: error: Undefined Behavior: Data race detected between (1) atomic store on thread
          `pool-worker-1` and (2) non-atomic read on thread `scoped_jobs_bor…`
```

### Why the user only gets `&Scope`: the "leakpocalypse"

Before Rust 1.0, std had `thread::scoped(f) -> JoinGuard`, where the guard
joined the thread in its `Drop`. Then people noticed that
`mem::forget(guard)` is *safe* in Rust: leaking is allowed, so `Drop` is not
guaranteed to run. Forget the guard, return from the function, and the
thread keeps using freed stack data. The API was removed. The lesson:
**soundness must never depend on a destructor running**. Our `scope` (like
today's `std::thread::scope`) keeps control: the user's closure runs
*inside* our function and only ever sees `&Scope`, so the wait is
unconditional code in `scope`, not a `Drop` someone could skip.

### Higher-ranked trait bounds: `for<'scope>`

`F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>)` means "`f` must work
for *every* `'scope` we choose". The caller can't pick a long one and
smuggle the `&Scope` out. The `PhantomData<&'a mut &'a ()>` fields make
both lifetimes **invariant**, so the compiler can't shrink or stretch them
to make an escaping borrow type-check.

## Rust concepts in this step

| Concept | Where |
|---------|-------|
| `Box<dyn FnOnce() + Send + 'static>`: type-erased, movable-to-thread, once-callable closures | `Job` |
| `Send`/`Sync` composition: `Mutex<Receiver<_>>` is `Sync` though `Receiver` isn't | worker queue |
| Temporaries' lifetimes in `while let` / `match` scrutinees | worker loop |
| `catch_unwind` + `AssertUnwindSafe`, `resume_unwind`, `Box<dyn Any>` downcast | jobs, `JobHandle::join` |
| `mem::forget` is safe → never rely on `Drop` for soundness | `scope` design |
| HRTB `for<'a>`, invariance via `PhantomData` | `Scope<'scope, 'env>` |
| `mem::transmute` of lifetimes, with a proof | `Scope::spawn` |
| `thread::Builder` (named threads: `pool-worker-3` in panics and debuggers) | `ThreadPool::new` |

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Job type | `std::function<void()>` (copyable only, until C++23 `move_only_function`) | `Box<dyn FnOnce() + Send>`: move-only, once, thread-safety checked |
| Capturing locals by reference | `[&]` compiles; dangling if the pool runs it later | `'static` required, or `scope` with proven lifetimes |
| Exception in a job | `std::terminate` if it escapes the thread | `catch_unwind`, reported through the handle |
| Shutdown | manual flag + notify + join (easy to get wrong) | drop the `Sender`; workers see `Err` and exit |
| Structured parallelism | `std::for_each(par, ...)`, TBB, `std::jthread` | `scope` with lifetime-checked borrows |

## Exercises

1. **Work stealing**: give each worker its own deque and steal from others
   when idle (rayon's design). Measure the prime example again.
2. Make nested `scope` calls from inside a pool job not deadlock when all
   workers are blocked waiting (hint: the waiting thread can run queued
   jobs itself).
3. Add `ThreadPool::join(a, b)`, rayon's fundamental primitive, using `scope`.
