//! The shipped vocabularies load once per binary and are shared by every test.

#![allow(dead_code)]

use std::sync::LazyLock;

use ashyo::context::{Estimator, ProviderCounts};
use ashyo::prompt::Inputs;
use ashyo::provider::openrouter::{self, ModelSlugs};
use ashyo::tokenizer::{Vocabularies, find_canonical_vocabulary, shipped_tokenizers_dir};

/// Counts nothing, and selects the vocabulary a provider knowing no model slugs would.
pub struct NoCounts;

impl ProviderCounts for NoCounts {
    fn tokenizer_vocabulary(&self, inputs: &Inputs) -> Option<&'static str> {
        vocabulary_knowing_no_slugs(inputs)
    }
}

/// The vocabulary the inputs' model selects before any model listing taught an alias.
pub fn vocabulary_knowing_no_slugs(inputs: &Inputs) -> Option<&'static str> {
    let model = inputs.model.as_deref()?;
    if inputs.provider != openrouter::KEY {
        return None;
    }
    openrouter::canonicalize_model_name(model, &ModelSlugs::default())
        .and_then(find_canonical_vocabulary)
}

pub fn vocabularies() -> &'static Vocabularies {
    static SHIPPED: LazyLock<Vocabularies> =
        LazyLock::new(|| Vocabularies::new(shipped_tokenizers_dir()));
    &SHIPPED
}

pub fn estimator(provider: &dyn ProviderCounts) -> Estimator<'_> {
    Estimator {
        provider,
        vocabularies: vocabularies(),
    }
}
