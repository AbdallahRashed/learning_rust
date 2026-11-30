//! `MyArc<T>` and `MyWeak<T>`: thread-safe reference counting, written the
//! way `std::sync::Arc` works (design from Mara Bos, *Rust Atomics and
//! Locks*, chapter 6).
//!
//! ```text
//!  MyArc ─┐
//!  MyArc ─┼──► ArcInner { strong: 3, weak: 2, data: T }   (one heap allocation)
//!  MyArc ─┘                             ▲
//!  MyWeak ──────────────────────────────┘
//! ```
//!
//! - `strong` counts `MyArc`s. When it reaches 0, `data` is dropped.
//! - `weak` counts `MyWeak`s **plus one** shared by all the `MyArc`s
//!   together. When it reaches 0, the allocation is freed.
//!
//! A `MyWeak` keeps the allocation alive but not the value: it can be
//! `upgrade`d back to a `MyArc` only while `strong > 0`. That's how
//! reference cycles are broken (a child points to its parent weakly).

use std::cell::UnsafeCell;
use std::fmt;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering, fence};

struct ArcInner<T> {
    strong: AtomicUsize,
    /// Number of `MyWeak`s, plus 1 if there is any `MyArc`.
    weak: AtomicUsize,
    /// `ManuallyDrop`: dropped by hand when `strong` reaches 0, which can be
    /// long before the allocation itself is freed. `UnsafeCell`: `get_mut`
    /// hands out `&mut T` through a shared pointer.
    data: UnsafeCell<ManuallyDrop<T>>,
}

/// A thread-safe, reference-counted pointer.
pub struct MyArc<T> {
    ptr: NonNull<ArcInner<T>>,
    /// We own an `ArcInner<T>` (for drop check and auto traits).
    _owns: PhantomData<ArcInner<T>>,
}

/// A non-owning reference to the value inside a `MyArc`.
pub struct MyWeak<T> {
    ptr: NonNull<ArcInner<T>>,
    _owns: PhantomData<ArcInner<T>>,
}

// SAFETY: sending a MyArc<T> to another thread lets that thread get a &T
// (needs T: Sync) and possibly drop the T there as the last owner (needs
// T: Send). Sharing &MyArc<T> lets another thread clone it, which is the
// same thing. The counters themselves are atomic.
unsafe impl<T: Send + Sync> Send for MyArc<T> {}
unsafe impl<T: Send + Sync> Sync for MyArc<T> {}
// SAFETY: a MyWeak can be upgraded into a MyArc, so the same bounds apply.
unsafe impl<T: Send + Sync> Send for MyWeak<T> {}
unsafe impl<T: Send + Sync> Sync for MyWeak<T> {}

impl<T> MyArc<T> {
    pub fn new(data: T) -> Self {
        let inner = Box::new(ArcInner {
            strong: AtomicUsize::new(1),
            weak: AtomicUsize::new(1),
            data: UnsafeCell::new(ManuallyDrop::new(data)),
        });
        Self {
            // `Box::leak` hands over ownership of the allocation; we free it
            // with `Box::from_raw` when `weak` reaches 0.
            ptr: NonNull::from(Box::leak(inner)),
            _owns: PhantomData,
        }
    }

    fn inner(&self) -> &ArcInner<T> {
        // SAFETY: while a MyArc exists, the allocation exists (weak ≥ 1).
        unsafe { self.ptr.as_ref() }
    }

    pub fn strong_count(this: &Self) -> usize {
        this.inner().strong.load(Ordering::Relaxed)
    }

    /// `true` if both point to the same allocation.
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.ptr == b.ptr
    }

    /// Give up ownership, returning an opaque pointer (for C-style APIs such
    /// as `RawWaker`). Unlike std, it points to the whole allocation, not
    /// to the `T`. Must be turned back with [`MyArc::from_raw`], exactly
    /// once, or the reference leaks.
    pub fn into_raw(this: Self) -> *const () {
        let ptr = this.ptr.as_ptr() as *const ();
        std::mem::forget(this); // keep the strong count: the pointer owns it now
        ptr
    }

    /// Re-take ownership of a pointer from [`MyArc::into_raw`].
    ///
    /// # Safety
    /// `ptr` must come from `MyArc::<T>::into_raw` (same `T`) and must not
    /// be used again afterwards (each `into_raw` pairs with one `from_raw`).
    pub unsafe fn from_raw(ptr: *const ()) -> Self {
        Self {
            // SAFETY: into_raw produced it from a valid, non-null NonNull.
            ptr: unsafe { NonNull::new_unchecked(ptr as *mut ArcInner<T>) },
            _owns: PhantomData,
        }
    }

    /// Create a weak reference.
    pub fn downgrade(this: &Self) -> MyWeak<T> {
        let weak = &this.inner().weak;
        let mut n = weak.load(Ordering::Relaxed);
        loop {
            // usize::MAX means `get_mut` has temporarily "locked" the weak
            // counter. Wait for it.
            if n == usize::MAX {
                std::hint::spin_loop();
                n = weak.load(Ordering::Relaxed);
                continue;
            }
            assert!(n < usize::MAX - 1, "too many weak references");
            // compare_exchange_weak: "if it's still n, make it n + 1". It can
            // fail spuriously (cheaper on ARM), so it's used in a loop.
            match weak.compare_exchange_weak(n, n + 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => {
                    return MyWeak {
                        ptr: this.ptr,
                        _owns: PhantomData,
                    };
                }
                Err(actual) => n = actual,
            }
        }
    }

    /// A mutable reference, if this is the only `MyArc` **and** there are no
    /// `MyWeak`s (which could be upgraded at any moment).
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        let inner = this.inner();
        // Checking "strong == 1 and weak == 1" with two separate loads is a
        // race: between them, another thread could downgrade and then drop
        // its MyArc, and a MyWeak would exist while we return &mut T.
        // So first *lock* the weak counter by swapping 1 → usize::MAX
        // (`downgrade` waits while it's locked).
        //
        // Acquire: pairs with the Release decrement in MyWeak::drop, so we
        // see any upgrade that happened before a weak was dropped.
        if inner
            .weak
            .compare_exchange(1, usize::MAX, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return None;
        }
        let is_unique = inner.strong.load(Ordering::Relaxed) == 1;
        // Release: pairs with the Acquire in `downgrade`, so a downgrade
        // after this point can't affect the `is_unique` we just computed.
        inner.weak.store(1, Ordering::Release);
        if !is_unique {
            return None;
        }
        // Pairs with the Release decrement in MyArc::drop: everything other
        // (now dropped) MyArcs did with the data happens-before our access.
        fence(Ordering::Acquire);
        // SAFETY: we are the only MyArc and there's no MyWeak, and `&mut
        // self` prevents anyone from cloning or downgrading this one.
        Some(unsafe { &mut *inner.data.get() })
    }
}

impl<T> Deref for MyArc<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: strong ≥ 1 while this MyArc exists, so the data hasn't
        // been dropped; and only shared references are handed out here.
        unsafe { &*self.inner().data.get() }
    }
}

impl<T> Clone for MyArc<T> {
    fn clone(&self) -> Self {
        // Relaxed is enough: we already hold a reference, so the object
        // can't disappear, and the increment needn't be ordered with any
        // other memory access (the same as C++ shared_ptr's copy).
        let old = self.inner().strong.fetch_add(1, Ordering::Relaxed);
        if old > usize::MAX / 2 {
            // Someone leaked > isize::MAX clones (mem::forget in a loop).
            // An overflow would wrap to 0 and cause a use-after-free; std
            // aborts in this case too.
            std::process::abort();
        }
        Self {
            ptr: self.ptr,
            _owns: PhantomData,
        }
    }
}

impl<T> Drop for MyArc<T> {
    fn drop(&mut self) {
        // Release: our last uses of the data must happen-before whoever
        // drops it. The last owner's Acquire fence completes the pair.
        if self.inner().strong.fetch_sub(1, Ordering::Release) == 1 {
            fence(Ordering::Acquire);
            // SAFETY: strong reached 0: nobody can access the data any more
            // (MyWeak::upgrade refuses at 0), and it's dropped exactly once.
            unsafe { ManuallyDrop::drop(&mut *self.inner().data.get()) };
            // Release the "+1" weak reference that all MyArcs shared.
            drop(MyWeak {
                ptr: self.ptr,
                _owns: PhantomData::<ArcInner<T>>,
            });
        }
    }
}

impl<T> MyWeak<T> {
    fn inner(&self) -> &ArcInner<T> {
        // SAFETY: while a MyWeak exists, weak ≥ 1, so the allocation exists.
        unsafe { self.ptr.as_ref() }
    }

    /// Get a `MyArc` back, if the value still exists.
    pub fn upgrade(&self) -> Option<MyArc<T>> {
        let strong = &self.inner().strong;
        let mut n = strong.load(Ordering::Relaxed);
        loop {
            if n == 0 {
                return None; // already dropped: never resurrect it
            }
            assert!(n < usize::MAX / 2, "too many strong references");
            // A loop, not fetch_add: we must not increment from 0.
            match strong.compare_exchange_weak(n, n + 1, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => {
                    return Some(MyArc {
                        ptr: self.ptr,
                        _owns: PhantomData,
                    });
                }
                Err(actual) => n = actual,
            }
        }
    }
}

impl<T> Clone for MyWeak<T> {
    fn clone(&self) -> Self {
        let old = self.inner().weak.fetch_add(1, Ordering::Relaxed);
        if old > usize::MAX / 2 {
            std::process::abort();
        }
        Self {
            ptr: self.ptr,
            _owns: PhantomData,
        }
    }
}

impl<T> Drop for MyWeak<T> {
    fn drop(&mut self) {
        if self.inner().weak.fetch_sub(1, Ordering::Release) == 1 {
            fence(Ordering::Acquire);
            // SAFETY: weak reached 0, so no MyArc or MyWeak is left; the data
            // was already dropped (strong reached 0 first). Free the box. Its
            // `data` field is ManuallyDrop, so it isn't dropped a second time.
            drop(unsafe { Box::from_raw(self.ptr.as_ptr()) });
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for MyArc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T> fmt::Debug for MyWeak<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(MyWeak)")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    use super::*;

    /// Counts drops in a static, so it works across threads.
    struct DetectDrop<'a>(&'a AtomicUsize);
    impl Drop for DetectDrop<'_> {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn shared_across_threads_dropped_exactly_once() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        let a = MyArc::new(("hello", DetectDrop(&DROPS)));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let b = a.clone(); // one clone per thread
                thread::spawn(move || assert_eq!(b.0, "hello"))
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(
            MyArc::strong_count(&a),
            1,
            "every thread's clone was dropped"
        );
        assert_eq!(DROPS.load(Ordering::Relaxed), 0);
        drop(a);
        assert_eq!(DROPS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn weak_upgrades_only_while_alive() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        let a = MyArc::new(DetectDrop(&DROPS));
        let w = MyArc::downgrade(&a);
        let w2 = w.clone();
        let b = w.upgrade().expect("still alive");
        assert!(MyArc::ptr_eq(&a, &b));
        drop((a, b));
        assert_eq!(
            DROPS.load(Ordering::Relaxed),
            1,
            "value dropped with the last MyArc..."
        );
        assert!(
            w2.upgrade().is_none(),
            "...even though weak references remain"
        );
        drop((w, w2)); // frees the allocation (Miri checks this)
    }

    #[test]
    fn get_mut_requires_uniqueness() {
        let mut a = MyArc::new(5);
        *MyArc::get_mut(&mut a).unwrap() += 1;
        assert_eq!(*a, 6);

        let b = a.clone();
        assert!(MyArc::get_mut(&mut a).is_none(), "another MyArc exists");
        drop(b);

        let w = MyArc::downgrade(&a);
        assert!(MyArc::get_mut(&mut a).is_none(), "a MyWeak could upgrade");
        drop(w);
        assert!(MyArc::get_mut(&mut a).is_some());
    }

    #[test]
    fn concurrent_clone_drop_upgrade_downgrade() {
        // A stress test: run it under Miri too, which explores weak memory
        // effects and reports data races.
        let a = MyArc::new(MyArc::new(vec![1, 2, 3]));
        thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..if cfg!(miri) { 10 } else { 1000 } {
                        let c = a.clone();
                        let w = MyArc::downgrade(&c);
                        let up = w.upgrade().unwrap();
                        assert_eq!(up.len(), 3);
                    }
                });
            }
        });
        assert_eq!(MyArc::strong_count(&a), 1);
    }

    /// The case the Release/Acquire pair in `drop` exists for: one thread
    /// reads the data and drops its MyArc, and *another* thread is the
    /// last owner and frees the data. The read must happen-before the free.
    /// (In `concurrent_clone_drop_upgrade_downgrade` the main thread always
    /// drops last, after `join`, so that test can't catch an ordering bug.)
    #[test]
    fn last_owner_on_another_thread() {
        for _ in 0..if cfg!(miri) { 20 } else { 1000 } {
            let a = MyArc::new(vec![1u8; 8]);
            let b = a.clone();
            let t = thread::spawn(move || {
                assert_eq!(b[0], 1);
                drop(b); // maybe the last owner: frees the Vec
            });
            let x = a[7];
            drop(a); // or this one is
            t.join().unwrap();
            assert_eq!(x, 1);
        }
    }

    /// `MyArc<T>` is Send/Sync only for `T: Send + Sync`.
    #[test]
    fn auto_traits() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<MyArc<String>>();
        send_sync::<MyWeak<Vec<u8>>>();
        // send_sync::<MyArc<std::cell::Cell<u8>>>(); // ← doesn't compile: Cell isn't Sync,
        //   two threads could mutate it at once through &T. This is the bug
        //   C++ shared_ptr<T> happily allows.
    }
}
