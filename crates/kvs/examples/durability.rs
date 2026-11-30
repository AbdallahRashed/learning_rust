//! What does durability cost? Time N writes with each `Durability` policy.
//!
//! ```sh
//! cargo run --release -p kvs --example durability [DIR]
//! ```
//!
//! Run it on a real disk: on tmpfs, `fsync` is free and both rows match.

use std::time::Instant;

use kvs::{Durability, KvStore, Options};

fn main() -> kvs::Result<()> {
    let parent = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    for (durability, n) in [(Durability::Flush, 10_000), (Durability::Sync, 500)] {
        let dir = tempfile::tempdir_in(&parent)?;
        let db = KvStore::open_with(
            dir.path(),
            Options {
                durability,
                ..Options::default()
            },
        )?;
        let value = vec![b'x'; 100];
        let start = Instant::now();
        for i in 0..n {
            db.set(format!("key{i}"), value.clone())?;
        }
        let per_op = start.elapsed() / n;
        println!("{durability:?}: {n} sets, {per_op:?} per set");
    }
    Ok(())
}
