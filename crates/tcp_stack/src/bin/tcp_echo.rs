//! `tcp_echo`: our TCP stack serving an echo service on 10.0.0.2.
//!
//! Every byte a client sends comes back; when the client closes, we close.
//!
//! ```sh
//! crates/tcp_stack/scripts/netns.sh bash
//! target/debug/tcp_echo 9000 &
//! nc 10.0.0.2 9000        # type lines, they come back
//! nc -v 10.0.0.2 9001     # "Connection refused" (our RST)
//! ```
//!
//! This is a single-threaded event loop that calls the sans-IO
//! `Connection` directly. Step 5d hides it behind a socket API.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::error::Error;
use std::net::SocketAddrV4;

use packet_parser::{IpProtocol, Ipv4Packet, TcpSegment};
use tcp_stack::tcp::{self, Connection, Quad, State};
use tcp_stack::tun::Tun;
use tcp_stack::wire::{Segment, build_packet};

fn main() -> Result<(), Box<dyn Error>> {
    let port: u16 = match std::env::args().nth(1) {
        Some(p) => p.parse()?,
        None => 9000,
    };
    let tun = Tun::open("tun0")?;
    eprintln!("listening on 10.0.0.2:{port} (via {})", tun.name());

    let mut conns: HashMap<Quad, Connection> = HashMap::new();
    let mut buf = [0u8; 1500];

    loop {
        let n = tun.recv(&mut buf)?;
        // `let ... else`: bind on success, otherwise skip this packet.
        let Ok(ip) = Ipv4Packet::parse(&buf[..n]) else {
            continue;
        };
        if ip.protocol() != IpProtocol::Tcp {
            continue;
        }
        let Ok(seg) = TcpSegment::parse(ip.payload()) else {
            continue;
        };
        if !seg.checksum_ok(ip.source(), ip.destination()) {
            eprintln!("dropping segment with bad checksum");
            continue;
        }

        // Addresses from *our* point of view.
        let quad = Quad {
            local: SocketAddrV4::new(ip.destination(), seg.destination_port()),
            remote: SocketAddrV4::new(ip.source(), seg.source_port()),
        };

        // The Entry API looks up the key once and then either updates or
        // inserts, with no second hash lookup.
        let (conn, before) = match conns.entry(quad) {
            Entry::Occupied(entry) => {
                let conn = entry.into_mut();
                let before = conn.state();
                conn.on_segment(&seg);
                (conn, Some(before))
            }
            Entry::Vacant(entry) => {
                // if-let chains (edition 2024): a condition and a pattern
                // match in one `if`.
                if seg.destination_port() == port
                    && let Some(conn) = Connection::accept(&seg, tcp::generate_isn())
                {
                    println!("{}: SYN received, mss {}", quad.remote, conn.mss());
                    (entry.insert(conn), None)
                } else {
                    if let Some(rst) = tcp::reset_for(&seg) {
                        send(&tun, quad, &rst)?;
                    }
                    continue;
                }
            }
        };

        echo(conn, quad);
        while let Some(out) = conn.poll_transmit() {
            send(&tun, quad, &out)?;
        }
        if let Some(before) = before {
            log_transition(quad, before, conn.state());
        }

        // TIME-WAIT should linger for 2·MSL to re-ACK a lost final FIN.
        // Without timers (step 5d) we simply forget the connection.
        if matches!(conn.state(), State::Closed | State::TimeWait) {
            conns.remove(&quad);
        }
    }
}

/// The "application": move bytes from the receive buffer to the send
/// buffer, and close when the client has finished sending.
///
/// We only read as much as the send buffer can take. If the client sends
/// faster than it reads, data stays in our receive buffer, our advertised
/// window shrinks to zero, and the client's TCP stops sending. That's flow
/// control working end to end.
fn echo(conn: &mut Connection, quad: Quad) {
    let mut buf = [0u8; 4096];
    loop {
        let room = conn.send_space().min(buf.len());
        if room == 0 {
            return;
        }
        match conn.read(&mut buf[..room]) {
            Ok(0) => {
                if conn.state() == State::CloseWait {
                    println!("{}: client finished sending, closing", quad.remote);
                }
                conn.close();
                return;
            }
            Ok(n) => {
                let written = conn.write(&buf[..n]).unwrap_or(0);
                debug_assert_eq!(written, n, "send_space() said it fits");
            }
            // WouldBlock: nothing more to read now. ConnectionReset: the
            // connection is gone and the loop will remove it.
            Err(_) => return,
        }
    }
}

fn send(tun: &Tun, quad: Quad, seg: &Segment) -> std::io::Result<()> {
    tun.send(&build_packet(quad.local, quad.remote, seg))
}

fn log_transition(quad: Quad, before: State, after: State) {
    if before != after {
        println!("{}: {before:?} -> {after:?}", quad.remote);
    }
}
