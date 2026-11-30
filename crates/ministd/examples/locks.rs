//! Lock benchmark: `cargo run --release -p ministd --example locks -- <kind> <threads>`
//!
//! kind = spin | mutex | std. Each thread does 1,000,000 / threads
//! increments of one shared counter, all fighting for the same lock.

use std::thread;
use std::time::Instant;

use ministd::sync::{Mutex, SpinLock};

const TOTAL: usize = 1_000_000;

fn bench(threads: usize, increment: impl Fn() + Sync) -> f64 {
    let start = Instant::now();
    thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                for _ in 0..TOTAL / threads {
                    increment();
                }
            });
        }
    });
    start.elapsed().as_secs_f64()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let kind = args.next().unwrap_or_else(|| "mutex".into());
    let threads: usize = args.next().map_or(4, |t| t.parse().expect("thread count"));

    let secs = match kind.as_str() {
        "spin" => {
            let l = SpinLock::new(0u64);
            bench(threads, || *l.lock() += 1)
        }
        "mutex" => {
            let l = Mutex::new(0u64);
            bench(threads, || *l.lock() += 1)
        }
        "std" => {
            let l = std::sync::Mutex::new(0u64);
            bench(threads, || *l.lock().unwrap() += 1)
        }
        other => panic!("unknown lock kind {other:?} (spin | mutex | std)"),
    };
    println!("{kind:>5} {threads:>3} threads: {:>7.1} ms", secs * 1000.0);
}
