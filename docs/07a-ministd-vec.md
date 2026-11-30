# Step 7a — `ministd`: `MyVec<T>` from scratch (`crates/ministd`)

## The project

Steps 7a–7g rebuild core pieces of Rust's standard library: `Vec`,
`Arc`, `Mutex`/`Condvar`, channels, a thread pool, an async executor, and
finally call them from C++. Using these types is easy. Writing them
teaches what the language guarantees, what `unsafe` code must
guarantee by hand, and how both compare to C++.

```text
7a MyVec<T>      raw memory, unsafe, Drop, ZSTs, iterators, macro_rules!, Miri
7b MyArc<T>      atomics, memory ordering, Send/Sync by hand
7c Mutex/Condvar UnsafeCell, guards, futex syscalls
7d channel       building on 7b + 7c, disconnection via Drop
7e ThreadPool    Box<dyn FnOnce + Send>, panic safety, scoped threads
7f executor      Future, Pin, Waker, a reactor, written by hand
7g C++ interop   extern "C", cdylib, a C++ program calling Rust
```

## `MyVec<T>`

```text
           MyVec<T>                       heap (one allocation)
 ┌──────────────────────────┐     ┌────┬────┬────┬────────────────┐
 │ buf: RawVec { ptr, cap } │ ──► │ e0 │ e1 │ e2 │ (uninitialised)│
 │ len: 3                   │     └────┴────┴────┴────────────────┘
 └──────────────────────────┘      ◄──── len ───►
                                   ◄────────── cap ───────────────►
```

- **`RawVec<T>`** owns the *memory*: `alloc`/`realloc`/`dealloc` with a
  `Layout`, doubling growth, and no knowledge of which slots are
  initialised.
- **`MyVec<T>`** owns the *elements*. Invariant: `0..len` initialised,
  `len..cap` not. It drops exactly the initialised ones.
- **`IntoIter<T>`** takes over the `RawVec` and the range of elements not
  yet yielded, so `for x in v` moves values out one by one.

API: `new`, `push`, `pop`, `insert`, `remove`, `clear`, `len`,
`capacity`, plus *all slice methods* through `Deref<Target = [T]>`
(`v[i]`, `iter()`, `sort()`, `contains()`...), `Clone`, `Debug`,
`PartialEq`, `FromIterator`, `Extend`, `IntoIterator` for `MyVec`, `&MyVec`
and `&mut MyVec`, and the `myvec![]` macro.

## Rust concepts in this step

### 1. What `unsafe` means

`unsafe { }` doesn't turn checks off. It allows five extra operations,
mainly *dereferencing raw pointers* and *calling `unsafe fn`s*. In return
**you** promise the invariants the compiler can't see. Every block in
`vec.rs` has a `// SAFETY:` comment stating that promise ("`len < cap`, so
the slot is inside the allocation...").

**The rule of encapsulation:** `MyVec`'s *public API is entirely safe*. No
sequence of safe calls can cause undefined behaviour, so `unsafe` stays
inside the module. That's the main difference from C++, where *every*
line can be UB.

### 2. Writing to uninitialised memory: `ptr::write` vs `=`

```rust
unsafe { ptr::write(p, value) }   // correct: just stores the bytes
unsafe { *p = value }             // WRONG: first drops the "old value", which is garbage
```

Assignment runs the destructor of whatever is already there. For a fresh
slot that's uninitialised memory, so for a `String` it frees a garbage
pointer. **Normal tests didn't catch this**, but Miri did:

```text
--- normal cargo test:  test result: ok. 1 passed        ← the bug is invisible
--- miri:
error: Undefined Behavior: reading memory at alloc43122[0x8..0x10],
       but memory is uninitialized
```

The C++ equivalent is the difference between placement-new
(`new (p) T(std::move(v))`) and `*p = std::move(v)` on raw storage.

### 3. Miri: an interpreter that detects UB

`cargo +nightly miri test -p ministd` runs the tests in an interpreter
that tracks every byte: initialised or not, which allocation it belongs
to, and which reference may access it ("stacked borrows"). It reports
out-of-bounds access, use-after-free, invalid reads and aliasing
violations, and **leaks**. Its leak checker flagged our *deliberate*
leak test, which is now `#[cfg_attr(miri, ignore = ...)]`. In C++ the
nearest tools are ASan/UBSan/MSan/Valgrind, each covering part of this.

### 4. `NonNull<T>`, `PhantomData<T>` and variance

- `NonNull<T>` promises "never null", so `Option<MyVec<T>>` is no bigger
  than `MyVec<T>` (the niche optimisation). It's also *covariant* like
  `*const T`, so `MyVec<&'static str>` can be used where `MyVec<&'a str>` is
  expected.
- `PhantomData<T>` tells the compiler that this type *owns* `T`s, even though
  it only holds a raw pointer. That affects the drop checker and auto
  traits.

### 5. `Send`/`Sync` by hand

Raw pointers are neither `Send` nor `Sync`, so `RawVec` wouldn't be
either. We declare `unsafe impl<T: Send> Send for RawVec<T> {}`:
"I own this memory exclusively, like `Box`." A unit test checks
`MyVec<String>: Send + Sync`. `MyVec<Rc<u8>>` correctly is *not* `Send`.

### 6. Zero-sized types

`MyVec<()>` must work. ZSTs occupy no memory: we never allocate, the
capacity is `usize::MAX`, and `ptr.add(i)` moves by 0 bytes. 1000 pushes,
no allocation. C++ can't express this: every object has a size of at
least 1 (`[[no_unique_address]]` only helps for members).

### 7. `Drop`, panics and `ManuallyDrop`

- `clear()` sets `len = 0` **before** dropping elements. If a destructor
  panics, the vector is already empty and nothing is dropped twice.
  Leaking is safe in Rust; a double drop is UB.
- A second panic during unwinding **aborts the process**. Our first test
  version had two panicking destructors and hit exactly that
  (`SIGABRT`). Now it uses one, and checks the others are still dropped and
  the buffer is freed.
- `into_iter` must move `buf` out of `self`, but types with `Drop` can't
  be partially moved. `ManuallyDrop::new(self)` suppresses the destructor
  and `ptr::read` moves the field out.

### 8. Testing memory with a global allocator

`tests/no_leaks.rs` installs a `#[global_allocator]` that counts live
bytes **per thread** (tests run in parallel; a `const` thread-local doesn't
allocate, which matters inside an allocator). One surprise: a panic
"leaked" 276 bytes. It turned out to be the panic *message* appended to
`cargo test`'s output-capture buffer. A silent panic hook during the
measurement fixed it. When a tool reports a leak, check what is actually
being allocated.

### 9. `macro_rules!`

```rust
macro_rules! myvec {
    () => { $crate::vec::MyVec::new() };
    ($elem:expr; $n:expr) => {{ ... }};
    ($($x:expr),+ $(,)?) => {{ let mut v = ...; $( v.push($x); )+ v }};
}
```

Pattern-matching on syntax: `$x:expr` captures an expression, `$( ... ),+`
repeats, `$(,)?` allows a trailing comma, and `$crate` resolves to this crate
wherever the macro is used. Unlike C preprocessor macros, these are
*hygienic* (the `v` inside can't clash with the caller's `v`) and work on
token trees, not text.

## C++ comparison

| | C++ `std::vector` (or hand-written) | Rust `MyVec` |
|---|---|---|
| Raw storage | `operator new` / `allocator_traits` | `std::alloc::{alloc, realloc, dealloc}` + `Layout` |
| Construct in place | placement new | `ptr::write` |
| Relocate on growth | move-construct + destroy each element (or `memcpy` if trivially relocatable) | always `realloc`/`memcpy`: **every Rust type is trivially relocatable** (moves are bitwise) |
| Exception/panic safety | strong guarantee needs `noexcept` move constructors | moves can't fail; only `Drop`/`Clone` can panic |
| Where UB can hide | anywhere | only in `unsafe` blocks (here: `vec.rs`) |
| UB detection | ASan / UBSan / Valgrind | Miri (+ ASan on nightly) |
| Empty types | size ≥ 1 | true zero-sized types |

The "trivially relocatable" row matters a lot: because Rust moves are
always a `memcpy` with no user code, `realloc` is always correct. In C++,
`std::vector<std::string>` must call move constructors one by one when it
grows.

## Exercises

1. Add `MyVec::with_capacity(n)` and `reserve(n)` (grow to at least n).
2. Implement `drain(range)` (hard: what if the `Drain` iterator is leaked
   with `mem::forget`? Look up "leak amplification").
3. Make the growth policy a const generic: `MyVec<T, const GROWTH: usize = 2>`.
4. Break an invariant on purpose (e.g. `pop` without decrementing `len`)
   and watch Miri report the double drop.
