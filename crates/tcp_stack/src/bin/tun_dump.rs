//! `tun_dump`: print every packet the kernel routes into a TUN device.
//!
//! ```sh
//! crates/tcp_stack/scripts/netns.sh bash        # shell with tun0 = 10.0.0.1/24
//! cargo run -p tcp_stack --bin tun_dump &       # inside that shell
//! ping -c1 10.0.0.2; nc -w1 10.0.0.2 9000      # generate traffic
//! ```
//!
//! Nothing answers yet, so a TCP client just retransmits its SYN. That's
//! what the next step fixes.

use std::process::ExitCode;

use packet_parser::{IpProtocol, Ipv4Packet, TcpSegment};
use tcp_stack::tun::Tun;

fn main() -> ExitCode {
    let name = std::env::args().nth(1).unwrap_or_else(|| "tun0".to_owned());
    let tun = match Tun::open(&name) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot open {name}: {e}");
            eprintln!("hint: run inside scripts/netns.sh, or see docs/05a-tun-device.md");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("listening on {}", tun.name());

    // 1500 = the interface MTU, so one packet always fits.
    let mut buf = [0u8; 1500];
    loop {
        let n = match tun.recv(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("read error: {e}");
                return ExitCode::FAILURE;
            }
        };
        println!("{}", describe(&buf[..n]));
    }
}

fn describe(packet: &[u8]) -> String {
    let ip = match Ipv4Packet::parse(packet) {
        Ok(ip) => ip,
        // The kernel also sends IPv6 (router solicitations etc.). Skip it.
        Err(_) if packet.first().map(|b| b >> 4) == Some(6) => {
            return format!("IPv6, {} bytes (ignored)", packet.len());
        }
        Err(e) => return format!("malformed: {e}"),
    };
    let (src, dst) = (ip.source(), ip.destination());
    match ip.protocol() {
        IpProtocol::Tcp => match TcpSegment::parse(ip.payload()) {
            Ok(tcp) => format!(
                "{src}:{} > {dst}:{} TCP {} seq {} ack {} win {} len {}{}",
                tcp.source_port(),
                tcp.destination_port(),
                tcp.flags(),
                tcp.sequence_number(),
                tcp.acknowledgment_number(),
                tcp.window(),
                tcp.payload().len(),
                if tcp.checksum_ok(src, dst) {
                    ""
                } else {
                    " [bad cksum]"
                },
            ),
            Err(e) => format!("{src} > {dst} TCP malformed: {e}"),
        },
        other => format!("{src} > {dst} {other:?}, {} bytes", ip.payload().len()),
    }
}
