//! `join(a, b)`: poll two futures concurrently, finish when both are done.
//!
//! Written by hand to show **pin projection**: going from `Pin<&mut Join>`
//! to `Pin<&mut A>` for a field. That's what `async fn` generates for you,
//! and what crates like `pin-project` automate.

use std::future::Future;
use std::mem;
use std::pin::Pin;
use std::task::{Context, Poll};

/// Run `a` and `b` at the same time (on the same thread: interleaved, not
/// parallel). Total time ≈ max(a, b), not a + b.
pub fn join<A: Future, B: Future>(a: A, b: B) -> Join<A, B> {
    Join {
        a: MaybeDone::Pending(a),
        b: MaybeDone::Pending(b),
    }
}

pub struct Join<A: Future, B: Future> {
    a: MaybeDone<A>,
    b: MaybeDone<B>,
}

enum MaybeDone<F: Future> {
    Pending(F),
    Done(F::Output),
    Taken,
}

impl<F: Future> MaybeDone<F> {
    /// Poll the inner future if it's still pending; `true` once done.
    fn poll_done(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> bool {
        // SAFETY (pin projection): we never move the future out of `self`.
        // We only poll it in place through a re-pinned reference, and
        // `Pin::set` below *drops* it in place before writing `Done`.
        let output = match unsafe { self.as_mut().get_unchecked_mut() } {
            MaybeDone::Pending(future) => match unsafe { Pin::new_unchecked(future) }.poll(cx) {
                Poll::Ready(output) => output,
                Poll::Pending => return false,
            },
            MaybeDone::Done(_) => return true,
            MaybeDone::Taken => panic!("polled after completion"),
        };
        self.set(MaybeDone::Done(output));
        true
    }

    fn take(self: Pin<&mut Self>) -> F::Output {
        // SAFETY: only called in the `Done` state, which holds no future,
        // so moving the value out doesn't move anything pinned.
        match mem::replace(unsafe { self.get_unchecked_mut() }, MaybeDone::Taken) {
            MaybeDone::Done(output) => output,
            _ => unreachable!("take() is only called after poll_done() returned true"),
        }
    }
}

/// Hand-written: `#[derive(Debug)]` would require `A::Output: Debug`, and
/// derive can't express bounds on associated types.
impl<A: Future, B: Future> std::fmt::Debug for Join<A, B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Join { .. }")
    }
}

impl<A: Future, B: Future> Future for Join<A, B> {
    type Output = (A::Output, B::Output);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: `Join` is pinned, so its fields are too ("structural
        // pinning"): we re-pin them and never move them. `Join` has no Drop
        // impl and no other way to move the fields out.
        let this = unsafe { self.get_unchecked_mut() };
        let mut a = unsafe { Pin::new_unchecked(&mut this.a) };
        let mut b = unsafe { Pin::new_unchecked(&mut this.b) };
        // Poll both every time: each may have been woken.
        let a_done = a.as_mut().poll_done(cx);
        let b_done = b.as_mut().poll_done(cx);
        if a_done && b_done {
            Poll::Ready((a.take(), b.take()))
        } else {
            Poll::Pending
        }
    }
}
