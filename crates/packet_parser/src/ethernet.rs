//! Ethernet II frames (the layer-2 header on most wired and Wi-Fi captures).
//!
//! ```text
//!  0                   6                  12      14
//! ┌───────────────────┬───────────────────┬───────┬──────────────
//! │ destination MAC   │ source MAC        │ type  │ payload ...
//! └───────────────────┴───────────────────┴───────┴──────────────
//! ```

use std::fmt;

use crate::error::ensure_len;
use crate::{ParseError, be_u16};

pub const HEADER_LEN: usize = 14;

/// A 6-byte hardware address.
///
/// A *newtype* around `[u8; 6]`: same memory layout, but a distinct type
/// with its own `Display`, so a MAC can't be confused with other bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MacAddr(pub [u8; 6]);

impl fmt::Display for MacAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{g:02x}")
    }
}

/// What the Ethernet payload contains.
///
/// `Other(u16)` keeps unknown values instead of failing, so a parser for
/// one protocol doesn't reject everything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EtherType {
    Ipv4,
    Arp,
    Vlan,
    Ipv6,
    Other(u16),
}

impl From<u16> for EtherType {
    fn from(v: u16) -> Self {
        match v {
            0x0800 => Self::Ipv4,
            0x0806 => Self::Arp,
            0x8100 => Self::Vlan,
            0x86dd => Self::Ipv6,
            other => Self::Other(other),
        }
    }
}

/// A borrowed view of an Ethernet II frame.
#[derive(Debug, Clone, Copy)]
pub struct EthernetFrame<'a> {
    header: &'a [u8],
    payload: &'a [u8],
}

impl<'a> EthernetFrame<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self, ParseError> {
        ensure_len("ethernet", buf, HEADER_LEN)?;
        let (header, payload) = buf.split_at(HEADER_LEN);
        Ok(Self { header, payload })
    }

    pub fn destination(&self) -> MacAddr {
        // `try_into` turns a `&[u8]` of length 6 into `[u8; 6]`. It can't
        // fail here because `parse` checked the length.
        MacAddr(
            self.header[0..6]
                .try_into()
                .expect("length checked in parse"),
        )
    }

    pub fn source(&self) -> MacAddr {
        MacAddr(
            self.header[6..12]
                .try_into()
                .expect("length checked in parse"),
        )
    }

    pub fn ether_type(&self) -> EtherType {
        EtherType::from(be_u16(self.header, 12))
    }

    /// Returns `&'a [u8]` rather than `&[u8]`: the result borrows the
    /// *original buffer*, not `self`, so it can outlive this `EthernetFrame`.
    pub fn payload(&self) -> &'a [u8] {
        self.payload
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_header_fields() {
        let mut frame = vec![
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, // dst: broadcast
            0x02, 0x00, 0x00, 0x00, 0x00, 0x01, // src
            0x08, 0x06, // ARP
        ];
        frame.extend_from_slice(b"payload");
        let eth = EthernetFrame::parse(&frame).unwrap();
        assert_eq!(eth.destination().to_string(), "ff:ff:ff:ff:ff:ff");
        assert_eq!(eth.source(), MacAddr([2, 0, 0, 0, 0, 1]));
        assert_eq!(eth.ether_type(), EtherType::Arp);
        assert_eq!(eth.payload(), b"payload");
    }

    #[test]
    fn rejects_short_frame() {
        let err = EthernetFrame::parse(&[0u8; 13]).unwrap_err();
        assert_eq!(
            err,
            ParseError::Truncated {
                layer: "ethernet",
                needed: 14,
                got: 13
            }
        );
    }
}
