//! Many threads on one store: writers, readers and automatic compaction
//! all at the same time.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

use kvs::{KvStore, Options};
use tempfile::TempDir;

const WRITERS: usize = 4;
const READERS: usize = 4;
const WRITES: usize = 2000;
const KEYS_PER_WRITER: usize = 50;

#[test]
fn readers_writers_and_compaction_in_parallel() {
    let dir = TempDir::new().unwrap();
    let options = Options {
        compaction_threshold: 16 * 1024, // compact often while readers run
        ..Options::default()
    };
    let db = KvStore::open_with(dir.path(), options).unwrap();
    db.set("fixed", "always here").unwrap();
    let done = AtomicBool::new(false);
    let reads = AtomicU64::new(0);

    // Scoped threads may borrow `db`, `done` and `reads` from this stack
    // frame: the scope joins them all before returning.
    thread::scope(|s| {
        let writers: Vec<_> = (0..WRITERS)
            .map(|t| {
                let db = &db;
                s.spawn(move || {
                    for i in 0..WRITES {
                        let key = format!("w{t}-k{}", i % KEYS_PER_WRITER);
                        db.set(key, format!("w{t}-v{i}")).unwrap();
                    }
                })
            })
            .collect();
        for _ in 0..READERS {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    // Never missing, never torn, even mid-compaction.
                    assert_eq!(
                        db.get("fixed").unwrap().as_deref(),
                        Some(&b"always here"[..])
                    );
                    if let Some(v) = db.get("w1-k7").unwrap() {
                        assert!(v.starts_with(b"w1-v"), "{:?}", String::from_utf8_lossy(&v));
                    }
                    reads.fetch_add(2, Ordering::Relaxed);
                }
            });
        }
        for w in writers {
            w.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
    });

    let check = |db: &KvStore| {
        assert_eq!(db.len(), WRITERS * KEYS_PER_WRITER + 1);
        for t in 0..WRITERS {
            for k in 0..KEYS_PER_WRITER {
                let last_i = WRITES - KEYS_PER_WRITER + k;
                let got = db.get(format!("w{t}-k{k}")).unwrap().unwrap();
                assert_eq!(got, format!("w{t}-v{last_i}").into_bytes());
            }
        }
    };
    check(&db);
    assert!(
        db.log_bytes() < 64 * 1024,
        "compaction ran: {} bytes",
        db.log_bytes()
    );
    assert!(reads.load(Ordering::Relaxed) > 0);
    drop(db);
    check(&KvStore::open(dir.path()).unwrap());
}

#[test]
fn clones_are_handles_to_the_same_store() {
    let dir = TempDir::new().unwrap();
    let db = KvStore::open(dir.path()).unwrap();
    // `thread::spawn` needs 'static, so instead of borrowing, each thread
    // gets its own clone (an Arc increment, not a copy of the data).
    let handles: Vec<_> = (0..4)
        .map(|t| {
            let db = db.clone();
            thread::spawn(move || db.set(format!("from-{t}"), "hi").unwrap())
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(db.len(), 4);
}

#[test]
fn concurrent_removes_of_one_key_succeed_exactly_once() {
    let dir = TempDir::new().unwrap();
    let db = KvStore::open(dir.path()).unwrap();
    for round in 0..100 {
        db.set("contested", "x").unwrap();
        let wins = AtomicU64::new(0);
        thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    if db.remove("contested").is_ok() {
                        wins.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(wins.into_inner(), 1, "round {round}");
    }
    // One set + one tombstone per round, never a duplicate tombstone.
    let record = 12 + "contested".len() as u64;
    assert_eq!(db.log_bytes(), 100 * (record + 1 + record));
}
