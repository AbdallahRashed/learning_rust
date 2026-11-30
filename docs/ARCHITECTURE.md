# Architecture

This document describes everything built in this repo. Each step's own
doc in this folder goes into detail, and [CONCEPTS.md](CONCEPTS.md) maps
every Rust concept to the step that teaches it, and
[STUDY_PLAN.md](STUDY_PLAN.md) gives the order to learn them in. There
are five independent projects:

1. **Networking (steps 3–5):** packet parsing → TCP applications → our own
   TCP stack.
2. **`rgrep` (step 2):** a parallel, gitignore-aware grep.
3. **`rlox` (step 6):** a Lox interpreter with two back ends.
4. **`ministd` (step 7):** std's core types rebuilt from scratch, then
   called from C++.
5. **`kvs` (step 8):** a crash-safe, concurrent, networked key-value
   store.

## 1. Networking: the big picture

```
                    ┌───────────── network namespace (scripts/netns.sh) ─────────────┐
                    │                                                                 │
   nc / python ───► │  kernel TCP (client) ─► route 10.0.0.0/24 ─► tun0 (10.0.0.1)   │
                    │                                                │ ▲              │
                    └────────────────────────────────────────────────┼─┼──────────────┘
                                         one IPv4 packet per read()  │ │ per write()
                    ┌────────────────────────────────────────────────▼─┴──────────────┐
                    │  tcp_stack (our process, plays 10.0.0.2)                        │
                    │                                                                  │
                    │   iface.rs   Interface / TcpListener / TcpStream (Read + Write)  │
                    │              packet thread + Mutex<Inner> + Condvar               │
                    │      │ on_segment / poll_transmit / on_timeout (now: Instant)    │
                    │   tcp.rs     sans-IO state machine: handshake, data, close,      │
                    │              windows, RTO + backoff, TIME-WAIT                    │
                    │   seq.rs     wrap-around sequence numbers (no Ord on purpose)     │
                    │   wire.rs    Segment → IPv4 + TCP bytes with checksums            │
                    │   tun.rs     /dev/net/tun: ioctl + poll  (the only unsafe code)   │
                    └───────────────────────────────┬──────────────────────────────────┘
                                                    │ parses incoming packets with
                    ┌───────────────────────────────▼──────────────────────────────────┐
                    │  packet_parser (step 3): zero-copy views over &[u8]              │
                    │  pcap · ethernet · ipv4 · tcp (+ options iterator) · udp ·       │
                    │  checksum                                                         │
                    └───────────────────────────────────────────────────────────────────┘

   chat_server (4a, std threads) and chat_server_tokio (4b, async) are TCP
   *applications* on the kernel's TCP via std::net / tokio::net.
   tcp_echo (5d) has the same shape as 4a, but runs on our TCP.
```

## 2. `rgrep`

```text
main.rs: clap Args ─► targets() (lazy: stdin | file | ignore::Walk of a dir)
                         │ batches of 256
                         ▼
          rayon par_iter: Searcher::search_target(target, &mut Vec<u8>)   ← Searcher: Sync
                         │   open → looks_binary (peek) → search(reader, &Regex, opts, &mut Sink)
                         │   Sink = LinePrinter | JsonPrinter | counting/early-stop closures
                         ▼
          write buffers in input order → stdout (BufWriter, locked once)
```

## 3. `rlox`

```text
                                         ┌─► tree.rs: Interpreter (walks the AST;
source ─► lexer.rs ─► parser.rs ─► ast.rs │     persistent Rc<Binding> environments)
          tokens borrow  recursive  enums  │
          the source     descent    + Box  └─► vm/compiler.rs ─► vm/chunk.rs (bytecode)
                                                   locals → slots,      │
                                                   upvalue chains       ▼
                                               vm/mod.rs: Vm (stack + CallFrames,
                                                   open/closed upvalues)

tests/programs/*.lox (with // expect: comments) run on BOTH engines: differential testing
```

## 4. `ministd`: each layer built on the one below

```text
 C++20 program (cpp/main.cpp) ──C ABI──► ministd_ffi (7g): opaque handles, catch_unwind
                                              │
 task (7f): block_on, Executor, sleep, join ──┤  Waker vtable over MyArc; timer reactor thread
 pool (7e): ThreadPool, scope ────────────────┤  workers share MyArc<Mutex<Receiver<Job>>>
 channel / oneshot (7d) ──────────────────────┤  MyArc<Mutex<State>> + Condvars; oneshot is lock-free
 sync (7c): SpinLock, Mutex, Condvar ─────────┤  AtomicU32 + futex(2) via libc
 arc (7b): MyArc, MyWeak ─────────────────────┤  AtomicUsize counters, Release/Acquire
 vec (7a): MyVec, myvec! ─────────────────────┘  std::alloc + raw pointers
```

Every `unsafe` block has a `// SAFETY:` comment, and the whole crate runs
under Miri (`cargo +nightly miri test -p ministd -p ministd_ffi`).

## 5. `kvs`: a storage engine, bottom to top

```text
 kvs --server ADDR / KvClient ──TCP──► kvs-server (8d): tokio accept loop, task per connection,
                                         │             length-prefixed frames, watch + JoinSet shutdown
                                         │ spawn_blocking
                                         ▼
 kvs --dir DIR (CLI) ───────────────► KvStore (8c): Clone + Send + Sync handle = Arc<Shared>
                                         ├── Mutex<Writer>   active segment, write_pos   (set/remove/compact)
                                         └── RwLock<State>   index: key → (gen, offset, len),
                                                             segments: gen → Arc<File>  (get: pread, no lock held)
                                         │
 on disk ────────────────────────────► 0000000002.log  0000000003.log …   append-only segments (8c)
                                         record = crc32 | key_len | value_len | key | value  (8a)
                                         open: replay all, repair a torn tail of the newest (8b)
                                         compact: live values → gen+1, new active gen+2, delete oldest first (8c)
```

## Crates

| Crate | Kind | Depends on | Role |
|-------|------|-----------|------|
| `rgrep` | lib + bin | clap, regex, anyhow, ignore, rayon, serde(+json), thiserror | Parallel grep with JSON output |
| `packet_parser` | lib + bin `pcap_dump` | – | Parse Ethernet/IPv4/TCP/UDP, read pcap files, Internet checksum |
| `chat_server` | lib + bin | – | Multithreaded TCP chat (std only) |
| `chat_server_tokio` | lib + bin | tokio, tokio-util, futures, bytes | Async TCP chat, graceful shutdown |
| `tcp_stack` | lib + bins `tun_dump`, `tcp_echo` | packet_parser, libc | TCP over a TUN device |
| `rlox` | lib + bin | clap, anyhow (CLI only) | Lox: lexer, parser, tree-walker, bytecode VM |
| `ministd` | lib + examples | libc | Vec, Arc, Mutex/Condvar, channels, thread pool, async executor |
| `ministd_ffi` | cdylib + rlib | ministd | C ABI + header + C++ client |
| `kvs` | lib + bins `kvs`, `kvs-server` | thiserror; anyhow + clap (bins); tokio (feature `network`, default) | Log-structured KV store, crash recovery, compaction, TCP server |

## How a byte travels through our TCP stack (step 5d)

```text
 client write("hi")
   → kernel TCP segment → tun0 → packet thread: tun.wait_readable → tun.recv
   → Ipv4Packet::parse → TcpSegment::parse → checksum_ok
   → conns[quad].on_segment(seg, now)      (data appended to `incoming`, needs_ack)
   → poll_transmit(now) → build_packet → tun.send     (our ACK)
   → Condvar::notify_all
 app thread blocked in stream.read()
   → wakes, Connection::read → "hi"
 app thread stream.write("hi")
   → Connection::write (into `outgoing`) → poll_transmit → tun.send   (data, timer armed)
 client's ACK → on_segment → outgoing drained, RTT sample, timer stopped
```

## Design principles

1. **Parse, don't validate.** Parsers return typed views (e.g.
   `TcpSegment<'a>`) that are valid by construction, instead of checking
   bytes and passing the raw buffer along.
2. **Zero-copy.** Views borrow the input (`&'a [u8]`). The borrow checker
   guarantees that a view cannot outlive its buffer, which C++
   `std::span`/`string_view` cannot check.
3. **Sans-IO protocol core.** `tcp::Connection` takes segments, app calls
   and the current time as inputs, and returns segments and events. It
   never touches a file descriptor, the clock, or a random number
   generator. Its 25 unit tests run in microseconds, without root, and
   include minutes of simulated retransmission backoff.
4. **Unsafe only at the edges.** Four small `unsafe` blocks, all in
   `tun.rs` (zeroed C struct, `ioctl`, `CStr`, `poll`), each with a
   `// SAFETY:` comment, behind a safe API.
5. **Types carry the rules.** `Seq` has no `<`; `State` matches are
   exhaustive; `Mutex<T>` owns its data; `Owner` makes socket lifetimes
   explicit; errors are `io::Result` with non-blocking-socket semantics.
6. **Library + thin binary.** Every crate keeps its logic in `lib.rs`
   (unit-testable, reusable) and keeps `main.rs` to argument parsing and
   exit codes. Libraries return precise error types (`thiserror`, hand-written
   enums); binaries use `anyhow` for context.
7. **Two implementations, one test suite.** `rlox`'s tree-walker and VM
   run the same `.lox` programs, so each checks the other (this found the
   NaN `<=` bug in 6d).

## Testing strategy

| Level | Where | Needs |
|-------|-------|-------|
| Unit | `#[cfg(test)]` in every module | nothing |
| Doc tests | examples in `///` comments | nothing |
| Integration | `crates/*/tests/` (real pcap capture, real sockets on 127.0.0.1, the `rgrep` binary on temp dirs) | nothing |
| Differential | `crates/rlox/tests/programs.rs`: every `.lox` program on both engines | nothing |
| UB / race / leak detection | `cargo +nightly miri test -p ministd -p ministd_ffi` | nightly + Miri |
| Compile-time guarantees | `compile_fail` doctests (e.g. `MutexGuard<Cell<_>>` must not be `Sync`) | nothing |
| Cross-language | `crates/ministd_ffi/cpp/build_and_run.sh` (C++ under ASan + UBSan) | g++ |
| Property-based (model) | `crates/kvs/tests/recovery.rs`: random op sequences vs a `BTreeMap`, shrunk on failure | nothing |
| Crash simulation | `crates/kvs/tests/{recovery,compaction}.rs`: reopen the store cut at every byte / every intermediate compaction state | nothing |
| Benchmarks | `cargo bench -p kvs` (criterion) | nothing |
| End-to-end | `crates/tcp_stack/scripts/e2e.sh` (Linux TCP ↔ our TCP over tun0, optional `LOSS=N`) | Linux, `unshare`, Python 3 |
