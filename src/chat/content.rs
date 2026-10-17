use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, LazyLock, OnceLock};

use super::Hash;
use super::database::{hash, hex};

#[derive(Debug, Clone, Default)]
pub struct Text {
    text: String,
    hash: OnceLock<Hash>,
}

static EMPTY: LazyLock<Arc<Text>> = LazyLock::new(Arc::default);

impl Text {
    pub fn new(text: String) -> Text {
        Text { text, hash: OnceLock::new() }
    }

    pub fn empty() -> Arc<Text> {
        Arc::clone(&EMPTY)
    }

    pub(crate) fn hashed(text: String, hash: Hash) -> Text {
        Text { text, hash: OnceLock::from(hash) }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn hash(&self) -> Hash {
        *self.hash.get_or_init(|| hash(&self.text))
    }

    pub fn hex(&self) -> String {
        hex(&self.hash())
    }

    pub fn matches(&self, hash: &Hash) -> bool {
        *hash == self.hash()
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

    #[test]
    fn an_append_forgets_the_remembered_hash_and_a_copy_keeps_it() {
        let mut text = Text::hashed("Once".to_owned(), hash("Once"));
        let copy = text.clone();
        text.push_str(" upon");
        assert!(text.matches(&hash("Once upon")), "the grown text's own hash");
        assert!(!text.matches(&hash("Once")));
        assert_eq!(copy.hash(), hash("Once"), "the copy still holds its text's hash");
    }
}
