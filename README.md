# learning_rust

Learning Rust by building a **userspace TCP/IP stack**, step by step.

Every step is a separate commit with a detailed commit message and a doc in
[`docs/`](docs/) that explains:

- **what** was built and **why**,
- the Rust concepts it teaches,
- how the same thing would look in **C++** and what Rust does differently.

Read the history in order with `git log --reverse`, and use `git show <sha>`
to study each step's diff next to its doc.

## Roadmap

| Step | Crate | What you learn | Doc |
|------|-------|----------------|-----|
| 0 | workspace | Cargo workspaces, project layout | [00-workspace-setup](docs/00-workspace-setup.md) |
| 2a | [`rgrep`](crates/rgrep) | `clap`, `regex`, `anyhow`, traits as sinks, generics vs `dyn`, exit codes | [02a-rgrep-basics](docs/02a-rgrep-basics.md) |
| 2b | `rgrep` | `.gitignore`-aware walking, `impl Iterator` + `Box<dyn Iterator>`, peeking, colour, CLI integration tests | [02b-rgrep-recursive](docs/02b-rgrep-recursive.md) |
| 2c | `rgrep` | `rayon` data parallelism, `Sync`, ordered output, `serde` JSON, `thiserror` vs `anyhow` | [02c-rgrep-parallel-json](docs/02c-rgrep-parallel-json.md) |
| 3 | [`packet_parser`](crates/packet_parser) | Byte parsing, slices, lifetimes, `Result`, enums, error types | [03-packet-parser](docs/03-packet-parser.md) |
| 4a | [`chat_server`](crates/chat_server) | `std::net`, threads, `Arc<Mutex<_>>`, channels, `Send`/`Sync` | [04a-chat-server-threads](docs/04a-chat-server-threads.md) |
| 4b | [`chat_server_tokio`](crates/chat_server_tokio) | `async`/`await`, tokio, `select!`, broadcast channels | [04b-chat-server-tokio](docs/04b-chat-server-tokio.md) |
| 5a | [`tcp_stack`](crates/tcp_stack) | TUN devices, FFI, `unsafe`, RAII with `Drop` | [05a-tun-device](docs/05a-tun-device.md) |
| 5b | `tcp_stack` | TCP state machine, 3-way handshake, checksums, sans-IO design | [05b-tcp-handshake](docs/05b-tcp-handshake.md) |
| 5c | `tcp_stack` | Data transfer, ACKs, FIN/close, sequence-number arithmetic | [05c-tcp-data-and-close](docs/05c-tcp-data-and-close.md) |
| 5d | `tcp_stack` | Socket API (`Read`/`Write`), `Condvar`, retransmission timers | [05d-socket-api](docs/05d-socket-api.md) |
| 6a | [`rlox`](crates/rlox) | The Lox language; lexer with borrowed tokens, `Iterator`, UTF-8 handling, diagnostics | [06a-rlox-lexer](docs/06a-rlox-lexer.md) |
| 6b | `rlox` | Recursive enums + `Box`, recursive descent, error recovery, desugaring, `match` vs Visitor | [06b-rlox-parser](docs/06b-rlox-parser.md) |
| 6c | `rlox` | Tree-walking interpreter, `Rc` + `RefCell`, closures, `Result` as control flow, big stacks | [06c-rlox-tree-walker](docs/06c-rlox-tree-walker.md) |
| 6d | `rlox` | Bytecode compiler + stack VM, `#[repr(u8)]`, backpatching, differential testing (NaN bug) | [06d-rlox-bytecode-vm](docs/06d-rlox-bytecode-vm.md) |
| 6e | `rlox` | Call frames, closures via upvalues, `Rc<RefCell<_>>`, labelled loops, benchmarks vs CPython | [06e-rlox-closures-vm](docs/06e-rlox-closures-vm.md) |
| 7a | [`ministd`](crates/ministd) | `Vec` from scratch: raw allocation, `unsafe` + `// SAFETY`, `Drop`, ZSTs, `macro_rules!`, Miri | [07a-ministd-vec](docs/07a-ministd-vec.md) |
| 7b | `ministd` | `Arc`/`Weak` from scratch: atomics, memory ordering, CAS loops, `Send`/`Sync` by hand | [07b-ministd-arc](docs/07b-ministd-arc.md) |
| 7c | `ministd` | `SpinLock`, futex `Mutex`, `Condvar`: `UnsafeCell`, guards, `compile_fail` tests, benchmarks | [07c-ministd-mutex-condvar](docs/07c-ministd-mutex-condvar.md) |
| 7d | `ministd` | MPSC channels + lock-free oneshot: protocols in types, `Drop` as a signal, `MaybeUninit`, lost wake-ups | [07d-ministd-channels](docs/07d-ministd-channels.md) |
| 7e | `ministd` | Thread pool: `Box<dyn FnOnce + Send>`, panic safety, scoped jobs, HRTBs, the leakpocalypse | [07e-ministd-thread-pool](docs/07e-ministd-thread-pool.md) |
| 7f | `ministd` | Async from scratch: `Future`, `Pin` projection, hand-written `RawWakerVTable`, executor, timer reactor | [07f-ministd-async](docs/07f-ministd-async.md) |
| 7g | [`ministd_ffi`](crates/ministd_ffi) | C ABI (`extern "C"`, `cdylib`, opaque pointers, `catch_unwind`) + a C++20 program, ASan/UBSan | [07g-ministd-cpp-interop](docs/07g-ministd-cpp-interop.md) |
| 8a | [`kvs`](crates/kvs) | Log-structured KV store: binary format, `const fn` CRC table, pread, `thiserror` vs `anyhow` | [08a-kvs-log-format](docs/08a-kvs-log-format.md) |
| 8b | `kvs` | Crash recovery (torn tails vs corruption), fsync policy, crash-at-every-byte test, proptest model test, disjoint borrows | [08b-kvs-crash-recovery](docs/08b-kvs-crash-recovery.md) |
| 8c | `kvs` | Segments + crash-safe compaction, `Arc<Mutex/RwLock>` shared handle, TOCTOU, lock order, criterion benchmarks | [08c-kvs-compaction-concurrency](docs/08c-kvs-compaction-concurrency.md) |
| 8d | `kvs` | Async TCP server + client: binary framing, `spawn_blocking` (measured), graceful shutdown with `watch` + `JoinSet`, cargo features, `#[non_exhaustive]` | [08d-kvs-network-server](docs/08d-kvs-network-server.md) |

(Step 1, the Rust Book and Rustlings, is done outside this repo.)

**Start with [docs/STUDY_PLAN.md](docs/STUDY_PLAN.md)**: the recommended
learning order (by difficulty, not commit order), prerequisites, and
self-check questions for every phase.

The overall design is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), and
[docs/CONCEPTS.md](docs/CONCEPTS.md) indexes every Rust concept by the step
that teaches it.

## Quick start

```sh
cargo build                 # build every crate in the workspace
cargo test                  # run every test (no root, no network needed)
cargo clippy --all-targets  # lints
cargo fmt                   # format
```

### Check the unsafe code (Miri) and the C++ interop

```sh
rustup toolchain install nightly --component miri
cargo +nightly miri test -p ministd -p ministd_ffi   # detects UB, data races, leaks, deadlocks
crates/ministd_ffi/cpp/build_and_run.sh              # C++20 program using the Rust library, under ASan+UBSan
```

### Try the TCP stack (Linux, no sudo)

```sh
crates/tcp_stack/scripts/e2e.sh            # Linux's TCP talks to ours over tun0
LOSS=5 crates/tcp_stack/scripts/e2e.sh     # same, with 5% packet loss each way

crates/tcp_stack/scripts/netns.sh bash     # or explore by hand in a private netns:
target/debug/tcp_echo 9000 &
nc 10.0.0.2 9000
```

### Try the key-value store

```sh
cargo run -p kvs -- set lang rust && cargo run -p kvs -- get lang
cargo run -p kvs --bin kvs-server &                   # 127.0.0.1:4000
cargo run -p kvs -- --server 127.0.0.1:4000 get lang
cargo bench -p kvs                                    # criterion benchmarks
```

Each step's doc explains how to run its crate.

## Repository layout

```
crates/
  rgrep/               step 2   a grep-like CLI
  packet_parser/       step 3   zero-copy parsers + pcap_dump
  chat_server/         step 4a  threads + std::net
  chat_server_tokio/   step 4b  async + tokio
  tcp_stack/           step 5   TUN, sans-IO TCP, socket API (+ scripts/)
  rlox/                step 6   Lox interpreter: lexer, parser, tree-walker, bytecode VM
  ministd/             step 7   std from scratch: Vec, Arc, Mutex, channel, pool, async executor
  ministd_ffi/         step 7g  C ABI for ministd + a C++ program using it
  kvs/                 step 8   log-structured KV store: crash recovery, compaction, TCP server
docs/                  one doc per step + STUDY_PLAN.md, ARCHITECTURE.md, CONCEPTS.md
```
