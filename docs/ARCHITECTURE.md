# Architecture

This document describes the whole system. It is updated as each step lands.

## Big picture

```
                    ┌─────────────────────────────────────────────┐
                    │                 Linux kernel                │
   nc / curl  ───►  │  socket ─► routing ─► tun0 (virtual NIC)    │
                    └───────────────────────────┬─────────────────┘
                                                │ raw IPv4 packets
                                                │ read()/write() on /dev/net/tun
                    ┌───────────────────────────▼─────────────────┐
                    │  tcp_stack (our process, step 5)            │
                    │   ├── tun        : open/read/write the NIC  │
                    │   ├── tcp        : state machine (sans-IO)  │
                    │   └── socket API : TcpListener / TcpStream  │
                    └───────────────────────────┬─────────────────┘
                                                │ uses
                    ┌───────────────────────────▼─────────────────┐
                    │  packet_parser (step 3)                     │
                    │   ethernet / ipv4 / tcp / udp / pcap        │
                    │   zero-copy parsing + checksum + building   │
                    └─────────────────────────────────────────────┘

   chat_server (4a, threads) and chat_server_tokio (4b, async) are TCP
   *applications* that use the kernel's TCP via std::net / tokio::net.
   Step 5 replaces the kernel's TCP with our own.
```

## Crates

| Crate | Kind | Depends on | Role |
|-------|------|-----------|------|
| `packet_parser` | lib + bin | – | Parse and build Ethernet/IPv4/TCP/UDP; read pcap files |
| `chat_server` | bin | – | Multithreaded TCP chat (std only) |
| `chat_server_tokio` | bin | tokio | Async TCP chat |
| `tcp_stack` | lib + bin | packet_parser, libc | TCP over a TUN device |

## Design principles

1. **Parse, don't validate.** A parser returns a typed view (e.g.
   `TcpSegment<'a>`) that is valid by construction, instead of checking
   bytes and passing the raw buffer along.
2. **Zero-copy.** Parsed views borrow the input buffer (`&'a [u8]`) and never
   copy it. The borrow checker guarantees that a view cannot outlive its
   buffer, which C++ cannot check (compare `std::string_view`).
3. **Sans-IO protocol core.** The TCP state machine never touches a socket or
   a file descriptor. It takes a parsed segment and returns the segments to
   send. This makes it deterministic and unit-testable without root or a
   network.
4. **Unsafe only at the edges.** The only `unsafe` code is the `ioctl` that
   creates the TUN device, wrapped in a small safe API.
