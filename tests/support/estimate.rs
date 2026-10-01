#![allow(dead_code)]

use ashyo::context::{Estimator, ProviderCounts};
use ashyo::prompt::Inputs;
use ashyo::provider::openrouter::{self, ModelSlugs};
use ashyo::tokenizer::find_canonical_vocabulary;

pub use crate::scratch::vocabularies;

pub struct NoCounts;

impl ProviderCounts for NoCounts {
    fn tokenizer_vocabulary(&self, inputs: &Inputs) -> Option<&'static str> {
        vocabulary_knowing_no_slugs(inputs)
    }
}

pub fn vocabulary_knowing_no_slugs(inputs: &Inputs) -> Option<&'static str> {
    let model = inputs.model.as_deref()?;
    if inputs.provider != openrouter::KEY {
        return None;
    }
    openrouter::canonicalize_model_name(model, &ModelSlugs::default()).and_then(find_canonical_vocabulary)
}

pub fn estimator(provider: &dyn ProviderCounts) -> Estimator<'_> {
    Estimator { provider, vocabularies: vocabularies() }
}
