//! Building outgoing packets: the inverse of `packet_parser`.
//!
//! The TCP state machine produces [`Segment`] values (plain data). This
//! module serialises them into IPv4 + TCP bytes with correct checksums,
//! ready for `Tun::send`.

use std::net::SocketAddrV4;

use packet_parser::TcpFlags;
use packet_parser::checksum::{Checksum, ipv4_pseudo_header};

use crate::seq::Seq;

const IPV4_HEADER_LEN: usize = 20;
const TCP_HEADER_LEN: usize = 20;
const TTL: u8 = 64;

/// A TCP segment we want to send, independent of addresses and byte layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub seq: Seq,
    pub ack: Seq,
    pub flags: TcpFlags,
    pub window: u16,
    /// MSS option, only sent on SYN segments.
    pub mss: Option<u16>,
    pub payload: Vec<u8>,
}

impl Segment {
    /// How many sequence numbers this segment uses: one per payload byte,
    /// plus one each for SYN and FIN.
    pub fn seq_len(&self) -> u32 {
        self.payload.len() as u32 + u32::from(self.flags.syn()) + u32::from(self.flags.fin())
    }
}

/// Serialise `seg` into a complete IPv4 packet from `src` to `dst`.
pub fn build_packet(src: SocketAddrV4, dst: SocketAddrV4, seg: &Segment) -> Vec<u8> {
    let options_len = if seg.mss.is_some() { 4 } else { 0 };
    let tcp_len = TCP_HEADER_LEN + options_len + seg.payload.len();
    let total_len = IPV4_HEADER_LEN + tcp_len;
    let mut pkt = Vec::with_capacity(total_len);

    // IPv4 header
    pkt.push(0x45); // version 4, IHL 5
    pkt.push(0); // DSCP/ECN
    pkt.extend_from_slice(&(total_len as u16).to_be_bytes());
    pkt.extend_from_slice(&[0, 0]); // identification (unused with DF)
    pkt.extend_from_slice(&[0x40, 0]); // flags: DF, fragment offset 0
    pkt.push(TTL);
    pkt.push(6); // protocol: TCP
    pkt.extend_from_slice(&[0, 0]); // header checksum, filled below
    pkt.extend_from_slice(&src.ip().octets());
    pkt.extend_from_slice(&dst.ip().octets());
    let ip_sum = Checksum::new().add_bytes(&pkt).finish();
    pkt[10..12].copy_from_slice(&ip_sum.to_be_bytes());

    // TCP header
    let tcp_start = pkt.len();
    pkt.extend_from_slice(&src.port().to_be_bytes());
    pkt.extend_from_slice(&dst.port().to_be_bytes());
    pkt.extend_from_slice(&seg.seq.0.to_be_bytes());
    pkt.extend_from_slice(&seg.ack.0.to_be_bytes());
    let data_offset_words = ((TCP_HEADER_LEN + options_len) / 4) as u8;
    pkt.push(data_offset_words << 4);
    pkt.push(seg.flags.0);
    pkt.extend_from_slice(&seg.window.to_be_bytes());
    pkt.extend_from_slice(&[0, 0]); // checksum, filled below
    pkt.extend_from_slice(&[0, 0]); // urgent pointer
    if let Some(mss) = seg.mss {
        pkt.extend_from_slice(&[2, 4]); // kind = MSS, length = 4
        pkt.extend_from_slice(&mss.to_be_bytes());
    }
    pkt.extend_from_slice(&seg.payload);

    let tcp_sum = ipv4_pseudo_header(*src.ip(), *dst.ip(), 6, tcp_len as u16)
        .add_bytes(&pkt[tcp_start..])
        .finish();
    pkt[tcp_start + 16..tcp_start + 18].copy_from_slice(&tcp_sum.to_be_bytes());
    pkt
}

#[cfg(test)]
mod tests {
    use super::*;
    use packet_parser::{IpProtocol, Ipv4Packet, TcpOption, TcpSegment};

    /// Round trip: whatever we build, step 3's parser must read back
    /// identically, with valid checksums.
    #[test]
    fn built_packet_parses_back() {
        let src: SocketAddrV4 = "10.0.0.2:9000".parse().unwrap();
        let dst: SocketAddrV4 = "10.0.0.1:41000".parse().unwrap();
        let seg = Segment {
            seq: Seq(7),
            ack: Seq(u32::MAX),
            flags: TcpFlags::SYN | TcpFlags::ACK,
            window: 1234,
            mss: Some(1460),
            payload: b"odd".to_vec(), // odd length exercises checksum padding
        };
        let bytes = build_packet(src, dst, &seg);

        let ip = Ipv4Packet::parse(&bytes).unwrap();
        assert!(ip.checksum_ok());
        assert_eq!(ip.protocol(), IpProtocol::Tcp);
        assert_eq!((ip.source(), ip.destination()), (*src.ip(), *dst.ip()));

        let tcp = TcpSegment::parse(ip.payload()).unwrap();
        assert!(tcp.checksum_ok(ip.source(), ip.destination()));
        assert_eq!(tcp.source_port(), 9000);
        assert_eq!(tcp.destination_port(), 41000);
        assert_eq!(tcp.sequence_number(), 7);
        assert_eq!(tcp.acknowledgment_number(), u32::MAX);
        assert_eq!(tcp.flags(), seg.flags);
        assert_eq!(tcp.window(), 1234);
        assert_eq!(tcp.payload(), b"odd");
        let opts: Vec<_> = tcp.options().map(Result::unwrap).collect();
        assert_eq!(opts, [TcpOption::MaxSegmentSize(1460)]);
        assert_eq!(seg.seq_len(), 4); // SYN + 3 bytes
    }
}
