//! The storage engine: append-only segment files on disk plus an in-memory
//! index (the Bitcask design), safe to share between threads.
//!
//! ```text
//!  index (HashMap, in RAM)                 segments (on disk, append-only)
//!
//!  "a" → gen 3, value @ 47, len 5 ──────┐  0000000002.log  sealed, read-only
//!  "b" → gen 2, value @ 13, len 3 ──────┼─►   …
//!                                       └─► 0000000003.log  active: appends go here
//! ```
//!
//! - `set`/`remove` append one record to the active segment.
//! - `get` is one hash lookup and **one positioned read** (`pread`).
//! - Opening the store replays every segment in generation order.
//! - Overwritten values and tombstones are *stale bytes*; once there are
//!   enough of them, [`KvStore::compact`] copies the live values into a new
//!   segment and deletes the old ones.
//!
//! # Concurrency
//!
//! ```text
//!  KvStore (Clone) ──► Arc<Shared>
//!                       ├── writer: Mutex<Writer>    one writer at a time: set, remove, compact
//!                       └── state:  RwLock<State>    index + open segment files
//!                                     ▲ read lock: get (many threads at once)
//!                                     └ write lock: held only to update the index
//! ```
//!
//! Lock order is always `writer` → `state`. `get` takes only the read lock,
//! and only long enough to copy a position and an `Arc<File>`; the disk
//! read happens with no lock held.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::error::{KvError, Result};
use crate::record::{self, DecodeError, HEADER_LEN, Record};

/// Where a key's current value lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ValuePos {
    /// Which segment file.
    generation: u64,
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
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub durability: Durability,
    /// Compact automatically once this many stale bytes have accumulated.
    /// `u64::MAX` disables automatic compaction.
    pub compaction_threshold: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            durability: Durability::default(),
            compaction_threshold: 1024 * 1024,
        }
    }
}

/// What [`KvStore::open`] found while replaying the log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Valid records replayed.
    pub records: u64,
    /// Bytes cut off the end of the log because they were a torn write.
    pub truncated_bytes: u64,
}

/// Key → position of its latest value.
#[derive(Debug, Default)]
struct Index {
    map: HashMap<Vec<u8>, ValuePos>,
    /// Bytes of records that are no longer the current value of any key.
    stale_bytes: u64,
}

impl Index {
    /// Update the index for a record at `offset` in segment `generation`.
    fn apply(&mut self, record: &Record, generation: u64, offset: u64, len: u64) {
        let old = match &record.value {
            Some(value) => {
                let pos = ValuePos {
                    generation,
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

/// What readers need: protected by the `RwLock`.
#[derive(Debug, Default)]
struct State {
    index: Index,
    /// Every segment, open for positioned reads. `Arc` so a reader can keep
    /// a file alive after compaction deletes it (fine on Unix: an unlinked
    /// file lives on until its last descriptor closes).
    segments: BTreeMap<u64, Arc<File>>,
    /// Sum of all segment sizes.
    total_bytes: u64,
}

/// The append side: protected by the `Mutex`.
#[derive(Debug)]
struct Writer {
    file: Arc<File>,
    generation: u64,
    /// End of the active segment: where the next record goes.
    write_pos: u64,
    /// Set when a failed write could not be rolled back: the file and
    /// `write_pos` may disagree, so every later write is refused.
    poisoned: bool,
}

impl Writer {
    /// Append encoded record bytes; returns the offset they were written at.
    fn append(&mut self, bytes: &[u8], durability: Durability) -> Result<u64> {
        if self.poisoned {
            return Err(KvError::Poisoned);
        }
        let written = (&*self.file)
            .write_all(bytes)
            .and_then(|()| match durability {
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
        self.write_pos += bytes.len() as u64;
        Ok(offset)
    }
}

#[derive(Debug)]
struct Shared {
    dir: PathBuf,
    options: Options,
    recovery: Recovery,
    writer: Mutex<Writer>,
    state: RwLock<State>,
}

/// A persistent key-value store in one directory.
///
/// Cheap to clone: clones share the same store, and every method takes
/// `&self`, so it can be used from many threads at once.
#[derive(Debug, Clone)]
pub struct KvStore {
    shared: Arc<Shared>,
}

// Fails to compile if a future change makes the store non-thread-safe
// (for example an `Rc` or a `Cell` sneaking into `Shared`).
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<KvStore>();
};

impl KvStore {
    /// Open (or create) the store in `dir` with default [`Options`].
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(dir, Options::default())
    }

    /// Open (or create) the store in `dir`: replay every segment to rebuild
    /// the index, repairing a torn tail on the newest one.
    pub fn open_with(dir: impl AsRef<Path>, options: Options) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let mut generations = list_segments(&dir)?;
        if generations.is_empty() {
            create_segment(&dir, 1)?;
            sync_dir(&dir)?;
            generations.push(1);
        }

        let mut state = State::default();
        let mut recovery = Recovery::default();
        let active = *generations.last().expect("at least one segment");
        let mut active_len = 0;
        for &generation in &generations {
            let path = segment_path(&dir, generation);
            let is_active = generation == active;
            let file = OpenOptions::new()
                .read(true)
                .append(is_active)
                .open(&path)?;
            let len = replay_segment(
                &file,
                &path,
                generation,
                is_active,
                &mut state.index,
                &mut recovery,
            )?;
            state.total_bytes += len;
            state.segments.insert(generation, Arc::new(file));
            active_len = len;
        }

        let writer = Writer {
            file: Arc::clone(&state.segments[&active]),
            generation: active,
            write_pos: active_len,
            poisoned: false,
        };
        Ok(Self {
            shared: Arc::new(Shared {
                dir,
                options,
                recovery,
                writer: Mutex::new(writer),
                state: RwLock::new(state),
            }),
        })
    }

    /// Store `value` under `key`, replacing any previous value.
    pub fn set(&self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Result<()> {
        let (key, value) = (key.into(), value.into());
        check_sizes(&key, Some(&value))?;
        let mut writer = self.lock_writer()?;
        self.append(
            &mut writer,
            &Record {
                key,
                value: Some(value),
            },
        )
    }

    /// Remove `key`. Errors with `KeyNotFound` if it isn't present.
    pub fn remove(&self, key: impl Into<Vec<u8>>) -> Result<()> {
        let key = key.into();
        // Check and append under the writer lock: otherwise another thread
        // could remove the key between our check and our append, and we
        // would write a second, pointless tombstone (check-then-act race).
        let mut writer = self.lock_writer()?;
        if !self.read_state()?.index.map.contains_key(&key) {
            return Err(KvError::KeyNotFound);
        }
        self.append(&mut writer, &Record { key, value: None })
    }

    fn append(&self, writer: &mut Writer, record: &Record) -> Result<()> {
        let mut bytes = Vec::with_capacity(record.encoded_len() as usize);
        record.encode(&mut bytes);
        let offset = writer.append(&bytes, self.shared.options.durability)?;
        let len = bytes.len() as u64;

        // Only now does the new value become visible to readers: the index
        // never points at bytes that haven't been written yet.
        let mut state = self.write_state()?;
        state.index.apply(record, writer.generation, offset, len);
        state.total_bytes += len;
        let compact = state.index.stale_bytes >= self.shared.options.compaction_threshold;
        drop(state);

        if compact {
            self.compact_locked(writer)?;
        }
        Ok(())
    }

    /// The current value of `key`, if any.
    pub fn get(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        let (file, pos) = {
            let state = self.read_state()?;
            let Some(&pos) = state.index.map.get(key.as_ref()) else {
                return Ok(None);
            };
            (Arc::clone(&state.segments[&pos.generation]), pos)
        }; // read lock released here, before any I/O
        let mut value = vec![0u8; pos.value_len as usize];
        file.read_exact_at(&mut value, pos.value_offset)?;
        Ok(Some(value))
    }

    /// Rewrite all live values into a fresh segment and delete the old
    /// segments, reclaiming the space taken by stale records.
    ///
    /// Writers wait while this runs; readers don't.
    pub fn compact(&self) -> Result<()> {
        let mut writer = self.lock_writer()?;
        self.compact_locked(&mut writer)
    }

    /// Compaction, with the writer lock already held, so the index can't
    /// change underneath us. Crash-safe at every step:
    ///
    /// 1. fsync the active segment, so sealed segments never have torn tails
    /// 2. write every live value into segment `gen + 1`, then fsync it
    /// 3. create an empty active segment `gen + 2`
    /// 4. switch the index and the readers over
    /// 5. delete the old segments, **oldest first**
    ///
    /// A crash before 3 leaves `gen + 1` as the newest segment, possibly
    /// torn. It only holds copies of the latest values, so replaying it
    /// after the old segments changes nothing. A crash during 5 leaves a
    /// *suffix* of the old segments. That's safe because a tombstone is
    /// never deleted before the older record it cancels.
    fn compact_locked(&self, writer: &mut Writer) -> Result<()> {
        if writer.poisoned {
            return Err(KvError::Poisoned);
        }
        writer.file.sync_data()?;
        let compact_gen = writer.generation + 1;
        let active_gen = writer.generation + 2;
        let (entries, old_segments) = {
            let state = self.read_state()?;
            let entries: Vec<(Vec<u8>, ValuePos)> = state
                .index
                .map
                .iter()
                .map(|(k, p)| (k.clone(), *p))
                .collect();
            (entries, state.segments.clone())
        };

        let dir = &self.shared.dir;
        // Steps 2 and 3. A closure, so `?` can be used inside and every
        // failure goes through the one cleanup path below (stable Rust has
        // no `try` blocks).
        let prepared = (|| {
            let compacted = write_compacted(dir, compact_gen, &entries, &old_segments)?;
            let active = create_segment(dir, active_gen)?;
            sync_dir(dir)?;
            Ok((compacted, active))
        })();
        let ((compacted, index, compacted_len), active) = match prepared {
            Ok(prepared) => prepared,
            Err(e) => {
                // Nothing points at the new files yet, so removing them is
                // safe, and it lets the next compaction reuse the numbers.
                let _ = fs::remove_file(segment_path(dir, compact_gen));
                let _ = fs::remove_file(segment_path(dir, active_gen));
                return Err(e);
            }
        };
        let active = Arc::new(active);

        {
            let mut state = self.write_state()?;
            state.index = index;
            state.segments = BTreeMap::from([
                (compact_gen, Arc::new(compacted)),
                (active_gen, Arc::clone(&active)),
            ]);
            state.total_bytes = compacted_len;
        }
        *writer = Writer {
            file: active,
            generation: active_gen,
            write_pos: 0,
            poisoned: false,
        };

        // BTreeMap iterates in ascending order: oldest first. Stop at the
        // first failure so what's left is always a suffix.
        for &generation in old_segments.keys() {
            fs::remove_file(segment_path(dir, generation))?;
        }
        sync_dir(dir)?;
        Ok(())
    }

    /// Force everything written so far to stable storage, whatever the
    /// [`Durability`] setting.
    pub fn sync(&self) -> Result<()> {
        Ok(self.lock_writer()?.file.sync_data()?)
    }

    /// What opening the store found and repaired.
    pub fn recovery(&self) -> Recovery {
        self.shared.recovery
    }

    pub fn len(&self) -> usize {
        self.read_state().map_or(0, |s| s.index.map.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes in the log that compaction could reclaim.
    pub fn stale_bytes(&self) -> u64 {
        self.read_state().map_or(0, |s| s.index.stale_bytes)
    }

    /// Total size of all segments.
    pub fn log_bytes(&self) -> u64 {
        self.read_state().map_or(0, |s| s.total_bytes)
    }

    /// Number of segment files.
    pub fn segment_count(&self) -> usize {
        self.read_state().map_or(0, |s| s.segments.len())
    }

    /// All keys (unordered). A snapshot: returns owned keys, because a
    /// borrow can't outlive the read lock.
    pub fn keys(&self) -> Result<Vec<Vec<u8>>> {
        Ok(self.read_state()?.index.map.keys().cloned().collect())
    }

    // A panic while holding a lock poisons it. We treat that like a failed
    // write we couldn't undo: refuse to continue, ask for a reopen.
    fn lock_writer(&self) -> Result<MutexGuard<'_, Writer>> {
        self.shared.writer.lock().map_err(|_| KvError::Poisoned)
    }

    fn read_state(&self) -> Result<RwLockReadGuard<'_, State>> {
        self.shared.state.read().map_err(|_| KvError::Poisoned)
    }

    fn write_state(&self) -> Result<RwLockWriteGuard<'_, State>> {
        self.shared.state.write().map_err(|_| KvError::Poisoned)
    }
}

/// Step 2 of compaction: copy every live value into segment `generation`.
/// Returns the new file, an index pointing into it, and its size.
fn write_compacted(
    dir: &Path,
    generation: u64,
    entries: &[(Vec<u8>, ValuePos)],
    segments: &BTreeMap<u64, Arc<File>>,
) -> Result<(File, Index, u64)> {
    let file = create_segment(dir, generation)?;
    let mut out = BufWriter::new(&file);
    let mut index = Index::default();
    let mut offset = 0;
    let mut bytes = Vec::new();
    for (key, pos) in entries {
        let mut value = vec![0u8; pos.value_len as usize];
        segments[&pos.generation].read_exact_at(&mut value, pos.value_offset)?;
        let record = Record {
            key: key.clone(),
            value: Some(value),
        };
        bytes.clear();
        record.encode(&mut bytes);
        out.write_all(&bytes)?;
        index.apply(&record, generation, offset, bytes.len() as u64);
        offset += bytes.len() as u64;
    }
    out.flush()?;
    drop(out);
    file.sync_data()?;
    Ok((file, index, offset))
}

/// Replay one segment into `index`; returns its (possibly repaired) length.
///
/// A bad record **at the end of the newest segment** is what a crash
/// mid-append leaves behind, so it is cut off. Anything else (a bad record
/// followed by more data, or damage in a sealed segment) can't come from a
/// crash, so it's real corruption and an error.
fn replay_segment(
    file: &File,
    path: &Path,
    generation: u64,
    is_active: bool,
    index: &mut Index,
    recovery: &mut Recovery,
) -> Result<u64> {
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(0))?;
    let mut offset = 0;
    loop {
        match record::read_record(&mut reader) {
            Ok(Some(record)) => {
                let len = record.encoded_len();
                index.apply(&record, generation, offset, len);
                recovery.records += 1;
                offset += len;
            }
            Ok(None) => return Ok(offset),
            Err(DecodeError::Io(e)) => return Err(e.into()),
            Err(reason) => {
                // After a checksum failure the reader sits right after
                // the bad record.
                let bad_record_end = reader.stream_position()?;
                if is_active && is_torn_tail(file, &reason, offset, bad_record_end, file_len)? {
                    file.set_len(offset)?;
                    file.sync_data()?;
                    recovery.truncated_bytes += file_len - offset;
                    return Ok(offset);
                }
                return Err(KvError::Corrupt {
                    path: path.to_path_buf(),
                    offset,
                    reason,
                });
            }
        }
    }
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

/// Segment files are named by generation, zero-padded so `ls` sorts them.
pub fn segment_path(dir: &Path, generation: u64) -> PathBuf {
    dir.join(format!("{generation:010}.log"))
}

/// Generations of all segment files in `dir`, ascending.
fn list_segments(dir: &Path) -> Result<Vec<u64>> {
    let mut generations = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let generation = name
            .to_str()
            .and_then(|n| n.strip_suffix(".log"))
            .and_then(|n| n.parse::<u64>().ok());
        if let Some(generation) = generation {
            generations.push(generation);
        }
    }
    generations.sort_unstable();
    Ok(generations)
}

fn create_segment(dir: &Path, generation: u64) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .append(true)
        .create_new(true) // never clobber an existing segment
        .open(segment_path(dir, generation))?)
}

/// fsync a directory, making file creations and deletions in it durable.
fn sync_dir(dir: &Path) -> Result<()> {
    Ok(File::open(dir)?.sync_all()?)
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
