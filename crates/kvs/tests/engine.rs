//! Engine tests through the public API, on real files in temp directories.

use std::fs;

use kvs::{KvError, KvStore};
use tempfile::TempDir;

fn get(db: &KvStore, key: &str) -> Option<String> {
    db.get(key).unwrap().map(|v| String::from_utf8(v).unwrap())
}

#[test]
fn set_get_overwrite_remove() {
    let dir = TempDir::new().unwrap();
    let mut db = KvStore::open(dir.path()).unwrap();
    assert_eq!(get(&db, "a"), None);
    db.set("a", "1").unwrap();
    db.set("b", "2").unwrap();
    db.set("a", "3").unwrap();
    assert_eq!(
        (get(&db, "a"), get(&db, "b")),
        (Some("3".into()), Some("2".into()))
    );
    db.remove("b").unwrap();
    assert_eq!(get(&db, "b"), None);
    assert!(matches!(db.remove("b"), Err(KvError::KeyNotFound)));
    assert_eq!(db.len(), 1);
}

#[test]
fn data_survives_reopen_including_removals() {
    let dir = TempDir::new().unwrap();
    {
        let mut db = KvStore::open(dir.path()).unwrap();
        db.set("keep", "yes").unwrap();
        db.set("gone", "soon").unwrap();
        db.set("keep", "updated").unwrap();
        db.remove("gone").unwrap();
    }
    let db = KvStore::open(dir.path()).unwrap();
    assert_eq!(get(&db, "keep"), Some("updated".into()));
    assert_eq!(get(&db, "gone"), None, "the tombstone was replayed");
    assert_eq!(db.len(), 1);
}

#[test]
fn binary_keys_and_values() {
    let dir = TempDir::new().unwrap();
    let mut db = KvStore::open(dir.path()).unwrap();
    let key = vec![0u8, 255, 10, 13];
    let value: Vec<u8> = (0..=255).collect();
    db.set(key.clone(), value.clone()).unwrap();
    db.set(Vec::new(), Vec::new()).unwrap(); // empty key and value are fine
    drop(db);
    let db = KvStore::open(dir.path()).unwrap();
    assert_eq!(db.get(&key).unwrap(), Some(value));
    assert_eq!(db.get(b"").unwrap(), Some(Vec::new()));
}

#[test]
fn stale_bytes_are_accounted() {
    let dir = TempDir::new().unwrap();
    let mut db = KvStore::open(dir.path()).unwrap();
    db.set("k", "v1").unwrap(); // 12 + 1 + 2 = 15 bytes
    assert_eq!(db.stale_bytes(), 0);
    db.set("k", "v2").unwrap(); // the first record becomes stale
    assert_eq!(db.stale_bytes(), 15);
    db.remove("k").unwrap(); // second record + the 13-byte tombstone
    assert_eq!(db.stale_bytes(), 15 + 15 + 13);
    assert_eq!(db.log_bytes(), 43, "every byte in the log is now stale");
    drop(db);
    assert_eq!(
        KvStore::open(dir.path()).unwrap().stale_bytes(),
        43,
        "same after replay"
    );
}

#[test]
fn corruption_in_the_middle_is_reported_with_its_offset() {
    let dir = TempDir::new().unwrap();
    {
        let mut db = KvStore::open(dir.path()).unwrap();
        db.set("first", "1").unwrap(); // 12 + 5 + 1 = 18 bytes
        db.set("second", "2").unwrap();
        db.set("third", "3").unwrap(); // so the damage is not at the tail
    }
    let log = dir.path().join("data.log");
    let mut bytes = fs::read(&log).unwrap();
    bytes[18 + 13] ^= 0xFF; // a byte inside the second record's key
    fs::write(&log, bytes).unwrap();

    let err = KvStore::open(dir.path()).unwrap_err();
    assert!(matches!(err, KvError::Corrupt { offset: 18, .. }), "{err}");
    assert!(err.to_string().contains("checksum mismatch"));
}

#[test]
fn oversized_keys_are_rejected() {
    let dir = TempDir::new().unwrap();
    let mut db = KvStore::open(dir.path()).unwrap();
    let err = db.set(vec![0u8; 70_000], "v").unwrap_err();
    assert!(matches!(err, KvError::KeyTooLarge(70_000)));
    assert_eq!(db.log_bytes(), 0, "nothing was written");
}
