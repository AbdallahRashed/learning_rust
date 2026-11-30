# Step 8a: `kvs` log format and engine (`crates/kvs`)

## Goal

A **persistent** key-value store that survives restarts, using the
*Bitcask* design (the storage engine of the Riak database):

- an **append-only log file** on disk, which is the only copy of the data
- an **in-memory hash index** from key to "where the latest value lives in the file"

```sh
cargo run -q -p kvs -- set greeting hello
cargo run -q -p kvs -- get greeting      # hello
cargo run -q -p kvs -- set greeting world
cargo run -q -p kvs -- stats
# keys:        1
# log bytes:   50
# stale bytes: 25     ← the old "hello" record is still in the file
```

This is the last project in the [study plan](STUDY_PLAN.md). It covers what
the earlier ones skipped: **files and durability**. 8b adds crash
recovery, 8c adds compaction and concurrency, and 8d adds a network server.

## Architecture

```text
 index: HashMap<Vec<u8>, ValuePos> (RAM)     data.log (disk, append-only)

 "a" → value @ 47, len 5 ──────┐             0:  set a = "hello"       (stale)
 "b" → value @ 31, len 3 ──────┼───────────► 18: set b = "xyz"
                               └───────────► 34: set a = "world"
                                             52: remove c (tombstone, stale)

 set/remove: append 1 record (sequential write, no seeks)
 get:        1 hash lookup + 1 pread at a known offset
 open:       replay the whole log to rebuild the index
```

| File | Role |
|------|------|
| `src/crc.rs` | CRC-32 with a lookup table **computed at compile time** (`const fn`) |
| `src/record.rs` | Record encode/decode; `DecodeError` (Truncated / BadChecksum / BadLength) |
| `src/engine.rs` | `KvStore`: open + replay, `set`/`get`/`remove`, stale-byte accounting |
| `src/error.rs` | `KvError` (thiserror) and the `Result` alias |
| `src/bin/kvs.rs` | clap CLI: `set`, `get`, `rm`, `stats` |
| `tests/engine.rs` | Persistence, tombstones, binary data, corruption, limits |

### Record format

```text
┌───────────┬─────────────┬───────────────┬───────────┬─────────────┐
│ crc32 u32 │ key_len u32 │ value_len u32 │ key bytes │ value bytes │
└───────────┴─────────────┴───────────────┴───────────┴─────────────┘
 little-endian, 12-byte header; value_len == u32::MAX means tombstone
 the CRC covers everything after itself
```

Design decisions:

- **Length-prefixed, not delimited.** Keys and values are arbitrary bytes
  (`Vec<u8>`, not `String`), so a separator byte can't be used.
- **Explicit endianness** (`to_le_bytes`/`from_le_bytes`). The file must
  read the same on any machine. Compare with C++ `fwrite(&header, sizeof header, …)`,
  which writes host byte order **and the struct padding**.
- **The tombstone is a record.** You can't "delete" from an append-only
  file. Instead you append "c is gone", and replay applies it.
- **The checksum comes first and covers the lengths.** A flipped bit in a
  length is caught too. The test `every_single_bit_flip_is_detected` flips
  each of the 64 bits of a record in turn and checks that none is ever
  accepted.
- **Lengths are checked before allocating.** A corrupted header might say
  `key_len = 4 GiB`. `read_record` rejects anything above `MAX_KEY_LEN` or
  `MAX_VALUE_LEN` before calling `vec![0; len]`
  (`huge_length_is_rejected_before_allocating`). Treat data read from disk
  exactly like data read from the network (step 3).

### Clean EOF vs torn record

`read_record` returns:

- `Ok(None)` when the file ends exactly **between** records
- `Err(Truncated)` when it ends **inside** a record
- `Err(BadChecksum)` / `Err(BadLength)` when the bytes are present but wrong

To tell these apart, `read_exact` is not enough, because it reports "EOF"
the same way in both cases. The helper `read_full` returns how many bytes
it actually got. In 8a every decode error is fatal and is reported with its
offset (`KvError::Corrupt { path, offset, reason }`). In 8b a torn tail is
repaired instead of reported, because that is what a crash mid-write leaves
behind.

### Why `get` takes `&self`: positioned reads

`get` uses `FileExt::read_exact_at(buf, offset)`, which is the `pread(2)`
syscall. It reads at an offset **without touching the file cursor**, so it
needs only `&File`. That's why `get(&self)` is possible. In step 8c this
lets many threads read at the same time.

There's a subtle trap here: `&File` **also** implements `Read` and `Seek`,
because the OS cursor lives in the kernel and Rust can't track it. So this
compiles too:

```rust
(&self.reader).seek(SeekFrom::Start(pos))?;   // compiles with &self!
(&self.reader).read_exact(&mut buf)?;
```

With two threads, it's a **logical race** (seek A, seek B, read A reads B's
data). It isn't memory-unsafe, so the type system allows it. Rust prevents
data races on memory, not every race condition on external state. `pread`
removes the race by making seek and read a single atomic syscall.

### Stale bytes

Every overwrite makes the old record garbage, and every tombstone is
garbage from the moment it's written. `stale_bytes` tracks this exactly,
including after a replay (`stale_bytes_are_accounted`). Step 8c uses it to
decide when to compact.

## Rust vs C++

| Concern | C++ | Rust (this step) |
|---------|-----|------------------|
| Compile-time tables | `constexpr` function + `std::array`. Also, `for` loops are allowed | `const fn make_table()`. Only `while` loops (`for` needs the `Iterator` trait, which isn't const yet) |
| Compile-time tests | `static_assert(table[1] == 0x77073096)` | `const _: () = assert!(TABLE[1] == 0x7707_3096);` (see the experiment below) |
| Binary serialisation | `memcpy`/`reinterpret_cast` a packed struct: endianness, padding and strict-aliasing UB are all your problem | `u32::to_le_bytes()`. There's no way to reinterpret bytes as a struct in safe Rust |
| "Could not read" vs "file ended" | `std::istream` state bits (`eof`, `fail`, `bad`), easy to get wrong | `Result<Option<Record>, DecodeError>`: the three outcomes are three types the caller must match |
| Error types | exceptions or `std::error_code`; context (path, offset) added by hand | `thiserror` enum with fields; `#[from] io::Error` makes `?` convert automatically |
| Library vs app errors | same mechanism for both | `thiserror` (typed, matchable) in the library; `anyhow` (just print it) in the binary |
| Read-only methods | `const` member, but `mutable`/`const_cast` can sneak mutation in | `&self`. pread fits, because it needs no `&mut` |
| Binary keys | `std::string` is happy to hold bytes, and also happy to be printed as text | `Vec<u8>` vs `String`: valid UTF-8 is a type-level property |
| Many I/O handles | file descriptors leak on early return unless wrapped | `File` closes on `Drop`, including on every `?` early return |

## Experiments

**Break the compile-time CRC table.** Change the constant in the
`const _: () = assert!(...)` in `crc.rs` to `0x7707_3097`:

```text
error[E0080]: evaluation panicked: assertion failed: TABLE[1] == 0x7707_3097
  --> crates/kvs/src/crc.rs:83:19
   |
83 |     const _: () = assert!(TABLE[1] == 0x7707_3097);
   |                   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ evaluation of `crc::tests::_` failed here
```

The whole table is computed by the compiler's const evaluator (the same
engine as Miri). A wrong table is a build error, not a test failure.

**Corrupt a log by hand.**

```sh
cargo run -q -p kvs -- --dir /tmp/kv set a 1
cargo run -q -p kvs -- --dir /tmp/kv set b 2
printf '\xff' | dd of=/tmp/kv/data.log bs=1 seek=16 conv=notrunc
cargo run -q -p kvs -- --dir /tmp/kv get a
# kvs: corrupt log /tmp/kv/data.log at offset 14: checksum mismatch
```

Record `a`/`1` takes bytes 0..14 (12 header + 1 + 1), so byte 16 is in the
CRC of the second record. Notice that the **whole store** refuses to open,
even though `a` is intact. That's the safe default for now. Step 8b
decides which damage can be repaired.

## Exercises

1. Add `kvs scan PREFIX`: print every key starting with a prefix. Why is
   this slow with a `HashMap` index, and what would a `BTreeMap` change?
2. Add a 1-byte **format version** to a file header. What should `open`
   do on an unknown version?
3. Make `get` return `Result<Option<Cow<[u8]>>>` and cache small values in
   the index. What does that cost in memory?
4. Explain why `stale_bytes` counts the tombstone itself as stale.
