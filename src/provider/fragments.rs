//! The fragment table every chat-completions adapter canonicalizes a model id through.

/// Fragments of model ids, each with the canonical name of the generation it names.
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

/// The canonical name of the longest fragment `model`, lowercased, contains; the earliest listed
/// among equals.
pub(crate) fn canonical_fragment(model: &str) -> Option<&'static str> {
    let mut best: Option<(&str, &'static str)> = None;
    for &(fragment, name) in MODEL_FRAGMENTS {
        if model.contains(fragment) && best.is_none_or(|(found, _)| fragment.len() > found.len()) {
            best = Some((fragment, name));
        }
    }
    best.map(|(_, name)| name)
}
