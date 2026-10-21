use std::sync::OnceLock;

use log::debug;
use tokenizers::Tokenizer;

use super::{Error, Result};

static BUILT_IN: &[(&str, &[u8])] = &include!(concat!(env!("OUT_DIR"), "/vocabularies.rs"));

static LOADED: [OnceLock<Vocabulary>; BUILT_IN.len()] = [const { OnceLock::new() }; BUILT_IN.len()];

#[derive(Debug)]
pub struct Vocabulary {
    name: &'static str,
    tokenizer: Tokenizer,
}

impl Vocabulary {
    pub fn built_in(name: &str) -> &'static Vocabulary {
        let index = BUILT_IN.iter().position(|&(built_in, _)| built_in == name).expect("the vocabulary is built in");
        LOADED[index].get_or_init(|| {
            let (name, compressed) = BUILT_IN[index];
            let bytes = zstd::decode_all(compressed).expect("a built-in vocabulary decompresses");
            let tokenizer = Tokenizer::from_bytes(bytes).expect("a built-in vocabulary parses");
            debug!("Loaded vocabulary {name}");
            Vocabulary { name, tokenizer }
        })
    }

    pub fn name(&self) -> &str {
        self.name
    }

    pub fn encode(&self, text: &str) -> Result<Vec<u32>> {
        self.tokenizer
            .encode_fast(text, false)
            .map(|encoding| encoding.get_ids().to_vec())
            .map_err(|error| Error::Encode { vocabulary: self.name.to_owned(), reason: error.to_string() })
    }

    pub fn count(&self, text: &str) -> Result<usize> {
        self.encode(text).map(|ids| ids.len())
    }
}
