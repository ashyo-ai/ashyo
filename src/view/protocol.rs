
use crate::config::Protocol;

impl Protocol {
    /// The protocol's name as a frontend shows it.
    pub fn label(self) -> &'static str {
        match self {
            Protocol::ChatCompletions => "Chat Completions",
            Protocol::TextCompletions => "Text Completions",
        }
    }

    /// Whether the prompt is sent as one serialized text rather than as a message list.
    pub fn serializes_prompt(self) -> bool {
        match self {
            Protocol::ChatCompletions => false,
            Protocol::TextCompletions => true,
        }
    }

    /// Whether a model message can be continued in place.
    pub fn continues_message(self) -> bool {
        match self {
            Protocol::ChatCompletions => false,
            Protocol::TextCompletions => true,
        }
    }
}
