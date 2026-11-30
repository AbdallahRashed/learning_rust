# Architecture

This document describes the whole system as built in steps 0–5d. Each
step's own doc in this folder goes into detail.

## Big picture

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

## Crates

| Crate | Kind | Depends on | Role |
|-------|------|-----------|------|
| `packet_parser` | lib + bin `pcap_dump` | – | Parse Ethernet/IPv4/TCP/UDP, read pcap files, Internet checksum |
| `chat_server` | lib + bin | – | Multithreaded TCP chat (std only) |
| `chat_server_tokio` | lib + bin | tokio, tokio-util, futures, bytes | Async TCP chat, graceful shutdown |
| `tcp_stack` | lib + bins `tun_dump`, `tcp_echo` | packet_parser, libc | TCP over a TUN device |

## How a byte travels (step 5d)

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

## Testing strategy

| Level | Where | Needs |
|-------|-------|-------|
| Unit | `#[cfg(test)]` in every module | nothing |
| Doc tests | examples in `///` comments | nothing |
| Integration | `crates/*/tests/` (real pcap capture, real sockets on 127.0.0.1) | nothing |
| End-to-end | `crates/tcp_stack/scripts/e2e.sh` (Linux TCP ↔ our TCP over tun0, optional `LOSS=N`) | Linux, `unshare`, Python 3 |
