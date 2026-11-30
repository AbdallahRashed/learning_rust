# Step 3 — Packet parser (`crates/packet_parser`)

## Goal

Read a `.pcap` file (what `tcpdump -w` or Wireshark save) and decode every
packet down to TCP/UDP, using only the standard library. This is the
parsing half of a TCP stack. Step 5 reuses this crate to read the packets
arriving on a TUN device.

```sh
cargo run -p packet_parser --bin pcap_dump -- crates/packet_parser/tests/fixtures/loopback_tcp_echo.pcap
```

```text
# ...: link type Ethernet, snaplen 262144
    1    0.000000 127.0.0.1:46524 > 127.0.0.1:8080 TCP [S] seq 3950812223 win 65495 len 0 <mss 65495,sackOK,TS val ... ecr 0,nop,wscale 7> [bad tcp cksum]
    2    0.000008 127.0.0.1:8080 > 127.0.0.1:46524 TCP [S.] seq 760235134 ack 3950812224 ...
    ...
   11    0.000166 127.0.0.1:34635 > 127.0.0.1:9999 UDP len 4

# summary
#   TCP      10
#   UDP      1
#   tcp connections: 1
```

Compare with `tcpdump -nr <same file>`: every field matches.

### Capture your own

```sh
sudo tcpdump -i lo -w /tmp/my.pcap -c 20 'tcp port 8080'   # -c: stop after 20 packets
# in another terminal: python3 -m http.server 8080 & curl localhost:8080
cargo run -p packet_parser --bin pcap_dump -- /tmp/my.pcap
```

> **Why `[bad tcp cksum]` on loopback?** Linux uses *checksum offload*: the
> kernel leaves the checksum for the NIC to fill in, and loopback never
> fills it in because the data never leaves the machine. tcpdump sees the
> packet before that would happen. This is why `checksum_ok()` is a separate
> method and not a hard error in `parse()`: the caller decides whether a
> bad checksum matters.

## Layout

```
crates/packet_parser/
├── src/
│   ├── lib.rs         # module list, re-exports, be_u16/be_u32 helpers
│   ├── error.rs       # ParseError enum + Display + Error
│   ├── checksum.rs    # RFC 1071 Internet checksum + IPv4 pseudo-header
│   ├── ethernet.rs    # EthernetFrame<'a>, MacAddr, EtherType
│   ├── ipv4.rs        # Ipv4Packet<'a>, IpProtocol
│   ├── tcp.rs         # TcpSegment<'a>, TcpFlags, TcpOption, options iterator
│   ├── udp.rs         # UdpDatagram<'a>
│   ├── pcap.rs        # PcapFile<'a>, Records iterator, LinkType, endianness
│   ├── testutil.rs    # hand-built packets for tests (doc-hidden)
│   └── bin/pcap_dump.rs   # the CLI
└── tests/
    ├── fixture.rs                     # integration test on a real capture
    └── fixtures/loopback_tcp_echo.pcap
```

Data flows through the layers like this. Each `payload()` is a sub-slice of
the same original buffer, so nothing is copied:

```
std::fs::read ─► Vec<u8> (the only allocation)
                   │ &[u8]
                   ▼
PcapFile::parse ─► records() ─► PcapRecord { data: &'a [u8] }
                                   ▼
                    EthernetFrame::parse ─► payload(): &'a [u8]
                                               ▼
                               Ipv4Packet::parse ─► payload(): &'a [u8]
                                                       ▼
                                        TcpSegment::parse / UdpDatagram::parse
```

## Rust concepts in this step

### 1. Slices and lifetimes: zero-copy views

```rust
pub struct Ipv4Packet<'a> {
    header: &'a [u8],
    payload: &'a [u8],
}
```

`'a` is a **lifetime parameter**. It means "this struct borrows bytes that
live at least as long as `'a`". The compiler then rejects code like this:

```rust
let ip = {
    let bytes = std::fs::read("x.pcap")?;
    Ipv4Packet::parse(&bytes)?
};          // `bytes` is freed here...
ip.ttl();   // ...so this is a compile error: `bytes` does not live long enough
```

`payload()` returns `&'a [u8]` and **not** `&[u8]`. With elision, `&[u8]`
would borrow from `&self` (the small view struct), and you couldn't return
`TcpSegment::parse(ip.payload())` from a function that owns only the
original buffer. Writing `'a` says "borrowed from the original packet bytes".

### 2. "Parse, don't validate"

`Ipv4Packet` has private fields and only one constructor, `parse()`, which
checks the version, IHL, total length and buffer length. So every
`Ipv4Packet` that exists is valid, and the accessors can index without
re-checking. The type itself records that validation already happened.

### 3. Enums with data, and `From`

```rust
pub enum IpProtocol { Icmp, Tcp, Udp, Other(u8) }
impl From<u8> for IpProtocol { ... }
```

- `Other(u8)` keeps unknown values. In C++ you'd cast to an `enum class`
  and hope nothing reads an out-of-range value.
- `match` must be **exhaustive**: if you add `Sctp`, every `match` that
  doesn't handle it fails to compile.
- `TcpOption<'a>` shows that enum variants can carry different data,
  including borrowed slices (`Sack(&'a [u8])`).

### 4. Error handling with `Result` and `?`

```rust
let ip = Ipv4Packet::parse(data)?;   // on Err, return it from this function
```

- `ParseError` is an enum: callers can `match` on it, and tests can assert
  the exact variant (`matches!(e, ParseError::Truncated { needed: 60, .. })`).
- `impl std::error::Error for ParseError` lets `?` convert it into
  `Box<dyn Error>` in `pcap_dump`, together with `std::io::Error`.
- `pcap_dump` does **not** stop on a malformed packet. It matches on the
  `Result`, prints `malformed: ...` and continues. Errors are ordinary
  values, so the caller chooses what to do with them.

### 5. Iterators

`TcpOptions` and `pcap::Records` implement `Iterator`, which gives them
`collect`, `filter_map`, `enumerate`, `count` and the rest for free:

```rust
let opts: Vec<TcpOption> = tcp.options().collect::<Result<_, _>>()?;
```

`collect::<Result<Vec<_>, _>>()` stops at the first `Err` and returns it.
That single line replaces a loop with an early return.

Both iterators set `rest = &[]` after an error, so they can't return the
same error forever. The test `truncated_record_yields_one_error_then_stops`
covers this.

### 6. Newtypes

`MacAddr([u8; 6])` and `TcpFlags(u8)` are *newtypes*: they have the same
memory layout as the wrapped type and cost nothing at runtime, but they are
distinct types with their own `Display`. `TcpFlags` implements `BitOr`, so
`TcpFlags::SYN | TcpFlags::ACK` works, and `Display` prints tcpdump-style
`[S.]`.

### 7. Endianness without `ntohs`

Network data is big-endian, and pcap files use the byte order of the
machine that wrote them. Rust has `u16::from_be_bytes` / `from_le_bytes`:
explicit, portable, and with no pointer casts. The pcap reader reads the
magic number once and stores an `Endian` enum to use for every later read.

### 8. Tests at three levels

| Kind | Where | Sees |
|------|-------|------|
| Unit tests | `#[cfg(test)] mod tests` inside each module | private items too |
| Integration tests | `tests/*.rs` | only the public API |
| Doc tests | ` ``` ` blocks in `///` comments | compiled and run by `cargo test` |

`include_bytes!("fixtures/...pcap")` embeds the capture file in the test
binary at compile time, so the test needs no file I/O at runtime.

## C++ comparison

### The typical C++ version

```cpp
#pragma pack(push, 1)
struct ipv4_hdr { uint8_t ver_ihl; uint8_t tos; uint16_t tot_len; /*...*/ uint32_t saddr, daddr; };
#pragma pack(pop)

const ipv4_hdr* ip = reinterpret_cast<const ipv4_hdr*>(buf);
if (len < sizeof(ipv4_hdr)) return -1;   // easy to forget, or to check after use
uint16_t total = ntohs(ip->tot_len);     // easy to forget ntohs
const uint8_t* payload = buf + (ip->ver_ihl & 0xf) * 4;  // IHL not validated
```

Problems the compiler doesn't catch here:

| Bug class | C++ | Rust version |
|-----------|-----|--------------|
| Read past the end of the buffer | Undefined behaviour, silent | Slices are bounds-checked; we check lengths up front and return `Truncated` |
| Misaligned / type-punned access via `reinterpret_cast` | Undefined behaviour (strict aliasing) | No casts: bytes are read with `from_be_bytes` |
| Forgetting `ntohs`/`ntohl` | Wrong values, silent | Every read names its byte order (`be_u16`) |
| View outlives buffer (`string_view` / `span` dangling) | Use-after-free | Compile error (lifetime `'a`) |
| Unhandled protocol value | `switch` without `default` warns, at most | Non-exhaustive `match` is a compile error |
| Errors | `-1` / `errno` / exceptions, easy to ignore | `Result` is `#[must_use]`; ignoring it gives a warning |

### What's similar

- `std::span<const uint8_t>` (C++20) ≈ `&[u8]`, and `std::string_view` ≈
  `&str`. Both are pointer + length. The difference is that Rust checks the
  lifetime and C++ doesn't.
- `std::optional` / `std::expected` (C++23) ≈ `Option` / `Result`.
  Rust's `?` operator is what makes `Result` easy to use. C++ has no
  built-in equivalent.
- Performance is the same: views are two pointers, accessors are inlined,
  and the iterator chains compile to the same loops you'd write by hand.
  The bounds checks are usually removed by the optimizer because `parse()`
  already proved the length.

## Exercises

1. Add an `Ipv6Packet<'a>` parser (fixed 40-byte header) and use it in
   `pcap_dump`.
2. Add VLAN (802.1Q) support: when `EtherType::Vlan`, skip 4 bytes and read
   the inner EtherType.
3. Add a `--filter tcp` flag to `pcap_dump`. Try the `clap` crate
   (`cargo add clap --features derive`) to compare it with hand-written
   argument parsing.
4. Use `std::io::BufReader` to read records from a `File` as a stream
   instead of loading the whole file. Notice how the lifetimes change: the
   records can no longer borrow from one big buffer.
