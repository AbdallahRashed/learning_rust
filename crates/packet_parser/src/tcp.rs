//! TCP segments (RFC 9293).
//!
//! ```text
//!  0                   1                   2                   3
//!  0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
//! +-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
//! |          Source Port          |       Destination Port        |
//! |                        Sequence Number                        |
//! |                    Acknowledgment Number                      |
//! |  Data |       |C|E|U|A|P|R|S|F|                               |
//! | Offset| Rsrvd |W|C|R|C|S|S|Y|I|            Window             |
//! |                       |R|E|G|K|H|T|N|N|                       |
//! |           Checksum            |         Urgent Pointer        |
//! |                    Options (if Data Offset > 5)               |
//! +-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
//! ```

use std::fmt;
use std::net::Ipv4Addr;
use std::ops::BitOr;

use crate::checksum::ipv4_pseudo_header;
use crate::error::ensure_len;
use crate::{ParseError, be_u16, be_u32};

pub const MIN_HEADER_LEN: usize = 20;

/// The 8 TCP control bits.
///
/// A newtype over `u8` with named constants, so flags print nicely and
/// can't be confused with other bytes. Combine them with `|`, like C++
/// bitmask enums.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TcpFlags(pub u8);

impl TcpFlags {
    pub const FIN: Self = Self(0x01);
    pub const SYN: Self = Self(0x02);
    pub const RST: Self = Self(0x04);
    pub const PSH: Self = Self(0x08);
    pub const ACK: Self = Self(0x10);
    pub const URG: Self = Self(0x20);
    pub const ECE: Self = Self(0x40);
    pub const CWR: Self = Self(0x80);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn fin(self) -> bool {
        self.contains(Self::FIN)
    }
    pub fn syn(self) -> bool {
        self.contains(Self::SYN)
    }
    pub fn rst(self) -> bool {
        self.contains(Self::RST)
    }
    pub fn psh(self) -> bool {
        self.contains(Self::PSH)
    }
    pub fn ack(self) -> bool {
        self.contains(Self::ACK)
    }
}

impl BitOr for TcpFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// tcpdump-style flags: `S` SYN, `F` FIN, `R` RST, `P` PSH, `.` ACK,
/// `U` URG, `E` ECE, `W` CWR. For example a SYN-ACK prints as `[S.]`.
impl fmt::Display for TcpFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const NAMES: [(TcpFlags, char); 8] = [
            (TcpFlags::SYN, 'S'),
            (TcpFlags::FIN, 'F'),
            (TcpFlags::RST, 'R'),
            (TcpFlags::PSH, 'P'),
            (TcpFlags::ACK, '.'),
            (TcpFlags::URG, 'U'),
            (TcpFlags::ECE, 'E'),
            (TcpFlags::CWR, 'W'),
        ];
        f.write_str("[")?;
        for (flag, c) in NAMES {
            if self.contains(flag) {
                write!(f, "{c}")?;
            }
        }
        f.write_str("]")
    }
}

impl fmt::Debug for TcpFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TcpFlags({self})")
    }
}

/// One entry from the TCP options area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpOption<'a> {
    EndOfList,
    Nop,
    MaxSegmentSize(u16),
    WindowScale(u8),
    SackPermitted,
    Sack(&'a [u8]),
    Timestamps { value: u32, echo_reply: u32 },
    Unknown { kind: u8, data: &'a [u8] },
}

impl fmt::Display for TcpOption<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EndOfList => f.write_str("eol"),
            Self::Nop => f.write_str("nop"),
            Self::MaxSegmentSize(mss) => write!(f, "mss {mss}"),
            Self::WindowScale(s) => write!(f, "wscale {s}"),
            Self::SackPermitted => f.write_str("sackOK"),
            Self::Sack(blocks) => write!(f, "sack {}", blocks.len() / 8),
            Self::Timestamps { value, echo_reply } => write!(f, "TS val {value} ecr {echo_reply}"),
            Self::Unknown { kind, data } => write!(f, "opt-{kind}:{}", data.len()),
        }
    }
}

/// Iterator over the TCP options area.
///
/// Implementing `Iterator` gives `for` loops, `.collect()`, `.filter()`
/// and the other iterator methods with no extra code. Malformed options
/// yield an `Err` and stop the iteration.
#[derive(Debug, Clone)]
pub struct TcpOptions<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for TcpOptions<'a> {
    type Item = Result<TcpOption<'a>, ParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        let (&kind, after_kind) = self.rest.split_first()?;
        match kind {
            0 => {
                // End of option list: anything after it is padding.
                self.rest = &[];
                Some(Ok(TcpOption::EndOfList))
            }
            1 => {
                self.rest = after_kind;
                Some(Ok(TcpOption::Nop))
            }
            _ => {
                // Every other option is kind, length, data, where the
                // length counts the kind and length bytes too.
                let Some(&len) = after_kind.first() else {
                    self.rest = &[];
                    return Some(Err(ParseError::Truncated {
                        layer: "tcp option",
                        needed: 2,
                        got: 1,
                    }));
                };
                let len = usize::from(len);
                if len < 2 || len > self.rest.len() {
                    self.rest = &[];
                    return Some(Err(ParseError::InvalidField {
                        layer: "tcp option",
                        field: "length",
                        value: len as u32,
                    }));
                }
                let data = &self.rest[2..len];
                self.rest = &self.rest[len..];
                let opt = match (kind, data.len()) {
                    (2, 2) => TcpOption::MaxSegmentSize(be_u16(data, 0)),
                    (3, 1) => TcpOption::WindowScale(data[0]),
                    (4, 0) => TcpOption::SackPermitted,
                    (5, _) => TcpOption::Sack(data),
                    (8, 8) => TcpOption::Timestamps {
                        value: be_u32(data, 0),
                        echo_reply: be_u32(data, 4),
                    },
                    _ => TcpOption::Unknown { kind, data },
                };
                Some(Ok(opt))
            }
        }
    }
}

/// A borrowed, validated view of a TCP segment.
#[derive(Debug, Clone, Copy)]
pub struct TcpSegment<'a> {
    header: &'a [u8],
    payload: &'a [u8],
}

impl<'a> TcpSegment<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self, ParseError> {
        ensure_len("tcp", buf, MIN_HEADER_LEN)?;
        let header_len = usize::from(buf[12] >> 4) * 4;
        if header_len < MIN_HEADER_LEN {
            return Err(ParseError::InvalidField {
                layer: "tcp",
                field: "data_offset",
                value: (header_len / 4) as u32,
            });
        }
        ensure_len("tcp", buf, header_len)?;
        let (header, payload) = buf.split_at(header_len);
        Ok(Self { header, payload })
    }

    pub fn source_port(&self) -> u16 {
        be_u16(self.header, 0)
    }

    pub fn destination_port(&self) -> u16 {
        be_u16(self.header, 2)
    }

    pub fn sequence_number(&self) -> u32 {
        be_u32(self.header, 4)
    }

    pub fn acknowledgment_number(&self) -> u32 {
        be_u32(self.header, 8)
    }

    pub fn header_len(&self) -> usize {
        self.header.len()
    }

    pub fn flags(&self) -> TcpFlags {
        TcpFlags(self.header[13])
    }

    pub fn window(&self) -> u16 {
        be_u16(self.header, 14)
    }

    pub fn checksum(&self) -> u16 {
        be_u16(self.header, 16)
    }

    pub fn urgent_pointer(&self) -> u16 {
        be_u16(self.header, 18)
    }

    pub fn options(&self) -> TcpOptions<'a> {
        TcpOptions {
            rest: &self.header[MIN_HEADER_LEN..],
        }
    }

    pub fn payload(&self) -> &'a [u8] {
        self.payload
    }

    /// Verify the checksum. TCP's checksum covers a pseudo-header made from
    /// the IP addresses, so the caller has to supply them.
    pub fn checksum_ok(&self, src: Ipv4Addr, dst: Ipv4Addr) -> bool {
        let len = (self.header.len() + self.payload.len()) as u16;
        ipv4_pseudo_header(src, dst, 6, len)
            .add_bytes(self.header)
            .add_bytes(self.payload)
            .finish()
            == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Ipv4Packet, testutil};

    #[test]
    fn parses_syn_with_options() {
        let bytes = testutil::ipv4_tcp_syn();
        let ip = Ipv4Packet::parse(&bytes).unwrap();
        let tcp = TcpSegment::parse(ip.payload()).unwrap();

        assert_eq!(tcp.source_port(), 54321);
        assert_eq!(tcp.destination_port(), 80);
        assert_eq!(tcp.sequence_number(), 1000);
        assert_eq!(tcp.flags(), TcpFlags::SYN);
        assert_eq!(tcp.flags().to_string(), "[S]");
        assert_eq!(tcp.window(), 64240);
        assert!(tcp.payload().is_empty());
        assert!(tcp.checksum_ok(ip.source(), ip.destination()));

        let opts: Vec<_> = tcp.options().collect::<Result<_, _>>().unwrap();
        assert_eq!(
            opts,
            vec![
                TcpOption::MaxSegmentSize(1460),
                TcpOption::Nop,
                TcpOption::WindowScale(7),
            ]
        );
    }

    #[test]
    fn flags_display_like_tcpdump() {
        assert_eq!((TcpFlags::SYN | TcpFlags::ACK).to_string(), "[S.]");
        assert_eq!(
            (TcpFlags::FIN | TcpFlags::PSH | TcpFlags::ACK).to_string(),
            "[FP.]"
        );
    }

    #[test]
    fn malformed_option_length_is_an_error() {
        // kind=2 (MSS) with length 9, but only 2 bytes left
        let mut it = TcpOptions { rest: &[2, 9] };
        assert!(matches!(
            it.next(),
            Some(Err(ParseError::InvalidField {
                field: "length",
                ..
            }))
        ));
        assert!(it.next().is_none());
    }

    #[test]
    fn rejects_data_offset_past_end() {
        let mut bytes = [0u8; 20];
        bytes[12] = 0xf0; // data offset 15 words = 60 bytes
        assert!(matches!(
            TcpSegment::parse(&bytes),
            Err(ParseError::Truncated { needed: 60, .. })
        ));
    }
}
