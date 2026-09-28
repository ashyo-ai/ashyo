
use serde::Serialize;

use super::field::{Control, LabeledOption};

/// A preference as a frontend edits it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AppearanceField {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub control: Control,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub options: &'static [LabeledOption],
}

const fn option(value: &'static str, label: &'static str) -> LabeledOption {
    LabeledOption { value, label }
}

const fn boolean(
    key: &'static str,
    label: &'static str,
    description: &'static str,
) -> AppearanceField {
    AppearanceField {
        key,
        label,
        description,
        control: Control::Boolean,
        options: &[],
    }
}

const fn choice(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    options: &'static [LabeledOption],
) -> AppearanceField {
    AppearanceField {
        key,
        label,
        description,
        control: Control::Enum,
        options,
    }
}

const APPEARANCE_FIELDS: &[AppearanceField] = &[
    choice(
        "color_scheme",
        "Theme colors",
        "Choose the color scheme.",
        &[
            option("blue_graphite", "Blue Graphite"),
            option("blue_mist", "Blue Mist"),
            option("rose_graphite", "Rose Graphite"),
            option("rose_mist", "Rose Mist"),
            option("violet_graphite", "Violet Graphite"),
            option("violet_mist", "Violet Mist"),
            option("graphite", "Graphite"),
            option("mist", "Mist"),
        ],
    ),
    boolean(
        "show_message_timestamps",
        "Show message timestamps",
        "Show the timestamp in each message header.",
    ),
    boolean(
        "show_message_indices",
        "Show message indices",
        "Show the numeric message index in each message header.",
    ),
    boolean(
        "show_message_token_count",
        "Show message token count",
        "Show generated token counts when available.",
    ),
    boolean(
        "show_message_duration",
        "Show message duration",
        "Show generation duration when available.",
    ),
    choice(
        "message_timing_display",
        "Message timing",
        "Draw the timing lines under each message header when available.",
        &[
            option("hidden", "Hidden"),
            option("under_header", "Under header"),
        ],
    ),
    boolean(
        "render_markdown",
        "Render markdown",
        "Enable markdown rendering for message and reasoning text.",
    ),
    choice(
        "reasoning_display",
        "Reasoning display",
        "Control the default expansion behavior of reasoning blocks.",
        &[
            option("always_expanded", "Always expanded"),
            option("always_collapsed", "Always collapsed"),
            option("last_expanded", "Only last expanded"),
        ],
    ),
    boolean(
        "highlight_dialogue",
        "Highlight dialogue",
        "Render dialogue in a distinct color from prose and action text.",
    ),
    boolean(
        "highlight_code_syntax",
        "Code block syntax highlighting",
        "Enable syntax highlighting for code blocks.",
    ),
];

/// The Appearance fields, in the order a frontend lists them.
pub fn appearance_fields() -> &'static [AppearanceField] {
    APPEARANCE_FIELDS
}
