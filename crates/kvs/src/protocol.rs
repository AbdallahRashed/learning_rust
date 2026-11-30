//! The wire protocol: length-prefixed binary frames over TCP.
//!
//! ```text
//! frame    = len: u32 LE | payload (len bytes)
//!
//! request  = 1 (GET)    | key_len u32 | key
//!          | 2 (SET)    | key_len u32 | key | value_len u32 | value
//!          | 3 (REMOVE) | key_len u32 | key
//!
//! response = 0 (VALUE)     | value_len u32 | value     GET hit
//!          | 1 (NONE)                                 GET miss
//!          | 2 (OK)                                   SET / REMOVE done
//!          | 3 (NOT_FOUND)                            REMOVE of a missing key
//!          | 4 (ERROR)     | UTF-8 message            anything else
//! ```
//!
//! Encoding and decoding are plain synchronous functions on byte slices,
//! so they are easy to unit-test. Only [`read_frame`] and [`write_frame`]
//! touch the network.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::record::{MAX_KEY_LEN, MAX_VALUE_LEN};

/// The largest frame either side accepts: a SET with maximal key and value.
pub const MAX_FRAME: usize = 1 + 4 + MAX_KEY_LEN + 4 + MAX_VALUE_LEN;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Get { key: Vec<u8> },
    Set { key: Vec<u8>, value: Vec<u8> },
    Remove { key: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Value(Vec<u8>),
    None,
    Ok,
    NotFound,
    Error(String),
}

/// Why a payload couldn't be decoded.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("unknown message type {0}")]
    UnknownType(u8),
    #[error("message truncated")]
    Truncated,
    #[error("{0} unexpected bytes after the message")]
    TrailingBytes(usize),
    #[error("error message is not UTF-8")]
    BadUtf8,
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Request::Get { key } => {
                out.push(1);
                put_bytes(&mut out, key);
            }
            Request::Set { key, value } => {
                out.push(2);
                put_bytes(&mut out, key);
                put_bytes(&mut out, value);
            }
            Request::Remove { key } => {
                out.push(3);
                put_bytes(&mut out, key);
            }
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader(payload);
        let request = match r.u8()? {
            1 => Request::Get { key: r.bytes()? },
            2 => Request::Set {
                key: r.bytes()?,
                value: r.bytes()?,
            },
            3 => Request::Remove { key: r.bytes()? },
            t => return Err(ProtocolError::UnknownType(t)),
        };
        r.finish()?;
        Ok(request)
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Response::Value(v) => {
                out.push(0);
                put_bytes(&mut out, v);
            }
            Response::None => out.push(1),
            Response::Ok => out.push(2),
            Response::NotFound => out.push(3),
            Response::Error(msg) => {
                out.push(4);
                out.extend_from_slice(msg.as_bytes());
            }
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader(payload);
        let response = match r.u8()? {
            0 => Response::Value(r.bytes()?),
            1 => Response::None,
            2 => Response::Ok,
            3 => Response::NotFound,
            4 => {
                let msg = std::str::from_utf8(r.rest()).map_err(|_| ProtocolError::BadUtf8)?;
                Response::Error(msg.to_owned())
            }
            t => return Err(ProtocolError::UnknownType(t)),
        };
        r.finish()?;
        Ok(response)
    }
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).expect("bounded by MAX_FRAME");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

/// A cursor over a payload. Every read is bounds-checked and fails with
/// `Truncated` instead of panicking: the bytes come from the network.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtocolError> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(ProtocolError::Truncated)?;
        self.0 = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, ProtocolError> {
        Ok(self.take(1)?[0])
    }

    fn bytes(&mut self) -> Result<Vec<u8>, ProtocolError> {
        let len = u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes"));
        // No allocation before the check: `take` fails if the payload is
        // shorter than `len`, and the payload is at most MAX_FRAME.
        Ok(self.take(len as usize)?.to_vec())
    }

    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }

    fn finish(self) -> Result<(), ProtocolError> {
        match self.0.len() {
            0 => Ok(()),
            n => Err(ProtocolError::TrailingBytes(n)),
        }
    }
}

/// Read one frame. `Ok(None)` means the peer closed the connection
/// cleanly, between frames.
pub async fn read_frame(r: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<Vec<u8>>> {
    let len = match r.read_u32_le().await {
        Ok(len) => len as usize,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes exceeds the {MAX_FRAME}-byte limit"),
        ));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).await?;
    Ok(Some(payload))
}

/// Write one frame: the length prefix and the payload in a single write.
pub async fn write_frame(w: &mut (impl AsyncWrite + Unpin), payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len()).map_err(|_| io::Error::other("frame too large"))?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(payload);
    w.write_all(&frame).await?;
    w.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_responses_round_trip() {
        let requests = [
            Request::Get { key: b"k".to_vec() },
            Request::Set {
                key: vec![],
                value: vec![0, 255],
            },
            Request::Remove {
                key: b"gone".to_vec(),
            },
        ];
        for req in requests {
            assert_eq!(Request::decode(&req.encode()), Ok(req));
        }
        let responses = [
            Response::Value(b"v".to_vec()),
            Response::None,
            Response::Ok,
            Response::NotFound,
            Response::Error("disk full".into()),
        ];
        for resp in responses {
            assert_eq!(Response::decode(&resp.encode()), Ok(resp));
        }
    }

    #[test]
    fn malformed_payloads_are_errors_not_panics() {
        let set = Request::Set {
            key: b"key".to_vec(),
            value: b"value".to_vec(),
        }
        .encode();
        for cut in 0..set.len() {
            assert_eq!(
                Request::decode(&set[..cut]),
                Err(ProtocolError::Truncated),
                "cut {cut}"
            );
        }
        let mut long = set.clone();
        long.push(0);
        assert_eq!(Request::decode(&long), Err(ProtocolError::TrailingBytes(1)));
        assert_eq!(Request::decode(&[9]), Err(ProtocolError::UnknownType(9)));
        // A key length of 4 GiB in a 6-byte payload: rejected, not allocated.
        let huge = [1, 0xFF, 0xFF, 0xFF, 0xFF, b'k'];
        assert_eq!(Request::decode(&huge), Err(ProtocolError::Truncated));
    }

    #[tokio::test]
    async fn frames_round_trip_and_eof_is_clean() {
        let (mut a, mut b) = tokio::io::duplex(64);
        write_frame(&mut a, b"hello").await.unwrap();
        drop(a);
        assert_eq!(read_frame(&mut b).await.unwrap(), Some(b"hello".to_vec()));
        assert_eq!(read_frame(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected_before_allocating() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&u32::MAX.to_le_bytes()).await.unwrap();
        let err = read_frame(&mut b).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
