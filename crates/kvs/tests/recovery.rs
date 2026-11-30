//! Crash recovery: what a crash can leave behind is repaired; anything
//! else is reported. Plus a model-based property test of the whole API.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use kvs::record::Record;
use kvs::{Durability, KvStore, Options, Recovery};
use proptest::prelude::*;
use tempfile::TempDir;

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn contents(db: &KvStore) -> Model {
    db.keys()
        .unwrap()
        .into_iter()
        .map(|k| {
            (
                k.to_vec(),
                db.get(k).unwrap().expect("indexed key has a value"),
            )
        })
        .collect()
}

fn append_raw(dir: &Path, bytes: &[u8]) {
    let mut f = OpenOptions::new()
        .append(true)
        .open(kvs::segment_path(dir, 1))
        .unwrap();
    f.write_all(bytes).unwrap();
}

fn encoded(key: &str, value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    Record {
        key: key.into(),
        value: Some(value.into()),
    }
    .encode(&mut out);
    out
}

fn two_keys(dir: &Path) -> u64 {
    let db = KvStore::open(dir).unwrap();
    db.set("a", "1").unwrap();
    db.set("b", "2").unwrap();
    db.log_bytes()
}

#[test]
fn torn_tail_is_cut_off_and_the_store_stays_writable() {
    let dir = TempDir::new().unwrap();
    let good = two_keys(dir.path());
    append_raw(dir.path(), &encoded("c", "never completed")[..7]);

    let db = KvStore::open(dir.path()).unwrap();
    assert_eq!(
        db.recovery(),
        Recovery {
            records: 2,
            truncated_bytes: 7
        }
    );
    assert_eq!(db.log_bytes(), good);
    assert_eq!(db.get("c").unwrap(), None);
    db.set("c", "3").unwrap(); // lands where the torn record was
    drop(db);

    let db = KvStore::open(dir.path()).unwrap();
    assert_eq!(
        db.recovery(),
        Recovery {
            records: 3,
            truncated_bytes: 0
        }
    );
    assert_eq!(db.get("c").unwrap().as_deref(), Some(&b"3"[..]));
}

#[test]
fn zero_filled_tail_is_cut_off() {
    // What a filesystem can leave after a power cut: the file size was
    // updated, the data blocks were not.
    let dir = TempDir::new().unwrap();
    let good = two_keys(dir.path());
    append_raw(dir.path(), &[0u8; 4096]);

    let db = KvStore::open(dir.path()).unwrap();
    assert_eq!(db.recovery().truncated_bytes, 4096);
    assert_eq!(
        fs::metadata(kvs::segment_path(dir.path(), 1))
            .unwrap()
            .len(),
        good
    );
}

#[test]
fn last_record_with_bad_checksum_is_cut_off() {
    let dir = TempDir::new().unwrap();
    two_keys(dir.path());
    let mut torn = encoded("c", "3");
    *torn.last_mut().unwrap() ^= 0xFF; // full length, wrong contents
    append_raw(dir.path(), &torn);

    let db = KvStore::open(dir.path()).unwrap();
    assert_eq!(db.recovery().truncated_bytes, torn.len() as u64);
    assert_eq!(db.len(), 2);
}

#[test]
fn garbage_after_a_bad_record_is_corruption_not_a_crash() {
    let dir = TempDir::new().unwrap();
    two_keys(dir.path());
    let mut bad = encoded("c", "3");
    *bad.last_mut().unwrap() ^= 0xFF;
    append_raw(dir.path(), &bad);
    append_raw(dir.path(), &encoded("d", "4")); // a crash can't write *after* a torn record

    let err = KvStore::open(dir.path()).unwrap_err();
    assert!(matches!(err, kvs::KvError::Corrupt { .. }), "{err}");
}

/// Simulate a crash at **every byte** of the log: for every possible
/// prefix, the store must open and equal the state after some prefix of
/// the operations (the last fully written one).
#[test]
fn crash_at_every_byte_recovers_a_consistent_prefix() {
    let dir = TempDir::new().unwrap();
    let db = KvStore::open(dir.path()).unwrap();
    let mut model = Model::new();
    // (log length after the op, expected contents after the op)
    let mut checkpoints = vec![(0, model.clone())];
    for i in 0..40u32 {
        let key = format!("k{}", i % 7).into_bytes();
        if i % 5 == 4 && model.contains_key(&key) {
            db.remove(key.clone()).unwrap();
            model.remove(&key);
        } else {
            let value = format!("value {i} {}", "x".repeat(i as usize)).into_bytes();
            db.set(key.clone(), value.clone()).unwrap();
            model.insert(key, value);
        }
        checkpoints.push((db.log_bytes(), model.clone()));
    }
    drop(db);
    let log = fs::read(kvs::segment_path(dir.path(), 1)).unwrap();

    for cut in 0..=log.len() as u64 {
        let crashed = TempDir::new().unwrap();
        fs::write(kvs::segment_path(crashed.path(), 1), &log[..cut as usize]).unwrap();
        let db = KvStore::open(crashed.path())
            .unwrap_or_else(|e| panic!("crash at byte {cut} made the store unopenable: {e}"));
        let (end, expected) = checkpoints
            .iter()
            .rev()
            .find(|(end, _)| *end <= cut)
            .unwrap();
        assert_eq!(contents(&db), *expected, "crash at byte {cut}");
        assert_eq!(
            db.recovery().truncated_bytes,
            cut - end,
            "crash at byte {cut}"
        );
    }
}

#[test]
fn sync_durability_round_trip() {
    let dir = TempDir::new().unwrap();
    let options = Options {
        durability: Durability::Sync,
        ..Options::default()
    };
    let db = KvStore::open_with(dir.path(), options).unwrap();
    db.set("k", "v").unwrap();
    drop(db);
    let db = KvStore::open_with(dir.path(), options).unwrap();
    assert_eq!(db.get("k").unwrap().as_deref(), Some(&b"v"[..]));
}

#[derive(Debug, Clone)]
enum Op {
    Set(u8, Vec<u8>),
    Remove(u8),
    Reopen,
    Compact,
}

fn op() -> impl Strategy<Value = Op> {
    // A small key space so overwrites and removes of existing keys are common.
    prop_oneof![
        4 => (0..8u8, prop::collection::vec(any::<u8>(), 0..32)).prop_map(|(k, v)| Op::Set(k, v)),
        2 => (0..8u8).prop_map(Op::Remove),
        1 => Just(Op::Reopen),
        1 => Just(Op::Compact),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// The store behaves exactly like a `BTreeMap`, across restarts and
    /// compactions.
    #[test]
    fn behaves_like_a_map(ops in prop::collection::vec(op(), 1..60)) {
        let dir = TempDir::new().unwrap();
        let mut db = KvStore::open(dir.path()).unwrap();
        let mut model = Model::new();
        for op in ops {
            match op {
                Op::Set(k, v) => {
                    db.set(vec![k], v.clone()).unwrap();
                    model.insert(vec![k], v);
                }
                Op::Remove(k) => {
                    let found = db.remove(vec![k]).is_ok();
                    prop_assert_eq!(found, model.remove(&vec![k]).is_some());
                }
                Op::Reopen => {
                    drop(db);
                    db = KvStore::open(dir.path()).unwrap();
                    prop_assert_eq!(db.recovery().truncated_bytes, 0);
                }
                Op::Compact => {
                    db.compact().unwrap();
                    prop_assert_eq!(db.stale_bytes(), 0);
                }
            }
            prop_assert_eq!(contents(&db), model.clone());
        }
    }
}
