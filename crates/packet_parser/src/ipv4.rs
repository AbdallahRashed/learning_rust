//! IPv4 packets (RFC 791).
//!
//! ```text
//!  0                   1                   2                   3
//!  0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
//! +-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
//! |Version|  IHL  |    DSCP/ECN   |          Total Length         |
//! |         Identification        |Flags|      Fragment Offset    |
//! |  Time to Live |    Protocol   |         Header Checksum       |
//! |                       Source Address                          |
//! |                    Destination Address                        |
//! |                    Options (if IHL > 5)                       |
//! +-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
//! ```

use std::net::Ipv4Addr;

use crate::checksum::Checksum;
use crate::error::ensure_len;
use crate::{ParseError, be_u16};

pub const MIN_HEADER_LEN: usize = 20;

/// The `Protocol` field: which transport header follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IpProtocol {
    Icmp,
    Tcp,
    Udp,
    Other(u8),
}

impl From<u8> for IpProtocol {
    fn from(v: u8) -> Self {
        match v {
            1 => Self::Icmp,
            6 => Self::Tcp,
            17 => Self::Udp,
            other => Self::Other(other),
        }
    }
}

impl From<IpProtocol> for u8 {
    fn from(p: IpProtocol) -> u8 {
        match p {
            IpProtocol::Icmp => 1,
            IpProtocol::Tcp => 6,
            IpProtocol::Udp => 17,
            IpProtocol::Other(v) => v,
        }
    }
}

/// A borrowed, validated view of an IPv4 packet.
///
/// Created only through [`Ipv4Packet::parse`], so every instance has a
/// valid header length and total length. Accessors read straight from the
/// borrowed bytes.
#[derive(Debug, Clone, Copy)]
pub struct Ipv4Packet<'a> {
    header: &'a [u8],
    payload: &'a [u8],
}

impl<'a> Ipv4Packet<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self, ParseError> {
        ensure_len("ipv4", buf, MIN_HEADER_LEN)?;

        let version = buf[0] >> 4;
        if version != 4 {
            return Err(ParseError::InvalidField {
                layer: "ipv4",
                field: "version",
                value: version.into(),
            });
        }

        // IHL counts 32-bit words, so multiply by 4 to get bytes.
        let header_len = usize::from(buf[0] & 0x0f) * 4;
        if header_len < MIN_HEADER_LEN {
            return Err(ParseError::InvalidField {
                layer: "ipv4",
                field: "ihl",
                value: (header_len / 4) as u32,
            });
        }

        let total_len = usize::from(be_u16(buf, 2));
        if total_len < header_len {
            return Err(ParseError::InvalidField {
                layer: "ipv4",
                field: "total_length",
                value: total_len as u32,
            });
        }
        ensure_len("ipv4", buf, total_len)?;

        // Slice to `total_len`, not `buf.len()`: Ethernet pads short frames
        // to 60 bytes, and those padding bytes are not IP payload.
        Ok(Self {
            header: &buf[..header_len],
            payload: &buf[header_len..total_len],
        })
    }

    pub fn header_len(&self) -> usize {
        self.header.len()
    }

    pub fn total_len(&self) -> u16 {
        be_u16(self.header, 2)
    }

    pub fn identification(&self) -> u16 {
        be_u16(self.header, 4)
    }

    pub fn dont_fragment(&self) -> bool {
        self.header[6] & 0x40 != 0
    }

    pub fn more_fragments(&self) -> bool {
        self.header[6] & 0x20 != 0
    }

    /// Fragment offset in bytes (the field counts 8-byte units).
    pub fn fragment_offset(&self) -> u16 {
        (be_u16(self.header, 6) & 0x1fff) * 8
    }

    pub fn ttl(&self) -> u8 {
        self.header[8]
    }

    pub fn protocol(&self) -> IpProtocol {
        IpProtocol::from(self.header[9])
    }

    pub fn header_checksum(&self) -> u16 {
        be_u16(self.header, 10)
    }

    pub fn source(&self) -> Ipv4Addr {
        Ipv4Addr::new(
            self.header[12],
            self.header[13],
            self.header[14],
            self.header[15],
        )
    }

    pub fn destination(&self) -> Ipv4Addr {
        Ipv4Addr::new(
            self.header[16],
            self.header[17],
            self.header[18],
            self.header[19],
        )
    }

    pub fn options(&self) -> &'a [u8] {
        &self.header[MIN_HEADER_LEN..]
    }

    pub fn payload(&self) -> &'a [u8] {
        self.payload
    }

    /// True if the header checksum is correct.
    ///
    /// Not checked in `parse`: captures taken on the sending host often
    /// show wrong checksums because the NIC fills them in later
    /// ("checksum offload"). The caller decides whether that matters.
    pub fn checksum_ok(&self) -> bool {
        Checksum::new().add_bytes(self.header).finish() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn parses_fields() {
        let bytes = testutil::ipv4_tcp_syn();
        let ip = Ipv4Packet::parse(&bytes).unwrap();
        assert_eq!(ip.header_len(), 20);
        assert_eq!(ip.protocol(), IpProtocol::Tcp);
        assert_eq!(ip.source(), Ipv4Addr::new(192, 168, 0, 2));
        assert_eq!(ip.destination(), Ipv4Addr::new(192, 168, 0, 1));
        assert_eq!(ip.ttl(), 64);
        assert!(ip.dont_fragment());
        assert!(ip.checksum_ok());
    }

    #[test]
    fn ignores_trailing_link_layer_padding() {
        let mut bytes = testutil::ipv4_tcp_syn();
        let real_len = bytes.len();
        bytes.extend_from_slice(&[0; 6]);
        let ip = Ipv4Packet::parse(&bytes).unwrap();
        assert_eq!(ip.header_len() + ip.payload().len(), real_len);
    }

    #[test]
    fn detects_corrupted_checksum() {
        let mut bytes = testutil::ipv4_tcp_syn();
        bytes[8] ^= 0xff; // flip the TTL
        assert!(!Ipv4Packet::parse(&bytes).unwrap().checksum_ok());
    }

    #[test]
    fn rejects_wrong_version_and_bad_lengths() {
        let mut v6 = testutil::ipv4_tcp_syn();
        v6[0] = 0x65;
        assert!(matches!(
            Ipv4Packet::parse(&v6),
            Err(ParseError::InvalidField {
                field: "version",
                ..
            })
        ));

        let mut short_ihl = testutil::ipv4_tcp_syn();
        short_ihl[0] = 0x44;
        assert!(matches!(
            Ipv4Packet::parse(&short_ihl),
            Err(ParseError::InvalidField { field: "ihl", .. })
        ));

        let bytes = testutil::ipv4_tcp_syn();
        assert!(matches!(
            Ipv4Packet::parse(&bytes[..bytes.len() - 1]),
            Err(ParseError::Truncated { .. })
        ));
    }
}
