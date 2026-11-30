# Step 7f — Async from scratch: `Future`, `Pin`, `Waker`, executors, a reactor

## Goal

Step 4b *used* tokio. This step builds the machinery underneath, with no
dependencies beyond this crate:

```rust
use ministd::task::{block_on, sleep, join, Executor};

block_on(async { sleep(Duration::from_millis(10)).await; 42 });    // simplest executor
let ex = Executor::new();
let h = ex.spawn(async { sleep(ms(200)).await; "done" });          // a task
ex.block_on(async move { h.await });                                // await another task
block_on(join(fut_a, fut_b));                                       // concurrency without threads
```

`examples/async_sleep.rs`: **10,000 tasks** each sleeping 200 ms finish in
**206 ms on one thread**, and each task's state machine is **24 bytes**.

## How async works (the model in one picture)

```text
  async fn / async block ──compiles to──► a state machine (an enum) implementing Future

  executor ──poll(cx)──► future
      ▲                    ├─ Ready(v): done
      │                    └─ Pending:  "I saved cx.waker(); I'll be woken"
      │                                        │
      └──────── waker.wake() ◄─────────────────┘ called by whoever can make
                (re-queue the task)               progress: here, the timer thread
```

Nothing runs a future except `poll`. If a future returns `Pending` without
arranging a wake-up, it is never polled again. The hand-written `CountDown`
test future shows the rule (`cx.waker().wake_by_ref()` before `Pending`).

## The pieces

| File | What | Key idea |
|------|------|----------|
| `task/mod.rs` | `block_on` | `pin!` the future on the stack; the waker unparks this thread (`std::task::Wake`, the safe way) |
| `task/executor.rs` | `Executor`, `JoinHandle` | tasks = `MyArc<Task>` holding a `Pin<Box<dyn Future + Send>>`; waking = sending the task through **our channel**; `run` sleeps in `recv` |
| `task/executor.rs` | `RawWakerVTable` | a `Waker` built **by hand**: a data pointer (`MyArc::into_raw`) + 4 functions |
| `task/timer.rs` | `sleep`, the reactor | a `BinaryHeap` of deadlines + our `Condvar::wait_timeout` (a futex with a timeout, added in this step) |
| `task/join.rs` | `join(a, b)` | hand-written **pin projection** |

## Rust concepts in this step

### 1. `Pin`: why futures must not move

An `async` block that borrows its own local across an `.await` becomes a
struct holding **a pointer into itself**. Moving it would leave that pointer
dangling. `Pin<&mut F>` is the promise "this value won't move again". So:

- `block_on` uses `pin!(future)` (pinned on the stack);
- the executor uses `Pin<Box<dyn Future>>` (pinned on the heap; the `Box`
  can move, but its contents don't);
- `Sleep` is `Unpin` (no self-references), so pinning costs it nothing.

### 2. Pin projection (`join.rs`)

`Join<A, B>` is pinned, and it must poll its fields `a` and `b`, so it needs
`Pin<&mut A>` from `Pin<&mut Join>`:

```rust
let this = unsafe { self.get_unchecked_mut() };          // promise: won't move anything
let a = unsafe { Pin::new_unchecked(&mut this.a) };       // structural pinning
...
self.set(MaybeDone::Done(output));                        // drop the future *in place*
```

Dropping in place is allowed; moving out is not. A future's output is
moved out only after the future itself is gone (`MaybeDone::Done`). That
reasoning is what `async fn` generates automatically and what the
`pin-project` crate encodes as a macro.

### 3. `Waker` is a vtable you can write yourself

```rust
static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_waker, wake, wake_by_ref, drop_waker);
fn waker_for(task: MyArc<Task>) -> Waker {
    unsafe { Waker::from_raw(RawWaker::new(MyArc::into_raw(task), &VTABLE)) }
}
```

It's a C++-style object with virtual functions, but spelled out: a data
pointer plus a table of function pointers. Each function must get the
reference counting exactly right: `wake` *consumes* the reference,
`wake_by_ref` only *borrows* it. To see what an error looks like, I broke
`wake_by_ref` so it consumes:

```text
--- normal run:  panicked at arc.rs … (signal: 6, SIGABRT)          ← crash far from the bug
--- Miri:        error: Undefined Behavior: constructing invalid value of type
                 &ArcInner<Task>: encountered a dangling reference (use-after-free)
```

That's also why `MyArc` gained `into_raw`/`from_raw` (an `unsafe fn` with a
`# Safety` contract) in this step.

### 4. `Send` futures, checked by the compiler

`Executor::spawn` requires `F: Future + Send`. Holding an `Rc` across an
`.await` makes the generated state machine `!Send`:

```text
error: future cannot be sent between threads safely
note: future is not `Send` as this value is used across an await
```

(a `compile_fail` doctest, checked to fail for this reason). In C++20
coroutines, nothing stops a coroutine frame holding a non-thread-safe
object from being resumed on another thread.

### 5. Runtime context via a thread-local (and a design fix Miri forced)

The first version had one **global** timer thread that ran forever. Miri
rejected it: *"the main thread terminated without waiting for all remaining
threads"*. That's a real design smell (a thread nobody owns), so I didn't
silence it with `-Zmiri-ignore-leaks`. Now each runtime (`Executor` or a
`block_on` call) **owns** its `Timer`, and its `Drop` stops and joins the
thread. `sleep()` finds the current runtime's timer through a
`thread_local!` that `run`/`block_on` set with an RAII `ContextGuard`, which
restores the previous value even on panic. That's tokio's design too
(`tokio::time::sleep` panics outside a runtime: "there is no reactor
running"). Miri also flagged a test whose 1 ms deadline gaps were smaller
than the time it takes to interpret the code; the gaps are now 50 ms.

### 6. No lost wake-ups, again

- `JoinHandle::poll` stores the waker under the same lock the task uses to
  publish its output, so the output can't arrive between the check and the store.
- The timer collects due wakers and calls them **after unlocking**: a waker
  runs arbitrary code (ours sends on a channel).
- `Task::queued` (an atomic flag) is cleared *before* polling, so a wake
  during the poll re-queues the task instead of being swallowed.

## C++ comparison

| | C++20 coroutines | Rust async |
|---|---|---|
| State machine | compiler-generated frame, **heap-allocated** by default (elision is optional) | compiler-generated enum, a **plain value** (24 bytes here); boxed only when you choose |
| Self-references | frame never moves (it's on the heap) | `Pin` makes "won't move" a type-level guarantee, so stack pinning is possible |
| Scheduling hook | `await_suspend(coroutine_handle<>)`: resume it later | `Waker::wake()`: re-poll it later |
| Executor/runtime | none standard; write one or use a library (Asio, libunifex) | none in std; write one (this step) or use tokio |
| Thread-safety of tasks | unchecked | `Send` bound on the whole future, checked at compile time |
| Borrows across suspension | dangling references compile | borrow-checked across `.await` |

## Exercises

1. Make `Executor` multi-threaded: run `run()` on several threads sharing
   the ready queue (`Mutex<Receiver>`, like the 7e pool). What must change
   in `Task`?
2. Add an async channel: `recv()` returns a future that stores the waker
   when empty.
3. Add `select(a, b)`: complete with whichever finishes first, and drop
   (cancel) the other. What happens to a cancelled `Sleep`'s timer entry?
4. Add an I/O reactor: `epoll` on a non-blocking `TcpListener`, and an async
   `accept()`. That's what tokio's `net` module is.
