use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) const WHITESPACE: [char; 5] = [' ', '\t', '\n', '\r', '\x0c'];

pub(crate) fn trim_whitespace(text: &str) -> &str {
    text.trim_matches(WHITESPACE)
}

pub(crate) fn is_blank(text: &str) -> bool {
    trim_whitespace(text).is_empty()
}

pub(crate) fn series(parts: &[String]) -> String {
    match parts {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => parts.concat(),
    }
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
