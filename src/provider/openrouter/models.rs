//! Canonicalization: model ids to generations.

use std::collections::HashMap;

use crate::provider::fragments::canonical_fragment;

/// OpenRouter ids naming no generation, mapped to the model each was inspected to be.
const MODEL_EXCEPTIONS: &[(&str, &str)] = &[
    ("anthracite-org/magnum-v4-72b", "qwen-2.5"),
    (
        "cognitivecomputations/dolphin-mistral-24b-venice-edition",
        "mistral-small-3",
    ),
    ("deepseek/deepseek-chat", "deepseek-3"),
    ("deepseek/deepseek-r1-distill-llama-70b", "llama-3"),
    ("gryphe/mythomax-l2-13b", "llama-2"),
    ("mancer/weaver", "llama-2"),
    ("meta-llama/llama-guard-4-12b", "llama-4"),
    ("microsoft/wizardlm-2-8x22b", "mixtral"),
    ("nousresearch/hermes-4-405b", "llama-3"),
    ("nousresearch/hermes-4-70b", "llama-3"),
    ("qwen/qwen-plus", "qwen-3"),
    ("qwen/qwen-plus-2025-07-28", "qwen-3"),
    ("sao10k/l3-lunaris-8b", "llama-3"),
    ("sao10k/l3.1-euryale-70b", "llama-3"),
    ("sao10k/l3.3-euryale-70b", "llama-3"),
    ("thedrummer/cydonia-24b-v4.1", "mistral-small-3"),
    ("thedrummer/rocinante-12b", "mistral-nemo"),
    ("thedrummer/skyfall-36b-v2", "mistral-small-3"),
    ("thedrummer/unslopnemo-12b", "mistral-nemo"),
    ("undi95/remm-slerp-l2-13b", "llama-2"),
];

/// Recorded from OpenRouter's model list as it is fetched, so an alias resolves to its model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSlugs {
    slugs: HashMap<String, String>,
}

impl ModelSlugs {
    pub fn record(&mut self, id: &str, slug: &str) {
        self.slugs.insert(id.to_owned(), slug.to_owned());
    }

    pub fn resolve(&self, model: &str) -> Option<&str> {
        self.slugs
            .get(model)
            .map(String::as_str)
            .filter(|slug| *slug != model)
    }
}

fn lookup(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(entry, _)| *entry == key)
        .map(|&(_, value)| value)
}

fn strip_model_variant(model: &str) -> &str {
    model.split(':').next().unwrap_or_default()
}

/// Exceptions win, else the shared fragment matcher's.
pub fn canonicalize_model_name(model: &str, slugs: &ModelSlugs) -> Option<&'static str> {
    let model = model.to_lowercase();
    let model = strip_model_variant(&model);
    let model = strip_model_variant(slugs.resolve(model).unwrap_or(model));
    if model.is_empty() || model.starts_with('~') {
        return None;
    }
    lookup(MODEL_EXCEPTIONS, model).or_else(|| canonical_fragment(model))
}
