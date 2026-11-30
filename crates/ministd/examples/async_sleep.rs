//! 10,000 concurrent "requests" that each wait 200 ms, on ONE thread:
//! `cargo run --release -p ministd --example async_sleep`
//!
//! With one OS thread per request this would need 10,000 threads; here
//! each task is just its state machine (a few dozen bytes).

use std::time::{Duration, Instant};

use ministd::task::{Executor, sleep};

fn main() {
    const TASKS: usize = 10_000;
    let ex = Executor::new();
    let start = Instant::now();
    let handles: Vec<_> = (0..TASKS)
        .map(|i| {
            ex.spawn(async move {
                sleep(Duration::from_millis(200)).await;
                i
            })
        })
        .collect();
    let sum = ex.block_on(async move {
        let mut sum = 0;
        for h in handles {
            sum += h.await;
        }
        sum
    });
    assert_eq!(sum, TASKS * (TASKS - 1) / 2);
    println!(
        "{TASKS} tasks × 200 ms sleep on 1 thread: {:.0} ms total",
        start.elapsed().as_secs_f64() * 1e3
    );

    // Size of one task's state machine: async blocks are ordinary values.
    let one_task = async {
        sleep(Duration::from_millis(1)).await;
        42u64
    };
    println!(
        "one task's future: {} bytes",
        std::mem::size_of_val(&one_task)
    );
}
