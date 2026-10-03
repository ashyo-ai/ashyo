use std::fs;
use std::path::Path;

use tokenizers::Tokenizer;

use super::{Error, Result};

#[derive(Debug)]
pub struct Vocabulary {
    name: String,
    tokenizer: Tokenizer,
}

fn reject(name: &str, reason: impl Into<String>) -> Error {
    Error::Rejected { vocabulary: name.to_owned(), reason: reason.into() }
}

impl Vocabulary {
    pub(super) fn load(name: &str, file: Option<&Path>) -> Result<Vocabulary> {
        let file = file.ok_or_else(|| reject(name, "No vocabulary file found."))?;
        let unreadable = |error: &dyn std::fmt::Display| reject(name, format!("Unreadable vocabulary file: {error}"));
        let bytes = fs::read(file).map_err(|error| unreadable(&error))?;
        let tokenizer = Tokenizer::from_bytes(&bytes).map_err(|error| unreadable(&error))?;
        Ok(Vocabulary { name: name.to_owned(), tokenizer })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn encode(&self, text: &str) -> Result<Vec<u32>> {
        self.tokenizer
            .encode_fast(text, false)
            .map(|encoding| encoding.get_ids().to_vec())
            .map_err(|error| Error::Encode { vocabulary: self.name.clone(), reason: error.to_string() })
    }

    pub fn count(&self, text: &str) -> Result<usize> {
        self.encode(text).map(|ids| ids.len())
    }
}
