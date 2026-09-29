//! Estimating through the shipped vocabularies, loaded once per binary and shared by every test
//! that reads them: the vocabularies themselves, and an estimator over them for a provider.

#![allow(dead_code)]

use std::sync::LazyLock;

use ashyo::context::{Estimator, ProviderCounts};
use ashyo::tokenizer::{ModelSlugs, Vocabularies, shipped_tokenizers_dir};

/// A provider counting nothing itself.
pub struct NoCounts;

impl ProviderCounts for NoCounts {}

/// The shipped vocabularies.
pub fn vocabularies() -> &'static Vocabularies {
    static SHIPPED: LazyLock<Vocabularies> =
        LazyLock::new(|| Vocabularies::new(shipped_tokenizers_dir()));
    &SHIPPED
}

/// An estimator over the shipped vocabularies for `provider`, knowing no model slugs.
pub fn estimator(provider: &dyn ProviderCounts) -> Estimator<'_> {
    static SLUGS: LazyLock<ModelSlugs> = LazyLock::new(ModelSlugs::default);
    Estimator {
        provider,
        vocabularies: vocabularies(),
        slugs: &SLUGS,
    }
}
