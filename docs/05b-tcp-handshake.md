# Step 5b — The 3-way handshake (sans-IO state machine)

## Goal

Make the kernel's `connect()` to `10.0.0.2:9000` **succeed**, with our
code playing the server, and make connections to other ports fail fast
with *Connection refused*.

```sh
cargo build -p tcp_stack
crates/tcp_stack/scripts/netns.sh bash
target/debug/tcp_echo 9000 &
nc -v 10.0.0.2 9000          # Connection to 10.0.0.2 9000 port [tcp/*] succeeded!
nc -v 10.0.0.2 9001          # Connection refused
```

Real run:

```text
port 9000: connected
port 9001: Connection refused after .004365067s
--- server log
listening on 10.0.0.2:9000 (via tun0)
10.0.0.1:37778: SYN received, mss 1460
10.0.0.1:37778: SynReceived -> Established
```

## The protocol

```text
  client (kernel)                          us (10.0.0.2)
  ─────────────                            ─────────────
  SYN-SENT     ── SYN seq=x, MSS=1460 ──►  Connection::accept → SYN-RECEIVED
               ◄─ SYN+ACK seq=y ack=x+1 ─  poll_transmit (y = random ISN)
  ESTABLISHED  ── ACK seq=x+1 ack=y+1 ───► on_segment → ESTABLISHED
```

- SYN and FIN each use **one sequence number** even though they carry no
  data. That's why the ACK is `x+1`.
- Each side picks a random **initial sequence number** (ISN), so old
  duplicate packets and blind attackers can't inject data.
- **MSS** (maximum segment size) is a TCP option in the SYN. We take
  min(theirs, ours) using step 3's `TcpOption` iterator.

Segments that match no connection get a **RST** (`reset_for`), following
RFC 9293's rules for the CLOSED state:

| Incoming | Reply |
|----------|-------|
| has ACK | `RST seq=SEG.ACK` |
| no ACK (e.g. SYN) | `RST+ACK seq=0 ack=SEG.SEQ+SEG.LEN` |
| is a RST | nothing (never reset a reset) |

## Architecture: sans-IO

```text
 ┌──────────────── bin/tcp_echo.rs (the I/O "shell") ───────────────────┐
 │ loop {                                                                │
 │   tun.recv ─► Ipv4Packet::parse ─► TcpSegment::parse ─► checksum_ok?  │
 │   conns.entry(quad):                                                  │
 │     Occupied → conn.on_segment(&seg)                                  │
 │     Vacant + open port + SYN → Connection::accept(&seg, generate_isn())│
 │     Vacant otherwise → reset_for(&seg) → send                         │
 │   while let Some(s) = conn.poll_transmit() → build_packet → tun.send  │
 │ }                                                                     │
 └───────────────────────────────────────────────────────────────────────┘
        tcp.rs: Connection  — pure logic, no I/O, no clock, no randomness
        wire.rs: Segment → bytes (IPv4 + TCP + checksums)
        seq.rs:  Seq newtype with wrap-around comparisons
```

`Connection` never touches the TUN device, the clock, or a random number
generator. All of them come in as arguments: the ISN is a parameter, and
in 5d time is a parameter too. That's why `tcp.rs` has 6 deterministic
unit tests that run in microseconds without root:

| Test | Checks |
|------|--------|
| `three_way_handshake` | SYN-ACK fields, MSS negotiation, ESTABLISHED, nothing extra sent |
| `accept_only_takes_plain_syns` | ACK / SYN+ACK / SYN+RST don't open connections |
| `retransmitted_syn_gets_syn_ack_again` | lost SYN-ACK is resent identically |
| `bad_ack_during_handshake_is_reset` | wrong ACK → `RST seq=SEG.ACK` |
| `rst_must_match_rcv_nxt_exactly` | RFC 5961 blind-reset protection |
| `closed_port_replies` | all three `reset_for` cases |

The tests build "peer" packets with our own `wire::build_packet` and parse
them with step 3's parser, so every test also round-trips the
serialisation code.

## Rust concepts in this step

### 1. Newtypes that *don't* implement a trait (`Seq`)

```rust
pub struct Seq(pub u32);
impl Seq { fn before(self, other: Seq) -> bool { (self.0.wrapping_sub(other.0) as i32) < 0 } }
impl Add<u32> for Seq { ... wrapping_add ... }
impl Sub for Seq { type Output = u32; ... }   // distance between two seqs
```

Sequence numbers wrap at 2³². `Seq` deliberately has **no `PartialOrd`**:
`<` on a circle isn't transitive, and `Ord` promises a total order that
`sort()` and `BTreeMap` depend on. So `a < b` doesn't compile, and you have
to write `a.before(b)`. The types also make `Seq + u32 → Seq` and
`Seq − Seq → u32` the only operations allowed, so adding two sequence
numbers or passing a length where a sequence number is expected is a type
error. Plain `u32` arithmetic would also panic on overflow in debug builds;
`wrapping_add` says explicitly that wrapping is intended.

### 2. "State is data" with enums

`State` is a plain `enum`, and transitions are assignments inside a
`match self.state { ... }`. Adding a new state in 5c (FinWait1, CloseWait,
…) makes every non-exhaustive `match` fail to compile until it's handled,
so the compiler tracks which code still needs updating.

### 3. Derive transmissions from state: `poll_transmit`

The connection doesn't push packets onto a queue. It *derives* what to send:

```rust
if self.state == SynReceived && self.snd.nxt == self.snd.iss {
    self.snd.nxt = self.snd.iss + 1;
    return Some(SYN+ACK);
}
```

Retransmitting a lost SYN-ACK is just `self.snd.nxt = self.snd.iss`, and
the next `poll_transmit` regenerates it. The same trick gives
retransmission of data in 5d almost for free. (Production stacks like
smoltcp and quinn use the same `poll_*` design.)

### 4. Small modern-Rust features used in the shell

- `let Ok(ip) = Ipv4Packet::parse(..) else { continue };` (**let-else**):
  bind on success, otherwise leave the loop iteration. It avoids nesting.
- `if port_open && let Some(conn) = Connection::accept(..) { .. }`
  (**if-let chains**, edition 2024): a boolean condition and a pattern match
  in one `if`.
- `HashMap::entry(quad)` → `Occupied` / `Vacant`: one hash lookup for
  "update or insert". `into_mut()` turns the entry into a `&mut Connection`
  that outlives the `match`.
- `std::iter::from_fn(|| conn.poll_transmit()).collect()` (tests): turns
  a "call until `None`" API into an iterator.

### 5. Randomness without dependencies

`generate_isn()` uses `std::hash::RandomState`, the randomly keyed SipHash
that `HashMap` uses against HashDoS, to hash the current `Instant`. There's
no `rand` crate. RFC 6528 recommends `clock + hash(4-tuple, secret)`;
adding the 4-tuple is an exercise.

## C++ comparison

| Concern | Typical C++ | This Rust code |
|---------|-------------|----------------|
| Sequence comparisons | `if (a < b)` on `uint32_t`: compiles, wrong near wrap | `a < b` doesn't compile; `a.before(b)` is wrap-aware |
| Overflow | Unsigned wraps silently; signed overflow is UB | Debug: panic; explicit `wrapping_*` when intended |
| State machine | `enum class` + `switch`; missing case = warning at most | Exhaustive `match` = compile error |
| Testability | Usually coupled to sockets/fds; needs mocks | Sans-IO: plain values in, values out |
| Reading options | Pointer walking over a byte array | Iterator + `find_map` (step 3) |

The sans-IO design isn't specific to Rust and you can write it in C++ too.
Rust makes it the natural choice, though: borrowed views such as
`TcpSegment<'_>` can be handed to the state machine safely, since the
compiler guarantees `on_segment` can't keep a reference to the packet
buffer after it returns.

## Exercises

1. Make `generate_isn` follow RFC 6528: hash `(quad, secret)` + a 4 µs
   clock. You'll have to change `accept`'s caller, not `accept` itself.
2. Handle a SYN arriving in ESTABLISHED (RFC 5961 says: send a "challenge
   ACK"). Write the test first.
3. Watch the handshake with `tcpdump -i tun0 -n` inside the namespace
   (in another `nsenter` shell). Do the sequence numbers match the logs?
