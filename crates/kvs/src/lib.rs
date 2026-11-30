//! `kvs`: a log-structured key-value store, in the style of Bitcask (the
//! storage engine of the Riak database).
//!
//! ```
//! let dir = tempfile::tempdir()?;
//! let db = kvs::KvStore::open(dir.path())?;
//! db.set("language", "rust")?;
//! assert_eq!(db.get("language")?.as_deref(), Some(&b"rust"[..]));
//! drop(db);
//! let db = kvs::KvStore::open(dir.path())?; // survives a restart
//! assert_eq!(db.get("language")?.as_deref(), Some(&b"rust"[..]));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod crc;
mod engine;
mod error;
pub mod record;

pub use engine::{Durability, KvStore, Options, Recovery, segment_path};
pub use error::{KvError, Result};
