//! Channels built on our own `MyArc`, `Mutex` and `Condvar`.
//!
//! ```text
//!  Sender ─┐                                         ┌──► Receiver
//!  Sender ─┼──► MyArc<Shared { Mutex<State>, not_empty, not_full }> ─┘
//!  Sender ─┘          State { queue: VecDeque<T>, senders, receiver_alive }
//! ```
//!
//! *Multi-producer, single-consumer*: `Sender` is `Clone`, `Receiver` is
//! neither `Clone` nor `Sync`, so "single consumer" is enforced by the type
//! system, not by documentation:
//!
//! ```compile_fail
//! let (_tx, rx) = ministd::channel::channel::<i32>();
//! std::thread::scope(|s| {
//!     s.spawn(|| rx.recv()); // error: `Receiver<i32>` cannot be shared between threads safely
//!     s.spawn(|| rx.recv());
//! });
//! ```
//!
//! Disconnection is driven by `Drop`: when the last `Sender` is dropped,
//! `recv` returns an error once the queue is empty; when the `Receiver`
//! is dropped, `send` fails and **returns the value** to the caller.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;

use crate::arc::MyArc;
use crate::sync::{Condvar, Mutex};

struct State<T> {
    queue: VecDeque<T>,
    senders: usize,
    receiver_alive: bool,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    not_empty: Condvar,
    not_full: Condvar,
    /// `None` = unbounded.
    capacity: Option<usize>,
}

/// The sending half. Clone it to get more producers.
pub struct Sender<T> {
    shared: MyArc<Shared<T>>,
}

/// The receiving half (only one).
pub struct Receiver<T> {
    shared: MyArc<Shared<T>>,
    /// `Cell<()>` is Send but not Sync: this makes `Receiver` !Sync, so two
    /// threads can't call `recv` on the same receiver.
    _not_sync: PhantomData<Cell<()>>,
}

/// An unbounded channel: `send` never blocks.
pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    new_channel(None)
}

/// A bounded channel: `send` blocks while `capacity` messages are queued.
/// This *backpressure* stops a fast producer from using unbounded memory.
pub fn sync_channel<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    assert!(
        capacity > 0,
        "a zero-capacity (rendezvous) channel isn't supported"
    );
    new_channel(Some(capacity))
}

fn new_channel<T>(capacity: Option<usize>) -> (Sender<T>, Receiver<T>) {
    let shared = MyArc::new(Shared {
        state: Mutex::new(State {
            queue: VecDeque::new(),
            senders: 1,
            receiver_alive: true,
        }),
        not_empty: Condvar::new(),
        not_full: Condvar::new(),
        capacity,
    });
    (
        Sender {
            shared: shared.clone(),
        },
        Receiver {
            shared,
            _not_sync: PhantomData,
        },
    )
}

/// The receiver is gone; here is your value back.
#[derive(PartialEq, Eq)]
pub struct SendError<T>(pub T);

/// All senders are gone and the queue is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecvError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    Empty,
    Disconnected,
}

impl<T> Sender<T> {
    /// Send a value. Fails (giving the value back) if the receiver is gone.
    /// On a bounded channel, blocks while the channel is full.
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        let shared = &*self.shared;
        let mut state = shared.state.lock();
        if let Some(cap) = shared.capacity {
            state = shared
                .not_full
                .wait_while(state, |s| s.queue.len() >= cap && s.receiver_alive);
        }
        if !state.receiver_alive {
            return Err(SendError(value));
        }
        // Only wake on the empty → non-empty transition: the single receiver
        // only ever sleeps while the queue is empty.
        let was_empty = state.queue.is_empty();
        state.queue.push_back(value);
        drop(state); // unlock before waking, so the receiver doesn't block on the lock
        if was_empty {
            shared.not_empty.notify_one();
        }
        Ok(())
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.shared.state.lock().senders += 1;
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock();
        state.senders -= 1;
        let last = state.senders == 0;
        drop(state);
        if last {
            // Wake the receiver so it notices the disconnection.
            self.shared.not_empty.notify_all();
        }
    }
}

impl<T> Receiver<T> {
    /// Block until a value arrives, or until every sender is gone and the
    /// queue is empty.
    pub fn recv(&self) -> Result<T, RecvError> {
        let shared = &*self.shared;
        let state = shared.state.lock();
        let mut state = shared
            .not_empty
            .wait_while(state, |s| s.queue.is_empty() && s.senders > 0);
        let was_full = shared.capacity == Some(state.queue.len());
        let value = state.queue.pop_front().ok_or(RecvError)?;
        drop(state);
        if was_full {
            wake_senders(shared);
        }
        Ok(value)
    }

    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let shared = &*self.shared;
        let mut state = shared.state.lock();
        let was_full = shared.capacity == Some(state.queue.len());
        match state.queue.pop_front() {
            Some(value) => {
                drop(state);
                if was_full {
                    wake_senders(shared);
                }
                Ok(value)
            }
            None if state.senders == 0 => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    /// Iterate until disconnected: `for msg in rx.iter() { ... }`.
    pub fn iter(&self) -> Iter<'_, T> {
        Iter { rx: self }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        // Values still queued are dropped with the State when the last
        // MyArc goes away.
        self.shared.state.lock().receiver_alive = false;
        // Blocked senders must wake up and get their values back.
        self.shared.not_full.notify_all();
    }
}

/// A slot opened up in a *full* bounded channel.
///
/// Waking on every `recv` costs a syscall per message whenever senders are
/// blocked (the benchmark measured 5x slower than std). So we only wake on
/// the full → not-full transition, and then *all* blocked senders: with
/// `notify_one`, a second blocked sender could miss its wake-up (the next
/// `recv` is no longer a transition) and sleep forever.
fn wake_senders<T>(shared: &Shared<T>) {
    shared.not_full.notify_all();
}

/// Borrowing iterator over received values.
pub struct Iter<'a, T> {
    rx: &'a Receiver<T>,
}

impl<T> Iterator for Iter<'_, T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.rx.recv().ok()
    }
}

/// Owning iterator: `for msg in rx { ... }`.
pub struct IntoIter<T> {
    rx: Receiver<T>,
}

impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.rx.recv().ok()
    }
}

impl<T> IntoIterator for Receiver<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;
    fn into_iter(self) -> IntoIter<T> {
        IntoIter { rx: self }
    }
}

impl<'a, T> IntoIterator for &'a Receiver<T> {
    type Item = T;
    type IntoIter = Iter<'a, T>;
    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}

// Error types: Display + std::error::Error, so they work with `?` and anyhow.

impl<T> fmt::Debug for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Don't require T: Debug, just to report an error.
        f.write_str("SendError(..)")
    }
}

impl<T> fmt::Display for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("sending on a channel whose receiver is gone")
    }
}

impl<T> std::error::Error for SendError<T> {}

impl fmt::Display for RecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("receiving on an empty channel whose senders are gone")
    }
}

impl std::error::Error for RecvError {}

impl<T> fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sender { .. }")
    }
}

impl<T> fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Receiver { .. }")
    }
}

impl<T> fmt::Debug for Iter<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Iter { .. }")
    }
}

impl<T> fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IntoIter { .. }")
    }
}
