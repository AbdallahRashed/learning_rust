//! Reader for classic libpcap capture files (what `tcpdump -w` writes).
//!
//! ```text
//! ┌──────────────────────┬────────────────┬──────────┬────────────────┬──────────┬───
//! │ global header (24 B) │ record hdr 16B │ packet   │ record hdr 16B │ packet   │ ...
//! └──────────────────────┴────────────────┴──────────┴────────────────┴──────────┴───
//! ```
//!
//! The file is written in the *capturing machine's* byte order. The magic
//! number tells us which order that was, so every integer read goes through
//! a private `Endian` helper.

use std::time::Duration;

use crate::ParseError;
use crate::error::ensure_len;

const GLOBAL_HEADER_LEN: usize = 24;
const RECORD_HEADER_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u32(self, buf: &[u8], offset: usize) -> u32 {
        let bytes: [u8; 4] = buf[offset..offset + 4].try_into().expect("length checked");
        match self {
            Self::Little => u32::from_le_bytes(bytes),
            Self::Big => u32::from_be_bytes(bytes),
        }
    }

    fn u16(self, buf: &[u8], offset: usize) -> u16 {
        let bytes: [u8; 2] = buf[offset..offset + 2].try_into().expect("length checked");
        match self {
            Self::Little => u16::from_le_bytes(bytes),
            Self::Big => u16::from_be_bytes(bytes),
        }
    }
}

/// What the first header of each packet is (the "link type").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkType {
    /// Ethernet II, e.g. `tcpdump -i eth0` or `-i lo` on Linux.
    Ethernet,
    /// Raw IP with no link header, e.g. `tcpdump -i tun0`.
    RawIp,
    /// Linux "cooked" capture v1 (`tcpdump -i any`, older versions).
    LinuxSll,
    /// Linux "cooked" capture v2 (`tcpdump -i any`, newer versions).
    LinuxSll2,
    Other(u32),
}

impl From<u32> for LinkType {
    fn from(v: u32) -> Self {
        match v {
            1 => Self::Ethernet,
            101 | 12 => Self::RawIp,
            113 => Self::LinuxSll,
            276 => Self::LinuxSll2,
            other => Self::Other(other),
        }
    }
}

/// Information from the 24-byte file header.
#[derive(Debug, Clone, Copy)]
pub struct PcapHeader {
    pub version: (u16, u16),
    pub snaplen: u32,
    pub link_type: LinkType,
    /// True if the timestamp's sub-second field is nanoseconds instead of
    /// microseconds.
    pub nanosecond_timestamps: bool,
}

/// One captured packet.
#[derive(Debug, Clone, Copy)]
pub struct PcapRecord<'a> {
    /// Time since the Unix epoch.
    pub timestamp: Duration,
    /// How long the packet was on the wire. `data` can be shorter if the
    /// capture used a snap length (`tcpdump -s`).
    pub original_len: u32,
    pub data: &'a [u8],
}

/// A parsed pcap file borrowing the whole file contents.
///
/// ```no_run
/// let bytes = std::fs::read("capture.pcap")?;
/// let pcap = packet_parser::pcap::PcapFile::parse(&bytes)?;
/// for record in pcap.records() {
///     let record = record?;
///     println!("{} bytes", record.data.len());
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Copy)]
pub struct PcapFile<'a> {
    header: PcapHeader,
    endian: Endian,
    body: &'a [u8],
}

impl<'a> PcapFile<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self, ParseError> {
        ensure_len("pcap", buf, GLOBAL_HEADER_LEN)?;

        // Read the magic number as little-endian, then compare it with the
        // four known values (two timestamp precisions × two byte orders).
        let magic = u32::from_le_bytes(buf[0..4].try_into().expect("length checked"));
        let (endian, nanos) = match magic {
            0xa1b2_c3d4 => (Endian::Little, false),
            0xa1b2_3c4d => (Endian::Little, true),
            0xd4c3_b2a1 => (Endian::Big, false),
            0x4d3c_b2a1 => (Endian::Big, true),
            other => return Err(ParseError::UnknownPcapMagic(other)),
        };

        let header = PcapHeader {
            version: (endian.u16(buf, 4), endian.u16(buf, 6)),
            snaplen: endian.u32(buf, 16),
            link_type: LinkType::from(endian.u32(buf, 20)),
            nanosecond_timestamps: nanos,
        };
        Ok(Self {
            header,
            endian,
            body: &buf[GLOBAL_HEADER_LEN..],
        })
    }

    pub fn header(&self) -> &PcapHeader {
        &self.header
    }

    pub fn records(&self) -> Records<'a> {
        Records {
            rest: self.body,
            endian: self.endian,
            nanos: self.header.nanosecond_timestamps,
        }
    }
}

/// Iterator over the packets in a pcap file.
#[derive(Debug, Clone)]
pub struct Records<'a> {
    rest: &'a [u8],
    endian: Endian,
    nanos: bool,
}

impl<'a> Iterator for Records<'a> {
    type Item = Result<PcapRecord<'a>, ParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        // Every exit below must leave `rest` empty or advanced, otherwise the
        // iterator would return the same error forever.
        let result = self.read_one();
        if result.is_err() {
            self.rest = &[];
        }
        Some(result)
    }
}

impl<'a> Records<'a> {
    fn read_one(&mut self) -> Result<PcapRecord<'a>, ParseError> {
        let buf = self.rest;
        ensure_len("pcap record", buf, RECORD_HEADER_LEN)?;
        let secs = self.endian.u32(buf, 0);
        let frac = self.endian.u32(buf, 4);
        let captured = self.endian.u32(buf, 8) as usize;
        let original_len = self.endian.u32(buf, 12);

        ensure_len("pcap record", buf, RECORD_HEADER_LEN + captured)?;
        let data = &buf[RECORD_HEADER_LEN..RECORD_HEADER_LEN + captured];
        self.rest = &buf[RECORD_HEADER_LEN + captured..];

        let nanos = if self.nanos {
            frac
        } else {
            frac.saturating_mul(1000)
        };
        Ok(PcapRecord {
            timestamp: Duration::new(secs.into(), nanos),
            original_len,
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn reads_little_endian_file() {
        let pkt = testutil::ipv4_tcp_syn();
        let file = testutil::pcap_file(LinkType::RawIp, &[(1, 500, &pkt), (2, 0, &pkt)]);
        let pcap = PcapFile::parse(&file).unwrap();
        assert_eq!(pcap.header().link_type, LinkType::RawIp);
        assert_eq!(pcap.header().version, (2, 4));

        let records: Vec<_> = pcap.records().collect::<Result<_, _>>().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].timestamp, Duration::new(1, 500_000));
        assert_eq!(records[0].data, &pkt[..]);
    }

    #[test]
    fn reads_big_endian_file() {
        let mut file = vec![0xa1, 0xb2, 0xc3, 0xd4, 0, 2, 0, 4];
        file.extend_from_slice(&[0; 8]); // thiszone + sigfigs
        file.extend_from_slice(&65535u32.to_be_bytes());
        file.extend_from_slice(&1u32.to_be_bytes());
        let pcap = PcapFile::parse(&file).unwrap();
        assert_eq!(pcap.header().link_type, LinkType::Ethernet);
        assert_eq!(pcap.header().snaplen, 65535);
        assert_eq!(pcap.records().count(), 0);
    }

    #[test]
    fn truncated_record_yields_one_error_then_stops() {
        let pkt = testutil::ipv4_tcp_syn();
        let mut file = testutil::pcap_file(LinkType::RawIp, &[(0, 0, &pkt)]);
        file.truncate(file.len() - 1);
        let mut records = PcapFile::parse(&file).unwrap().records();
        assert!(matches!(
            records.next(),
            Some(Err(ParseError::Truncated { .. }))
        ));
        assert!(records.next().is_none());
    }

    #[test]
    fn rejects_unknown_magic() {
        assert_eq!(
            PcapFile::parse(&[0u8; 24]).unwrap_err(),
            ParseError::UnknownPcapMagic(0)
        );
    }
}
