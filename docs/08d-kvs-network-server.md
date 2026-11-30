# Step 8d: `kvs` over the network: async server, binary protocol, cargo features

## Goal

Put the thread-safe store from 8c behind a TCP server, so many clients can
use it at once. It's the same shape as Redis or memcached, at small scale.

```sh
cargo run -q -p kvs --bin kvs-server -- --dir /tmp/kvdb --addr 127.0.0.1:4000 &
cargo run -q -p kvs -- --server 127.0.0.1:4000 set lang rust
cargo run -q -p kvs -- --server 127.0.0.1:4000 get lang      # rust
kill -INT %1                                                 # kvs-server: shut down cleanly
cargo run -q -p kvs -- --dir /tmp/kvdb get lang              # rust (it's on disk)
```

Step 4b (`chat_server_tokio`) already used tokio with `Framed` + a codec,
`CancellationToken` and `TaskTracker`. This step deliberately uses the
**lower-level** building blocks, so you see what those abstractions do:
hand-written framing with `read_u32_le`/`read_exact`, a `watch` channel and
a `JoinSet` for shutdown, and `spawn_blocking` to bridge sync and async.

## Architecture

```text
 kvs --server ADDR ──┐                       kvs-server (tokio, multi-threaded)
 KvClient (async)  ──┼── TCP ──► accept loop ──spawn──► connection task (1 per client)
 raw socket (tests)──┘              │                     │ read_frame → Request::decode
                                    │                     │ spawn_blocking(execute) ──► KvStore (8c)
                                    │                     │ write_frame(Response)
                                    │ Ctrl-C
                                    ▼
                         drop listener → watch::send(true) → JoinSet::join_next until empty
```

| File | Role |
|------|------|
| `src/protocol.rs` | Frames (`u32` length + payload), `Request`/`Response` encode/decode, `read_frame`/`write_frame` |
| `src/server.rs` | `serve(listener, db, shutdown)`: accept loop, connection tasks, graceful shutdown, `execute` |
| `src/client.rs` | `KvClient::connect` / `get` / `set` / `remove` |
| `src/bin/kvs-server.rs` | `#[tokio::main]` binary: open, bind, print the address, serve until Ctrl-C |
| `src/bin/kvs.rs` | Gains `--server ADDR`. `main` stays synchronous and builds a runtime only when needed |
| `tests/server.rs` | 16 parallel clients, bad clients, shutdown with idle clients, the real binaries end to end |

## The protocol

```text
frame    = len: u32 LE | payload
request  = 1 GET key | 2 SET key value | 3 REMOVE key      (key/value = u32 LE length + bytes)
response = 0 VALUE value | 1 NONE | 2 OK | 3 NOT_FOUND | 4 ERROR utf8-message
```

The same rules as the disk format in 8a, because the network is just
another untrusted byte source:

- **Length-prefixed frames.** TCP is a byte stream, not a message stream:
  one `write` can arrive as three `read`s, or two writes as one read. The
  length prefix restores message boundaries.
- **Limit before allocating.** `read_frame` rejects lengths above
  `MAX_FRAME` *before* `vec![0; len]`. Test: a client that sends
  `u32::MAX` gets disconnected, and the server never tries to allocate 4 GiB.
- **Decoding never panics.** The `Reader` cursor uses
  `split_at_checked` and returns `ProtocolError::Truncated` instead of
  indexing out of bounds. The unit test cuts a valid request at every
  byte and also checks trailing garbage and unknown types.
- **Encode/decode are pure functions on `&[u8]`.** Only two small functions
  touch sockets. The protocol logic is tested without any network.
- **A malformed request closes the connection** (after an `ERROR` reply).
  After garbage, we can't trust where the next frame starts.

## Bridging sync and async: `spawn_blocking`

`KvStore` does blocking file I/O (`write`, `pread`, `fsync`). Calling it
directly inside an async task blocks the **runtime worker thread**, and
every other task scheduled on that thread waits with it.

```rust
let db = db.clone();   // spawn_blocking needs 'static: give it its own handle
let response = tokio::task::spawn_blocking(move || execute(&db, request)).await;
```

Experiment (a throwaway example, not committed): the server on a
single-threaded runtime with `Durability::Sync`. 4 clients hammer `set`
(each one fsyncs) while a 5th client measures `get` latency for a missing
key, which touches no disk at all:

| Engine call | `get` p50 | `get` p99 | `get` max |
|-------------|-----------|-----------|-----------|
| `spawn_blocking(execute)` | **26 µs** | 51 µs | 142 µs |
| `execute(...)` directly in the task | **5.9 ms** | 17.2 ms | 22.7 ms |

That's 230x worse, for a request that does no I/O, because it waited in
line behind other clients' fsyncs. Nothing in the type system warns you
about this. Blocking in async code is the most common tokio mistake. The
rule: anything that may block for more than ~10–100 µs goes to
`spawn_blocking` (or a dedicated thread). `tokio::fs` does exactly this
internally.

(With `Durability::Flush`, each call takes ~2 µs and the difference is
small. `spawn_blocking` has its own overhead, a thread handoff of a few µs.
Real systems measure. Some run very short operations inline and send the
slow ones to the blocking pool.)

## Graceful shutdown

```rust
loop {
    tokio::select! {
        accepted = listener.accept() => { connections.spawn(connection(stream, db.clone(), stop_rx.clone())); }
        Some(_) = connections.join_next(), if !connections.is_empty() => {}   // reap finished tasks
        () = &mut shutdown => break,
    }
}
drop(listener);                       // new clients: connection refused
stop_tx.send_replace(true);           // tell every connection
while connections.join_next().await.is_some() {}   // wait for all of them
```

Each connection waits for **either** its next frame **or** the stop
signal:

```rust
let payload = tokio::select! {
    frame = read_frame(&mut reader) => ...,
    _ = stop.wait_for(|&stop| stop) => return Ok(()),
};
```

- **Idle clients don't block shutdown.** Experiment: remove the `stop`
  branch, and `shutdown_does_not_wait_for_idle_clients` fails with
  `serve() hung waiting for an idle connection: Elapsed(())`. The server
  waits forever for a client that will never send anything.
- **Busy clients finish their request.** The stop signal is only checked
  *between* requests, so a `set` that has started always completes and is
  answered.
- **Cancellation safety.** When `select!` picks one branch, it **drops** the
  other future. If shutdown wins while `read_frame` has read half a frame,
  those bytes are lost. That's fine here, because we close the connection
  anyway. In a loop that continues after `select!`, it would corrupt the
  stream. Tokio documents per method whether it is cancel-safe:
  `read_u32_le`/`read_exact` are not.
- **Reaping** with `join_next` in the accept loop keeps the `JoinSet` from
  holding a finished entry for every client that ever connected.
- **The accept-error back-off** (100 ms sleep) avoids a 100% CPU spin
  when the process runs out of file descriptors (`EMFILE`): the error
  repeats until some connection closes.

## Cargo features: an optional network layer

```toml
[features]
default = ["network"]
network = ["dep:tokio"]

[[bin]]
name = "kvs-server"
required-features = ["network"]
```

```rust
#[cfg(feature = "network")]
pub mod server;

struct Cli {
    #[cfg(feature = "network")]
    #[arg(long)]
    server: Option<String>,
}
```

With two binaries in one package, `cargo run -p kvs` stops working
("could not determine which binary to run") until the manifest says
`default-run = "kvs"`. I found this by running the commands at the top
of this doc.

`cargo build -p kvs --no-default-features` builds the embedded engine
without tokio or any of its dependencies, and `cargo test -p kvs
--no-default-features` runs every engine test. Features must be
**additive**: turning one on may add API, never remove or change it,
because Cargo unifies features across the whole dependency graph. That's
also why `KvError` gained `Protocol`/`Server` **unconditionally**: a
`#[cfg]`'d enum variant would change exhaustive `match`es depending on
which *other* crate enabled the feature.

`KvError` is now `#[non_exhaustive]`, so downstream `match`es need a
`_ =>` arm and future variants aren't breaking changes. This is the
semver lesson from 8c's `Options` change, applied to enums.

## Rust vs C++

| Concern | C++ | Rust |
|---------|-----|------|
| Async I/O | Boost.Asio callbacks or C++20 coroutines (`co_await`) with Asio/libunifex. The runtime and lifetimes are your problem | `async fn` + tokio. Each task's state is one owned, `Send`-checked object |
| Data shared across tasks | `shared_ptr` captured in lambdas/coroutines; dangling `this` in a coroutine is a classic bug | `spawn` requires `'static + Send`: you *must* move a clone in. The compiler rejects the dangling case |
| Blocking inside the event loop | Same danger, same lack of warnings | Same danger, same lack of warnings. The measurement above is the lesson |
| Graceful shutdown | `io_context::stop()` + a "stopping" flag checked in handlers | `select!` + `watch` + `JoinSet`: cancellation is "drop the future" |
| Cancellation | Explicit cancellation slots/tokens, opt-in per operation | Implicit: any `.await` point can be the last one if the future is dropped. Powerful, and requires the cancel-safety thinking above |
| Wire format | Packed structs + `htonl`, or protobuf/flatbuffers | Explicit `to_le_bytes`, checked slicing (`split_at_checked`), no reinterpretation |
| Optional components | Preprocessor `#ifdef`, CMake options; any combination may or may not compile | `#[cfg(feature)]` + `required-features`; `cargo hack --feature-powerset` checks every combination |
| Testing binaries | Shell scripts or CTest | `env!("CARGO_BIN_EXE_kvs-server")` gives integration tests the path of the built binary |

## Exercises

1. **Pipelining.** The client waits for each response before sending the
   next request. Let it send N requests and then read N responses. What
   must the server guarantee about response order?
2. **Batch request.** Add `MSET key value key value …` that writes all
   records with one `write` (and one fsync under `Durability::Sync`). This
   is group commit, from the client side.
3. **Connection limit.** Use a `tokio::sync::Semaphore` to cap concurrent
   connections. What should happen to client 1001: wait, or be refused?
4. **Timeouts.** A client that sends half a frame and stops holds a task
   forever. Wrap `read_frame` in `tokio::time::timeout`. Is that cancel-safe?
5. **Replace the hand-written framing** with `tokio_util::codec::LengthDelimitedCodec`
   (as in 4b) and compare the amount of code.
