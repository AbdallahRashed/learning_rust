//! Integration tests: these see the crate only through its public API, the
//! same way a user of the crate would.
//!
//! The fixture is a real capture from `tcpdump -i lo` while a client sent
//! "hello rust" to an echo server on 127.0.0.1:8080, then sent one UDP
//! datagram to port 9999.

use packet_parser::pcap::{LinkType, PcapFile};
use packet_parser::{EtherType, EthernetFrame, IpProtocol, Ipv4Packet, TcpFlags, TcpSegment};

const FIXTURE: &[u8] = include_bytes!("fixtures/loopback_tcp_echo.pcap");

/// Decode every TCP segment in the fixture.
fn tcp_segments(pcap: &PcapFile<'static>) -> Vec<TcpSegment<'static>> {
    pcap.records()
        .map(|r| r.expect("valid record"))
        .filter_map(|r| {
            let eth = EthernetFrame::parse(r.data).ok()?;
            (eth.ether_type() == EtherType::Ipv4).then_some(())?;
            let ip = Ipv4Packet::parse(eth.payload()).ok()?;
            (ip.protocol() == IpProtocol::Tcp).then_some(())?;
            TcpSegment::parse(ip.payload()).ok()
        })
        .collect()
}

#[test]
fn fixture_header() {
    let pcap = PcapFile::parse(FIXTURE).unwrap();
    assert_eq!(pcap.header().link_type, LinkType::Ethernet);
    assert_eq!(pcap.records().count(), 11);
}

#[test]
fn tcp_conversation_follows_the_textbook() {
    let pcap = PcapFile::parse(FIXTURE).unwrap();
    let segs = tcp_segments(&pcap);
    let flags: Vec<String> = segs.iter().map(|s| s.flags().to_string()).collect();
    assert_eq!(
        flags,
        [
            "[S]", "[S.]", "[.]", // 3-way handshake
            "[P.]", "[.]", // client data + ACK
            "[P.]", "[.]", // server echo + ACK
            "[F.]", "[F.]", "[.]", // close
        ]
    );

    let (syn, syn_ack) = (&segs[0], &segs[1]);
    // The SYN-ACK acknowledges the client's ISN + 1 (a SYN uses one
    // sequence number even though it carries no data).
    assert_eq!(
        syn_ack.acknowledgment_number(),
        syn.sequence_number().wrapping_add(1)
    );
    assert!(syn_ack.flags().contains(TcpFlags::SYN | TcpFlags::ACK));

    assert_eq!(segs[3].payload(), b"hello rust");
    assert_eq!(segs[5].payload(), b"echo: hello rust");
}
