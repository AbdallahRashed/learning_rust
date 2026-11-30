//! `ministd`: pieces of Rust's standard library, rebuilt from scratch to
//! learn how they work, and why they're safe.
//!
//! | Module | Rebuilds | Core concepts |
//! |--------|----------|---------------|
//! | [`vec`](mod@vec) | `Vec<T>` | raw allocation, `unsafe`, uninitialised slots, `Drop`, ZSTs, `macro_rules!` |
//! | [`arc`] | `Arc<T>`, `Weak<T>` | atomics, memory ordering, `Send`/`Sync` by hand |
//! | [`sync`] | `Mutex`, `Condvar`, a spin lock | `UnsafeCell`, guards, futex syscalls |
//! | [`channel`] | `mpsc::channel`, `sync_channel` | composing primitives, disconnection via `Drop`, `!Sync` |
//! | [`oneshot`] | a one-value channel | lock-free, `MaybeUninit`, consuming `self` |
//! | [`pool`] | a thread pool (like rayon's core) | `Box<dyn FnOnce + Send>`, panic safety, scoped jobs |
//! | [`task`] | `block_on`, an executor, `sleep`, `join` | `Future`, `Pin`, `Waker`/`RawWakerVTable`, reactors |
//!
//! Every `unsafe` block carries a `// SAFETY:` comment, and the test suite
//! also runs under [Miri](https://github.com/rust-lang/miri), an
//! interpreter that detects undefined behaviour:
//!
//! ```sh
//! cargo +nightly miri test -p ministd
//! ```

pub mod arc;
pub mod channel;
pub mod oneshot;
pub mod pool;
pub mod sync;
pub mod task;
pub mod vec;
