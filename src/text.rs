use std::sync::OnceLock;

use icu_locale_core::Locale;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

static LOCALE: OnceLock<Option<Locale>> = OnceLock::new();

pub(crate) const WHITESPACE: [char; 5] = [' ', '\t', '\n', '\r', '\x0c'];

pub(crate) fn trim_whitespace(text: &str) -> &str {
    text.trim_matches(WHITESPACE)
}

pub(crate) fn is_blank(text: &str) -> bool {
    trim_whitespace(text).is_empty()
}

const EXAMPLE_MARKER: &str = "<START>";

fn find_example_marker(text: &str) -> Option<usize> {
    text.as_bytes()
        .windows(EXAMPLE_MARKER.len())
        .position(|window| window.eq_ignore_ascii_case(EXAMPLE_MARKER.as_bytes()))
}

pub(crate) fn example_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = text;
    loop {
        let index = find_example_marker(rest);
        let block = trim_whitespace(&rest[..index.unwrap_or(rest.len())]);
        if !block.is_empty() {
            blocks.push(block);
        }
        match index {
            Some(index) => rest = &rest[index + EXAMPLE_MARKER.len()..],
            None => return blocks,
        }
    }
}

pub(crate) fn series(parts: &[String]) -> String {
    match parts {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => parts.concat(),
    }
}

pub fn set_locale(name: Option<&str>) {
    let _ = LOCALE.set(name.and_then(|name| Locale::try_from_str(name).ok()));
}

pub fn locale() -> Option<&'static Locale> {
    LOCALE.get_or_init(|| None).as_ref()
}

pub fn width(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum::<usize>()
        + text.chars().filter(|&char| matches!(char, '\u{FF9E}' | '\u{FF9F}')).count()
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    #[test]
    fn a_width_is_the_cells_the_buffer_draws_text_in() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 1));
        for text in ["ｶﾞ", "ﾊﾟ", "aﾞﾟb"] {
            let (drawn, _) = buffer.set_stringn(0, 0, text, 40, Style::default());
            assert_eq!(super::width(text), usize::from(drawn), "{text}");
        }
    }
}
