use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Its file is missing, unreadable, or refused by the crate.
    Rejected {
        vocabulary: String,
        reason: String,
    },
    Encode {
        vocabulary: String,
        reason: String,
    },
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

pub type Result<T, E = Error> = std::result::Result<T, E>;
