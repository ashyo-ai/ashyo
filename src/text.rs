
/// The characters whitespace trimming removes.
pub(crate) const WHITESPACE: [char; 5] = [' ', '\t', '\n', '\r', '\x0c'];

/// `text` without spaces, tabs, line feeds, carriage returns, or form feeds at either end.
pub(crate) fn trim_whitespace(text: &str) -> &str {
    text.trim_matches(WHITESPACE)
}

/// Whether `text` is empty once its whitespace is trimmed.
pub(crate) fn is_blank(text: &str) -> bool {
    trim_whitespace(text).is_empty()
}
