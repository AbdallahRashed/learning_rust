//! Hand-built packets for tests and doc examples.
//!
//! Public so integration tests and other crates in this workspace can reuse
//! them, but hidden from the docs because it is not part of the real API.

use crate::checksum::{Checksum, ipv4_pseudo_header};
use crate::pcap::LinkType;

/// A complete IPv4 + TCP SYN, 192.168.0.2:54321 → 192.168.0.1:80,
/// seq 1000, options MSS 1460 / NOP / wscale 7, valid checksums.
pub fn ipv4_tcp_syn() -> Vec<u8> {
    #[rustfmt::skip]
    let mut tcp = vec![
        0xd4, 0x31,             // src port 54321
        0x00, 0x50,             // dst port 80
        0x00, 0x00, 0x03, 0xe8, // seq 1000
        0x00, 0x00, 0x00, 0x00, // ack 0
        0x70,                   // data offset 7 (28 bytes)
        0x02,                   // flags: SYN
        0xfa, 0xf0,             // window 64240
        0x00, 0x00,             // checksum (filled below)
        0x00, 0x00,             // urgent pointer
        0x02, 0x04, 0x05, 0xb4, // MSS 1460
        0x01,                   // NOP
        0x03, 0x03, 0x07,       // window scale 7
    ];
    let src = [192, 168, 0, 2];
    let dst = [192, 168, 0, 1];
    let tcp_sum = ipv4_pseudo_header(src.into(), dst.into(), 6, tcp.len() as u16)
        .add_bytes(&tcp)
        .finish();
    tcp[16..18].copy_from_slice(&tcp_sum.to_be_bytes());

    let total_len = (20 + tcp.len()) as u16;
    #[rustfmt::skip]
    let mut ip = vec![
        0x45, 0x00,             // version 4, IHL 5, DSCP/ECN 0
        0x00, 0x00,             // total length (filled below)
        0x12, 0x34,             // identification
        0x40, 0x00,             // flags: DF, fragment offset 0
        0x40, 0x06,             // TTL 64, protocol TCP
        0x00, 0x00,             // header checksum (filled below)
    ];
    ip[2..4].copy_from_slice(&total_len.to_be_bytes());
    ip.extend_from_slice(&src);
    ip.extend_from_slice(&dst);
    let ip_sum = Checksum::new().add_bytes(&ip).finish();
    ip[10..12].copy_from_slice(&ip_sum.to_be_bytes());

    ip.extend_from_slice(&tcp);
    ip
}

/// Wrap `ipv4` in an Ethernet II header.
pub fn ethernet_frame(ipv4: &[u8]) -> Vec<u8> {
    let mut frame = vec![
        0x02, 0, 0, 0, 0, 0x01, // dst
        0x02, 0, 0, 0, 0, 0x02, // src
        0x08, 0x00, // IPv4
    ];
    frame.extend_from_slice(ipv4);
    frame
}

/// Build a little-endian, microsecond pcap file.
/// Each record is `(seconds, microseconds, bytes)`.
pub fn pcap_file(link: LinkType, records: &[(u32, u32, &[u8])]) -> Vec<u8> {
    let link: u32 = match link {
        LinkType::Ethernet => 1,
        LinkType::RawIp => 101,
        LinkType::LinuxSll => 113,
        LinkType::LinuxSll2 => 276,
        LinkType::Other(v) => v,
    };
    let mut out = Vec::new();
    out.extend_from_slice(&0xa1b2_c3d4u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes()); // thiszone
    out.extend_from_slice(&0u32.to_le_bytes()); // sigfigs
    out.extend_from_slice(&65535u32.to_le_bytes()); // snaplen
    out.extend_from_slice(&link.to_le_bytes());
    for (secs, usecs, data) in records {
        out.extend_from_slice(&secs.to_le_bytes());
        out.extend_from_slice(&usecs.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}
