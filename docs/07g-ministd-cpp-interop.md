# Step 7g — C++ interop: exposing `ministd` through a C ABI (`crates/ministd_ffi`)

## Goal

Use the Rust channel and thread pool **from a C++20 program**. That's the
realistic way Rust enters an existing C++ codebase: one component at a
time, behind a C interface.

```sh
crates/ministd_ffi/cpp/build_and_run.sh
```

```text
job threw: caught in the trampoline, never reaches Rust
using ministd 0.1.0 from C++
channel: received 100000 values, sum 4999950000 -> ok
pool: sum of squares 1..100 = 338350 -> ok
```

The script builds `libministd_ffi.so` (a `cdylib`), compiles `cpp/main.cpp`
with `-Wall -Wextra -Werror -fsanitize=address,undefined`, and runs it.
It's clean under ASan and UBSan.

## Layers

```text
 C++ (cpp/main.cpp)                ms::channel() → unique_ptr<MsSender, SenderFree>
                                   ms::Pool::execute(lambda) → trampoline<F>(void*) noexcept
          │ C ABI: include/ministd.h (opaque pointers, int64_t, MsStatus, void(*)(void*))
          ▼
 Rust (ministd_ffi/src/lib.rs)     #[unsafe(no_mangle)] pub unsafe extern "C" fn ms_*
                                   Box::into_raw / Box::from_raw, catch_unwind, NULL checks
          │
          ▼
 Rust (ministd)                    channel::{Sender, Receiver}, pool::ThreadPool, sync::Mutex
```

## The C API design rules

| Rule | Why | How |
|------|-----|-----|
| **Opaque pointers only** | Rust layouts aren't stable; C must never see a `Sender`'s fields | `typedef struct MsSender MsSender;` + `Box::into_raw(Box::new(..))` |
| **`*_new` / `*_free` pairs** | ownership must cross explicitly | `Box::into_raw` hands it to C, `Box::from_raw` takes it back (like `new`/`delete`) |
| **NULL-tolerant** | C callers make mistakes the compiler can't see | `ptr.as_ref()` → `Option<&T>`; `*_free(NULL)` is a no-op like `free(NULL)` |
| **No panic crosses the boundary** | unwinding into C is UB; since Rust 1.81 it aborts | `catch_unwind` → `MS_PANIC` |
| **Sound even if misused** | C++ can call `recv` from two threads at once | the `!Sync` `Receiver` is wrapped in our `Mutex` |
| **Stable enum layout** | C reads it as an `int` | `#[repr(C)] enum MsStatus` |

### Edition-2024 details

- `#[unsafe(no_mangle)]`: exporting an unmangled symbol can clash with
  other symbols (UB at link time), so the attribute itself is marked unsafe.
- Functions that dereference caller pointers are `pub unsafe extern "C" fn`
  with a `# Safety` section. C ignores the `unsafe`, but Rust callers
  (the unit tests) must acknowledge the contract.
- `c"ministd 0.1.0"` is a C-string literal (`&'static CStr`, NUL-terminated,
  no allocation).
- `Option<unsafe extern "C" fn(*mut c_void)>` is a *nullable* function
  pointer with the same size as a C function pointer (the niche
  optimisation again), so a NULL callback is an `Option::None`, not UB.

### A Rust 2021 capture subtlety

```rust
let arg = SendPtr(arg);                 // SendPtr(*mut c_void) has `unsafe impl Send`
pool.execute(move || {
    let arg = arg;                      // ← needed!
    unsafe { callback(arg.0) }
});
```

Since edition 2021, closures capture **disjoint fields**: using only `arg.0`
would capture the bare `*mut c_void`, which isn't `Send`, and the job
wouldn't compile. Binding the whole wrapper first makes the closure
capture `SendPtr`.

## The C++ side: making a C API idiomatic again

```cpp
struct SenderFree { void operator()(MsSender* p) const noexcept { ms_sender_free(p); } };
using Sender = std::unique_ptr<MsSender, SenderFree>;        // RAII, move-only

template <class F> void Pool::execute(F f) {
    auto* boxed = new F(std::move(f));                       // lambda → heap
    ms_pool_execute(pool_, &trampoline<F>, boxed);           // → void*
}
template <class F> static void trampoline(void* arg) noexcept {
    std::unique_ptr<F> f(static_cast<F*>(arg));               // void* → lambda, freed after
    try { (*f)(); } catch (const std::exception& e) { ... }  // nothing escapes into Rust
}
```

This is the C++ mirror of Rust's `Box<dyn FnOnce>`: type erasure through a
heap box and a function pointer. `std::jthread` producers each own a
`Sender` clone, and `tx.reset()` drops the main thread's sender so the
receive loop sees `MS_DISCONNECTED`. That's Rust's "close by dropping"
expressed with C++ RAII.

## What goes wrong at the boundary (experiments)

**1. A C++ exception escaping into Rust** (callback without `try` and
without `noexcept`):

```text
fatal runtime error: Rust cannot catch foreign exceptions, aborting
```

It's a deterministic abort rather than silent corruption, but still a
crash. The trampoline's `try/catch` exists for this.

**2. A double free from C++** (`ms_sender_free(tx)` twice):

```text
ERROR: AddressSanitizer: SEGV on unknown address ...
    #0 in core::ptr::drop_glue<ministd_ffi::MsSender>   (libministd_ffi.so)
    #1 in ms_sender_free
```

The bug is in C++, but it **crashes inside Rust code**. Rust guarantees
that *safe Rust* can't double-free a `Box` (it's moved into `from_raw` and
gone), but those guarantees stop at the C boundary. Across it, the
C/C++ toolbox applies: sanitizers, clear ownership rules in the header,
and RAII wrappers on the C++ side so `free` is called exactly once.

## Testing at three levels

| Level | What | Tool |
|-------|------|------|
| Rust unit tests | the `ms_*` functions called from Rust: round trip, NULL handling, C callbacks, C string | `cargo test`, also clean under **Miri** |
| Cross-language | the C++ program over the real `.so` | `cpp/build_and_run.sh` with **ASan + UBSan** |
| Boundary misuse | exceptions into Rust, double free | the experiments above |

## C++ comparison: two ways to cross the boundary

| | Rust → C ABI → C++ (this step) | Pure C++ library |
|---|---|---|
| ABI stability | the C ABI is stable across compilers and versions | C++ ABI depends on compiler, standard library, flags |
| Ownership | explicit `*_new`/`*_free`, wrapped in RAII on the C++ side | RAII types directly |
| Errors | status codes (panics caught at the boundary) | exceptions |
| Type safety of callbacks | `void*` + function pointer (C level) | templates / `std::function` |
| Richer alternatives | the `cxx` crate generates safe C++ ↔ Rust bindings with `std::string`, `unique_ptr`, `Vec` | — |

## Exercises

1. Generate `ministd.h` with **cbindgen** (`cbindgen --lang c -o include/ministd.h`)
   and diff it against the hand-written one.
2. Expose a channel of byte buffers (`const uint8_t*`, `size_t`) where Rust
   copies the data in and C++ gets a `MsBytes` handle to free.
3. Rewrite the bridge with the `cxx` crate, so the C++ side gets a real
   `rust::Box<Sender>` with methods instead of `void*` and status codes.
4. Link the **static** library instead (`crate-type = ["staticlib"]`). Which
   system libraries does g++ then need (`-lpthread -ldl -lm`)? Why?
