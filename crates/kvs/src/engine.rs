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
use std::io::{BufReader, BufWriter, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::error::{KvError, Result};
use crate::record::{self, HEADER_LEN, Record};

const LOG_NAME: &str = "data.log";

/// Where a key's current value lives in the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ValuePos {
    /// Start of the whole record (for stale-byte accounting).
    record_offset: u64,
    record_len: u64,
    /// Where the value bytes start, and how many.
    value_offset: u64,
    value_len: u32,
}

/// A persistent key-value store in one directory.
#[derive(Debug)]
pub struct KvStore {
    path: PathBuf,
    /// Appends go through a buffer; `flush` after each operation makes them
    /// visible to `reader` (but not yet durable: see step 8b).
    writer: BufWriter<File>,
    /// A second handle, used only with positioned reads (`read_exact_at`),
    /// which take `&self` and don't touch the file cursor.
    reader: File,
    index: HashMap<Vec<u8>, ValuePos>,
    /// End of the log: where the next record goes.
    write_pos: u64,
    /// Bytes of records that are no longer the current value of any key.
    stale_bytes: u64,
}

impl KvStore {
    /// Open (or create) the store in `dir`, replaying the log to rebuild the
    /// index.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        let path = dir.join(LOG_NAME);
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;

        let mut store = Self {
            reader: file.try_clone()?,
            writer: BufWriter::new(file.try_clone()?),
            path,
            index: HashMap::new(),
            write_pos: 0,
            stale_bytes: 0,
        };
        file.seek(SeekFrom::Start(0))?;
        store.replay(BufReader::new(file))?;
        Ok(store)
    }

    /// Rebuild the index by reading every record from the start.
    fn replay(&mut self, mut reader: BufReader<File>) -> Result<()> {
        let mut offset = 0;
        loop {
            let record = match record::read_record(&mut reader) {
                Ok(Some(record)) => record,
                Ok(None) => break,
                Err(reason) => {
                    return Err(KvError::Corrupt {
                        path: self.path.clone(),
                        offset,
                        reason,
                    });
                }
            };
            let len = record.encoded_len();
            self.apply(&record, offset, len);
            offset += len;
        }
        self.write_pos = offset;
        Ok(())
    }

    /// Update the index for a record that is at `offset` in the log.
    fn apply(&mut self, record: &Record, offset: u64, len: u64) {
        let old = match &record.value {
            Some(value) => {
                let pos = ValuePos {
                    record_offset: offset,
                    record_len: len,
                    value_offset: offset + HEADER_LEN + record.key.len() as u64,
                    value_len: value.len() as u32,
                };
                self.index.insert(record.key.clone(), pos)
            }
            None => {
                self.stale_bytes += len; // a tombstone is never "live" data
                self.index.remove(&record.key)
            }
        };
        if let Some(old) = old {
            self.stale_bytes += old.record_len;
        }
    }

    fn append(&mut self, record: &Record) -> Result<()> {
        let mut buf = Vec::with_capacity(record.encoded_len() as usize);
        record.encode(&mut buf);
        self.writer.write_all(&buf)?;
        self.writer.flush()?;
        let offset = self.write_pos;
        self.write_pos += buf.len() as u64;
        self.apply(record, offset, buf.len() as u64);
        Ok(())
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
        let Some(pos) = self.index.get(key.as_ref()) else {
            return Ok(None);
        };
        let mut value = vec![0u8; pos.value_len as usize];
        self.reader.read_exact_at(&mut value, pos.value_offset)?;
        Ok(Some(value))
    }

    /// Remove `key`. Errors with `KeyNotFound` if it isn't present.
    pub fn remove(&mut self, key: impl Into<Vec<u8>>) -> Result<()> {
        let key = key.into();
        if !self.index.contains_key(&key) {
            return Err(KvError::KeyNotFound);
        }
        self.append(&Record { key, value: None })
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Bytes in the log that compaction could reclaim.
    pub fn stale_bytes(&self) -> u64 {
        self.stale_bytes
    }

    /// Total size of the log.
    pub fn log_bytes(&self) -> u64 {
        self.write_pos
    }

    /// All keys (unordered).
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.index.keys().map(Vec::as_slice)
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
