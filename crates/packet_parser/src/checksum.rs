//! The Internet checksum (RFC 1071), used by IPv4, TCP and UDP.
//!
//! It is the one's-complement sum of all 16-bit big-endian words, then
//! inverted. To *verify*, sum everything including the stored checksum:
//! a valid packet sums to zero.

use std::net::Ipv4Addr;

/// Incremental checksum calculator.
///
/// Builder-style API so a header and payload stored in different buffers can
/// be checksummed without first copying them into one buffer:
///
/// ```
/// use packet_parser::checksum::Checksum;
/// let sum = Checksum::new().add_bytes(&[0x45, 0x00]).add_bytes(&[0x00, 0x1c]).finish();
/// assert_eq!(sum, !0x451c);
/// ```
#[derive(Debug, Default, Clone)]
pub struct Checksum {
    // u64 so we can add many words before folding without overflow.
    sum: u64,
    // An odd trailing byte from the previous `add_bytes` call, waiting to be
    // paired with the first byte of the next call.
    pending: Option<u8>,
}

impl Checksum {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a slice of bytes. Slices of odd length are handled correctly
    /// across calls.
    pub fn add_bytes(mut self, mut data: &[u8]) -> Self {
        if let Some(hi) = self.pending.take() {
            match data.split_first() {
                Some((&lo, rest)) => {
                    self.sum += u64::from(u16::from_be_bytes([hi, lo]));
                    data = rest;
                }
                None => {
                    self.pending = Some(hi);
                    return self;
                }
            }
        }
        // `as_chunks::<2>()` splits into `&[[u8; 2]]` plus a remainder.
        // The chunk size is a compile-time constant (a const generic), so
        // each item is a fixed-size array and needs no bounds checks.
        let (words, remainder) = data.as_chunks::<2>();
        for w in words {
            self.sum += u64::from(u16::from_be_bytes(*w));
        }
        if let [last] = remainder {
            self.pending = Some(*last);
        }
        self
    }

    pub fn add_u16(self, v: u16) -> Self {
        self.add_bytes(&v.to_be_bytes())
    }

    /// Fold the carries and return the inverted 16-bit result.
    pub fn finish(mut self) -> u16 {
        if let Some(hi) = self.pending.take() {
            // An odd final byte is padded with a zero byte.
            self.sum += u64::from(u16::from_be_bytes([hi, 0]));
        }
        while self.sum > 0xffff {
            self.sum = (self.sum & 0xffff) + (self.sum >> 16);
        }
        !(self.sum as u16)
    }
}

/// Start a checksum with the IPv4 *pseudo-header* that TCP and UDP include:
/// source IP, destination IP, zero, protocol, and the TCP/UDP length.
///
/// It ties the transport segment to its IP addresses, so a segment delivered
/// to the wrong host fails the checksum.
pub fn ipv4_pseudo_header(src: Ipv4Addr, dst: Ipv4Addr, protocol: u8, length: u16) -> Checksum {
    Checksum::new()
        .add_bytes(&src.octets())
        .add_bytes(&dst.octets())
        .add_bytes(&[0, protocol])
        .add_u16(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc1071_example() {
        // Example from RFC 1071 section 3: words 0001 f203 f4f5 f6f7.
        let data = [0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7];
        assert_eq!(Checksum::new().add_bytes(&data).finish(), !0xddf2);
    }

    #[test]
    fn odd_bytes_split_across_calls_match_single_call() {
        let data = [1u8, 2, 3, 4, 5, 6, 7];
        let whole = Checksum::new().add_bytes(&data).finish();
        let split = Checksum::new()
            .add_bytes(&data[..3])
            .add_bytes(&[])
            .add_bytes(&data[3..])
            .finish();
        assert_eq!(whole, split);
    }
}
