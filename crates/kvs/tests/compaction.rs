//! Compaction: space is reclaimed, and a crash at any point of it leaves a
//! store that opens with exactly the same contents.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use kvs::{KvStore, Options};
use tempfile::TempDir;

type Files = BTreeMap<String, Vec<u8>>;

fn manual() -> Options {
    Options {
        compaction_threshold: u64::MAX,
        ..Options::default()
    }
}

fn contents(db: &KvStore) -> BTreeMap<Vec<u8>, Vec<u8>> {
    db.keys()
        .unwrap()
        .into_iter()
        .map(|k| {
            let v = db.get(&k).unwrap().unwrap();
            (k, v)
        })
        .collect()
}

fn files(dir: &Path) -> Files {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().into_string().unwrap(),
                fs::read(e.path()).unwrap(),
            )
        })
        .collect()
}

fn restore(files: &Files) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (name, bytes) in files {
        fs::write(dir.path().join(name), bytes).unwrap();
    }
    dir
}

#[test]
fn compaction_reclaims_stale_space() {
    let dir = TempDir::new().unwrap();
    let db = KvStore::open_with(dir.path(), manual()).unwrap();
    for i in 0..1000 {
        db.set("counter", i.to_string()).unwrap();
    }
    db.set("gone", "x").unwrap();
    db.remove("gone").unwrap();
    let before = db.log_bytes();

    db.compact().unwrap();
    let live = 12 + "counter".len() as u64 + "999".len() as u64;
    assert_eq!(
        (db.log_bytes(), db.stale_bytes()),
        (live, 0),
        "was {before}"
    );
    assert_eq!(
        files(dir.path()).len(),
        2,
        "compacted + empty active segment"
    );
    db.set("after", "compaction").unwrap();
    drop(db);

    let db = KvStore::open(dir.path()).unwrap();
    assert_eq!(db.get("counter").unwrap().as_deref(), Some(&b"999"[..]));
    assert_eq!(
        db.get("after").unwrap().as_deref(),
        Some(&b"compaction"[..])
    );
    assert_eq!(db.get("gone").unwrap(), None);
}

#[test]
fn automatic_compaction_bounds_the_log() {
    let dir = TempDir::new().unwrap();
    let options = Options {
        compaction_threshold: 4096,
        ..Options::default()
    };
    let db = KvStore::open_with(dir.path(), options).unwrap();
    for i in 0..10_000 {
        db.set(format!("k{}", i % 10), format!("value-{i}"))
            .unwrap();
    }
    // Without compaction this would be ~250 KB.
    assert!(
        db.log_bytes() < 4096 + 1024,
        "log is {} bytes",
        db.log_bytes()
    );
    assert_eq!(db.segment_count(), 2);
    assert_eq!(db.get("k3").unwrap().as_deref(), Some(&b"value-9993"[..]));
}

/// Build a store whose *second* compaction we can take apart:
/// returns (files before it, files after it, expected contents).
fn two_compactions() -> (Files, Files, BTreeMap<Vec<u8>, Vec<u8>>) {
    let dir = TempDir::new().unwrap();
    let db = KvStore::open_with(dir.path(), manual()).unwrap();
    for i in 0..20 {
        db.set(format!("k{i}"), format!("v{i}")).unwrap();
    }
    db.compact().unwrap(); // segments 2 (all 20 keys) and 3 (empty, active)
    for i in 0..10 {
        db.remove(format!("k{i}")).unwrap(); // tombstones in 3 for records in 2
    }
    db.set("k15", "updated").unwrap();
    let before = files(dir.path());
    let expected = contents(&db);
    db.compact().unwrap(); // segments 4 (10 keys) and 5 (empty)
    let after = files(dir.path());
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        ["0000000002.log", "0000000003.log"]
    );
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        ["0000000004.log", "0000000005.log"]
    );
    (before, after, expected)
}

#[test]
fn crash_while_writing_the_compacted_segment() {
    let (before, after, expected) = two_compactions();
    let compacted = &after["0000000004.log"];
    for cut in 0..=compacted.len() {
        let mut crashed = before.clone();
        crashed.insert("0000000004.log".into(), compacted[..cut].to_vec());
        let dir = restore(&crashed);
        let db = KvStore::open(dir.path()).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        assert_eq!(
            contents(&db),
            expected,
            "crash after {cut} bytes of the compacted segment"
        );
    }
}

#[test]
fn crash_while_deleting_old_segments() {
    let (before, after, expected) = two_compactions();
    // Oldest first: 2 is deleted before 3. Every state the disk can be in:
    for kept in [
        &["0000000002.log", "0000000003.log"][..],
        &["0000000003.log"],
        &[],
    ] {
        let mut crashed = after.clone();
        for name in kept {
            crashed.insert(name.to_string(), before[*name].clone());
        }
        let db = KvStore::open(restore(&crashed).path()).unwrap();
        assert_eq!(contents(&db), expected, "old segments left: {kept:?}");
    }
}

#[test]
fn deleting_newest_first_would_resurrect_removed_keys() {
    // Why the order matters: if segment 3 (holding the tombstones) went
    // first and the crash hit before 2 was deleted, the keys removed in 3
    // would come back from 2.
    let (before, after, expected) = two_compactions();
    let mut crashed = after.clone();
    crashed.insert("0000000002.log".into(), before["0000000002.log"].clone());
    let db = KvStore::open(restore(&crashed).path()).unwrap();
    assert_eq!(
        db.get("k0").unwrap().as_deref(),
        Some(&b"v0"[..]),
        "k0 is back from the dead"
    );
    assert_ne!(contents(&db), expected);
}
