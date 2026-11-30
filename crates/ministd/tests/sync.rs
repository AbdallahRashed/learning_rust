//! Multi-threaded tests for SpinLock, Mutex and Condvar. They also run
//! under Miri, which supports the futex syscall and checks every
//! interleaving it explores for data races.

use std::collections::VecDeque;
use std::thread;
use std::time::Duration;

use ministd::sync::{Condvar, Mutex, SpinLock};

const THREADS: usize = 4;
const ITERS: usize = if cfg!(miri) { 50 } else { 50_000 };

#[test]
fn mutex_counter_has_no_lost_updates() {
    let counter = Mutex::new(0usize);
    thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| {
                for _ in 0..ITERS {
                    // `+= 1` on the guard is a read-modify-write: without
                    // the lock, increments would be lost.
                    *counter.lock() += 1;
                }
            });
        }
    });
    assert_eq!(counter.into_inner(), THREADS * ITERS);
}

#[test]
fn spinlock_counter_has_no_lost_updates() {
    let counter = SpinLock::new(0usize);
    thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| {
                for _ in 0..ITERS {
                    *counter.lock() += 1;
                }
            });
        }
    });
    assert_eq!(*counter.lock(), THREADS * ITERS);
}

#[test]
fn try_lock_and_get_mut() {
    let mut m = Mutex::new(String::from("a"));
    {
        let mut guard = m.try_lock().expect("free");
        guard.push('b');
        assert!(m.try_lock().is_none(), "held by `guard`");
    } // guard dropped → unlocked
    m.get_mut().push('c'); // &mut Mutex: no locking needed
    assert_eq!(m.into_inner(), "abc");
}

#[test]
fn contended_waiters_sleep_and_are_woken() {
    // The holder sleeps while holding the lock, so the other threads take
    // the futex (sleeping) path, not just the spin path.
    let m = Mutex::new(Vec::new());
    thread::scope(|s| {
        let guard = m.lock();
        for i in 0..THREADS {
            let m = &m;
            s.spawn(move || m.lock().push(i));
        }
        thread::sleep(Duration::from_millis(if cfg!(miri) { 1 } else { 50 }));
        drop(guard);
    });
    let mut got = m.into_inner();
    got.sort();
    assert_eq!(got, (0..THREADS).collect::<Vec<_>>());
}

#[test]
fn condvar_producer_consumer() {
    let queue = Mutex::new(VecDeque::new());
    let not_empty = Condvar::new();
    let n = if cfg!(miri) { 20 } else { 10_000 };

    thread::scope(|s| {
        s.spawn(|| {
            for i in 0..n {
                queue.lock().push_back(i);
                not_empty.notify_one();
            }
        });

        let mut received = Vec::new();
        while received.len() < n {
            let mut q = not_empty.wait_while(queue.lock(), |q| q.is_empty());
            received.extend(q.drain(..));
        }
        assert_eq!(received, (0..n).collect::<Vec<_>>(), "in order, none lost");
    });
}

#[test]
fn notify_all_wakes_every_waiter() {
    let ready = Mutex::new(false);
    let cv = Condvar::new();
    let woken = Mutex::new(0);
    thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| {
                drop(cv.wait_while(ready.lock(), |ready| !*ready));
                *woken.lock() += 1;
            });
        }
        thread::sleep(Duration::from_millis(if cfg!(miri) { 1 } else { 20 }));
        *ready.lock() = true;
        cv.notify_all();
    });
    assert_eq!(*woken.lock(), THREADS);
}
