# Step 7b — `MyArc<T>` and `MyWeak<T>`: atomics and memory ordering

## Goal

Thread-safe reference counting, built the way `std::sync::Arc` is (the
design follows Mara Bos, *Rust Atomics and Locks*, ch. 6), to learn
**atomics, memory ordering, and writing `Send`/`Sync` impls by hand**.

```text
 MyArc ─┐
 MyArc ─┼──► ArcInner { strong: 3, weak: 2, data: T }   (one heap allocation)
 MyArc ─┘                             ▲
 MyWeak ──────────────────────────────┘

 strong = number of MyArcs                 → 0: drop the T
 weak   = number of MyWeaks + 1 (for all MyArcs together) → 0: free the allocation
```

API: `new`, `clone`, `Deref`, `strong_count`, `ptr_eq`, `downgrade`,
`get_mut`; `MyWeak::upgrade`, `clone`.

## Memory ordering, operation by operation

| Operation | Ordering | Why |
|-----------|----------|-----|
| `clone`: `strong.fetch_add(1)` | `Relaxed` | We already hold a reference, so the object can't vanish, and nothing else needs ordering against the increment |
| `drop`: `strong.fetch_sub(1)` | `Release` | Our last reads/writes of the data must be visible to whoever drops it |
| last `drop`: `fence(Acquire)` | `Acquire` | Pairs with every other thread's `Release`: all their uses *happen-before* our `drop(T)` |
| `upgrade`: CAS loop on `strong` | `Relaxed` | Must never increment **from 0** (that would resurrect a dropped value), hence a loop, not `fetch_add` |
| `get_mut`: CAS `weak` 1 → `usize::MAX` | `Acquire`/`Release` | "Locks" the weak count so no `downgrade` can sneak in between checking `weak == 1` and `strong == 1` |

### Proving the `Release`/`Acquire` pair matters

I weakened `drop` to `fetch_sub(1, Relaxed)` and removed the fence (a
classic mistake), then ran a test whose **last owner is on another
thread** than the one that just read the data:

```text
--- normal cargo test (x86), buggy version:
test result: ok. 1 passed                 ← x86 hardware orders these operations anyway
--- cargo +nightly miri test, buggy version:
error: Undefined Behavior: Data race detected between (1) retag read on thread
       `arc::tests::las…` and (2) retag write of type ManuallyDrop<Vec<u8>> on thread `unnamed-2`
--- miri, correct version: clean
```

The code is wrong under the **language's** memory model even though the
x86 CPU hides it. On ARM (phones, Apple Silicon, AWS Graviton) it can
really fail. Miri checks against the abstract model, not the CPU in front
of you.

Another lesson: my first stress test (`concurrent_clone_drop_upgrade_downgrade`)
**didn't catch the bug**, because the main thread always dropped last, after
`join()`, and `join` itself creates the happens-before edge. A test only
detects what it actually exercises; `last_owner_on_another_thread` was
written specifically for this path.

## Rust concepts in this step

### 1. `Send` and `Sync`, written by hand

```rust
unsafe impl<T: Send + Sync> Send for MyArc<T> {}
unsafe impl<T: Send + Sync> Sync for MyArc<T> {}
```

- `T: Sync` is needed because other threads get `&T` through `Deref`.
- `T: Send` is needed because *any* thread may be the last owner and run
  `drop(T)` there.

So `MyArc<Cell<u8>>` is **not** `Send`, which is a compile error. In C++,
`std::shared_ptr<T>` makes only the *count* thread-safe; sharing a
non-thread-safe `T` across threads compiles fine and races at runtime.

### 2. `UnsafeCell`: the only legal way to mutate through `&`

`get_mut` returns `&mut T` from a pointer that other code also has (as
`&ArcInner`). Mutating through a shared reference is UB **unless** the
data is inside `UnsafeCell`. Every interior-mutability type (`Cell`,
`RefCell`, `Mutex`, atomics) is built on it. Step 7c's `Mutex` too.

### 3. `ManuallyDrop<T>`: separate the value's lifetime from the allocation's

The `T` is dropped when `strong` hits 0, but the memory stays until `weak`
hits 0. `ManuallyDrop::drop` runs the destructor at the right time;
`Box::from_raw` frees the memory later without dropping `T` twice.

### 4. Compare-and-swap loops

```rust
match strong.compare_exchange_weak(n, n + 1, Relaxed, Relaxed) {
    Ok(_) => return Some(MyArc { .. }),
    Err(actual) => n = actual,   // someone changed it: retry with the new value
}
```

`compare_exchange_weak` may fail spuriously (it maps to LL/SC on ARM),
which is fine inside a loop and cheaper there.

### 5. Overflow and `abort`

`mem::forget(arc.clone())` in a loop could overflow the count, wrap it to 0
and cause a use-after-free. Like std, `clone` aborts the process past
`usize::MAX / 2`. A panic wouldn't be enough: other threads could keep
cloning while this one unwinds.

### 6. `thread::scope`

The stress test borrows `a` from multiple threads without cloning or
`'static`, because `thread::scope` guarantees every spawned thread is
joined before `a` goes out of scope.

## C++ comparison

The memory model is **the same**: Rust adopted C++20's model, and
`Ordering::{Relaxed, Release, Acquire, AcqRel, SeqCst}` map 1:1 to
`std::memory_order_*`. libstdc++'s `shared_ptr` uses the same orderings.

| | C++ `shared_ptr` / `weak_ptr` | Rust `MyArc` / `MyWeak` |
|---|---|---|
| Atomic count | always (even single-threaded) | `Arc` atomic, `Rc` not: you choose, the compiler checks |
| Sharing a non-thread-safe `T` | compiles, races | compile error (`T: Sync` bound) |
| Control block | separate allocation (unless `make_shared`) | always one allocation |
| Unique mutable access | none (`use_count() == 1` is racy) | `get_mut` with a proof of uniqueness |
| Detecting ordering bugs | TSan (sees only the executions that actually happen) | Miri (checks against the abstract memory model, explores schedules) |

## Exercises

1. Implement `MyArc::make_mut` (clone-on-write: clone the `T` if not unique).
2. Run `last_owner_on_another_thread` under Miri with only the `fence`
   removed (keep `Release`). Is it still a data race? Why?
3. Add `MyArc::try_unwrap(this) -> Result<T, Self>`.
4. Replace `std::thread` in the tests with the `loom` crate, which
   exhaustively explores all interleavings of small concurrent programs.
