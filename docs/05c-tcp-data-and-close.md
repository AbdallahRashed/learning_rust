# Step 5c — Data transfer and connection teardown

## Goal

Turn the handshake-only stack into a working **echo server**: receive
bytes in order, acknowledge them, send bytes within the peer's window,
and close connections correctly in both directions.

```sh
crates/tcp_stack/scripts/e2e.sh       # build, start tcp_echo in a netns, run the client checks
```

```text
PASS  small echo
PASS  half-close then EOF
PASS  1 MiB round trip  38.8 MiB/s
PASS  5 concurrent connections
PASS  closed port refused
```

The client is Python's `socket` module, which means **Linux's TCP**. Each
check is our stack talking to a production TCP implementation through
`tun0`. Or try it by hand:

```sh
crates/tcp_stack/scripts/netns.sh bash
target/debug/tcp_echo 9000 &
nc 10.0.0.2 9000          # type: every line comes back; Ctrl-D closes cleanly
```

## What a segment goes through (`on_segment`)

```text
 RST?  ──yes──► exact seq match? → Closed + reset flag   (RFC 5961)
  │
 SYN-RECEIVED? → handshake (5b); if now ESTABLISHED, keep going
  │
 1. acceptable(seq, len)?  RFC 9293 window test ─ no ─► re-ACK, drop
  │
 2. on_ack(ack, window):   ack > snd.nxt? → re-ACK, drop
  │                        una < ack      → drain acked bytes from `outgoing`,
  │                                         FIN acked? → FinWait2 / TimeWait / Closed
  │                        snd.wnd = window
 3. data: seq > rcv.nxt (gap)  → re-ACK, drop      (no out-of-order queue)
  │       seq ≤ rcv.nxt        → skip bytes we have, take what fits, rcv.nxt += n
  │
 4. FIN (and all data before it received) → rcv.nxt += 1, peer_fin
          Established → CloseWait,  FinWait1 → Closing,  FinWait2 → TimeWait
```

## What gets sent (`poll_transmit`)

```text
         snd.una            snd.nxt                    una + outgoing.len()
 outgoing  ├── sent, unacked ──┼──── unsent ──────────────────┤ [FIN]
           └─────── peer window (snd.wnd) ──────┘
 send n = min(unsent, window room, MSS); PSH on the segment that empties the buffer
 then, if close() was called and everything is sent: FIN (Established → FinWait1,
 CloseWait → LastAck)
 otherwise, if needs_ack: a bare ACK
```

Everything is derived from three numbers (`una`, `nxt`, `wnd`) and the
buffer length. There's no separate list of segments in flight. In 5d,
retransmission is just "move `nxt` back to `una`".

## Closing

```text
 Passive close (client closes first; what tcp_echo does)    Active close (we close first)
 ─────────────────────────────────────────────────────      ─────────────────────────────
 ◄─ FIN        ESTABLISHED → CLOSE-WAIT                      close()
  ─ ACK ─►     (read() now returns Ok(0) = EOF)              ─ FIN ─►   → FIN-WAIT-1
 app: close()                                                ◄─ ACK     → FIN-WAIT-2
  ─ FIN ─►     → LAST-ACK                                    ◄─ FIN     → TIME-WAIT
 ◄─ ACK        → CLOSED                                       ─ ACK ─►
```

In the server log, `Established -> LastAck` skips `CloseWait` because one
incoming FIN triggers the whole chain within a single loop iteration:
receive FIN → CloseWait → echo reads EOF → close() → FIN sent → LastAck.

**Half-close:** in CLOSE-WAIT we can still *send*. The `half-close then EOF`
check sends data, calls `shutdown(SHUT_WR)`, and still receives the full
echo before EOF.

## Rust concepts in this step

### 1. `io::Result` with non-blocking socket semantics

```rust
pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>
//   Ok(n>0)  data          Ok(0)  EOF
//   Err(WouldBlock)  no data yet      Err(ConnectionReset)  RST received
pub fn write(&mut self, data: &[u8]) -> io::Result<usize>
//   Ok(n)  accepted (0 = buffer full)   Err(BrokenPipe)  after close()
```

These are the same conventions as a non-blocking POSIX socket
(`EAGAIN`, `EPIPE`, `ECONNRESET`) and as `std::io::Read`, so step 5d can
wrap them in a blocking `Read`/`Write` implementation almost directly.
`io::ErrorKind::WouldBlock.into()` builds an `io::Error` from a kind
without allocating.

### 2. `VecDeque<u8>` as a byte ring buffer

`incoming` and `outgoing` are `VecDeque<u8>`: a growable ring buffer with
O(1) push-back/pop-front. Useful methods:

- `drain(..n)`: remove the first n bytes as an iterator (acked data, or
  data the app reads).
- `range(a..b)`: iterate a sub-range without removing it (building a
  segment from unsent bytes).
- `extend(&slice)`: append.

### 3. Exhaustive state transitions as `match` expressions

```rust
self.state = match self.state {
    State::Established => State::CloseWait,
    State::FinWait1 => State::Closing,
    State::FinWait2 => State::TimeWait,
    other => other,
};
```

Adding 6 variants to `State` in this step broke the build at every
`match` that didn't handle them, which is how I found every place that
needed updating. `matches!(self.state, A | B | C)` is the boolean form.

### 4. Integer conversions are explicit

Sequence distances are `u32`, buffer lengths are `usize`, and windows are
`u16`. Rust has no implicit conversions, so every crossing is visible:
`u32::from(self.snd.wnd)` (lossless, can't fail), `n as u32` (we know
`n ≤ 64 KiB`), `self.recv_window() as u16` (≤ `u16::MAX` by construction).
In C++, mixing `size_t`, `uint32_t` and `uint16_t` silently truncates and
sign-converts. These are the usual sources of TCP window bugs.

### 5. Testing a protocol without a network

`tcp.rs` now has 19 deterministic tests. The new ones:

| Test | Checks |
|------|--------|
| `receives_data_across_the_wrap_point_and_acks_it` | `WouldBlock` before data, ACK = 4 after wrapping past 2³², window shrinks |
| `duplicates_and_gaps_are_acked_but_not_delivered` | dup + out-of-order → one re-ACK, no bad data |
| `overlapping_retransmission_is_trimmed` | partial overlap delivers only new bytes |
| `sends_mss_sized_segments_and_drains_on_ack` | 4000 B → 1400/1400/1200, PSH on last, partial ACK drains |
| `never_sends_more_than_the_peer_window` | 1000 B window respected; reopens on update |
| `send_buffer_is_bounded` | `write` returns short count, then `Ok(0)` |
| `passive_close_peer_first` | CloseWait, EOF, half-close send, LastAck, Closed, BrokenPipe |
| `active_close_we_go_first` | FinWait1 → (data ack) → FinWait2 → TimeWait |
| `simultaneous_close` | FinWait1 → Closing → TimeWait |
| `retransmitted_fin_is_re_acked` | lost ACK of FIN recovered |

Then `scripts/e2e.sh` runs the same logic against the real Linux kernel.

## Flow control, end to end

`tcp_echo` only reads as much as fits in the send buffer. If a client
writes without reading, the chain backs up:

```text
client stops reading → client's receive window → 0 → our snd.wnd = 0
→ we stop sending → `outgoing` fills (64 KiB) → echo stops reading
→ `incoming` fills → our advertised window → 0 → client's TCP stops sending
```

Each buffer is bounded. That's why `e2e_client.py` reads in a thread
while writing 1 MiB.

## Simplifications (and what a real stack does)

| Ours | Real TCP |
|------|----------|
| Out-of-order segments dropped | Kept in a reassembly queue (and SACK, RFC 2018) |
| **No retransmission**: a lost segment stalls the connection | RTO timer (step 5d) + fast retransmit on 3 dup-ACKs |
| TIME-WAIT forgotten immediately | Kept for 2·MSL (step 5d) |
| Zero window: we wait forever | Persist timer sends window probes |
| No congestion control | Slow start, congestion avoidance (Reno/CUBIC/BBR) |
| 64 KiB windows | Window scaling (RFC 7323) up to 1 GiB |
| Window taken from every ACK | SND.WL1/WL2 ordering check |

On a lossless virtual link, retransmission and congestion control are never
needed, so the e2e tests pass. Step 5d adds retransmission timers.

## C++ comparison

| | Typical C++ | Here |
|---|---|---|
| Byte queues | `std::deque<uint8_t>` (chunked; no contiguous ranges) or a hand-written ring buffer | `VecDeque<u8>` with `drain`/`range` |
| Error signalling | `-1` + `errno` (`EAGAIN`…) or exceptions | `io::Result` with `ErrorKind` — same semantics, typed, must be handled |
| Numeric mixing | Implicit narrowing/sign conversions | Explicit `from` (lossless) / `as` (visible truncation) |
| Missing state case | `-Wswitch` warning if enabled | Hard error for non-exhaustive `match` |

## Exercises

1. Keep out-of-order segments in a `BTreeMap<u32 offset, Vec<u8>>` and
   deliver them once the gap fills. Write the test first.
2. Implement delayed ACKs: ACK every second full-sized segment, or after
   200 ms (needs the timers from 5d).
3. Make the echo server uppercase the data. Where does the change belong:
   in `Connection`, or in the shell?
4. Add a "zero window probe": if `snd.wnd == 0` and data is waiting, send
   1 byte every second.
