use std::fmt;
use std::ops::Deref;
use std::sync::OnceLock;

use super::database::{digits, hash, hash_bytes};

#[derive(Debug, Clone, Default)]
pub struct Text {
    text: String,
    hash: OnceLock<[u8; 32]>,
}

impl Text {
    pub fn new(text: String) -> Text {
        Text { text, hash: OnceLock::new() }
    }

    pub(crate) fn hashed(text: String, hash: [u8; 16]) -> Text {
        Text { text, hash: OnceLock::from(digits(hash)) }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    fn digits(&self) -> &[u8; 32] {
        self.hash.get_or_init(|| digits(hash(&self.text)))
    }

    pub(crate) fn hash(&self) -> [u8; 16] {
        hash_bytes(self.digits()).expect("the remembered hash is 32 hex digits")
    }

    pub fn hex(&self) -> String {
        String::from_utf8(self.digits().to_vec()).expect("hex digits are ASCII")
    }

    pub fn matches(&self, hash: &str) -> bool {
        hash.as_bytes() == self.digits()
    }

    pub fn push_str(&mut self, more: &str) {
        self.text.push_str(more);
        self.hash = OnceLock::new();
    }
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Text) -> bool {
        self.text == other.text
    }
}

impl Eq for Text {}

impl PartialEq<str> for Text {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for Text {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<String> for Text {
    fn from(text: String) -> Text {
        Text::new(text)
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Text {
        Text::new(text.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::hash_context_content;

    #[test]
    fn an_append_forgets_the_remembered_hash_and_a_copy_keeps_it() {
        let mut text = Text::hashed("Once".to_owned(), hash("Once"));
        let copy = text.clone();
        text.push_str(" upon");
        assert!(text.matches(&hash_context_content("Once upon")), "the grown text's own hash");
        assert!(!text.matches(&hash_context_content("Once")));
        assert_eq!(copy.hex(), hash_context_content("Once"), "the copy still holds its text's hash");
    }
}
