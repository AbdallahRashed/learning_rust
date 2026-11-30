# Step 4b — Async chat server (`crates/chat_server_tokio`)

## Goal

Rewrite step 4a with `async`/`await` on [tokio](https://tokio.rs), keeping
the **same protocol**, so the two designs can be compared side by side
(`diff crates/chat_server/src/lib.rs crates/chat_server_tokio/src/lib.rs`).

```sh
cargo run -p chat_server_tokio          # listens on 127.0.0.1:7879
nc 127.0.0.1 7879                       # same commands as 4a
# Ctrl-C the server: every client gets "* server shutting down" + "Bye!"
```

## What changed compared to 4a

| | 4a (threads) | 4b (async) |
|---|---|---|
| Concurrency unit | 2 OS threads per client (reader + writer) | 1 tokio *task* per client (a few hundred bytes) |
| Reading and writing | Separate threads | One task, `tokio::select!` over both |
| Fan-out | One **unbounded** `mpsc` queue per client | One **bounded** `broadcast` channel (128 msgs) |
| Slow client | Its queue grows without limit (memory DoS) | It gets `Lagged(n)` → "(missed n messages)" |
| Framing | `read_line` + `take(4096)` | `Framed<TcpStream, ChatCodec>` |
| Shutdown | None (loops forever) | `CancellationToken` + `TaskTracker`; waits for every client |

## Architecture

```text
#[tokio::main] ── serve(listener, ctrl_c())
                    │
                    ├─ select! { accept() → tasks.spawn(handle_client)
                    │            shutdown → break }
                    ├─ cancel.cancel()      ← every client task sees it
                    └─ tasks.wait().await   ← returns when all have said "Bye!"

handle_client (one task):
    Framed<TcpStream, ChatCodec>  ──next()──►  Line::Text / Line::TooLong
                                  ◄─send()──   String
    loop select! {
        lines.next()     → command / room.say()
        rx.recv()        → lines.send(msg)       (skip own messages)
        cancel.cancelled → "* server shutting down", break
    }

Room { names: Arc<std::sync::Mutex<HashMap>>, tx: broadcast::Sender<Msg> }
```

## Rust concepts in this step

### 1. What `async fn` really is

```rust
async fn handle_client(...) -> Result<(), LinesCodecError>
```

Calling it does **nothing yet**. It returns a value that implements
`Future`, which is a state machine the compiler generates from your code.
Each `.await` is a point where the state machine can pause. The runtime
(tokio) polls futures and, when one returns `Pending`, parks it until the
OS (epoll on Linux) says its socket is ready.

- A task's memory is the size of its state machine (variables live across
  `.await` points), not an 8 MiB thread stack. 100k idle clients is
  realistic.
- `#[tokio::main]` is a macro that builds the runtime and calls `block_on`
  on your async `main`.

C++20 coroutines (`co_await`) are the same idea. The difference is that
Rust ships the Future trait and `async` syntax in the language, and
libraries (tokio, smol, embassy for microcontrollers) provide the executor.
In C++ you'd use Asio or write your own promise types.

### 2. `tokio::select!` and cancel safety

`select!` waits on several futures and runs the branch of the first one
that completes. The other futures are **dropped** (cancelled). So every
future in a `select!` *loop* must be **cancel-safe**: dropping it halfway
must not lose data.

| Future | Cancel-safe? |
|--------|--------------|
| `Framed::next()` (data is buffered inside `Framed`) | ✅ |
| `broadcast::Receiver::recv()` | ✅ |
| `CancellationToken::cancelled()` | ✅ |
| `AsyncBufReadExt::read_line()` | ❌ partially read bytes can be lost |

This is one reason to use `Framed`: it keeps its buffer *between* calls,
so a cancelled `next()` loses nothing.

### 3. Framing: TCP is a byte stream, not a message stream

`write("hello\n")` on one side does **not** guarantee that one `read()`
returns `"hello\n"` on the other. It may arrive as `"hel"` + `"lo\n"`, or
merged with the next message. (We'll see why in step 5: TCP only numbers
bytes and has no message boundaries.) A *codec* turns bytes into messages:

```rust
impl Decoder for ChatCodec {
    type Item = Line;
    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Line>, _>;
    //                                                   ^^^^ None = "need more bytes"
}
```

### 4. A bug the tests found: `Framed` stops after any decode error

The first version used plain `LinesCodec`, which reports an overlong line
as `Err(MaxLineLengthExceeded)`. The test
`overlong_line_is_rejected_without_disconnecting` failed with
`ConnectionReset`. `Framed` **ends the stream after any decoder error**,
so the server saw `None` ("client left") and closed the socket while
several KB of unread data was still in the kernel's receive buffer. Closing a socket
with unread data makes Linux send **RST** instead of FIN, so the client's
next write failed with `ECONNRESET`.

The fix is `ChatCodec`, a wrapper that implements `Decoder` by delegating to
`LinesCodec` and turns that one error into a normal item,
`Line::TooLong`. It's ~40 lines of trait impls with no inheritance.

### 5. `std::sync::Mutex` inside async code

`Room::names` uses the *std* mutex, not `tokio::sync::Mutex`. That's
correct and faster **as long as the guard is never held across `.await`**:
holding a blocking lock across a suspension point could block a runtime
worker thread. If you write

```rust
let names = room.lock();
lines.send("...").await;     // guard still alive here
```

tokio's multi-threaded runtime refuses to compile it: `MutexGuard` is not
`Send`, so the future isn't `Send`, so `tokio::spawn` rejects it. The
compiler catches the deadlock hazard.

### 6. Graceful shutdown with `CancellationToken` + `TaskTracker`

- `serve` takes `shutdown: impl Future<Output = ()>`. `main` passes
  `ctrl_c()`, and tests pass a `oneshot` receiver. Writing it generically
  costs nothing because it's monomorphised, like a C++ template.
- `std::pin::pin!(shutdown)` pins the future on the stack so `select!`
  can poll it repeatedly through `&mut`. (Futures may contain
  self-references, so they mustn't move once polled; `Pin` enforces that.)
- `cancel.cancel()` wakes every client's `cancelled()` branch;
  `tasks.wait()` resolves when all of them have returned.

### 7. Async tests

`#[tokio::test]` gives each test its own runtime. Every `recv()` is wrapped
in `tokio::time::timeout(5s)`, so a missing message fails instead of
hanging CI. Three tests: the same chat scenario as 4a, an overlong line,
and graceful shutdown (goodbye message, EOF, and `serve` actually
returning).

## C++ comparison

| Concern | C++ | Rust/tokio |
|---------|-----|-----------|
| Async model | Asio (callbacks or C++20 coroutines), libuv, Seastar | `async`/`await` in the language + tokio executor |
| Coroutine frame | Usually heap-allocated; lifetime bugs (dangling refs captured in coroutine) common | Future is a value; borrow checker validates borrows across `.await` |
| "Don't block the event loop" | Code review | Partly compiler-enforced (`!Send` guards across `.await` rejected by `spawn`) |
| Cancellation | Asio cancellation slots, easy to get wrong | Drop the future, plus explicit cancel-safety rules |
| Bounded fan-out | Hand-rolled ring buffer | `tokio::sync::broadcast` with `Lagged` |
| Framing | Hand-written parsers on `asio::streambuf` | `Decoder`/`Encoder` traits + `Framed` |

Async Rust has a real cost too: `Pin`, `Send` bounds on futures, and
cancel-safety are some of the harder parts of the language. If threads are
fast enough for your use case (as in 4a), they are a reasonable choice.

## Exercises

1. Spawn 10,000 clients in a test (`for _ in 0..10_000 { tokio::spawn(..) }`)
   against both servers and compare memory use (`/usr/bin/time -v`).
2. Make one client stop reading (never call `recv`) while others chat.
   What happens to server memory in 4a vs 4b?
3. Swap `std::sync::Mutex` for a version that holds the guard across
   `lines.send(..).await` and read the compiler error.
4. Add an idle timeout: disconnect clients silent for 5 minutes
   (`tokio::time::sleep` as another `select!` branch, reset on each line).
