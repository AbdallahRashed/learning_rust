//! `pcap_dump`: a tiny tcpdump-like reader for pcap files.
//!
//! ```sh
//! cargo run -p packet_parser --bin pcap_dump -- capture.pcap
//! ```
//!
//! For each packet it prints one summary line, then per-protocol counts and
//! the number of distinct TCP connections.

use std::collections::{BTreeMap, HashSet};
use std::error::Error;
use std::net::Ipv4Addr;
use std::process::ExitCode;

use packet_parser::pcap::{LinkType, PcapFile};
use packet_parser::{
    EtherType, EthernetFrame, IpProtocol, Ipv4Packet, ParseError, TcpSegment, UdpDatagram,
};

/// Running statistics, updated as packets are decoded.
#[derive(Debug, Default)]
struct Stats {
    // BTreeMap keeps the keys sorted, so the summary prints in a stable order.
    per_protocol: BTreeMap<&'static str, usize>,
    // A connection is identified by its 4-tuple. Both directions are stored
    // in one canonical order so A→B and B→A count as one connection.
    tcp_connections: HashSet<(Ipv4Addr, u16, Ipv4Addr, u16)>,
    malformed: usize,
}

impl Stats {
    fn count(&mut self, proto: &'static str) {
        *self.per_protocol.entry(proto).or_insert(0) += 1;
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("usage: pcap_dump <file.pcap>");
        return ExitCode::from(2);
    };
    match run(&path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `Box<dyn Error>` accepts any error type, so `?` works for both
/// `std::io::Error` (reading the file) and our `ParseError`.
fn run(path: &str) -> Result<(), Box<dyn Error>> {
    let bytes = std::fs::read(path)?;
    let pcap = PcapFile::parse(&bytes)?;
    let link = pcap.header().link_type;
    println!(
        "# {path}: link type {link:?}, snaplen {}",
        pcap.header().snaplen
    );

    let mut stats = Stats::default();
    let mut first_ts = None;

    for (index, record) in pcap.records().enumerate() {
        let record = record?;
        let start = *first_ts.get_or_insert(record.timestamp);
        let rel = record.timestamp.saturating_sub(start);

        let line = match decode_link(link, record.data, &mut stats) {
            Ok(line) => line,
            Err(e) => {
                stats.malformed += 1;
                format!("malformed: {e}")
            }
        };
        println!(
            "{:>5} {:>4}.{:06} {line}",
            index + 1,
            rel.as_secs(),
            rel.subsec_micros()
        );
    }

    println!("\n# summary");
    for (proto, n) in &stats.per_protocol {
        println!("#   {proto:<8} {n}");
    }
    println!("#   tcp connections: {}", stats.tcp_connections.len());
    if stats.malformed > 0 {
        println!("#   malformed: {}", stats.malformed);
    }
    Ok(())
}

/// Strip the link-layer header and hand the network-layer bytes on.
fn decode_link(link: LinkType, data: &[u8], stats: &mut Stats) -> Result<String, ParseError> {
    match link {
        LinkType::Ethernet => {
            let eth = EthernetFrame::parse(data)?;
            decode_ether_type(eth.ether_type(), eth.payload(), stats)
        }
        LinkType::RawIp => match data.first().map(|b| b >> 4) {
            Some(4) => decode_ether_type(EtherType::Ipv4, data, stats),
            Some(6) => decode_ether_type(EtherType::Ipv6, data, stats),
            _ => Ok(format!("raw packet, {} bytes", data.len())),
        },
        // Linux "cooked" headers: SLL is 16 bytes with the protocol in the
        // last 2 bytes; SLL2 is 20 bytes with the protocol in the first 2.
        LinkType::LinuxSll if data.len() >= 16 => {
            let proto = u16::from_be_bytes([data[14], data[15]]);
            decode_ether_type(proto.into(), &data[16..], stats)
        }
        LinkType::LinuxSll2 if data.len() >= 20 => {
            let proto = u16::from_be_bytes([data[0], data[1]]);
            decode_ether_type(proto.into(), &data[20..], stats)
        }
        other => Ok(format!("unsupported link type {other:?}")),
    }
}

fn decode_ether_type(
    ether_type: EtherType,
    payload: &[u8],
    stats: &mut Stats,
) -> Result<String, ParseError> {
    match ether_type {
        EtherType::Ipv4 => decode_ipv4(payload, stats),
        EtherType::Arp => {
            stats.count("ARP");
            Ok("ARP".into())
        }
        EtherType::Ipv6 => {
            stats.count("IPv6");
            Ok(format!("IPv6, {} bytes (not decoded)", payload.len()))
        }
        EtherType::Vlan | EtherType::Other(_) => {
            stats.count("other");
            Ok(format!("ethertype {ether_type:?}"))
        }
    }
}

fn decode_ipv4(data: &[u8], stats: &mut Stats) -> Result<String, ParseError> {
    let ip = Ipv4Packet::parse(data)?;
    let (src, dst) = (ip.source(), ip.destination());
    let bad_ip_sum = if ip.checksum_ok() {
        ""
    } else {
        " [bad ip cksum]"
    };

    if ip.fragment_offset() != 0 {
        stats.count("fragment");
        return Ok(format!(
            "{src} > {dst} IPv4 fragment offset {}",
            ip.fragment_offset()
        ));
    }

    let line = match ip.protocol() {
        IpProtocol::Tcp => {
            let tcp = TcpSegment::parse(ip.payload())?;
            stats.count("TCP");
            let (sp, dp) = (tcp.source_port(), tcp.destination_port());
            stats
                .tcp_connections
                .insert(std::cmp::min((src, sp, dst, dp), (dst, dp, src, sp)));

            // Collect the options as strings, or report the first bad one.
            let opts: Vec<String> = tcp
                .options()
                .map(|o| o.map(|o| o.to_string()))
                .collect::<Result<_, _>>()?;
            let opts = if opts.is_empty() {
                String::new()
            } else {
                format!(" <{}>", opts.join(","))
            };
            let ack = if tcp.flags().ack() {
                format!(" ack {}", tcp.acknowledgment_number())
            } else {
                String::new()
            };
            let bad = if tcp.checksum_ok(src, dst) {
                ""
            } else {
                " [bad tcp cksum]"
            };
            format!(
                "{src}:{sp} > {dst}:{dp} TCP {} seq {}{ack} win {} len {}{opts}{bad}",
                tcp.flags(),
                tcp.sequence_number(),
                tcp.window(),
                tcp.payload().len(),
            )
        }
        IpProtocol::Udp => {
            let udp = UdpDatagram::parse(ip.payload())?;
            stats.count("UDP");
            format!(
                "{src}:{} > {dst}:{} UDP len {}",
                udp.source_port(),
                udp.destination_port(),
                udp.payload().len()
            )
        }
        IpProtocol::Icmp => {
            stats.count("ICMP");
            format!("{src} > {dst} ICMP len {}", ip.payload().len())
        }
        IpProtocol::Other(p) => {
            stats.count("other");
            format!("{src} > {dst} IP protocol {p}")
        }
    };
    Ok(line + bad_ip_sum)
}
