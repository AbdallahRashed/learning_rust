use std::fmt;

/// Everything that can go wrong while parsing.
///
/// A plain `enum` rather than strings or exception classes: callers can
/// `match` on the exact failure, and adding a variant forces every
/// exhaustive `match` to handle it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The buffer is shorter than the layer needs.
    Truncated {
        layer: &'static str,
        needed: usize,
        got: usize,
    },
    /// A field holds a value the format does not allow.
    InvalidField {
        layer: &'static str,
        field: &'static str,
        value: u32,
    },
    /// The pcap magic number is not one we know.
    UnknownPcapMagic(u32),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { layer, needed, got } => {
                write!(f, "{layer}: truncated, need {needed} bytes but got {got}")
            }
            Self::InvalidField {
                layer,
                field,
                value,
            } => write!(f, "{layer}: invalid {field} ({value:#x})"),
            Self::UnknownPcapMagic(m) => write!(f, "pcap: unknown magic number {m:#010x}"),
        }
    }
}

/// Implementing `std::error::Error` lets `?` convert this type into
/// `Box<dyn Error>`, and lets other error types wrap it as a "source".
impl std::error::Error for ParseError {}

/// Return `Truncated` unless `buf` holds at least `needed` bytes.
pub(crate) fn ensure_len(layer: &'static str, buf: &[u8], needed: usize) -> Result<(), ParseError> {
    if buf.len() < needed {
        Err(ParseError::Truncated {
            layer,
            needed,
            got: buf.len(),
        })
    } else {
        Ok(())
    }
}
