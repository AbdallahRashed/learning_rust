//! Async tests: block_on, the executor, sleep, join, JoinHandle.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use ministd::sync::Mutex;
use ministd::task::{Executor, block_on, join, sleep};

const MS: u64 = 100;

/// A hand-written future: ready after being polled `n` times. Each time it
/// returns Pending it wakes itself immediately ("yield").
struct CountDown(u32);

impl Future for CountDown {
    type Output = &'static str;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.0 == 0 {
            return Poll::Ready("liftoff");
        }
        self.0 -= 1;
        cx.waker().wake_by_ref(); // "poll me again soon", or we'd never be polled
        Poll::Pending
    }
}

#[test]
fn block_on_a_hand_written_future() {
    assert_eq!(block_on(CountDown(3)), "liftoff");
}

#[test]
fn async_blocks_compose() {
    async fn add(a: u32, b: u32) -> u32 {
        sleep(Duration::from_millis(1)).await;
        a + b
    }
    let total = block_on(async { add(1, 2).await + add(3, 4).await });
    assert_eq!(total, 10);
}

#[test]
#[cfg_attr(miri, ignore = "wall-clock timing")]
fn join_runs_futures_concurrently() {
    let start = Instant::now();
    let (a, b) = block_on(join(
        async {
            sleep(Duration::from_millis(MS)).await;
            "a"
        },
        async {
            sleep(Duration::from_millis(MS)).await;
            "b"
        },
    ));
    let elapsed = start.elapsed();
    assert_eq!((a, b), ("a", "b"));
    assert!(
        elapsed < Duration::from_millis(MS * 2 - MS / 4),
        "took {elapsed:?}: sequential, not concurrent"
    );
}

#[test]
fn executor_interleaves_tasks_on_one_thread() {
    let ex = Executor::new();
    let log = ministd::arc::MyArc::new(Mutex::new(Vec::new()));
    let main_thread = std::thread::current().id();
    for (name, delay) in [("slow", 3), ("fast", 1), ("medium", 2)] {
        let log = log.clone();
        ex.spawn(async move {
            sleep(Duration::from_millis(delay * MS / 2)).await;
            assert_eq!(
                std::thread::current().id(),
                main_thread,
                "every task runs on the run() thread"
            );
            log.lock().push(name);
        });
    }
    ex.run();
    assert_eq!(
        *log.lock(),
        ["fast", "medium", "slow"],
        "completion order follows the deadlines"
    );
}

#[test]
fn join_handles_return_outputs_to_other_tasks() {
    let ex = Executor::new();
    let total = ex.block_on({
        let workers: Vec<_> = (1..=5u64)
            .map(|i| {
                ex.spawn(async move {
                    sleep(Duration::from_millis(i)).await;
                    i * 10
                })
            })
            .collect();
        async move {
            let mut sum = 0;
            for handle in workers {
                sum += handle.await; // awaiting another task's JoinHandle
            }
            sum
        }
    });
    assert_eq!(total, 150);
}

#[test]
fn executor_runs_self_waking_futures() {
    // CountDown calls `wake_by_ref`, which goes through the executor's
    // hand-written RawWakerVTable.
    let ex = Executor::new();
    let handles: Vec<_> = (0..4).map(|i| ex.spawn(CountDown(i * 3))).collect();
    let all = ex.block_on(async move {
        let mut out = Vec::new();
        for h in handles {
            out.push(h.await);
        }
        out
    });
    assert_eq!(all, ["liftoff"; 4]);
}

#[test]
fn many_tasks_one_thread() {
    static DONE: AtomicUsize = AtomicUsize::new(0);
    let n = if cfg!(miri) { 20 } else { 10_000 };
    let ex = Executor::new();
    for _ in 0..n {
        ex.spawn(async {
            sleep(Duration::from_millis(MS / 2)).await;
            DONE.fetch_add(1, Ordering::Relaxed);
        });
    }
    ex.run();
    assert_eq!(DONE.load(Ordering::Relaxed), n);
}
