//! The storage engine: an append-only log on disk plus an in-memory index
//! (the Bitcask design).
//!
//! ```text
//!  index (HashMap, in RAM)            data.log (on disk, append-only)
//!
//!  "a" → value @ 47, len 5 ───┐        0:  set a = "hello"       (stale)
//!  "b" → value @ 31, len 3 ───┼──────► 18: set b = "xyz"
//!                             └──────► 34: set a = "world"
//!                                      52: remove c (tombstone, stale)
//! ```
//!
//! - `set`/`remove` append one record: one sequential write, never a seek.
//! - `get` is one hash lookup and **one positioned read** (`pread`).
//! - Opening the store replays the log to rebuild the index.
//! - Overwritten values and removed keys stay in the file as *stale bytes*
//!   until compaction (step 8c) reclaims them.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::error::{KvError, Result};
use crate::record::{self, DecodeError, HEADER_LEN, Record};

const LOG_NAME: &str = "data.log";

/// Where a key's current value lives in the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ValuePos {
    /// Size of the whole record, for stale-byte accounting.
    record_len: u64,
    /// Where the value bytes start, and how many.
    value_offset: u64,
    value_len: u32,
}

/// How hard a write works to be durable before `set`/`remove` return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Durability {
    /// `write(2)` only: the bytes are in the OS page cache. They survive a
    /// crash **of this process**, but not a power cut or kernel panic.
    #[default]
    Flush,
    /// Also `fdatasync(2)` after every write: survives power loss. Costs a
    /// disk round trip per write: hundreds of times slower (`examples/durability.rs`).
    Sync,
}

/// Settings for [`KvStore::open_with`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub durability: Durability,
}

/// What [`KvStore::open`] found while replaying the log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Valid records replayed.
    pub records: u64,
    /// Bytes cut off the end of the log because they were a torn write.
    pub truncated_bytes: u64,
}

/// The in-memory half: key → position of its latest value.
#[derive(Debug, Default)]
struct Index {
    map: HashMap<Vec<u8>, ValuePos>,
    /// Bytes of records that are no longer the current value of any key.
    stale_bytes: u64,
}

impl Index {
    /// Update the index for a record that is at `offset` in the log.
    fn apply(&mut self, record: &Record, offset: u64, len: u64) {
        let old = match &record.value {
            Some(value) => {
                let pos = ValuePos {
                    record_len: len,
                    value_offset: offset + HEADER_LEN + record.key.len() as u64,
                    value_len: value.len() as u32,
                };
                self.map.insert(record.key.clone(), pos)
            }
            None => {
                self.stale_bytes += len; // a tombstone is never "live" data
                self.map.remove(&record.key)
            }
        };
        if let Some(old) = old {
            self.stale_bytes += old.record_len;
        }
    }
}

/// A persistent key-value store in one directory.
#[derive(Debug)]
pub struct KvStore {
    path: PathBuf,
    /// One handle for both directions. Appends use `write_all` (`O_APPEND`
    /// puts them at the end); reads use positioned reads (`read_exact_at`),
    /// which take `&File` and don't touch the file cursor.
    file: File,
    options: Options,
    index: Index,
    /// End of the log: where the next record goes.
    write_pos: u64,
    recovery: Recovery,
    /// Set when a failed write could not be rolled back: the file and
    /// `write_pos` may disagree, so every later write is refused.
    poisoned: bool,
}

impl KvStore {
    /// Open (or create) the store in `dir` with default [`Options`].
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(dir, Options::default())
    }

    /// Open (or create) the store in `dir`, replaying the log to rebuild the
    /// index and repairing a torn tail left by a crash.
    pub fn open_with(dir: impl AsRef<Path>, options: Options) -> Result<Self> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        let path = dir.join(LOG_NAME);
        let created = !path.exists();
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;
        if created {
            // A new file's *name* lives in the directory. Without syncing
            // the directory, a power cut can lose the whole file even though
            // its contents were fsynced.
            File::open(dir)?.sync_all()?;
        }

        let mut store = Self {
            file,
            path,
            options,
            index: Index::default(),
            write_pos: 0,
            recovery: Recovery::default(),
            poisoned: false,
        };
        store.replay()?;
        Ok(store)
    }

    /// Rebuild the index by reading every record from the start.
    ///
    /// A bad record **at the end** of the log is what a crash mid-append
    /// leaves behind, so it is cut off. A bad record **followed by more
    /// data** can't come from a crash (we only ever append), so it is real
    /// corruption and an error.
    fn replay(&mut self) -> Result<()> {
        let file_len = self.file.metadata()?.len();
        let mut reader = BufReader::new(&self.file);
        reader.seek(SeekFrom::Start(0))?;
        let mut offset = 0;
        let torn = loop {
            match record::read_record(&mut reader) {
                Ok(Some(record)) => {
                    // `reader` borrows `self.file` while this mutates
                    // `self.index`: fine, they are different fields. A
                    // `&mut self` method here would not compile.
                    let len = record.encoded_len();
                    self.index.apply(&record, offset, len);
                    self.recovery.records += 1;
                    offset += len;
                }
                Ok(None) => break false,
                Err(DecodeError::Io(e)) => return Err(e.into()),
                Err(reason) => {
                    // After a checksum failure the reader sits right after
                    // the bad record.
                    let bad_record_end = reader.stream_position()?;
                    if is_torn_tail(&self.file, &reason, offset, bad_record_end, file_len)? {
                        break true;
                    }
                    return Err(KvError::Corrupt {
                        path: self.path.clone(),
                        offset,
                        reason,
                    });
                }
            }
        };
        drop(reader);

        if torn {
            self.file.set_len(offset)?;
            self.file.sync_data()?;
            self.recovery.truncated_bytes = file_len - offset;
        }
        self.write_pos = offset;
        Ok(())
    }

    fn append(&mut self, record: &Record) -> Result<()> {
        if self.poisoned {
            return Err(KvError::Poisoned);
        }
        let mut buf = Vec::with_capacity(record.encoded_len() as usize);
        record.encode(&mut buf);
        let written = (&self.file)
            .write_all(&buf)
            .and_then(|()| match self.options.durability {
                Durability::Flush => Ok(()),
                Durability::Sync => self.file.sync_data(),
            });
        if let Err(e) = written {
            // Part of the record may have reached the file. Cut it off so
            // the file matches `write_pos` again; if even that fails, stop
            // accepting writes rather than index the wrong offsets.
            if self.file.set_len(self.write_pos).is_err() {
                self.poisoned = true;
            }
            return Err(e.into());
        }
        let offset = self.write_pos;
        self.write_pos += buf.len() as u64;
        self.index.apply(record, offset, buf.len() as u64);
        Ok(())
    }

    /// Force everything written so far to stable storage, whatever the
    /// [`Durability`] setting.
    pub fn sync(&self) -> Result<()> {
        Ok(self.file.sync_data()?)
    }

    /// What opening the store found and repaired.
    pub fn recovery(&self) -> Recovery {
        self.recovery
    }

    /// Store `value` under `key`, replacing any previous value.
    pub fn set(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Result<()> {
        let (key, value) = (key.into(), value.into());
        check_sizes(&key, Some(&value))?;
        self.append(&Record {
            key,
            value: Some(value),
        })
    }

    /// The current value of `key`, if any. Takes `&self`: reads never
    /// modify the store (positioned reads don't move a file cursor).
    pub fn get(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        let Some(pos) = self.index.map.get(key.as_ref()) else {
            return Ok(None);
        };
        let mut value = vec![0u8; pos.value_len as usize];
        self.file.read_exact_at(&mut value, pos.value_offset)?;
        Ok(Some(value))
    }

    /// Remove `key`. Errors with `KeyNotFound` if it isn't present.
    pub fn remove(&mut self, key: impl Into<Vec<u8>>) -> Result<()> {
        let key = key.into();
        if !self.index.map.contains_key(&key) {
            return Err(KvError::KeyNotFound);
        }
        self.append(&Record { key, value: None })
    }

    pub fn len(&self) -> usize {
        self.index.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.map.is_empty()
    }

    /// Bytes in the log that compaction could reclaim.
    pub fn stale_bytes(&self) -> u64 {
        self.index.stale_bytes
    }

    /// Total size of the log.
    pub fn log_bytes(&self) -> u64 {
        self.write_pos
    }

    /// All keys (unordered).
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.index.map.keys().map(Vec::as_slice)
    }
}

fn check_sizes(key: &[u8], value: Option<&[u8]>) -> Result<()> {
    if key.len() > record::MAX_KEY_LEN {
        return Err(KvError::KeyTooLarge(key.len()));
    }
    if let Some(v) = value
        && v.len() > record::MAX_VALUE_LEN
    {
        return Err(KvError::ValueTooLarge(v.len()));
    }
    Ok(())
}

/// Can the bad record at `offset` be explained by a crash during an append?
///
/// - `Truncated`: the file ends inside the record. A classic torn write.
/// - `BadChecksum` on the **last** record: the file was extended but not all
///   of the new data reached the disk (the page cache writes pages in any
///   order).
/// - Only zero bytes from `offset` to the end: the filesystem grew the file
///   but the data blocks were never written. Zeros parse as a record with
///   empty key and value and a wrong checksum, possibly many times over.
fn is_torn_tail(
    file: &File,
    reason: &DecodeError,
    offset: u64,
    bad_record_end: u64,
    file_len: u64,
) -> Result<bool> {
    Ok(match reason {
        DecodeError::Truncated => true,
        DecodeError::BadChecksum if bad_record_end == file_len => true,
        _ => all_zero(file, offset, file_len)?,
    })
}

fn all_zero(file: &File, mut from: u64, to: u64) -> Result<bool> {
    let mut chunk = [0u8; 8192];
    while from < to {
        let n = chunk.len().min((to - from) as usize);
        file.read_exact_at(&mut chunk[..n], from)?;
        if chunk[..n].iter().any(|&b| b != 0) {
            return Ok(false);
        }
        from += n as u64;
    }
    Ok(true)
}
