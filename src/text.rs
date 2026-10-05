use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) const WHITESPACE: [char; 5] = [' ', '\t', '\n', '\r', '\x0c'];

pub(crate) fn trim_whitespace(text: &str) -> &str {
    text.trim_matches(WHITESPACE)
}

pub(crate) fn is_blank(text: &str) -> bool {
    trim_whitespace(text).is_empty()
}

pub fn width(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum()
}
