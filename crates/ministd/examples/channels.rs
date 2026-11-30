//! Channel benchmark: `cargo run --release -p ministd --example channels`
//!
//! 4 producers send 250,000 u64 each to one consumer.

use std::thread;
use std::time::Instant;

const PRODUCERS: u64 = 4;
const PER_PRODUCER: u64 = 250_000;

macro_rules! bench {
    ($name:expr, $make:expr) => {{
        let (tx, rx) = $make;
        let start = Instant::now();
        thread::scope(|s| {
            for _ in 0..PRODUCERS {
                let tx = tx.clone();
                s.spawn(move || {
                    for i in 0..PER_PRODUCER {
                        tx.send(i).unwrap();
                    }
                });
            }
            drop(tx);
            let sum: u64 = rx.iter().sum();
            assert_eq!(sum, PRODUCERS * PER_PRODUCER * (PER_PRODUCER - 1) / 2);
        });
        println!(
            "{:<32} {:>7.1} ms",
            $name,
            start.elapsed().as_secs_f64() * 1000.0
        );
    }};
}

fn main() {
    bench!(
        "ministd::channel (unbounded)",
        ministd::channel::channel::<u64>()
    );
    bench!(
        "ministd::sync_channel(1024)",
        ministd::channel::sync_channel::<u64>(1024)
    );
    bench!(
        "std::sync::mpsc::channel",
        std::sync::mpsc::channel::<u64>()
    );
    bench!(
        "std::sync::mpsc::sync_channel(1024)",
        std::sync::mpsc::sync_channel::<u64>(1024)
    );
}
