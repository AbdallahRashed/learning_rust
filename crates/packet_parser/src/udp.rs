//! UDP datagrams (RFC 768).
//!
//! ```text
//! ┌──────────────┬──────────────┬──────────────┬──────────────┬─────────
//! │ source port  │ dest port    │ length       │ checksum     │ data ...
//! └──────────────┴──────────────┴──────────────┴──────────────┴─────────
//! ```

use crate::error::ensure_len;
use crate::{ParseError, be_u16};

pub const HEADER_LEN: usize = 8;

#[derive(Debug, Clone, Copy)]
pub struct UdpDatagram<'a> {
    header: &'a [u8],
    payload: &'a [u8],
}

impl<'a> UdpDatagram<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self, ParseError> {
        ensure_len("udp", buf, HEADER_LEN)?;
        let len = usize::from(be_u16(buf, 4));
        if len < HEADER_LEN {
            return Err(ParseError::InvalidField {
                layer: "udp",
                field: "length",
                value: len as u32,
            });
        }
        ensure_len("udp", buf, len)?;
        Ok(Self {
            header: &buf[..HEADER_LEN],
            payload: &buf[HEADER_LEN..len],
        })
    }

    pub fn source_port(&self) -> u16 {
        be_u16(self.header, 0)
    }

    pub fn destination_port(&self) -> u16 {
        be_u16(self.header, 2)
    }

    pub fn length(&self) -> u16 {
        be_u16(self.header, 4)
    }

    pub fn checksum(&self) -> u16 {
        be_u16(self.header, 6)
    }

    pub fn payload(&self) -> &'a [u8] {
        self.payload
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dns_like_datagram() {
        let bytes = [
            0xc3, 0x50, // src 50000
            0x00, 0x35, // dst 53
            0x00, 0x0b, // len 11 (8 header + 3 data)
            0x00, 0x00, // checksum (0 = not computed)
            b'a', b'b', b'c', 0xee, // 0xee: trailing byte past `length`
        ];
        let udp = UdpDatagram::parse(&bytes).unwrap();
        assert_eq!(udp.source_port(), 50000);
        assert_eq!(udp.destination_port(), 53);
        assert_eq!(udp.payload(), b"abc");
    }

    #[test]
    fn rejects_length_smaller_than_header() {
        let bytes = [0, 1, 0, 2, 0, 4, 0, 0];
        assert!(UdpDatagram::parse(&bytes).is_err());
    }
}
