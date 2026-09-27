
use std::fs;
use std::path::Path;

use serde_json::Value;
use tokenizers::Tokenizer;

use super::{Error, Result};

/// A token matched in the raw text before normalizing and pre-tokenizing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedToken {
    pub id: u32,
    pub content: String,
    pub special: bool,
    pub normalized: bool,
    pub left_strip: bool,
    pub right_strip: bool,
    pub single_word: bool,
}

/// A loaded vocabulary.
#[derive(Debug)]
pub struct Vocabulary {
    name: String,
    tokenizer: Tokenizer,
    added_tokens: Vec<AddedToken>,
    template_overhead_ids: Vec<u32>,
}

fn reject(name: &str, reason: impl Into<String>) -> Error {
    Error::Rejected {
        vocabulary: name.to_owned(),
        reason: reason.into(),
    }
}

/// The post-processors `value` declares, a sequence flattened in order.
fn post_processors(value: Value) -> Vec<Value> {
    match value {
        Value::Object(mut object) if object.get("type") == Some(&"Sequence".into()) => match object
            .remove("processors")
        {
            Some(Value::Array(nested)) => nested.into_iter().flat_map(post_processors).collect(),
            _ => Vec::new(),
        },
        value => vec![value],
    }
}

/// The ids the single-sequence templates of `post_processors` add around a text: each special
/// token's declared ids, in order.
fn template_overhead_ids(post_processors: &[Value]) -> Vec<u32> {
    post_processors
        .iter()
        .filter(|processor| processor["type"] == "TemplateProcessing")
        .flat_map(|processor| {
            processor["single"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.get("SpecialToken")?["id"].as_str())
                .flat_map(|id| processor["special_tokens"][id]["ids"].as_array())
                .flatten()
                .filter_map(Value::as_u64)
                .map(|id| id as u32)
        })
        .collect()
}

impl Vocabulary {
    /// Load the vocabulary `name` from `file`. A missing file, or one that cannot be read or the
    /// crate refuses, rejects it.
    pub(super) fn load(name: &str, file: Option<&Path>) -> Result<Vocabulary> {
        let file = file.ok_or_else(|| reject(name, "No vocabulary file found."))?;
        let unreadable = |error: &dyn std::fmt::Display| {
            reject(name, format!("Unreadable vocabulary file: {error}"))
        };
        let bytes = fs::read(file).map_err(|error| unreadable(&error))?;
        let tokenizer = Tokenizer::from_bytes(&bytes).map_err(|error| unreadable(&error))?;
        let post_processors = tokenizer
            .get_post_processor()
            .map(|processor| serde_json::to_value(processor).map(post_processors))
            .transpose()
            .map_err(|error| unreadable(&error))?
            .unwrap_or_default();
        let template_overhead_ids = template_overhead_ids(&post_processors);
        let mut added_tokens: Vec<AddedToken> = tokenizer
            .get_added_tokens_decoder()
            .into_iter()
            .map(|(id, token)| AddedToken {
                id,
                content: token.content,
                special: token.special,
                normalized: token.normalized,
                left_strip: token.lstrip,
                right_strip: token.rstrip,
                single_word: token.single_word,
            })
            .collect();
        added_tokens.sort_by_key(|token| token.id);
        Ok(Vocabulary {
            name: name.to_owned(),
            tokenizer,
            added_tokens,
            template_overhead_ids,
        })
    }

    /// The vocabulary's name, its file's stem.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The ids `text` encodes to, without the ids a template adds around it.
    pub fn encode(&self, text: &str) -> Result<Vec<u32>> {
        self.tokenizer
            .encode_fast(text, false)
            .map(|encoding| encoding.get_ids().to_vec())
            .map_err(|error| Error::Encode {
                vocabulary: self.name.clone(),
                reason: error.to_string(),
            })
    }

    /// How many tokens `text` encodes to.
    pub fn count(&self, text: &str) -> Result<usize> {
        self.encode(text).map(|ids| ids.len())
    }

    /// The added tokens, by id.
    pub fn added_tokens(&self) -> &[AddedToken] {
        &self.added_tokens
    }

    /// The ids the vocabulary's templates add around a single text, which
    /// [`Vocabulary::encode`] leaves out.
    pub fn template_overhead_ids(&self) -> &[u32] {
        &self.template_overhead_ids
    }
}
