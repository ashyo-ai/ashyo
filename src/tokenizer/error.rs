#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Its file is missing, unreadable, or refused by the crate.
    #[error("Tokenizer vocabulary {vocabulary:?} is unusable: {reason}")]
    Rejected { vocabulary: String, reason: String },
    #[error("Tokenizer vocabulary {vocabulary:?} failed to encode: {reason}")]
    Encode { vocabulary: String, reason: String },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
