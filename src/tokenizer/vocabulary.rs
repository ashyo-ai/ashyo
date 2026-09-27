
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use tokenizers::{Model, ModelWrapper, Tokenizer};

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

/// The added tokens a vocabulary file declares, read for their ids alone, since the crate
/// renumbers them.
#[derive(Deserialize)]
struct DeclaredAddedTokens {
    #[serde(default)]
    added_tokens: Vec<DeclaredAddedToken>,
}

#[derive(Deserialize)]
struct DeclaredAddedToken {
    id: u32,
    content: String,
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

/// The ids the single-sequence templates of `post_processors` add around a text, in order.
/// A template special token without ids, or a template that does not reference sequence A
/// exactly once and no other, rejects the vocabulary.
fn template_overhead_ids(name: &str, post_processors: &[Value]) -> Result<Vec<u32>> {
    let mut ids = Vec::new();
    for processor in post_processors {
        if processor["type"] != "TemplateProcessing" {
            continue;
        }
        let mut sequences = Vec::new();
        for entry in processor["single"].as_array().into_iter().flatten() {
            if let Some(sequence) = entry.get("Sequence") {
                sequences.push(&sequence["id"]);
            } else if let Some(special) = entry.get("SpecialToken") {
                let id = &special["id"];
                let declared = id
                    .as_str()
                    .and_then(|id| processor["special_tokens"][id]["ids"].as_array())
                    .ok_or_else(|| {
                        reject(
                            name,
                            format!("Template special token {id} has no declared ids."),
                        )
                    })?;
                ids.extend(
                    declared
                        .iter()
                        .filter_map(Value::as_u64)
                        .map(|id| id as u32),
                );
            }
        }
        match sequences.as_slice() {
            [id] if *id == "A" => {}
            [_] => {
                return Err(reject(
                    name,
                    "A single-sequence template must reference sequence A.",
                ));
            }
            _ => {
                return Err(reject(
                    name,
                    "A template must reference exactly one sequence.",
                ));
            }
        }
    }
    Ok(ids)
}

impl Vocabulary {
    /// Load the vocabulary `name` from `file`. A missing file, one the crate cannot read, an added
    /// token whose declared id differs from the id the crate assigns it, BPE dropout, declared
    /// truncation or padding, an unknown token missing from the vocabulary, or a template
    /// [`Vocabulary::template_overhead_ids`] cannot read rejects it.
    pub(super) fn load(name: &str, file: Option<&Path>) -> Result<Vocabulary> {
        let file = file.ok_or_else(|| reject(name, "No vocabulary file found."))?;
        let unreadable = |error: &dyn std::fmt::Display| {
            reject(name, format!("Unreadable vocabulary file: {error}"))
        };
        let bytes = fs::read(file).map_err(|error| unreadable(&error))?;
        let tokenizer = Tokenizer::from_bytes(&bytes).map_err(|error| unreadable(&error))?;
        let declared: DeclaredAddedTokens =
            serde_json::from_slice(&bytes).map_err(|error| unreadable(&error))?;
        for token in declared.added_tokens {
            if let Some(assigned) = tokenizer.token_to_id(&token.content)
                && assigned != token.id
            {
                return Err(reject(
                    name,
                    format!(
                        "Added token {:?} declares id {} but loads as id {}.",
                        token.content, token.id, assigned
                    ),
                ));
            }
        }
        if let ModelWrapper::BPE(model) = tokenizer.get_model()
            && model.dropout.is_some()
        {
            return Err(reject(
                name,
                "BPE dropout makes tokenization non-deterministic.",
            ));
        }
        if tokenizer.get_truncation().is_some() {
            return Err(reject(
                name,
                "Declared truncation would silently shorten a prompt.",
            ));
        }
        if tokenizer.get_padding().is_some() {
            return Err(reject(
                name,
                "Declared padding would silently lengthen a prompt.",
            ));
        }
        if let ModelWrapper::BPE(model) = tokenizer.get_model()
            && let Some(unknown) = &model.unk_token
            && model.token_to_id(unknown).is_none()
        {
            return Err(reject(
                name,
                format!("Unknown token {unknown:?} has no id in the vocabulary."),
            ));
        }
        let post_processors = tokenizer
            .get_post_processor()
            .map(|processor| serde_json::to_value(processor).map(post_processors))
            .transpose()
            .map_err(|error| unreadable(&error))?
            .unwrap_or_default();
        let template_overhead_ids = template_overhead_ids(name, &post_processors)?;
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
