//! Channel and oneshot tests (also run under Miri).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use ministd::channel::{RecvError, SendError, TryRecvError, channel, sync_channel};
use ministd::oneshot::{Canceled, oneshot};

const N: usize = if cfg!(miri) { 30 } else { 10_000 };

#[test]
fn fifo_order_and_disconnect_after_draining() {
    let (tx, rx) = channel();
    for i in 0..5 {
        tx.send(i).unwrap();
    }
    drop(tx); // the last sender: disconnects, but queued values stay
    assert_eq!(rx.iter().collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
    assert_eq!(rx.recv(), Err(RecvError));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
}

#[test]
fn many_producers_one_consumer() {
    let (tx, rx) = channel();
    thread::scope(|s| {
        for p in 0..4 {
            let tx = tx.clone();
            s.spawn(move || {
                for i in 0..N {
                    tx.send(p * N + i).unwrap();
                }
            });
        }
        drop(tx); // otherwise the receiver would wait forever for this one
        let mut got: Vec<usize> = rx.into_iter().collect();
        got.sort_unstable();
        assert_eq!(got, (0..4 * N).collect::<Vec<_>>());
    });
}

#[test]
fn send_to_dropped_receiver_returns_the_value() {
    let (tx, rx) = channel::<String>();
    drop(rx);
    let SendError(back) = tx.send("precious".to_string()).unwrap_err();
    assert_eq!(back, "precious", "ownership comes back to the caller");
}

#[test]
fn bounded_channel_applies_backpressure() {
    static SENT: AtomicUsize = AtomicUsize::new(0);
    let (tx, rx) = sync_channel(2);
    thread::scope(|s| {
        s.spawn(move || {
            for i in 0..5 {
                tx.send(i).unwrap();
                SENT.fetch_add(1, Ordering::SeqCst);
            }
        });
        // Deterministic: first wait until two sends completed (no timing
        // assumption about when the producer runs)...
        while SENT.load(Ordering::SeqCst) < 2 {
            thread::yield_now();
        }
        // ...then give it time to (wrongly) send more. However long we wait,
        // a correct bounded channel keeps the third send blocked.
        thread::sleep(Duration::from_millis(if cfg!(miri) { 5 } else { 50 }));
        assert_eq!(
            SENT.load(Ordering::SeqCst),
            2,
            "the third send blocks: the channel is full"
        );
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
    });
}

#[test]
fn many_blocked_senders_all_finish() {
    // Several senders blocked on a full channel at once. Regression test for
    // the wake-up optimisation: waking only *one* sender on the full →
    // not-full transition can lose a wake-up. Two senders block; the consumer
    // pops twice (only the first pop is a transition, so only one sender is
    // woken); once the other producers finish, the second sender sleeps
    // forever while the consumer waits on an empty channel. Needs capacity
    // >= 2 (with capacity 1 every pop is a transition), and producers that
    // finish at different times.
    let per = if cfg!(miri) { 6 } else { 500 };
    let (tx, rx) = sync_channel(2);
    thread::scope(|s| {
        for p in 0..4 {
            let tx = tx.clone();
            s.spawn(move || {
                for i in 0..per * (p + 1) {
                    tx.send(i).unwrap();
                }
            });
        }
        drop(tx);
        assert_eq!(rx.iter().count(), per * (1 + 2 + 3 + 4));
    });
}

#[test]
fn blocked_sender_is_released_when_receiver_drops() {
    let (tx, rx) = sync_channel(1);
    tx.send(1).unwrap();
    thread::scope(|s| {
        let h = s.spawn(move || tx.send(2)); // blocks: full
        thread::sleep(Duration::from_millis(if cfg!(miri) { 5 } else { 20 }));
        drop(rx);
        assert_eq!(h.join().unwrap(), Err(SendError(2)));
    });
}

#[test]
fn oneshot_across_threads() {
    let (tx, rx) = oneshot();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(if cfg!(miri) { 1 } else { 10 }));
        tx.send(vec![1, 2, 3]);
    });
    assert_eq!(rx.recv(), Ok(vec![1, 2, 3]));
}

#[test]
fn oneshot_sender_dropped_cancels() {
    let (tx, rx) = oneshot::<u8>();
    thread::spawn(move || drop(tx));
    assert_eq!(rx.recv(), Err(Canceled));
}

#[test]
fn unreceived_oneshot_value_is_dropped_once() {
    static DROPS: AtomicUsize = AtomicUsize::new(0);
    struct D;
    impl Drop for D {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }
    let (tx, rx) = oneshot();
    tx.send(D);
    assert!(rx.is_ready());
    drop(rx); // never received: Inner's Drop must drop the value
    assert_eq!(DROPS.load(Ordering::SeqCst), 1);

    let (tx, rx) = oneshot();
    tx.send(D);
    drop(rx.recv().unwrap()); // received: dropped by the receiver, not again by Inner
    assert_eq!(DROPS.load(Ordering::SeqCst), 2);
}
