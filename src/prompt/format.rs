use crate::config::ContextTemplate;

const WHITESPACE: [char; 5] = [' ', '\t', '\n', '\r', '\x0c'];

const SENTENCE_ENDS: [char; 4] = ['.', '!', '?', '…'];

const SENTENCE_CLOSERS: [char; 8] = ['"', '\'', '’', '”', '*', ')', ']', '»'];

pub(crate) fn trim_whitespace(text: &str) -> &str {
    text.trim_matches(WHITESPACE)
}

/// Keeps at most two line feeds per run.
fn normalize_whitespace(text: &str) -> String {
    let mut run = 0;
    let mut normalized = String::with_capacity(text.len());
    for char in text.chars() {
        if char == '\n' {
            run += 1;
        } else {
            run = 0;
        }
        if run <= 2 {
            normalized.push(char);
        }
    }
    trim_whitespace(&normalized).to_owned()
}

/// Keeps closing quotes, asterisks, and brackets after the last sentence end; all without one.
fn trim_incomplete_sentence(text: &str) -> &str {
    let Some(end) = text.rfind(SENTENCE_ENDS) else {
        return text;
    };
    let start = end + text[end..].chars().next().map_or(0, char::len_utf8);
    let cut = text[start..]
        .find(|char| !SENTENCE_CLOSERS.contains(&char))
        .map_or(text.len(), |index| start + index);
    &text[..cut]
}

/// Model output also loses an incomplete trailing sentence.
pub fn apply_context_formatting(template: &ContextTemplate, text: &str, output: bool) -> String {
    let text = if template.normalize_whitespace {
        normalize_whitespace(text)
    } else {
        text.to_owned()
    };
    let text = if output && template.trim_incomplete_sentences {
        trim_incomplete_sentence(&text).to_owned()
    } else {
        text
    };
    if template.trim_spaces {
        trim_whitespace(&text).to_owned()
    } else {
        text
    }
}

pub fn expand_participant_names(text: &str, persona: &str, character: &str) -> String {
    text.replace("{{user}}", persona)
        .replace("{{char}}", character)
}
