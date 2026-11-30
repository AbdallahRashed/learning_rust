//! TCP sequence numbers: 32-bit counters that wrap around.
//!
//! A connection can start anywhere in `0..2^32` and wraps after 4 GiB, so
//! `a < b` on plain `u32`s gives wrong answers near the wrap point:
//!
//! ```text
//!   seq 4_294_967_000 + 1000 bytes = seq 704     (wrapped)
//!   plain u32:      704 < 4_294_967_000          ✗ wrong: 704 is *after*
//!   sequence space: 704 is ahead by 1000 → after ✓
//! ```
//!
//! RFC 1982 "serial number arithmetic": `a` is before `b` if going forward
//! from `a` reaches `b` in fewer than 2^31 steps, i.e. `(b - a) as i32 > 0`.

use std::fmt;
use std::ops::{Add, AddAssign, Sub};

/// A sequence number. A newtype so it can't be mixed up with lengths or
/// ports, and so comparisons go through wrap-aware methods.
///
/// It deliberately does **not** implement `PartialOrd`/`Ord`: sequence
/// order isn't transitive (a < b < c < a is possible around the circle),
/// and `Ord` promises a total order that sorting and `BTreeMap` rely on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Seq(pub u32);

impl Seq {
    /// `self` comes strictly before `other` in sequence space.
    pub fn before(self, other: Seq) -> bool {
        (self.0.wrapping_sub(other.0) as i32) < 0
    }

    pub fn before_or_eq(self, other: Seq) -> bool {
        self == other || self.before(other)
    }

    pub fn after(self, other: Seq) -> bool {
        other.before(self)
    }

    /// `start <= self < start + len`, the window test from RFC 9293.
    pub fn in_window(self, start: Seq, len: u32) -> bool {
        self.0.wrapping_sub(start.0) < len
    }
}

impl Add<u32> for Seq {
    type Output = Seq;
    fn add(self, rhs: u32) -> Seq {
        Seq(self.0.wrapping_add(rhs))
    }
}

impl AddAssign<u32> for Seq {
    fn add_assign(&mut self, rhs: u32) {
        *self = *self + rhs;
    }
}

/// `a - b` = how many sequence numbers lie between `b` and `a`.
/// Only meaningful when `b` is before or equal to `a`.
impl Sub for Seq {
    type Output = u32;
    fn sub(self, rhs: Seq) -> u32 {
        self.0.wrapping_sub(rhs.0)
    }
}

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_survives_wraparound() {
        let near_end = Seq(u32::MAX - 10);
        let wrapped = near_end + 100;
        assert_eq!(wrapped, Seq(89));
        assert!(near_end.before(wrapped));
        assert!(wrapped.after(near_end));
        assert_eq!(wrapped - near_end, 100);
        assert!(!wrapped.before(wrapped));
        assert!(wrapped.before_or_eq(wrapped));
    }

    #[test]
    fn window_test_wraps() {
        let start = Seq(u32::MAX - 1);
        assert!(start.in_window(start, 10));
        assert!(Seq(5).in_window(start, 10)); // past the wrap point
        assert!(!Seq(8).in_window(start, 10)); // start + 10 is excluded
        assert!(!Seq(100).in_window(start, 0)); // empty window
    }
}
