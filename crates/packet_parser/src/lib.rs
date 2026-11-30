//! Zero-copy parsers for network packets.
//!
//! Every parser takes a byte slice `&'a [u8]` and returns a *view* type (for
//! example [`Ipv4Packet<'a>`]) that borrows the input. Nothing is copied, and
//! the borrow checker guarantees that a view never outlives its buffer.
//!
//! ```
//! use packet_parser::{Ipv4Packet, TcpSegment, IpProtocol};
//!
//! # let bytes = packet_parser::testutil::ipv4_tcp_syn();
//! let ip = Ipv4Packet::parse(&bytes)?;
//! assert_eq!(ip.protocol(), IpProtocol::Tcp);
//! let tcp = TcpSegment::parse(ip.payload())?;
//! assert!(tcp.flags().syn());
//! # Ok::<(), packet_parser::ParseError>(())
//! ```
//!
//! Layering (each layer's `payload()` is the next layer's input):
//!
//! ```text
//! pcap record ─► EthernetFrame ─► Ipv4Packet ─► TcpSegment / UdpDatagram
//! ```

pub mod checksum;
mod error;
pub mod ethernet;
pub mod ipv4;
pub mod pcap;
pub mod tcp;
pub mod udp;

#[doc(hidden)]
pub mod testutil;

pub use error::ParseError;
pub use ethernet::{EtherType, EthernetFrame, MacAddr};
pub use ipv4::{IpProtocol, Ipv4Packet};
pub use tcp::{TcpFlags, TcpOption, TcpSegment};
pub use udp::UdpDatagram;

/// Read a big-endian ("network byte order") `u16` at `offset`.
///
/// Callers check the length first, so the indexing cannot panic.
#[inline]
pub(crate) fn be_u16(buf: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([buf[offset], buf[offset + 1]])
}

/// Read a big-endian `u32` at `offset`.
#[inline]
pub(crate) fn be_u32(buf: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}
