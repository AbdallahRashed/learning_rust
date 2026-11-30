//! Parallel speed-up with the pool: `cargo run --release -p ministd --example pool`
//!
//! Counts primes below 3,000,000 by trial division, sequentially and with
//! `ThreadPool::scope` over chunks (borrowing a local results array).

use std::time::Instant;

use ministd::pool::ThreadPool;

fn is_prime(n: u64) -> bool {
    n >= 2
        && (2..)
            .take_while(|d| d * d <= n)
            .all(|d| !n.is_multiple_of(d))
}

fn count(range: std::ops::Range<u64>) -> usize {
    range.filter(|&n| is_prime(n)).count()
}

fn main() {
    const N: u64 = 3_000_000;
    let start = Instant::now();
    let sequential = count(0..N);
    let t_seq = start.elapsed();

    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let pool = ThreadPool::new(threads);
    let chunks = 64;
    let mut counts = vec![0usize; chunks];
    let start = Instant::now();
    pool.scope(|s| {
        for (i, slot) in counts.iter_mut().enumerate() {
            let lo = N * i as u64 / chunks as u64;
            let hi = N * (i as u64 + 1) / chunks as u64;
            s.spawn(move || *slot = count(lo..hi)); // writes into the borrowed Vec
        }
    });
    let parallel: usize = counts.iter().sum();
    let t_par = start.elapsed();

    assert_eq!(sequential, parallel);
    println!("{parallel} primes below {N}");
    println!("sequential:          {:>7.1} ms", t_seq.as_secs_f64() * 1e3);
    println!(
        "pool, {threads:>2} threads:    {:>7.1} ms  ({:.1}x)",
        t_par.as_secs_f64() * 1e3,
        t_seq.as_secs_f64() / t_par.as_secs_f64()
    );
}
