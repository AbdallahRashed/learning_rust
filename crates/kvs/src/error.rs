use std::io;
use std::path::PathBuf;

/// Errors from the key-value store.
#[derive(Debug, thiserror::Error)]
pub enum KvError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    /// A record in the middle of the log is damaged. (A damaged *tail* is a
    /// torn write and is repaired instead.)
    #[error("corrupt log {path} at offset {offset}: {reason}")]
    Corrupt {
        path: PathBuf,
        offset: u64,
        reason: crate::record::DecodeError,
    },
    /// A write failed and could not be rolled back; the store refuses
    /// further writes. Reopen it to recover.
    #[error("an earlier write failed and could not be undone; reopen the store")]
    Poisoned,
    #[error("key not found")]
    KeyNotFound,
    #[error("key is {0} bytes; the maximum is {max}", max = crate::record::MAX_KEY_LEN)]
    KeyTooLarge(usize),
    #[error("value is {0} bytes; the maximum is {max}", max = crate::record::MAX_VALUE_LEN)]
    ValueTooLarge(usize),
}

pub type Result<T> = std::result::Result<T, KvError>;
