//! `ministd`: pieces of Rust's standard library, rebuilt from scratch to
//! learn how they work, and why they're safe.
//!
//! | Module | Rebuilds | Core concepts |
//! |--------|----------|---------------|
//! | [`vec`] | `Vec<T>` | raw allocation, `unsafe`, uninitialised slots, `Drop`, ZSTs, `macro_rules!` |
//! | [`arc`] | `Arc<T>`, `Weak<T>` | atomics, memory ordering, `Send`/`Sync` by hand |
//! | [`sync`] | `Mutex`, `Condvar`, a spin lock | `UnsafeCell`, guards, futex syscalls |
//!
//! Every `unsafe` block carries a `// SAFETY:` comment, and the test suite
//! also runs under [Miri](https://github.com/rust-lang/miri), an
//! interpreter that detects undefined behaviour:
//!
//! ```sh
//! cargo +nightly miri test -p ministd
//! ```

pub mod arc;
pub mod sync;
pub mod vec;
