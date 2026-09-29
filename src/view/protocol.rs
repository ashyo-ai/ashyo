//! Protocols and their definitions.

use crate::config::Protocol;

impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Protocol::ChatCompletions => "Chat Completions",
            Protocol::TextCompletions => "Text Completions",
        }
    }

    /// Sent as one serialized text rather than as a message list.
    pub fn serializes_prompt(self) -> bool {
        match self {
            Protocol::ChatCompletions => false,
            Protocol::TextCompletions => true,
        }
    }

    pub fn continues_message(self) -> bool {
        match self {
            Protocol::ChatCompletions => false,
            Protocol::TextCompletions => true,
        }
    }
}
