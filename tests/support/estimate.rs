//! The shipped vocabularies load once per binary and are shared by every test.

#![allow(dead_code)]

use std::sync::LazyLock;

use ashyo::context::{Estimator, ProviderCounts};
use ashyo::tokenizer::{ModelSlugs, Vocabularies, shipped_tokenizers_dir};

pub struct NoCounts;

impl ProviderCounts for NoCounts {}

pub fn vocabularies() -> &'static Vocabularies {
    static SHIPPED: LazyLock<Vocabularies> =
        LazyLock::new(|| Vocabularies::new(shipped_tokenizers_dir()));
    &SHIPPED
}

/// Knows no model slugs.
pub fn estimator(provider: &dyn ProviderCounts) -> Estimator<'_> {
    static SLUGS: LazyLock<ModelSlugs> = LazyLock::new(ModelSlugs::default);
    Estimator {
        provider,
        vocabularies: vocabularies(),
        slugs: &SLUGS,
    }
}
