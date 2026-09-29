//! Canonicalization: model ids to generations.

use std::collections::HashMap;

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

/// Fragments of OpenRouter model ids, each with the canonical name of the generation it names.
const MODEL_FRAGMENTS: &[(&str, &str)] = &[
    ("codestral", "codestral"),
    ("command-a", "command-a"),
    ("command-r", "command-r"),
    ("command-r7b", "command-r7b"),
    ("deepseek-chat-v3", "deepseek-3"),
    ("deepseek-r1", "deepseek-r1"),
    ("deepseek-v3", "deepseek-3"),
    ("deepseek-v4", "deepseek-4"),
    ("gemini-1", "gemini-1"),
    ("gemini-2", "gemini-2"),
    ("gemini-3", "gemini-3"),
    ("gemma-2", "gemma-2"),
    ("gemma-3", "gemma-3"),
    ("gemma-4", "gemma-4"),
    ("glm-4", "glm-4"),
    ("glm-5", "glm-5"),
    ("gpt-3.5", "gpt-3.5"),
    ("gpt-4", "gpt-4"),
    ("gpt-4.1", "gpt-4.1"),
    ("gpt-4o", "gpt-4o"),
    ("gpt-5", "gpt-5"),
    ("gpt-chat", "gpt-chat"),
    ("gpt-oss", "gpt-oss"),
    ("kimi-k2", "kimi-k2"),
    ("kimi-k3", "kimi-k3"),
    ("llama-2", "llama-2"),
    ("llama-3", "llama-3"),
    ("llama-4", "llama-4"),
    ("ministral", "ministral"),
    ("mistral-large-2402", "mistral-large-2402"),
    ("mistral-large-2407", "mistral-large-2407"),
    ("mistral-large-2411", "mistral-large-2411"),
    ("mistral-large-2512", "mistral-large-2512"),
    ("mistral-medium-3", "mistral-medium-3"),
    ("mistral-nemo", "mistral-nemo"),
    ("mistral-saba", "mistral-saba"),
    ("mistral-small-24b", "mistral-small-3"),
    ("mistral-small-26", "mistral-small-3"),
    ("mistral-small-3", "mistral-small-3"),
    ("mixtral", "mixtral"),
    ("openai/o1", "o1"),
    ("openai/o3", "o3"),
    ("openai/o4", "o4"),
    ("qwen-2.5", "qwen-2.5"),
    ("qwen2.5", "qwen-2.5"),
    ("qwen3", "qwen-3"),
    ("qwen3.5", "qwen-3.5"),
    ("qwen3.6", "qwen-3.6"),
    ("qwen3.7", "qwen-3.7"),
    ("voxtral", "voxtral"),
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

/// Exceptions win, else the longest fragment contained, the earliest listed among equals.
pub fn canonicalize_model_name(model: &str, slugs: &ModelSlugs) -> Option<&'static str> {
    let model = model.to_lowercase();
    let model = strip_model_variant(&model);
    let model = strip_model_variant(slugs.resolve(model).unwrap_or(model));
    if model.is_empty() || model.starts_with('~') {
        return None;
    }
    lookup(MODEL_EXCEPTIONS, model).or_else(|| {
        let mut best: Option<(&str, &'static str)> = None;
        for &(fragment, name) in MODEL_FRAGMENTS {
            if model.contains(fragment)
                && best.is_none_or(|(found, _)| fragment.len() > found.len())
            {
                best = Some((fragment, name));
            }
        }
        best.map(|(_, name)| name)
    })
}
