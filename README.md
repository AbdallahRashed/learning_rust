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

(Links start working once the commit for that step is in.)

| Step | Crate | What you learn | Doc |
|------|-------|----------------|-----|
| 0 | workspace | Cargo workspaces, project layout | [00-workspace-setup](docs/00-workspace-setup.md) |
| 3 | [`packet_parser`](crates/packet_parser) | Byte parsing, slices, lifetimes, `Result`, enums, error types | [03-packet-parser](docs/03-packet-parser.md) |
| 4a | [`chat_server`](crates/chat_server) | `std::net`, threads, `Arc<Mutex<_>>`, channels, `Send`/`Sync` | [04a-chat-server-threads](docs/04a-chat-server-threads.md) |
| 4b | [`chat_server_tokio`](crates/chat_server_tokio) | `async`/`await`, tokio, `select!`, broadcast channels | [04b-chat-server-tokio](docs/04b-chat-server-tokio.md) |
| 5a | [`tcp_stack`](crates/tcp_stack) | TUN devices, FFI, `unsafe`, RAII with `Drop` | [05a-tun-device](docs/05a-tun-device.md) |
| 5b | `tcp_stack` | TCP state machine, 3-way handshake, checksums, sans-IO design | [05b-tcp-handshake](docs/05b-tcp-handshake.md) |
| 5c | `tcp_stack` | Data transfer, ACKs, FIN/close, sequence-number arithmetic | [05c-tcp-data-and-close](docs/05c-tcp-data-and-close.md) |
| 5d | `tcp_stack` | Socket API (`Read`/`Write`), `Condvar`, retransmission timers | [05d-socket-api](docs/05d-socket-api.md) |

(Steps 1–2 — the Rust Book and Rustlings, then a small CLI tool — are done
outside this repo.)

The overall design is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Quick start

```sh
cargo build                 # build every crate in the workspace
cargo test                  # run every test
cargo clippy --all-targets  # lints
cargo fmt                   # format
```

Each crate's doc explains how to run it.
