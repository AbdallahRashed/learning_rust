# Step 5a — TUN device (`crates/tcp_stack`, `tun` module)

## Goal

Get raw IP packets from the kernel into our process, and send packets
back, without the kernel's TCP getting involved. That's what a **TUN
device** is for:

```text
 ┌───────────── network namespace ──────────────┐
 │  nc 10.0.0.2 9000                             │
 │     │ kernel TCP (client side)                │
 │     ▼                                         │
 │  route 10.0.0.0/24 → tun0 (10.0.0.1)          │
 │     │ read()                       ▲ write()  │
 │     ▼                              │          │
 │  our process: Tun ── one IPv4 packet per call │
 │  (pretends to be host 10.0.0.2)               │
 └───────────────────────────────────────────────┘
```

The kernel treats `tun0` like a network card, except that the "wire" is a
file descriptor in our process. So whatever we write must be a valid
IPv4 packet with correct checksums, or the kernel drops it.

TUN carries IP packets (layer 3). Its sibling **TAP** carries Ethernet
frames (layer 2), which would also need ARP. TUN keeps us focused on TCP.

## Running it

### Option A: no sudo, using a network namespace (recommended)

```sh
cargo build -p tcp_stack
crates/tcp_stack/scripts/netns.sh bash        # a shell inside a private netns
# inside:
target/debug/tun_dump &
ping -c1 10.0.0.2
nc -w1 10.0.0.2 9000
```

Output from a real run:

```text
listening on tun0
IPv6, 48 bytes (ignored)
10.0.0.1 > 10.0.0.2 Icmp, 64 bytes
10.0.0.1:42062 > 10.0.0.2:9000 TCP [S] seq 236687897 ack 0 win 64240 len 0
10.0.0.1:42062 > 10.0.0.2:9000 TCP [S] seq 236687897 ack 0 win 64240 len 0
```

Note the **same SYN twice**, about one second apart. Nothing answered, so
the kernel's TCP retransmitted after its initial 1 s retransmission
timeout (RFC 6298). We implement that timer ourselves in step 5d.

`scripts/netns.sh` uses `unshare --user --map-root-user --net`. Inside a
new *user* namespace we are root, and that root has `CAP_NET_ADMIN` over
the new *network* namespace only. We can create `tun0`, set addresses and
routes, and the host network isn't touched. Everything is gone when the
shell exits.

### Option B: on the host, with sudo once

```sh
sudo ip tuntap add dev tun0 mode tun user $USER   # owned by you: no caps needed to attach
sudo ip addr add 10.0.0.1/24 dev tun0
sudo ip link set tun0 up
cargo run -p tcp_stack --bin tun_dump
# clean up: sudo ip link del tun0
```

## How the code works

```rust
let file = OpenOptions::new().read(true).write(true).open("/dev/net/tun")?;
let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
req.ifr_name = "tun0";                               // (copied byte by byte)
req.ifr_ifru.ifru_flags = IFF_TUN | IFF_NO_PI;
unsafe { libc::ioctl(file.as_raw_fd(), libc::TUNSETIFF, &mut req) };
// from now on: file.read() = one packet in, file.write() = one packet out
```

- `IFF_TUN`: IP packets, not Ethernet frames.
- `IFF_NO_PI`: no 4-byte "packet information" header in front of each
  packet.
- If `tun0` already exists (as in both setups above) this *attaches* to it,
  otherwise it creates it.

## Rust concepts in this step

### 1. `unsafe` and FFI

`libc` is a crate of raw C declarations: `ioctl`, `ifreq`, `TUNSETIFF`,
etc. Calling a C function is `unsafe`, because the compiler can't check
what C does with your pointers. Three things in `tun.rs` need `unsafe`:

| Operation | Why it's unsafe | Why it's fine here (the `// SAFETY:` comment) |
|-----------|-----------------|----------------------------------------------|
| `mem::zeroed::<ifreq>()` | All-zero bytes aren't valid for every type (e.g. references, `NonZero`) | `ifreq` is plain integers/arrays/union |
| `libc::ioctl(fd, TUNSETIFF, &mut req)` | Variadic C call; the compiler can't check fd validity or pointer type | fd owned by `file`; `req` outlives the call; the ioctl expects an `ifreq*` |
| `CStr::from_ptr(name.as_ptr())` | Reads until a NUL byte, possibly past the buffer | the kernel NUL-terminates `ifr_name` |

What `unsafe` does **not** do is turn off the borrow checker or type
checking. It only allows five extra operations (dereferencing raw pointers,
calling unsafe functions, and a few others). Each `unsafe` block gets a
`// SAFETY:` comment explaining why its invariants hold, which is the Rust
convention (and clippy can enforce it). The workspace lint
`unsafe_op_in_unsafe_fn = deny` (step 0) forces these blocks to stay
small and explicit.

### 2. A safe wrapper around unsafe code

The rest of the stack only sees:

```rust
pub fn open(name: &str) -> io::Result<Tun>
pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize>
pub fn send(&self, packet: &[u8]) -> io::Result<()>
```

The unsafe code is reviewed once, inside `open()`. A caller can't misuse
`Tun` (pass a bad fd, a bad pointer, or use it after close) without
writing `unsafe` themselves. **That's the main idea of Rust's `unsafe`:
it's contained in a small module behind a safe API**, instead of every
line of a C++ program potentially causing UB.

### 3. RAII without writing `Drop`

`Tun` has no `Drop` impl. It contains a `File`, and `File`'s `Drop` closes
the fd, which detaches from (or destroys) the interface. Composing owned
types gives correct cleanup automatically, much like C++'s "rule of zero".

### 4. `&self` I/O and sharing across threads

`recv`/`send` take `&self`: `std` implements `Read`/`Write` for `&File`,
because the kernel serialises operations on one fd. `File` is `Sync`, so in
step 5d one thread can block in `recv` while another calls `send` on the
same `Tun` with no mutex.

### 5. Validating input before going unsafe

`open()` rejects names ≥ 16 bytes (`IFNAMSIZ`) or containing NUL
*before* building the C struct, so the byte-copy loop can't overflow or
produce a truncated name.

## C++ comparison

The C++ code would make the same `ioctl` call. The difference is what
surrounds it:

```cpp
int fd = open("/dev/net/tun", O_RDWR);           // forget to check -1? silent bug
struct ifreq ifr{};                              // fine
strncpy(ifr.ifr_name, name, IFNAMSIZ);           // name ≥ 16 → no NUL terminator!
ifr.ifr_flags = IFF_TUN | IFF_NO_PI;
if (ioctl(fd, TUNSETIFF, &ifr) < 0) { /* leak fd unless you close it */ }
```

| | C++ | Rust |
|---|---|---|
| Where can UB happen? | Anywhere | Only inside `unsafe { }` blocks (3 small ones, in one file) |
| fd lifetime | Manual `close`, or write your own RAII class | `File` already owns it |
| Error reporting | `-1` + `errno`, easy to ignore | `io::Result`, `last_os_error()`; ignoring it gives a warning |
| Thread sharing | Allowed whether or not it's safe | Allowed because `File: Sync`, checked by the compiler |

## Observations worth remembering

- On loopback (step 3) we saw `[bad tcp cksum]` because of checksum offload.
  On TUN every checksum is valid: the kernel computes them in software,
  since a TUN device advertises no offload features.
- The kernel also sends **IPv6** packets (router solicitations) as soon as
  the link comes up. Our stack only handles IPv4 and ignores the rest.

## Exercises

1. Add a `--pcap out.pcap` flag to `tun_dump` that writes packets in pcap
   format (link type 101 = raw IP), then open the file with `pcap_dump`
   from step 3 and with Wireshark.
2. Answer ICMP echo requests, so `ping 10.0.0.2` works. You need to swap
   addresses, set type 0, and recompute the ICMP and IP checksums.
3. Change the flags to `IFF_TAP` and look at what arrives (ARP!).
