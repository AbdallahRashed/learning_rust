//! Leak and double-free detection with a custom **global allocator**.
//!
//! `#[global_allocator]` replaces the allocator for this whole test binary.
//! Ours forwards to the system allocator and counts live bytes **per
//! thread** (tests run in parallel threads, so a global counter would mix
//! their numbers up).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use ministd::myvec;
use ministd::vec::MyVec;

struct Counting;

thread_local! {
    // `const` initialisation: the thread-local itself never allocates,
    // which matters inside an allocator (it would recurse).
    static LIVE_BYTES: Cell<isize> = const { Cell::new(0) };
}

// SAFETY: we only forward to `System` and adjust a counter; every
// GlobalAlloc contract is upheld by `System`.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE_BYTES.with(|c| c.set(c.get() + layout.size() as isize));
        // SAFETY: same contract as our caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.with(|c| c.set(c.get() - layout.size() as isize));
        // SAFETY: same contract as our caller's.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE_BYTES.with(|c| c.set(c.get() - layout.size() as isize + new_size as isize));
        // SAFETY: same contract as our caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Bytes allocated by `f` that are still allocated when it returns.
fn leaked_by(f: impl FnOnce()) -> isize {
    let before = LIVE_BYTES.with(Cell::get);
    f();
    LIVE_BYTES.with(Cell::get) - before
}

#[test]
fn vec_frees_everything() {
    let leaked = leaked_by(|| {
        let mut v: MyVec<String> = (0..100).map(|i| i.to_string()).collect();
        v.insert(50, "middle".into());
        v.remove(3);
        let copy = v.clone();
        let mut it = copy.into_iter();
        it.next();
        it.next_back();
        // `it` dropped with 99 strings left; `v` dropped with 100.
    });
    assert_eq!(leaked, 0);
}

#[test]
// Miri has its own leak checker, and it (correctly) reports this deliberate
// leak as an error. Skip it there: `cfg(miri)` is set when running under Miri.
#[cfg_attr(miri, ignore = "deliberate leak; Miri's leak checker reports it")]
fn the_allocator_really_counts() {
    // Sanity check of the test tool itself: a deliberate leak is seen.
    let leaked = leaked_by(|| std::mem::forget(myvec![1u64, 2, 3, 4]));
    assert_eq!(leaked, 4 * 8);
}

#[test]
fn panicking_destructor_still_drops_the_rest_and_frees_memory() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static DROPPED: AtomicUsize = AtomicUsize::new(0);

    enum Item {
        Counted,
        Panics,
    }
    impl Drop for Item {
        fn drop(&mut self) {
            match self {
                Item::Counted => {
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                }
                Item::Panics => panic!("boom"),
            }
        }
    }

    // Panicking prints a message, and under `cargo test` that message is
    // appended to the test's output-capture buffer: memory that grows on
    // this thread and would be counted as a "leak" (we measured 276 bytes
    // before adding this). A silent panic hook keeps the measurement to
    // MyVec's own memory. The hook is global, so restore it afterwards.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| panic!("warm-up: first-panic runtime state"));

    // Exactly ONE panicking element: a second panic while the first is
    // unwinding would abort the whole process (we saw that happen).
    let leaked = leaked_by(|| {
        let result = std::panic::catch_unwind(|| {
            let mut v = MyVec::new();
            v.push(Item::Counted);
            v.push(Item::Panics);
            v.push(Item::Counted);
            drop(v);
        });
        assert!(result.is_err(), "the panic propagates to the caller");
    });
    std::panic::set_hook(previous_hook);

    // `drop_in_place` on a slice keeps dropping the remaining elements while
    // unwinding, and RawVec's Drop still frees the buffer: nothing leaks,
    // nothing is dropped twice.
    assert_eq!(DROPPED.load(Ordering::Relaxed), 2);
    assert_eq!(leaked, 0);
}
