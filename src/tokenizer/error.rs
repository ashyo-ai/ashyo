//! Tokenizer errors.

use std::fmt;

/// An error raised while loading a vocabulary or encoding with one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The vocabulary is unusable: its file is missing or unreadable, or it declares something
    /// that would miscount.
    Rejected { vocabulary: String, reason: String },
    /// The vocabulary failed to encode a text.
    Encode { vocabulary: String, reason: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Rejected { vocabulary, reason } => {
                write!(
                    f,
                    "Tokenizer vocabulary {vocabulary:?} is unusable: {reason}"
                )
            }
            Error::Encode { vocabulary, reason } => {
                write!(
                    f,
                    "Tokenizer vocabulary {vocabulary:?} failed to encode: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for Error {}

/// The tokenizer result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
