use crate::config::Protocol;

impl Protocol {
    pub fn label(self) -> &'static str {
        self.into()
    }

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
