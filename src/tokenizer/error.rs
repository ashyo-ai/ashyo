#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Tokenizer vocabulary {vocabulary:?} failed to encode: {reason}")]
    Encode { vocabulary: String, reason: String },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
