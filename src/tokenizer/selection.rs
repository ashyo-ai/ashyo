
use crate::config::ProviderKey;

/// Each canonical model name and the shipped vocabulary that tokenizes it. Closed: a name absent
/// here has no vocabulary.
const CANONICAL_VOCABULARIES: &[(&str, &str)] = &[
    ("codestral", "mistral-tekken"),
    ("command-a", "command-a"),
    ("command-r", "command-r"),
    ("command-r7b", "command-a"),
    ("deepseek-3", "deepseek3"),
    ("deepseek-4", "deepseek3"),
    ("deepseek-r1", "deepseek3"),
    ("gemini-1", "gemma1"),
    ("gemini-2", "gemma3"),
    ("gemini-3", "gemma3"),
    ("gemma-1", "gemma1"),
    ("gemma-2", "gemma1"),
    ("gemma-3", "gemma3"),
    ("gemma-4", "gemma3"),
    ("glm-4", "glm4"),
    ("glm-5", "glm5"),
    ("gpt-3.5", "gpt-oss"),
    ("gpt-4", "gpt-oss"),
    ("gpt-4.1", "gpt-oss"),
    ("gpt-4o", "gpt-oss"),
    ("gpt-5", "gpt-oss"),
    ("gpt-chat", "gpt-oss"),
    ("gpt-oss", "gpt-oss"),
    ("kimi-k2", "kimi-k2"),
    ("kimi-k3", "kimi-k2"),
    ("llama-1", "llama1"),
    ("llama-2", "llama1"),
    ("llama-3", "llama3"),
    ("llama-4", "llama4"),
    ("ministral", "mistral-tekken"),
    ("mistral-7b", "mistral"),
    ("mistral-large-2402", "mistral"),
    ("mistral-large-2407", "mistral"),
    ("mistral-large-2411", "mistral"),
    ("mistral-large-2512", "mistral-tekken"),
    ("mistral-medium-3", "mistral-tekken"),
    ("mistral-nemo", "mistral-tekken"),
    ("mistral-saba", "mistral-tekken"),
    ("mistral-small-2409", "mistral"),
    ("mistral-small-3", "mistral-tekken"),
    ("mixtral", "mistral"),
    ("nerdstash-1", "nerdstash1"),
    ("nerdstash-2", "nerdstash2"),
    ("o1", "gpt-oss"),
    ("o3", "gpt-oss"),
    ("o4", "gpt-oss"),
    ("qwen-1.5", "qwen1.5"),
    ("qwen-2", "qwen1.5"),
    ("qwen-2.5", "qwen1.5"),
    ("qwen-3", "qwen1.5"),
    ("qwen-3.5", "qwen3.5"),
    ("qwen-3.6", "qwen3.5"),
    ("qwen-3.7", "qwen3.5"),
    ("voxtral", "mistral-tekken"),
];

/// OpenRouter models whose ids name no generation, each with the canonical name of the model it
/// was inspected to be.
const OPENROUTER_MODEL_EXCEPTIONS: &[(&str, &str)] = &[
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
const OPENROUTER_MODEL_FRAGMENTS: &[(&str, &str)] = &[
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

/// The shipped vocabulary for the canonical model name `name`, if the table has one.
pub fn find_canonical_vocabulary(name: &str) -> Option<&'static str> {
    lookup(CANONICAL_VOCABULARIES, name)
}

/// The canonical model name of `model` as `provider` names it, if it has one. Only OpenRouter
/// canonicalizes; a koboldcpp model has no canonical name.
pub fn canonicalize_model_name(provider: ProviderKey, model: &str) -> Option<&'static str> {
    match provider {
        ProviderKey::Koboldcpp => None,
        ProviderKey::Openrouter => canonicalize_openrouter_model_name(model),
    }
}

/// The shipped vocabulary that tokenizes `model` as `provider` names it: its canonical model
/// name's, if it has one.
pub fn select_tokenizer_vocabulary(provider: ProviderKey, model: &str) -> Option<&'static str> {
    canonicalize_model_name(provider, model).and_then(find_canonical_vocabulary)
}

fn lookup(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(entry, _)| *entry == key)
        .map(|&(_, value)| value)
}

/// Lowercased and stripped of its `:variant` suffix, an OpenRouter model id is canonicalized by
/// its exception, else by the longest fragment it contains, the earliest listed among equals. An
/// empty id, or an alias (`~`-prefixed), has no canonical name.
fn canonicalize_openrouter_model_name(model: &str) -> Option<&'static str> {
    let model = model.to_lowercase();
    let model = model.split(':').next().unwrap_or_default();
    if model.is_empty() || model.starts_with('~') {
        return None;
    }
    lookup(OPENROUTER_MODEL_EXCEPTIONS, model).or_else(|| {
        let mut best: Option<(&str, &'static str)> = None;
        for &(fragment, name) in OPENROUTER_MODEL_FRAGMENTS {
            if model.contains(fragment)
                && best.is_none_or(|(found, _)| fragment.len() > found.len())
            {
                best = Some((fragment, name));
            }
        }
        best.map(|(_, name)| name)
    })
}
