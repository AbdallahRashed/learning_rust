//! `tcp_echo`: our TCP stack serving one port on 10.0.0.2.
//!
//! Step 5b: it completes handshakes and refuses closed ports, nothing more.
//!
//! ```sh
//! crates/tcp_stack/scripts/netns.sh bash
//! target/debug/tcp_echo 9000 &
//! nc -v 10.0.0.2 9000     # "succeeded!" (handshake done)
//! nc -v 10.0.0.2 9001     # "Connection refused" (our RST)
//! ```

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
        let conn = match conns.entry(quad) {
            Entry::Occupied(entry) => {
                let conn = entry.into_mut();
                let before = conn.state();
                conn.on_segment(&seg);
                log_transition(quad, before, conn.state());
                conn
            }
            Entry::Vacant(entry) => {
                // if-let chains (edition 2024): a condition and a pattern
                // match in one `if`.
                if seg.destination_port() == port
                    && let Some(conn) = Connection::accept(&seg, tcp::generate_isn())
                {
                    println!("{}: SYN received, mss {}", quad.remote, conn.mss());
                    entry.insert(conn)
                } else {
                    if let Some(rst) = tcp::reset_for(&seg) {
                        send(&tun, quad, &rst)?;
                    }
                    continue;
                }
            }
        };

        while let Some(out) = conn.poll_transmit() {
            send(&tun, quad, &out)?;
        }
        if conn.state() == State::Closed {
            conns.remove(&quad);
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
