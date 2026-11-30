# Study plan

A path through this repository for a C++ developer learning Rust. The
order below is **not** the commit order: it's sorted by difficulty, so each
phase only needs concepts from the phases before it.

**Time:** ~14 weeks at 8–10 hours/week (faster if you skip the exercises,
but don't: the exercises are where the learning happens).

## How to study one step

For every step in the plan:

1. **Read the prerequisites** listed for the phase (free online books).
2. **Read the step's doc** in `docs/` (the "why", the concepts, the C++ comparison).
3. **Read the code in the commit**: `git show <sha> --stat`, then the diff,
   file by file. For a step that changes earlier code (5b→5c→5d, 6d→6e), the
   diff *is* the lesson.
4. **Run it**: tests, examples, the experiments described in the doc
   (break the code the way the doc did and watch the test or Miri catch it).
5. **Rebuild it from memory** for at least one module per phase: check out
   the commit before the step (`git switch -c practice <sha>~1`), delete the
   file, and rewrite it using only the doc. Compare with the original.
6. **Do 1–2 exercises** from the end of the doc.
7. **Answer the self-check questions** below without looking. If you can't,
   reread that part.

Find commits with `git log --oneline --reverse`; each message begins with
`Step Na:`. [CONCEPTS.md](CONCEPTS.md) maps every concept to the step that
teaches it.

---

## Phase 0: Rust basics (before this repo), ~2 weeks

**Read:** *The Rust Programming Language* ("the Book"), chapters 1–10, 13
(closures, iterators), 15 (smart pointers), 16 (concurrency).
**Practice:** [Rustlings](https://github.com/rust-lang/rustlings) to the end.
**Then:** [00 workspace setup](00-workspace-setup.md) (Cargo, workspaces, lints).

**Self-check:** Why does `let b = a;` make `a` unusable for a `String` but
not an `i32`? What's the difference between `&T`, `&mut T` and `T` as a
function parameter? When do you need an explicit lifetime annotation?

---

## Phase 1: Ecosystem and traits: `rgrep` (steps 2a–2c), ~1 week

| Step | Focus | Key code |
|------|-------|----------|
| [2a](02a-rgrep-basics.md) | `clap`, `regex`, `anyhow`; the `Sink` trait + blanket impl; generics vs `dyn`; exit codes | `rgrep/src/lib.rs` (`search`) |
| [2b](02b-rgrep-recursive.md) | `impl Iterator` + `Box<dyn Iterator>`; `BufRead::fill_buf`; builders; CLI tests | `targets()` in `main.rs` |
| [2c](02c-rgrep-parallel-json.md) | `rayon`, `Sync`, ordered parallel output; `serde`; `thiserror` vs `anyhow` | `searcher.rs`, `search_batch` |

**Prerequisites:** Book ch. 9 (errors), 10 (traits), 17 (trait objects).
**Rebuild:** `search()` and the `Sink` trait.
**Self-check:** Why does `search` take `R: BufRead + ?Sized`? Why is
`Box<dyn BufRead>` used for opening inputs but generics for the hot loop?
Why does `par_iter().map().collect()` keep the order? When do you choose
`thiserror` and when `anyhow`?

---

## Phase 2: Bytes, lifetimes, zero-copy: `packet_parser` (step 3), ~1 week

| Step | Focus |
|------|-------|
| [3](03-packet-parser.md) | `&'a [u8]` views, "parse, don't validate", enums + `From`, `Result`/`?`, implementing `Iterator`, endianness, unit/integration/doc tests |

**Prerequisites:** Book ch. 10.3 (lifetimes), 11 (testing).
**Rebuild:** `Ipv4Packet::parse` and the TCP options iterator.
**Self-check:** Why does `payload()` return `&'a [u8]` and not `&[u8]`?
What C++ bug does that lifetime prevent? Why is `checksum_ok()` not part of
`parse()`?

---

## Phase 3: Enums, `Box`, `Rc`/`RefCell`: `rlox` (steps 6a–6e), ~2.5 weeks

The best phase for core Rust idioms, all single-threaded.

| Step | Focus |
|------|-------|
| [6a](06a-rlox-lexer.md) | lexer as an `Iterator`, borrowed tokens, UTF-8 safety, diagnostics |
| [6b](06b-rlox-parser.md) | recursive enums + `Box`, recursive descent, error recovery, `match` vs Visitor |
| [6c](06c-rlox-tree-walker.md) | `Rc` + `RefCell`, closures, persistent environments, `Result` as control flow, cycles leak |
| [6d](06d-rlox-bytecode-vm.md) | `#[repr(u8)]`, bytecode, backpatching, differential testing (the NaN bug) |
| [6e](06e-rlox-closures-vm.md) | call frames, upvalues, labelled loops, the borrow checker shaping the dispatch loop, benchmarks |

**Prerequisites:** Book ch. 6 (enums), 15 (`Box`, `Rc`, `RefCell`);
*Crafting Interpreters* (free online) part II for 6a–6c, part III ch. 14–25
for 6d–6e. Read each book chapter *before* the matching step.
**Rebuild:** the parser's `binary_level`, and the VM's `close_upvalues`.
**Self-check:** Why can't `ExprKind::Binary` hold `Expr` directly? How do
persistent environments avoid the resolver pass? Why does `a <= b` need
its own opcode? Why does the VM reload `chunk` and `ip` in the outer
`'frames` loop? Why did the REPL bug in 6e only show up after a runtime error?

---

## Phase 4: Concurrency as a user: chat servers (steps 4a, 4b), ~1 week

| Step | Focus |
|------|-------|
| [4a](04a-chat-server-threads.md) | threads, `move`, `Send`/`Sync`, `Arc<Mutex<T>>`, channels, poisoning, RAII membership |
| [4b](04b-chat-server-tokio.md) | `async`/`await`, tokio, `select!` + cancel safety, codecs/framing, graceful shutdown |

**Prerequisites:** Book ch. 16; the tokio tutorial (tokio.rs/tokio/tutorial).
**Rebuild:** 4a's `Room` + `Membership`.
**Self-check:** Why does replacing `Arc` with `Rc` fail to compile? Why
was the "joined" message sent after inserting? What makes a future
cancel-safe? Why did an overlong line cause a TCP RST in 4b's first version?

---

## Phase 5: Systems programming: the TCP stack (steps 5a–5d), ~2.5 weeks

| Step | Focus |
|------|-------|
| [5a](05a-tun-device.md) | FFI with `libc`, `unsafe` + `// SAFETY:`, safe wrappers, TUN devices, network namespaces |
| [5b](05b-tcp-handshake.md) | sans-IO design, `Seq` newtype without `Ord`, enums as states, deriving transmissions from state |
| [5c](05c-tcp-data-and-close.md) | windows, ACKs, FIN states, `VecDeque`, non-blocking `io::Result` semantics, flow control |
| [5d](05d-socket-api.md) | `Mutex` + `Condvar` socket API, timers as inputs, RTO/backoff, the lost-wake-up bug, loss tests |

**Prerequisites:** RFC 9293 sections 3.3–3.10 (TCP); *Beej's Guide to Network
Programming* if sockets are new to you. Watch with
`tcpdump -i tun0 -n` inside `scripts/netns.sh`.
**Rebuild:** `Connection::on_segment` for the ESTABLISHED state (5c), then
compare.
**Self-check:** Why is the state machine sans-IO, and what did that buy the
tests? Why does go-back-N need `snd.max`? Why must the shutdown flag be set
while holding the mutex? What is the RTO after three consecutive timeouts
starting from 200 ms?

---

## Phase 6: Under the hood: `ministd` (steps 7a–7g), ~3 weeks

The hardest phase: `unsafe`, atomics and async internals. Run Miri constantly.

| Step | Focus | Read alongside |
|------|-------|----------------|
| [7a](07a-ministd-vec.md) | raw allocation, `ptr::write`, `Drop`, ZSTs, `macro_rules!`, Miri | *Rustonomicon*: "Implementing Vec" |
| [7b](07b-ministd-arc.md) | atomics, Release/Acquire, CAS loops, manual `Send`/`Sync` | *Rust Atomics and Locks* (free online) ch. 1–3, 6 |
| [7c](07c-ministd-mutex-condvar.md) | `UnsafeCell`, futexes, guards, the guard-`Sync` bug, `compile_fail` tests | *Atomics and Locks* ch. 4, 8, 9 |
| [7d](07d-ministd-channels.md) | channels, `MaybeUninit`, wake-up strategies, deadlock found by Miri | *Atomics and Locks* ch. 5 |
| [7e](07e-ministd-thread-pool.md) | `Box<dyn FnOnce + Send>`, `catch_unwind`, scoped jobs, HRTBs, the leakpocalypse | `std::thread::scope` docs |
| [7f](07f-ministd-async.md) | `Future`, `Pin`, pin projection, `RawWakerVTable`, executors, reactors | *Asynchronous Programming in Rust* (rust-lang.github.io/async-book) |
| [7g](07g-ministd-cpp-interop.md) | `extern "C"`, `cdylib`, opaque handles, panics/exceptions at the boundary, ASan | *Rustonomicon*: FFI |

**Rebuild:** `MyArc` (then run `last_owner_on_another_thread` under Miri),
and the futex `Mutex`.
**Self-check:** Why `ptr::write` instead of `*p = v`? Why is a `Relaxed`
`fetch_add` fine in `clone` but not a `Relaxed` `fetch_sub` in `drop`? Why
must `MutexGuard<T>: Sync` require `T: Sync`? Why does `notify_one` on the
full→not-full transition deadlock? Why can't soundness rely on `Drop`?
What does `Pin` guarantee, and why does `Sleep` not care?

---

## Phase 7: Storage and durability: `kvs` (steps 8a–8d), ~1.5 weeks

The capstone. It reuses almost everything from earlier phases (binary
formats from 3, error types from 2, locks from 4/7, tokio from 4b) and adds
what they skipped: **files, crash safety, and professional testing
techniques**.

| Step | Focus | Builds on |
|------|-------|-----------|
| [8a](08a-kvs-log-format.md) | binary record format, `const fn` CRC table, `Result<Option<T>>`, `pread`, `thiserror` + `anyhow` | 3 (parsing untrusted bytes), 2a (errors) |
| [8b](08b-kvs-crash-recovery.md) | torn tails vs corruption, `fsync` policy, rollback + poisoning, crash-at-every-byte test, proptest, disjoint borrows | 7c (poisoning), 6c (differential testing) |
| [8c](08c-kvs-compaction-concurrency.md) | segments, crash-safe compaction, `Arc<Shared>` handle with `Mutex` + `RwLock`, lock order, TOCTOU, criterion, measuring contention | 4a, 7b, 7c |
| [8d](08d-kvs-network-server.md) | async server + client, hand-written framing, `spawn_blocking` (measured), `watch` + `JoinSet` shutdown, cargo features, `#[non_exhaustive]` | 4b, 7f |

**Prerequisites:** the Bitcask paper (6 pages, "Bitcask: A Log-Structured
Hash Table for Fast Key/Value Data"); `std::fs::File`, `std::io::{Read,
Write, Seek}`, `std::os::unix::fs::FileExt` docs; *Designing Data-Intensive
Applications* ch. 3 (storage engines) if you want the bigger picture.
**Rebuild:** `replay_segment` + `is_torn_tail` (8b/8c), then run
`crash_at_every_byte_recovers_a_consistent_prefix`; and `compact_locked`,
then run the `compaction` tests.
**Self-check:** Why is a bad record at the end of the log repaired but one
in the middle reported? What does `Ok(())` from `set` promise under each
`Durability`? Why must the directory be fsynced after creating a file? Why
must old segments be deleted oldest first? Which race in `remove` can Rust
not catch, and why? Why don't read locks scale? What happened to `get`
latency when the engine ran on the runtime thread instead of
`spawn_blocking`?

---

## Suggested 14-week calendar

| Week | Work |
|------|------|
| 1–2 | Phase 0 (Book + Rustlings), step 0 |
| 3 | Phase 1: rgrep |
| 4 | Phase 2: packet parser |
| 5–7 | Phase 3: rlox (with *Crafting Interpreters*) |
| 8 | Phase 4: chat servers |
| 9–10 | Phase 5: TCP stack |
| 11–13 | Phase 6: ministd (with *Rust Atomics and Locks*) |
| 14 | Phase 7: kvs |

## After this repo

Topics this repo doesn't cover, in suggested order:

1. **Procedural macros**: write a `#[derive(...)]` (the `syn` + `quote` crates).
2. **`no_std` and embedded**: the Embedded Rust Book, on a microcontroller board.
3. **WebAssembly**: compile `rlox` to WASM with `wasm-bindgen` and run it in a browser.
4. **Contributing**: pick a "good first issue" in a crate you used here
   (clap, regex, tokio, rayon).
