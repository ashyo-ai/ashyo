//! A canonical generation name to its vocabulary.

/// Closed: a canonical name absent here has no vocabulary.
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

pub fn find_canonical_vocabulary(name: &str) -> Option<&'static str> {
    lookup(CANONICAL_VOCABULARIES, name)
}

fn lookup(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(entry, _)| *entry == key)
        .map(|&(_, value)| value)
}
