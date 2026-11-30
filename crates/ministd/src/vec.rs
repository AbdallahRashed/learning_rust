//! `MyVec<T>`: a growable array, written the way `std::vec::Vec` is.
//!
//! ```text
//!            MyVec<T>                       heap (one allocation)
//!  ┌──────────────────────────┐     ┌────┬────┬────┬────────────────┐
//!  │ buf: RawVec { ptr, cap } │ ──► │ e0 │ e1 │ e2 │ (uninitialised)│
//!  │ len: 3                   │     └────┴────┴────┴────────────────┘
//!  └──────────────────────────┘      ◄──── len ───►
//!                                    ◄────────── cap ───────────────►
//! ```
//!
//! Split into two types, like std:
//! - [`RawVec`] owns the **memory** (allocate, grow, free) but knows
//!   nothing about which slots hold values.
//! - [`MyVec`] owns the **elements**: it tracks `len` and drops exactly the
//!   initialised ones.
//!
//! The split keeps each `unsafe` block small, and lets the owning iterator
//! reuse `RawVec` to free the memory.

use std::alloc::{self, Layout};
use std::fmt;
use std::marker::PhantomData;
use std::mem;
use std::ops::{Deref, DerefMut};
use std::ptr::{self, NonNull};
use std::slice;

/// An allocation big enough for `cap` values of `T`. Never reads or drops
/// a `T`.
pub struct RawVec<T> {
    /// `NonNull`: never null (so `Option<MyVec<T>>` costs no extra space),
    /// and *covariant* in `T` like `*const T`, so a `MyVec<&'static str>`
    /// can be used where a `MyVec<&'a str>` is expected.
    ptr: NonNull<T>,
    cap: usize,
    /// Tells the compiler "this type owns `T` values", for the drop checker
    /// and auto traits. A raw pointer alone says nothing about ownership.
    _owns: PhantomData<T>,
}

// SAFETY: RawVec uniquely owns its allocation (like Box<[T]>), so it can
// move to another thread if T can, and be shared if T can be shared.
// Raw pointers are neither Send nor Sync by default, hence the manual impls.
unsafe impl<T: Send> Send for RawVec<T> {}
unsafe impl<T: Sync> Sync for RawVec<T> {}

impl<T> RawVec<T> {
    /// Zero-sized types (`()`, empty structs) take no memory: we never
    /// allocate for them and pretend capacity is infinite.
    const IS_ZST: bool = mem::size_of::<T>() == 0;

    pub fn new() -> Self {
        Self {
            // A well-aligned, non-null pointer that must not be dereferenced
            // for real sizes. Fine while cap == 0, or for ZSTs forever.
            ptr: NonNull::dangling(),
            cap: if Self::IS_ZST { usize::MAX } else { 0 },
            _owns: PhantomData,
        }
    }

    pub fn ptr(&self) -> *mut T {
        self.ptr.as_ptr()
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Double the capacity (or start at 4).
    pub fn grow(&mut self) {
        // A ZST vec has cap == usize::MAX, so growing means len overflowed.
        assert!(!Self::IS_ZST, "capacity overflow");
        let new_cap = if self.cap == 0 {
            4
        } else {
            self.cap.checked_mul(2).expect("capacity overflow")
        };
        // `Layout::array` fails if the size overflows isize::MAX, which
        // the allocator API requires.
        let new_layout = Layout::array::<T>(new_cap).expect("capacity overflow");

        let new_ptr = if self.cap == 0 {
            // SAFETY: the layout has non-zero size (T isn't a ZST, cap > 0).
            unsafe { alloc::alloc(new_layout) }
        } else {
            let old_layout = Layout::array::<T>(self.cap).expect("valid before");
            // SAFETY: `ptr` was allocated by this allocator with `old_layout`,
            // and the new size is non-zero and doesn't overflow isize.
            unsafe {
                alloc::realloc(
                    self.ptr.as_ptr().cast::<u8>(),
                    old_layout,
                    new_layout.size(),
                )
            }
        };
        // A null pointer means out of memory: abort like std does.
        self.ptr = NonNull::new(new_ptr.cast::<T>())
            .unwrap_or_else(|| alloc::handle_alloc_error(new_layout));
        self.cap = new_cap;
    }
}

impl<T> Default for RawVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for RawVec<T> {
    fn drop(&mut self) {
        if self.cap != 0 && !Self::IS_ZST {
            let layout = Layout::array::<T>(self.cap).expect("valid when allocated");
            // SAFETY: allocated by us with exactly this layout. Elements were
            // already dropped (or moved out) by the owner of RawVec.
            unsafe { alloc::dealloc(self.ptr.as_ptr().cast::<u8>(), layout) }
        }
    }
}

impl<T> fmt::Debug for RawVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawVec").field("cap", &self.cap).finish()
    }
}

/// A growable array. Invariant: slots `0..len` are initialised, slots
/// `len..cap` are not.
pub struct MyVec<T> {
    buf: RawVec<T>,
    len: usize,
}

impl<T> MyVec<T> {
    /// No allocation until the first push.
    pub fn new() -> Self {
        Self {
            buf: RawVec::new(),
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn capacity(&self) -> usize {
        self.buf.cap()
    }

    pub fn push(&mut self, value: T) {
        if self.len == self.buf.cap() {
            self.buf.grow();
        }
        // SAFETY: len < cap, so the slot is inside the allocation, and it is
        // uninitialised: `write` must be used, not `*p = value`, because
        // assignment would first *drop* the garbage that's "there".
        unsafe { ptr::write(self.buf.ptr().add(self.len), value) }
        self.len += 1;
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        // SAFETY: slot `len` was initialised; after decrementing `len` it is
        // logically uninitialised, so reading (moving) it out is sound and
        // it won't be dropped again.
        Some(unsafe { ptr::read(self.buf.ptr().add(self.len)) })
    }

    /// Insert at `index`, shifting later elements right. Panics if
    /// `index > len`.
    pub fn insert(&mut self, index: usize, value: T) {
        assert!(
            index <= self.len,
            "insertion index {index} out of bounds (len {})",
            self.len
        );
        if self.len == self.buf.cap() {
            self.buf.grow();
        }
        // SAFETY: there is room for len + 1 elements. `ptr::copy` is
        // memmove (overlapping ranges are fine): it moves `len - index`
        // values one slot right as raw bytes, without dropping or
        // duplicating them. Then the gap is filled with `write`.
        unsafe {
            let p = self.buf.ptr().add(index);
            ptr::copy(p, p.add(1), self.len - index);
            ptr::write(p, value);
        }
        self.len += 1;
    }

    /// Remove and return the element at `index`, shifting later elements
    /// left. Panics if `index >= len`.
    pub fn remove(&mut self, index: usize) -> T {
        assert!(
            index < self.len,
            "removal index {index} out of bounds (len {})",
            self.len
        );
        self.len -= 1;
        // SAFETY: `index` is initialised; we move it out, then close the gap.
        unsafe {
            let p = self.buf.ptr().add(index);
            let value = ptr::read(p);
            ptr::copy(p.add(1), p, self.len - index);
            value
        }
    }

    /// Drop all elements, keep the allocation.
    pub fn clear(&mut self) {
        let elems: *mut [T] = &mut **self;
        // Set len first: if a destructor panics, the vector is already
        // empty and nothing is dropped twice (leaking is safe; double drop isn't).
        self.len = 0;
        // SAFETY: the slice covered exactly the initialised elements.
        unsafe { ptr::drop_in_place(elems) }
    }
}

impl<T> Default for MyVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for MyVec<T> {
    fn drop(&mut self) {
        // Drop the elements; RawVec's own Drop then frees the memory
        // (fields are dropped after this function returns).
        self.clear();
    }
}

/// `Deref` to a slice gives `MyVec` every slice method for free: indexing,
/// `iter()`, `sort()`, `contains()`, `len()`... just like `Vec`.
impl<T> Deref for MyVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: ptr is non-null and aligned (dangling is OK for len 0 and
        // ZSTs), and 0..len are initialised.
        unsafe { slice::from_raw_parts(self.buf.ptr(), self.len) }
    }
}

impl<T> DerefMut for MyVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as above, and `&mut self` guarantees exclusive access.
        unsafe { slice::from_raw_parts_mut(self.buf.ptr(), self.len) }
    }
}

impl<T: Clone> Clone for MyVec<T> {
    fn clone(&self) -> Self {
        // If `T::clone` panics halfway, `out` is dropped with a correct
        // `len`: the clones made so far are dropped, nothing leaks.
        let mut out = MyVec::new();
        for item in self.iter() {
            out.push(item.clone());
        }
        out
    }
}

impl<T: fmt::Debug> fmt::Debug for MyVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T: PartialEq> PartialEq for MyVec<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T> FromIterator<T> for MyVec<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut v = MyVec::new();
        v.extend(iter);
        v
    }
}

impl<T> Extend<T> for MyVec<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for item in iter {
            self.push(item);
        }
    }
}

/// Owning iterator: `for x in vec` moves the elements out one by one.
pub struct IntoIter<T> {
    /// Keeps the allocation alive until the iterator is dropped.
    buf: RawVec<T>,
    /// Elements `start..end` haven't been yielded yet.
    start: usize,
    end: usize,
}

impl<T> IntoIterator for MyVec<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;

    fn into_iter(self) -> IntoIter<T> {
        let len = self.len;
        // We need to move `buf` out of `self`, but `MyVec` has a Drop impl,
        // so its fields can't be moved out directly. `ManuallyDrop` stops
        // `self`'s destructor (which would drop the elements we're about to
        // hand out), and `ptr::read` takes the RawVec out.
        let this = mem::ManuallyDrop::new(self);
        // SAFETY: `this` is never used or dropped again, so the RawVec is
        // moved, not duplicated.
        let buf = unsafe { ptr::read(&this.buf) };
        IntoIter {
            buf,
            start: 0,
            end: len,
        }
    }
}

impl<T> Iterator for IntoIter<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        if self.start == self.end {
            return None;
        }
        self.start += 1;
        // SAFETY: start-1 was in the not-yet-yielded range.
        Some(unsafe { ptr::read(self.buf.ptr().add(self.start - 1)) })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end - self.start;
        (n, Some(n))
    }
}

impl<T> DoubleEndedIterator for IntoIter<T> {
    fn next_back(&mut self) -> Option<T> {
        if self.start == self.end {
            return None;
        }
        self.end -= 1;
        // SAFETY: `end` was in the not-yet-yielded range.
        Some(unsafe { ptr::read(self.buf.ptr().add(self.end)) })
    }
}

impl<T> ExactSizeIterator for IntoIter<T> {}

impl<T> Drop for IntoIter<T> {
    fn drop(&mut self) {
        // Drop the elements that were never yielded; RawVec frees memory.
        for _ in &mut *self {}
    }
}

impl<T> fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntoIter")
            .field("remaining", &(self.end - self.start))
            .finish()
    }
}

/// Iterating `&MyVec` borrows the elements, via the slice.
impl<'a, T> IntoIterator for &'a MyVec<T> {
    type Item = &'a T;
    type IntoIter = slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut MyVec<T> {
    type Item = &'a mut T;
    type IntoIter = slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// Build a `MyVec` like `vec!`: `myvec![]`, `myvec![1, 2, 3]`,
/// `myvec![0; 10]`.
///
/// ```
/// use ministd::myvec;
/// let v = myvec![1, 2, 3];
/// assert_eq!(&*v, &[1, 2, 3]);
/// assert_eq!(myvec!["x"; 2].len(), 2);
/// ```
///
/// `$crate` refers to *this* crate wherever the macro is expanded, so it
/// works even if the user renamed the dependency.
#[macro_export]
macro_rules! myvec {
    () => {
        $crate::vec::MyVec::new()
    };
    ($elem:expr; $n:expr) => {{
        let mut v = $crate::vec::MyVec::new();
        let elem = $elem;
        for _ in 0..$n {
            v.push(::core::clone::Clone::clone(&elem));
        }
        v
    }};
    ($($x:expr),+ $(,)?) => {{
        let mut v = $crate::vec::MyVec::new();
        $( v.push($x); )+
        v
    }};
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    /// Counts how many times it was dropped.
    #[derive(Clone)]
    struct Tracked(Rc<Cell<usize>>);
    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn push_pop_grow() {
        let mut v = MyVec::new();
        assert_eq!(v.capacity(), 0, "no allocation before the first push");
        for i in 0..10 {
            v.push(i);
        }
        assert_eq!((v.len(), v.capacity()), (10, 16), "4 → 8 → 16");
        assert_eq!(v.pop(), Some(9));
        assert_eq!(v[0], 0); // Index comes from Deref<Target = [T]>
        assert_eq!(v.iter().sum::<i32>(), 36);
    }

    #[test]
    fn insert_and_remove_shift_elements() {
        let mut v: MyVec<String> = ["a", "c"].into_iter().map(String::from).collect();
        v.insert(1, "b".into());
        v.insert(3, "d".into());
        assert_eq!(
            v,
            myvec!["a".to_string(), "b".into(), "c".into(), "d".into()]
        );
        assert_eq!(v.remove(0), "a");
        assert_eq!(&*v, ["b", "c", "d"]);
    }

    #[test]
    fn slice_methods_come_from_deref() {
        let mut v = myvec![3, 1, 2];
        v.sort();
        assert_eq!(&*v, &[1, 2, 3]);
        assert!(v.contains(&2));
        assert_eq!(v.iter().rev().copied().collect::<Vec<_>>(), [3, 2, 1]);
        for x in &mut v {
            *x *= 10;
        }
        assert_eq!(v.first(), Some(&10));
    }

    #[test]
    fn every_element_is_dropped_exactly_once() {
        let drops = Rc::new(Cell::new(0));
        let mut v = myvec![Tracked(drops.clone()); 5]; // 5 clones; `elem` itself dropped too
        assert_eq!(drops.get(), 1);
        drop(v.pop()); // 1 more
        drop(v.remove(0)); // 1 more
        assert_eq!(drops.get(), 3);
        drop(v); // the remaining 3
        assert_eq!(drops.get(), 6);
    }

    #[test]
    fn into_iter_moves_out_and_drops_the_rest() {
        let drops = Rc::new(Cell::new(0));
        let v: MyVec<Tracked> = (0..4).map(|_| Tracked(drops.clone())).collect();
        let mut it = v.into_iter();
        let first = it.next().unwrap();
        let last = it.next_back().unwrap();
        assert_eq!(it.len(), 2);
        drop(it); // drops the 2 never-yielded elements
        assert_eq!(drops.get(), 2);
        drop((first, last));
        assert_eq!(drops.get(), 4);
    }

    #[test]
    fn zero_sized_types_never_allocate() {
        let mut v = MyVec::new();
        for _ in 0..1000 {
            v.push(());
        }
        assert_eq!((v.len(), v.capacity()), (1000, usize::MAX));
        assert_eq!(v.into_iter().count(), 1000);
    }

    #[test]
    fn clone_is_deep() {
        let a = myvec![String::from("x"), String::from("y")];
        let mut b = a.clone();
        b[0].push('!');
        assert_eq!(format!("{a:?} {b:?}"), r#"["x", "y"] ["x!", "y"]"#);
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn insert_past_the_end_panics() {
        myvec![1].insert(5, 2);
    }

    /// Compile-time check: `MyVec<T>` is Send/Sync exactly when `T` is.
    #[test]
    fn auto_traits_follow_the_element_type() {
        fn is_send_sync<T: Send + Sync>() {}
        is_send_sync::<MyVec<String>>();
        // is_send_sync::<MyVec<Rc<u8>>>();  // ← does not compile: Rc isn't Send
    }
}
