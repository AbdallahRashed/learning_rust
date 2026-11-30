//! ```sh
//! cargo bench -p kvs                 # all
//! cargo bench -p kvs -- parallel_get # one group
//! ```
//! HTML reports land in target/criterion/.

use std::hint::black_box;
use std::thread;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use kvs::{KvStore, Options};
use tempfile::TempDir;

const KEYS: usize = 10_000;

fn filled() -> (TempDir, KvStore) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let options = Options {
        compaction_threshold: u64::MAX,
        ..Options::default()
    };
    let db = KvStore::open_with(dir.path(), options).unwrap();
    for i in 0..KEYS {
        db.set(format!("key{i}"), vec![b'v'; 100]).unwrap();
    }
    (dir, db)
}

fn single_thread(c: &mut Criterion) {
    let (_dir, db) = filled();
    let mut i = 0;
    c.bench_function("set_100b", |b| {
        b.iter(|| {
            i += 1;
            db.set(format!("key{}", i % KEYS), vec![b'v'; 100]).unwrap();
        })
    });
    c.bench_function("get_100b", |b| {
        b.iter(|| {
            i += 7919; // a prime stride: hop around the key space
            black_box(db.get(format!("key{}", i % KEYS)).unwrap());
        })
    });
}

/// Reads scale with threads because `get` takes a read lock only long
/// enough to copy a position, then does its pread with no lock held.
fn parallel_get(c: &mut Criterion) {
    let (_dir, db) = filled();
    let mut group = c.benchmark_group("parallel_get");
    for threads in [1, 2, 4, 8] {
        group.throughput(Throughput::Elements(threads as u64));
        group.bench_with_input(
            BenchmarkId::from_parameter(threads),
            &threads,
            |b, &threads| {
                // `iter_custom`: we time the batch ourselves, because the work
                // is split across threads. Throughput = threads * iters gets.
                b.iter_custom(|iters| {
                    let start = Instant::now();
                    thread::scope(|s| {
                        for t in 0..threads {
                            let db = &db;
                            s.spawn(move || {
                                for i in 0..iters as usize {
                                    let key = format!("key{}", (i * 7919 + t) % KEYS);
                                    black_box(db.get(key).unwrap());
                                }
                            });
                        }
                    });
                    start.elapsed()
                })
            },
        );
    }
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default().measurement_time(Duration::from_secs(3));
    targets = single_thread, parallel_get
}
criterion_main!(benches);
