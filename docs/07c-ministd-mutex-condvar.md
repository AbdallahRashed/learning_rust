# Step 7c — `SpinLock`, `Mutex` and `Condvar` from atomics and futexes

## Goal

Build the synchronisation primitives that step 4a and 5d *used*: a spin
lock, a futex-based `Mutex<T>` (std's design on Linux) and a `Condvar`.
They teach `UnsafeCell`, RAII guards, `Send`/`Sync` subtleties, and how
user space and the kernel cooperate.

```rust
let counter = ministd::sync::Mutex::new(0);
*counter.lock() += 1;            // guard: Deref/DerefMut + unlock on Drop
let q = cv.wait_while(queue.lock(), |q| q.is_empty());
```

## Design

### The futex

A futex is an `AtomicU32` the kernel can put threads to sleep on:

```text
futex::wait(&a, expected)  → sleep only if a == expected (checked atomically in the kernel)
futex::wake_one(&a) / wake_all(&a)
```

`sync/futex.rs` wraps `libc::syscall(SYS_futex, ...)` in three tiny safe
functions. Those are the only `unsafe` blocks in this step besides the
`UnsafeCell` accesses.

### `Mutex<T>`: three states

```text
state 0 unlocked ── lock: CAS 0→1 (one atomic op, no syscall) ──► 1 locked, no waiters
                                                                  │ contended lock:
                                                                  ▼ spin ≤100, then swap(2) + futex::wait
                                                                  2 locked, maybe waiters
unlock: swap(0); if it was 2 → futex::wake_one
```

The uncontended path never enters the kernel. Contended waiters spin
briefly (in case the holder is about to unlock), then **sleep**.

### `Condvar`: a counter against lost wake-ups

```rust
fn wait(&self, guard) -> guard {
    let seen = counter.load();      // read BEFORE unlocking
    unlock(guard);
    futex::wait(&counter, seen);    // returns at once if a notify changed it meanwhile
    lock()
}
fn notify_one(&self) { counter += 1; futex::wake_one(&counter) }
```

The waiter can't miss a notify sent after its unlock but before its sleep,
because the kernel only sleeps if the counter is unchanged. `wait_while`
wraps the loop that handles spurious wake-ups.

## The guard `Sync` bug: auto traits can be wrong

`MutexGuard<'a, T>` only contains `&'a Mutex<T>`. The compiler's **auto**
`Sync` impl would therefore require only `Mutex<T>: Sync`, i.e. `T: Send`.
But sharing `&MutexGuard<T>` between threads gives each of them `&T`
through `Deref`, which needs **`T: Sync`**. With `T = Cell<i32>` (`Send`
but not `Sync`), two threads could `set` the cell at once. std shipped this
exact soundness bug once
([rust-lang/rust#41622](https://github.com/rust-lang/rust/issues/41622)).

The fix: opt out of the auto impls (`PhantomData<*const ()>`) and state the
correct bounds by hand:

```rust
unsafe impl<T: Send> Send for MutexGuard<'_, T> {}
unsafe impl<T: Sync> Sync for MutexGuard<'_, T> {}
```

A **`compile_fail` doctest** keeps it fixed: it shares a
`MutexGuard<Cell<i32>>` and must *not* compile. I checked that the doctest
really guards this. Temporarily restoring the auto impl made rustdoc fail
with *"Test compiled successfully, but it's marked `compile_fail`"*.

## Benchmark

`cargo run --release -p ministd --example locks -- <spin|mutex|std> <threads>`:
1,000,000 increments of one shared counter, split over N threads, on a
16-core machine. Single runs, wall time (and total CPU use):

| Threads | `SpinLock` | our `Mutex` | `std::sync::Mutex` |
|---------|-----------|-------------|--------------------|
| 1 | **6.6 ms** | 11.6 ms | 12.6 ms |
| 4 | 59 ms | **45 ms** | 74 ms |
| 16 | 114 ms | **58 ms** | 83 ms |
| 64 (oversubscribed) | 282 ms (1365% CPU) | **55 ms** | 81 ms |

- **Uncontended**, the spin lock wins: its unlock is a plain `store`; the
  mutex's is an atomic `swap` (it must know whether to wake someone).
- **Oversubscribed** (64 threads, 16 cores), the spin lock is **5× slower**
  and burns 13+ cores: when a lock holder is descheduled, every waiter
  spins for its whole time slice. Futex waiters sleep instead.
- Our mutex beating std is likely std's extra work: **poisoning**
  bookkeeping (checking whether the thread is panicking on every unlock)
  and the `Result` from `lock()`. That's a feature we didn't implement,
  not magic.

## Rust concepts in this step

### 1. `UnsafeCell<T>`: interior mutability's foundation

`lock(&self)` takes a *shared* reference, yet hands out `&mut T`. Mutating
through `&` is UB, except through `UnsafeCell`, which tells the compiler
"this memory may change behind a shared reference". `Cell`, `RefCell`,
`Mutex`, `RwLock` and atomics are all built on it.

### 2. Guards make "forgot to lock" and "forgot to unlock" impossible

The `T` is only reachable through a guard (`Deref`/`DerefMut`), and the guard
unlocks in `Drop`, on every path including panics. In C++, `std::mutex`
and the data it protects are separate variables, linked only by
convention.

### 3. `Mutex<T>: Sync` requires only `T: Send`

```rust
unsafe impl<T: Send> Sync for Mutex<T> {}
```

The lock guarantees one thread at a time, so `T` needs to *move* between
threads safely but never be *shared*. That's why `Mutex<Cell<i32>>` is
fine to share, while `Arc<Cell<i32>>` isn't.

### 4. Ownership in APIs: `wait(guard) -> guard`

`Condvar::wait` takes the guard **by value** (you must hold the lock) and
returns a new one (you hold it again). Waiting without the lock, or using
the data after `wait` without re-locking, doesn't compile.

### 5. `#[cold]`, `const fn`, `compile_fail` doctests

- `#[cold]` on `lock_contended` keeps the fast path small, so it gets inlined.
- `Mutex::new` is a `const fn`, so `static M: Mutex<u32> = Mutex::new(0);` works
  with no lazy initialisation.
- A ` ```compile_fail ` code block in docs is a test that **must not compile**,
  which is how Rust libraries test their type-level guarantees.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Mutex ↔ data | `std::mutex m; T data;` (convention) | `Mutex<T>`: data only via the guard |
| Unlock | `lock_guard` RAII (opt-in; manual `unlock()` exists) | the guard is the only way; unlock on `Drop` |
| Condition wait | `cv.wait(unique_lock&)`: any lock, any mutex | `cv.wait(guard)` consumes and returns *this* mutex's guard |
| Sharing non-thread-safe data under a lock | allowed if you're careful | type-checked: `Mutex<T>: Sync` needs `T: Send`; guards need `T: Sync` |
| Futex | same syscall (glibc's `pthread_mutex` uses it too) | same |
| Testing "this must not compile" | not possible in standard tooling | `compile_fail` doctests |

## Exercises

1. Add poisoning: record in the guard's `Drop` whether `thread::panicking()`,
   and make `lock()` return `Result`. Re-run the benchmark: how much does it cost?
2. Implement `RwLock<T>` with a futex (readers count + writer bit).
3. Add `Condvar::wait_timeout` (`FUTEX_WAIT` takes a `timespec`).
4. Replace `std::thread::sleep` in the tests with a barrier built from your
   own `Mutex` + `Condvar`.
