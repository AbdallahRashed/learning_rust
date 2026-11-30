# Step 8c: `kvs` compaction and concurrency

## Goal

Two limits of 8b:

1. **The log only grows.** Overwrite one key a million times and the file
   holds a million records, 999,999 of them stale.
2. **One thread at a time.** Every method took `&mut self`, so a server
   (step 8d) couldn't serve two clients at once.

This step adds **segments + compaction** and makes `KvStore` a cheap,
cloneable, `Send + Sync` handle. All methods now take `&self`, so many
threads can use one store.

```sh
for i in $(seq 50); do cargo run -q -p kvs -- set k "value $i"; done
cargo run -q -p kvs -- stats     # log bytes: 1041, stale bytes: 1020, segments: 1
cargo run -q -p kvs -- compact   # 1041 -> 21 bytes
ls kvs-data                      # 0000000002.log  0000000003.log
```

## Segments

The single `data.log` becomes numbered **segments**. Only the newest one
(the *active* segment) receives appends. The others are sealed and
read-only.

```text
 index entry:  key → (generation, value offset, value length)

 0000000002.log   sealed: the output of the last compaction
 0000000003.log   active: appends go here
```

> **Format change:** a store written by 8a/8b (`data.log`) isn't picked
> up by 8c. A real system would migrate it on open. See the exercises.

## Compaction

`compact()` copies every **live** value into a new segment and deletes the
old ones. It runs automatically once `stale_bytes >= compaction_threshold`
(1 MiB by default), and you can call it by hand (`kvs compact`).

With the writer lock held (so the index can't change), current generation `g`:

| # | Step | If we crash right after it |
|---|------|----------------------------|
| 1 | fsync the active segment `g` | nothing changed |
| 2 | write all live values to `g+1`, fsync it | `g+1` is the newest segment and may be torn: its tail is repaired, and it only holds **copies of the latest values**, so replaying it after the old segments changes nothing |
| 3 | create the empty active segment `g+2`, fsync the directory | same contents, just an extra empty file |
| 4 | swap in the new index and segment list (under the `RwLock` write lock) | in memory only |
| 5 | delete old segments, **oldest first**, then fsync the directory | the disk holds a *suffix* of the old segments plus `g+1`, `g+2`: same contents |

Step 1 is there so that **sealed segments never have torn tails**. Recovery
can then stay strict: a torn tail is only allowed in the newest segment,
and anything wrong in a sealed segment is corruption.

### Why "oldest first" matters, as a test

`deleting_newest_first_would_resurrect_removed_keys` constructs the state a
crash would leave if deletion went the other way: segment 3 (holding the
tombstones) is gone, and segment 2 (holding the values those tombstones
cancelled) is still there. On reopen, `k0` comes back from the dead.
Deleting oldest first guarantees a tombstone is never deleted before the
record it cancels.

`crash_while_writing_the_compacted_segment` cuts the compacted segment at
**every byte**, and `crash_while_deleting_old_segments` tries every state
the oldest-first deletion can leave. All must open with exactly the
pre-compaction contents.

## Concurrency design

```text
 KvStore (Clone = Arc increment) ──► Arc<Shared>
                                      ├── writer: Mutex<Writer>    set / remove / compact: one at a time
                                      └── state:  RwLock<State>    { index, segments: BTreeMap<gen, Arc<File>> }
```

| Operation | Locks | Notes |
|-----------|-------|-------|
| `get` | `state.read()`, briefly | Copies the position and an `Arc<File>`, **drops the lock**, then does the pread |
| `set` / `remove` | `writer`, then `state.write()` briefly | Appends to the file **first**, then publishes in the index, so a reader never sees a position whose bytes aren't written yet |
| `compact` | `writer` for the whole run; `state.read()` to snapshot; `state.write()` to swap | Readers keep running during compaction; writers wait |

Rules that make this correct:

- **One lock order, `writer` → `state`.** Code never takes `writer` while
  holding `state`, so the two locks can't deadlock.
- **Check-then-act happens under one lock.** `remove` checks that the key
  exists and appends the tombstone while holding `writer`. Experiment:
  move the check before `lock_writer()` and
  `concurrent_removes_of_one_key_succeed_exactly_once` fails:

  ```text
  assertion `left == right` failed: round 0
    left: 2      ← two threads both "removed" the key
   right: 1
  ```

  **Rust didn't catch this, and it can't.** Every access is properly
  locked, so there's no data race; the bug is a *race condition* in the
  logic (TOCTOU). Rust's guarantee is "no data races", not "no race
  conditions".
- **Unlinking a file that readers still use is fine (on Unix).** A reader
  that cloned the `Arc<File>` just before compaction deleted that segment
  still reads correct data: the inode lives until its last descriptor
  closes. The `Arc` is what keeps the descriptor open, so the "last
  reader" closes it automatically. (On Windows you can't delete an open
  file by default. This is one reason the crate is Unix-only, along with
  `FileExt`.)
- **Lock poisoning maps to `KvError::Poisoned`.** If a thread panics while
  holding a lock, std marks the lock poisoned, and we refuse further use,
  the same policy as a failed write rollback.

### Compile-time thread-safety check

```rust
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<KvStore>();
};
```

Experiment: change `Arc<Shared>` to `Rc<Shared>`:

```text
error[E0277]: `Rc<Shared>` cannot be sent between threads safely
    = help: within `KvStore`, the trait `Send` is not implemented for `Rc<Shared>`
note: required by a bound in `assert_send_sync`
```

Without this assert, the error would only appear later, in a user's
`thread::spawn`. With it, the library itself fails to build.

### `thread::scope` vs `clone`

The tests show both ways to share the store:

```rust
thread::scope(|s| {                       // borrow: threads can't outlive `db`
    s.spawn(|| db.get("fixed"));
});

let db2 = db.clone();                     // own: thread::spawn needs 'static
thread::spawn(move || db2.set("k", "v"));
```

## Benchmarks (criterion)

```sh
cargo bench -p kvs        # HTML reports in target/criterion/
```

i7-11850H (8 cores / 16 threads), ext4 on NVMe, 10,000 keys of 100 bytes, all in page cache:

| Benchmark | Result |
|-----------|--------|
| `set_100b` | 2.00 µs |
| `get_100b` | 0.76 µs |
| `parallel_get/1` | 1.40 M gets/s |
| `parallel_get/2` | 1.92 M gets/s |
| `parallel_get/4` | 3.06 M gets/s |
| `parallel_get/8` | 3.66 M gets/s |

Reads scale, but well below linear. Here is how I found out why, as a
lesson in **measuring instead of guessing**:

1. **Hypothesis 1:** contention on the `Arc<File>` refcount (every reader
   of one segment increments the same counter). Experiment: pread *inside*
   the read lock, with no `Arc` clone. Result: **no change** (within ±4%).
   Wrong guess.
2. **Hypothesis 2:** the read lock itself. Experiment: keep the lock and
   the lookup, skip the pread:

   | Threads | Throughput without the syscall |
   |---------|-------------------------------|
   | 1 | 8.54 M/s |
   | 2 | 8.27 M/s |
   | 4 | 8.47 M/s |
   | 8 | 8.12 M/s |

   **Completely flat.** Taking a read lock *writes* to the lock's reader
   count, so all threads fight over one cache line, and the uncontended
   path caps total throughput at about 8 M/s however many cores you add.
   With the real ~600 ns pread in each `get`, that serialized part is a
   smaller fraction, so we get partial scaling.

A "read" lock is still a write to shared memory. C++'s
`std::shared_mutex` has the same problem. The fixes (see the exercises)
are sharding (N locks chosen by key hash), or read-mostly structures where
readers write nothing shared (RCU, `arc-swap`, left-right/`evmap`,
seqlocks).

## Rust vs C++

| Concern | C++ | Rust |
|---------|-----|------|
| Shared handle to an engine | `std::shared_ptr<Engine>`; whether the methods are thread-safe is in the comments | `#[derive(Clone)] struct KvStore { Arc<Shared> }`; thread-safety is the `Send + Sync` auto traits, checked at compile time |
| Mutation through a shared handle | `const` methods + `mutable` members + a mutex, by convention | `&self` methods + `Mutex`/`RwLock` (interior mutability). The data is *inside* the lock, so it can't be touched without the lock |
| Which data a lock protects | A comment: `// guarded by mu_` (or Clang's `GUARDED_BY` annotations) | `Mutex<Writer>`, `RwLock<State>`: the type system *is* the annotation |
| Forgetting to unlock | RAII `std::lock_guard`, as in Rust | RAII guards. Also, the guard borrows the lock, so it can't outlive it |
| Returning a reference into locked data | Compiles; dangling once unlocked | Doesn't compile: hence `keys()` returns an owned `Vec` snapshot |
| Panic/exception while locked | The mutex is unlocked by RAII; the data may be half updated and nobody knows | Lock **poisoning**: later lockers get an `Err` and must decide |
| Race conditions (TOCTOU) | Possible | **Also possible**: see the `remove` experiment. Rust prevents data races, not logic races |
| Adding a field to a public struct | Source-compatible if it has a default member initialiser | **Breaking**: every `Options { durability }` literal stopped compiling when `compaction_threshold` was added. Fixed with `..Options::default()`. Libraries use `#[non_exhaustive]` or builders to avoid this |
| Benchmarks | Google Benchmark | criterion: warm-up, statistics, comparison with the last run (`+3.07%` / "no change") |

## Exercises

1. **Shard the index.** Replace `RwLock<State>` with `[RwLock<Shard>; 16]`
   chosen by key hash. Re-run `parallel_get`. What happens to `compact`?
2. **Lock-free reads.** Use the `arc-swap` crate: readers load an
   `Arc<Index>` snapshot with no lock at all. What does a writer have to
   do now?
3. **Background compaction.** Compaction blocks writers for its whole
   duration. Write the compacted segment *without* the writer lock, then
   take it and apply the writes that happened meanwhile. (This is what
   LSM trees do with immutable memtables.)
4. **Migrate the 8b format.** On open, if `data.log` exists and no
   segments do, rename it to `0000000001.log`. Which fsyncs are needed?
5. **Hint files.** Bitcask writes a "hint file" next to each compacted
   segment (key + position, no values), so `open` doesn't have to read
   every value. Implement it.
