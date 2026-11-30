# Step 8b: `kvs` crash recovery, durability and property tests

## Goal

8a was correct **as long as nothing crashes**. This step makes `kvs`
survive the two things that happen to real storage engines:

1. **A crash in the middle of `set`.** The process is killed or the power
   fails while a record is half written. On the next start, the store must
   open, with every complete record intact.
2. **A failed write.** The disk is full, or an I/O error happens halfway
   through a record. The store must not silently put its index out of sync
   with the file.

Two professional testing techniques prove it: **crash simulation at every
byte** and **model-based property testing** (proptest).

## What a crash can leave behind

`kvs` only ever **appends**, so damage from a crash can only be at the
**end** of the log. That one observation drives the whole design:

```text
 ┌──────────┬──────────┬──────────┬────────────┐
 │ record 1 │ record 2 │ record 3 │ ???        │  ← only the tail can be torn
 └──────────┴──────────┴──────────┴────────────┘
```

| What's at the tail | How it happens | `read_record` says | Action |
|--------------------|----------------|--------------------|--------|
| A partial record | Process killed during `write(2)` | `Truncated` | cut it off |
| A full-length record with wrong bytes | The page cache writes pages in any order. The file grew, but only some pages reached the disk | `BadChecksum` on the last record | cut it off |
| Zeros | The filesystem updated the file size, but the data blocks were never written | `BadChecksum` (zeros parse as empty key/value), possibly many times | cut it off |
| A bad record **followed by valid data** | Not possible from a crash: bit rot, a bug, a human with `dd` | anything | **error**: `KvError::Corrupt { offset }` |

`is_torn_tail` in `engine.rs` encodes this table. On a torn tail, `open`
truncates the file (`set_len`), fsyncs, and reports what it did:

```rust
let db = KvStore::open(dir)?;
db.recovery()  // Recovery { records: 2, truncated_bytes: 7 }
```

Being strict about "bad data in the middle" matters. A store that skips
bad records wherever they are silently loses acknowledged writes. Refusing
to open makes the problem visible, and the operator can decide what to do.

### The trade-off we accept

If bit rot hits the **last** record of a fully synced log, we can't tell it
apart from a torn write, so we drop it silently. LevelDB and RocksDB make
the same call for their write-ahead logs (their recovery modes like
"tolerate corrupted tail records" exist because of exactly this).

## Durability: what `Ok(())` from `set` actually promises

```text
 set() ─► write(2) ─► OS page cache ─► (seconds later) ─► disk
          │                                                ▲
          └─ Durability::Flush returns here                │
          └─ Durability::Sync also calls fdatasync(2) ─────┘ and returns here
```

```text
$ cargo run --release -p kvs --example durability
Flush: 10000 sets, 1.919µs per set
Sync: 500 sets, 510.14µs per set      ← ~265x slower (ext4 on an NVMe SSD)
```

| Policy | Survives process crash (panic, kill -9, OOM) | Survives power loss / kernel panic |
|--------|:---:|:---:|
| `Flush` (default) | yes | no: the last few seconds can be lost |
| `Sync` | yes | yes |

Real databases offer this knob too: Redis `appendfsync always|everysec|no`,
PostgreSQL `synchronous_commit`. "Sync every N ms" (group commit) is the
middle ground. See the exercises.

Two less obvious fsync details are handled in `open_with`:

- **A new file needs its directory synced.** The file's name lives in the
  directory, and `fsync(file)` doesn't persist it. `open_with` syncs the
  directory after creating `data.log`.
- **After truncating a torn tail, fsync.** Otherwise a second crash could
  bring the garbage back.

### Why the BufWriter from 8a is gone: failed writes

8a had `BufWriter<File>` + `flush()` after every record. Two problems:

1. **It bought nothing.** The record was already encoded into one `Vec`
   and flushed immediately, so it was one extra copy.
2. **It was wrong on error.** If `write_all` failed halfway, part of the
   record was in the file, `BufWriter` still held the rest (and would retry
   it on the next write), and `write_pos` hadn't moved. The next record
   would land at a different offset than the index recorded.

Now `append` writes straight to the `File`. On error it truncates the file
back to `write_pos`, so the file matches the index again. If even that
fails, the store is **poisoned**: every later write returns
`KvError::Poisoned` until it is reopened, and reopening runs the normal
recovery. Look for the same pattern elsewhere: `std::sync::Mutex`
poisoning (step 7c) and PostgreSQL's reaction to a failed fsync
("fsyncgate": panic and recover from the WAL, because retrying fsync after
a failure is not safe on Linux).

## Testing

### Crash at every byte

`crash_at_every_byte_recovers_a_consistent_prefix` runs 40 operations and
records `(log length, expected contents)` after each one. Then, **for every
byte offset of the log** (~2 KB, so ~2000 crash points), it:

1. copies the first `cut` bytes into a fresh directory (the crash)
2. opens the store, which must succeed
3. checks that the contents equal the state after the last operation that
   completed before `cut`, and that `truncated_bytes == cut - that_end`

This is a cheap version of how real storage engines are tested
(FoundationDB's simulation, ALICE, CrashMonkey). Here is what it reports
when tail recovery is disabled (8a's behaviour):

```text
crash at byte 1 made the store unopenable: corrupt log …/data.log at offset 0:
record truncated: the file ends inside it
```

### Property-based testing: the store vs a `BTreeMap`

```rust
enum Op { Set(u8, Vec<u8>), Remove(u8), Reopen }

proptest! {
    fn behaves_like_a_map(ops in prop::collection::vec(op(), 1..60)) {
        // apply each op to the store AND to a BTreeMap, compare after each
    }
}
```

proptest generates 64 random sequences of up to 60 operations (with only 8
distinct keys, so overwrites and removes of existing keys are common). When
a sequence fails, proptest **shrinks** it to a minimal failing case.

Experiment: make `replay` skip tombstones (keep only the
`record.value.is_some()` branch). proptest reports:

```text
Test failed: assertion failed: `(left == right)`
  left: `{[6]: []}`,
 right: `{}`
minimal failing input: ops = [
    Set(6, []),
    Remove(6),
    Reopen,
]
```

That is the bug in three steps: a removed key comes back after a restart.
You don't write that test case; proptest finds it. proptest also writes the
failing seed to `tests/recovery.proptest-regressions` so the case is re-run
first next time. **Commit that file** for real bugs. (I deleted it here,
because the bug was injected on purpose.)

## The borrow checker lesson: disjoint fields

`replay` reads through a `BufReader` that **borrows `self.file`**, while
updating the index for each record. The first version called a `&mut self`
method in the loop:

```text
error[E0502]: cannot borrow `*self` as mutable because it is also borrowed as immutable
162 |         let mut reader = BufReader::new(&self.file);
    |                                         ---------- immutable borrow occurs here
172 |                     self.apply_record(&record, offset, len);
    |                     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ mutable borrow occurs here
```

A `&mut self` method borrows **all** of `self`, and the compiler doesn't
look inside the method body to see that it only touches the index. Two
fixes:

- **Bad:** collect all records into a `Vec` first, drop the reader, then
  apply them. It compiles, but it holds **the entire database in RAM**
  while opening. (My first draft did this.)
- **Good:** move the index into its own struct (`Index { map,
  stale_bytes }`) with its own `apply(&mut self)`. Now the loop borrows
  `self.file` (shared) and `self.index` (mutable), which are **disjoint
  fields**. Rust allows that within one function body.

"Split the struct so the borrows are disjoint" is one of the most common
Rust refactors. It usually improves the design too: `Index` is now a
self-contained unit that 8c can put behind its own lock.

## Rust vs C++

| Concern | C++ | Rust |
|---------|-----|------|
| Reading while mutating another member | Always compiles. Whether it's safe depends on whether the read aliases the mutation (iterator invalidation) | Must prove disjointness: separate fields work, `&mut self` methods don't. This pushes you to split structs |
| "Close enough" error handling | `fwrite` returns a short count; ignoring it is easy and common | `write_all` returns `Result`, and `#[must_use]` warns if you drop it. The rollback path is visible in the code |
| Buffered writer on error | `std::ofstream` sets `badbit`; what's left in the buffer is rarely considered | `BufWriter` keeps unwritten bytes and retries them on the next write, which is exactly wrong for us. Removed instead of worked around |
| Poisoning | Manual flag, easy to forget a check | Same manual flag here (`poisoned`), but modelled on `Mutex` poisoning, which std does for you |
| Property testing | RapidCheck, fuzzers (libFuzzer) | proptest/quickcheck: `Strategy` combinators + automatic shrinking; `cargo fuzz` for libFuzzer |
| Test isolation | hand-rolled temp dirs, cleanup in `TearDown` | `TempDir` deletes itself on `Drop`, even when the test panics |

## Exercises

1. **Group commit.** Add `Durability::Periodic(Duration)`: fsync at most
   every N ms. Which writes can be lost now? Measure throughput.
2. **Inject write failures.** Wrap `File` behind a trait `LogFile` with a
   test implementation that fails after N bytes. Test that a failed `set`
   leaves the store usable and the file the same length as before.
3. Make `open` **read-only** when it finds mid-log corruption (`open_read_only`)
   so data before the damage can be rescued.
4. Why is `Remove` of a missing key a no-op on disk? What would happen to
   `crash_at_every_byte` if it wrote a tombstone anyway?
