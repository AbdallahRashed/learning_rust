# Step 5d — Socket API and retransmission timers

## Goal

1. Hide the sans-IO state machine behind a **blocking socket API** that
   looks like `std::net`: `Interface::bind` → `TcpListener::accept` →
   `TcpStream` implementing `Read` + `Write`.
2. Make the stack survive **packet loss**: retransmission timeout (RTO)
   with RTT estimation (RFC 6298), exponential backoff, giving up after
   repeated failures, and a real TIME-WAIT timer.

The echo server is now as short as the step 4a chat server, and has the
same shape:

```rust
let iface = Interface::new("tun0")?;
let listener = iface.bind(9000)?;
loop {
    let stream = listener.accept()?;
    thread::spawn(move || io::copy(&mut &stream, &mut &stream));
}
```

## Results

```sh
crates/tcp_stack/scripts/e2e.sh                 # perfect link
LOSS=5 crates/tcp_stack/scripts/e2e.sh          # 5% loss in *each* direction
```

| Link | 1 MiB echo round trip | All 5 checks |
|------|----------------------|--------------|
| perfect | 0.03 s (~32 MiB/s, debug build) | ✅ |
| 2% loss each way | 2.9 s | ✅ |
| 5% loss each way | 12 s | ✅ |

Server log under loss:

```text
10.0.0.1:57530: retransmit #1, next RTO 400ms
10.0.0.1:57530: retransmit #1, next RTO 800ms
10.0.0.1:57530: retransmit #2, next RTO 800ms
10.0.0.1:57530: echoed 1048576 bytes, closing
10.0.0.1:40544: retransmit #1, next RTO 2s       ← a lost SYN-ACK (initial RTO 1 s, doubled)
```

The data arrives intact, but slowly. Every lost segment costs a whole RTO
(≥ 200 ms) because we only retransmit on timeout. Real TCP also does
**fast retransmit** (resend after 3 duplicate ACKs) and SACK, which repair
most losses within one RTT. That's the first exercise below.

`LOSS=N` uses Linux traffic control inside the namespace: `netem` on
`tun0`'s egress drops kernel→us packets, and an `ifb` device with a
`mirred` redirect applies `netem` to `tun0`'s ingress (us→kernel). Both
sides' recovery is tested: Linux's and ours.

## Architecture

```text
 app thread ─ accept()/read()/write() ─┐           ┌─ packet thread ("tcp-packets") ─┐
 app thread ─ accept()/read()/write() ─┤           │ loop {                          │
                                       ▼           │   t = min(poll_timeout), ≤50ms  │
                    Arc<Shared> {                  │   tun.wait_readable(t)  (poll)  │
                      tun: Tun,        ◄───────────┤   recv → handle_packet          │
                      inner: Mutex<Inner {         │   due timers → on_timeout       │
                        conns: HashMap<Quad, Socket{tcp, owner}>,                    │
                        listeners: HashMap<port, accept queue> }>,                   │
                      changed: Condvar ◄───────────┤   notify_all()                  │
                      shutdown: AtomicBool         │ }                               │
                    }                              └─────────────────────────────────┘
```

| Call | What happens |
|------|--------------|
| `Interface::new` | open TUN, spawn the packet thread |
| `bind(port)` | add an empty accept queue (`AddrInUse` if taken) |
| SYN arrives | `Connection::accept` → `Owner::Handshake` |
| handshake completes | quad pushed on the listener's accept queue → `Owner::AcceptQueue` |
| `accept()` | pop a quad (or `Condvar::wait`) → `Owner::App`, return `TcpStream` |
| `read()` / `write()` | lock → call `Connection::read/write` → on `WouldBlock`, wait on the condvar → flush output from this thread |
| drop `TcpStream` | `close()` (FIN), discard unread data → `Owner::Dropped` |
| `Closed` + owner `Handshake`/`Dropped` | removed from the map by the packet thread |

### Retransmission in the state machine (`tcp.rs`)

```text
 poll_transmit(now): sends seq-consuming segment → arm timer (now + RTO) if not running
                     new data & nothing timed → rtt_probe = (end_seq, now)
 on_ack(ack, now):   una advances → retries = 0; probe covered → RTT sample → new RTO
                     everything acked → timer off, else restart (now + RTO)
 on_timeout(now):    TIME-WAIT → Closed
                     retries ≥ 8 → Closed + TimedOut
                     else: RTO ×2, drop probe (Karn), snd.nxt = snd.una  (go-back-N)
                           → poll_transmit regenerates SYN-ACK / data / FIN
```

Retransmission needed **no queue of sent segments**. Since 5b, what to send
is derived from `una`, `nxt` and the buffers, so moving `nxt` back to `una`
is enough. The one subtle addition is `snd.max`: after a rewind, an ACK
for data sent *before* the timeout is still valid, so ACKs are checked
against `max` (and `nxt` jumps forward). The test
`ack_of_pre_timeout_data_skips_the_resend` covers this.

## Rust concepts in this step

### 1. `Mutex` + `Condvar`: blocking without busy-waiting

```rust
let mut inner = self.shared.lock();
loop {
    match op(&mut inner.conns[quad].tcp) {
        Err(e) if e.kind() == WouldBlock => {}
        result => return result,
    }
    inner = self.shared.changed.wait(inner)?;   // atomically: unlock, sleep, relock
}
```

`Condvar::wait` **takes the `MutexGuard` by value and gives it back**. The
type system enforces "you must hold the lock to wait" and "you hold it
again afterwards". Spurious wake-ups are handled by the `loop`. In C++,
`std::condition_variable::wait(std::unique_lock&)` has the same semantics,
but nothing stops you from waiting on the wrong mutex or reading the data
after `unlock()`.

**What the type system does *not* catch: lost wake-ups.** A review of this
step found one. The first version shut down like this:

```rust
shared.shutdown.store(true, Release);   // no lock held!
shared.changed.notify_all();
```

An app thread in `accept()` does `check_running()` (flag still false) →
the packet thread fails, stores `true`, notifies **nobody, because no one
is waiting yet** → the app thread calls `wait()` and sleeps forever, since
the packet thread is gone. The rule: **change the condition while holding
the mutex the waiters use**. Then the store can't land between a waiter's
check and its `wait()`. `Shared::shut_down()` now does exactly that, and
the fix was verified by deleting `tun0` under a running server:

```text
tcp stack: packet thread failed: File descriptor in bad state (os error 77)
Error: Custom { kind: NotConnected, error: "the network interface has shut down" }
```

Rust prevents *data races*, but not *logic races* like this one. Those
are still your job (and a reviewer's).

### 2. Time as a parameter

`on_segment(seg, now)`, `poll_transmit(now)`, `on_timeout(now)`,
`poll_timeout() -> Option<Instant>`: the state machine never reads the
clock. The test `syn_ack_is_retried_with_backoff_then_gives_up` simulates
**3+ minutes** of backoff (1, 2, 4, 8, 16, 32, 60, 60 s, then `TimedOut`)
in microseconds. `static T0: LazyLock<Instant>` gives tests a fixed start
time (lazily initialised once, thread-safe).

### 3. Enums for results: `TimerEvent`

```rust
pub enum TimerEvent { Retransmit { attempt: u32, next_rto: Duration }, GaveUp, TimeWaitOver }
pub fn on_timeout(&mut self, now: Instant) -> Option<TimerEvent>
```

The state machine *reports* what it did, and the I/O layer decides whether
to log it. The sans-IO core stays free of `eprintln!`, and tests can
`assert_eq!` on the event.

### 4. `Owner` enum instead of reference counting

Deciding when a connection can be freed is the hard part of socket
lifecycles. Rather than `Arc` cycles or `Weak`, each connection has an
explicit `Owner` (`Handshake → AcceptQueue → App → Dropped`), and the
removal rule is one line:

```rust
inner.conns.retain(|_, s| !(s.tcp.state() == Closed && matches!(s.owner, Handshake | Dropped)));
```

### 5. Split borrows by destructuring

```rust
let Inner { conns, listeners } = inner;      // two independent &mut borrows
let sock = conns.entry(quad)...;             // &mut into conns
listeners.get_mut(&port)...;                 // &mut into listeners, at the same time
```

`inner.conns.get_mut(..)` followed by `inner.listeners.get_mut(..)` through
a method on `inner` would be rejected: the borrow checker sees two `&mut
inner`. Destructuring tells it the borrows are of *disjoint fields*.

### 6. `impl Read for &TcpStream`

Implementing `Read`/`Write` for the **shared reference** (as `std` does)
means `&stream` can be passed as both reader and writer:
`io::copy(&mut &stream, &mut &stream)`. Internal synchronisation (the
mutex) makes this safe, and the compiler accepts it because `TcpStream:
Sync`. The owned `impl Read for TcpStream` just delegates.

### 7. Poisoning: two different policies

The chat room (4a) **recovers** from a poisoned mutex, because its map
can't be half-updated. The TCP stack **panics** instead
(`expect("a thread panicked inside the TCP stack")`): a panic in the middle
of `on_segment` could leave sequence numbers inconsistent, and continuing
would corrupt data. `Drop` impls still use `unwrap_or_else(into_inner)`,
because panicking inside `Drop` during unwinding aborts the process.

### 8. Atomics with explicit ordering

`shutdown: AtomicBool` uses `Release` on store and `Acquire` on load.
Everything written before setting the flag is visible to a thread that
sees it set. These are the same memory-ordering concepts as C++
`std::atomic`, but Rust has no default ordering, so you always write one.

### 9. One more `unsafe` block: `poll(2)`

`Tun::wait_readable(timeout)` wraps `libc::poll` so the packet thread can
sleep until "a packet arrives **or** the next timer is due". That makes
four `unsafe` blocks in the crate, all in `tun.rs` and each with a
`// SAFETY:` comment.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Blocking API on an event loop | `std::mutex` + `std::condition_variable` | Same primitives; the guard-by-value API prevents misuse |
| Socket lifetime | `shared_ptr` cycles, or manual `close()` + "who deletes?" | `Drop` + explicit `Owner` state; no cycles |
| Data shared between app and packet thread | Possible to forget the lock | Only reachable through `MutexGuard<Inner>` |
| Testing timers | Mock clocks, `sleep` in tests (slow, flaky) | `now` is a parameter; 3 minutes of backoff in µs |
| `&stream` as reader and writer | Need two handles / `dup()` | `impl Read for &TcpStream` (as std) |

## Simplifications, and the next exercises

1. **Fast retransmit** (RFC 5681): count duplicate ACKs; on the 3rd,
   resend just the segment at `snd.una` without waiting for the RTO.
   Re-run `LOSS=5 e2e.sh` and compare with the 12 s above.
2. **Congestion control** (Reno): `cwnd` starts at 10·MSS, grows by 1 MSS
   per ACK (slow start), halves on loss. Send `min(cwnd, snd.wnd)`.
3. **Active open**: add `SynSent` and `Interface::connect(addr)`, then point
   the step 4a chat server at it.
4. **Per-connection locks**: replace the single `Mutex<Inner>` with
   `Mutex<HashMap<Quad, Arc<Mutex<Socket>>>>` and per-connection
   `Condvar`s. Measure with many concurrent clients.
5. **Wake-ups**: replace the 50 ms poll cap with an `eventfd` that app
   threads write to after arming a timer.
6. **async**: implement `tokio::io::AsyncRead`/`AsyncWrite` for `TcpStream`
   by storing `Waker`s instead of using a `Condvar`, and run the step 4b
   chat server on top of our TCP.
