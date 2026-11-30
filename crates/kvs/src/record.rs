//! The on-disk record format.
//!
//! ```text
//! ┌───────────┬─────────────┬───────────────┬───────────┬─────────────┐
//! │ crc32 u32 │ key_len u32 │ value_len u32 │ key bytes │ value bytes │
//! └───────────┴─────────────┴───────────────┴───────────┴─────────────┘
//!   all integers little-endian; header = 12 bytes
//!   value_len == u32::MAX  →  tombstone ("key was removed"), no value bytes
//!   crc32 covers everything after itself (lengths, key, value)
//! ```
//!
//! The file is an append-only sequence of these. A *set* appends a record;
//! a *remove* appends a tombstone. Nothing is ever overwritten in place.

use std::io::{self, Read};

use crate::crc::Crc32;

pub const HEADER_LEN: u64 = 12;
const TOMBSTONE: u32 = u32::MAX;

/// Upper bounds, checked on write **and on read**: a corrupted length field
/// must not make us allocate gigabytes.
pub const MAX_KEY_LEN: usize = 64 * 1024;
pub const MAX_VALUE_LEN: usize = 64 * 1024 * 1024;

/// A decoded record. `value: None` is a tombstone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

impl Record {
    /// Total size on disk.
    pub fn encoded_len(&self) -> u64 {
        HEADER_LEN + self.key.len() as u64 + self.value.as_ref().map_or(0, |v| v.len() as u64)
    }

    /// Serialise into `out` (appending).
    pub fn encode(&self, out: &mut Vec<u8>) {
        let value_len = match &self.value {
            Some(v) => u32::try_from(v.len()).expect("checked by the caller"),
            None => TOMBSTONE,
        };
        let key_len = u32::try_from(self.key.len()).expect("checked by the caller");
        let value = self.value.as_deref().unwrap_or(&[]);

        let crc = Crc32::new()
            .update(&key_len.to_le_bytes())
            .update(&value_len.to_le_bytes())
            .update(&self.key)
            .update(value)
            .finish();
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&key_len.to_le_bytes());
        out.extend_from_slice(&value_len.to_le_bytes());
        out.extend_from_slice(&self.key);
        out.extend_from_slice(value);
    }
}

/// Why a record couldn't be decoded.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// The file ends in the middle of a record (a "torn write").
    #[error("record truncated: the file ends inside it")]
    Truncated,
    #[error("checksum mismatch")]
    BadChecksum,
    #[error("implausible length {0}")]
    BadLength(u32),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Read the next record, or `Ok(None)` at a clean end of file.
pub fn read_record(r: &mut impl Read) -> Result<Option<Record>, DecodeError> {
    let mut header = [0u8; HEADER_LEN as usize];
    match read_full(r, &mut header)? {
        0 => return Ok(None), // clean EOF between records
        n if n < header.len() => return Err(DecodeError::Truncated),
        _ => {}
    }
    let crc = u32::from_le_bytes(header[0..4].try_into().expect("4 bytes"));
    let key_len = u32::from_le_bytes(header[4..8].try_into().expect("4 bytes"));
    let value_len = u32::from_le_bytes(header[8..12].try_into().expect("4 bytes"));

    // Never trust lengths read from disk before allocating.
    if key_len as usize > MAX_KEY_LEN {
        return Err(DecodeError::BadLength(key_len));
    }
    if value_len != TOMBSTONE && value_len as usize > MAX_VALUE_LEN {
        return Err(DecodeError::BadLength(value_len));
    }

    let mut key = vec![0u8; key_len as usize];
    let value_bytes = if value_len == TOMBSTONE {
        0
    } else {
        value_len as usize
    };
    let mut value = vec![0u8; value_bytes];
    if read_full(r, &mut key)? < key.len() || read_full(r, &mut value)? < value.len() {
        return Err(DecodeError::Truncated);
    }

    let actual = Crc32::new()
        .update(&key_len.to_le_bytes())
        .update(&value_len.to_le_bytes())
        .update(&key)
        .update(&value)
        .finish();
    if actual != crc {
        return Err(DecodeError::BadChecksum);
    }
    Ok(Some(Record {
        key,
        value: (value_len != TOMBSTONE).then_some(value),
    }))
}

/// Like `read_exact`, but returns how many bytes were read instead of
/// failing on EOF, so a clean EOF can be told apart from a torn record.
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(record: &Record) -> Vec<u8> {
        let mut out = Vec::new();
        record.encode(&mut out);
        out
    }

    #[test]
    fn round_trip_value_and_tombstone() {
        let set = Record {
            key: b"k".to_vec(),
            value: Some(b"value".to_vec()),
        };
        let del = Record {
            key: b"k".to_vec(),
            value: None,
        };
        let mut bytes = encoded(&set);
        bytes.extend(encoded(&del));
        assert_eq!(bytes.len() as u64, set.encoded_len() + del.encoded_len());

        let mut r = &bytes[..];
        assert_eq!(read_record(&mut r).unwrap(), Some(set));
        assert_eq!(read_record(&mut r).unwrap(), Some(del));
        assert_eq!(read_record(&mut r).unwrap(), None, "clean EOF");
    }

    #[test]
    fn every_truncation_is_detected() {
        let bytes = encoded(&Record {
            key: b"key".to_vec(),
            value: Some(b"value".to_vec()),
        });
        for cut in 1..bytes.len() {
            let err = read_record(&mut &bytes[..cut]).unwrap_err();
            assert!(
                matches!(err, DecodeError::Truncated),
                "cut at {cut}: {err:?}"
            );
        }
    }

    #[test]
    fn every_single_bit_flip_is_detected() {
        let bytes = encoded(&Record {
            key: b"key".to_vec(),
            value: Some(b"value".to_vec()),
        });
        for byte in 0..bytes.len() {
            for bit in 0..8 {
                let mut corrupt = bytes.clone();
                corrupt[byte] ^= 1 << bit;
                // A flipped length can also look like a truncation or a bad
                // length; what matters is that it's never accepted.
                assert!(
                    read_record(&mut &corrupt[..]).is_err(),
                    "flip {byte}:{bit} accepted"
                );
            }
        }
    }

    #[test]
    fn huge_length_is_rejected_before_allocating() {
        let mut bytes = [0u8; 12];
        bytes[4..8].copy_from_slice(&u32::MAX.to_le_bytes()); // key_len = 4 GiB
        assert!(matches!(
            read_record(&mut &bytes[..]),
            Err(DecodeError::BadLength(_))
        ));
    }
}
