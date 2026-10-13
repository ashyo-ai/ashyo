use serde_json::{Map, Value};

use super::field::{Control, LabeledOption, display};
use super::library::ItemValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppearanceField {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub control: Control,
    pub options: &'static [LabeledOption],
}

const fn option(value: &'static str, label: &'static str) -> LabeledOption {
    LabeledOption { value, label }
}

const fn boolean(key: &'static str, label: &'static str, description: &'static str) -> AppearanceField {
    AppearanceField { key, label, description, control: Control::Boolean, options: &[] }
}

const fn choice(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    options: &'static [LabeledOption],
) -> AppearanceField {
    AppearanceField { key, label, description, control: Control::Enum, options }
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
            option("ashyo_dark", "Ashyo Dark"),
            option("ashyo_light", "Ashyo Light"),
        ],
    ),
    choice(
        "chat_sort_by",
        "Chat sort criteria",
        "Choose the default ordering for the chat picker.",
        &[
            option("display_name", "Name"),
            option("time_created", "Created"),
            option("time_modified", "Modified"),
            option("turn_count", "Turns"),
            option("duration", "Duration"),
            option("file_size", "Size"),
        ],
    ),
    boolean("chat_sort_ascending", "Sort chats ascending", "Choose the default sort direction for the chat picker."),
    choice(
        "reading_format",
        "Reading format",
        "Center the transcript at a line length from typography and accessibility standards.",
        &[
            option("full_width", "Full width"),
            option("narrow", "Narrow (45)"),
            option("classic", "Classic (66)"),
            option("accessible", "Accessible (80)"),
            option("fast", "Fast (100)"),
        ],
    ),
    boolean("show_message_timestamps", "Show message timestamps", "Show the timestamp in each message header."),
    boolean("show_message_indices", "Show message indices", "Show the numeric message index in each message header."),
    boolean("show_message_token_count", "Show message token count", "Show generated token counts when available."),
    boolean("show_message_duration", "Show message duration", "Show generation duration when available."),
    choice(
        "message_timing_display",
        "Message timing",
        "Draw the timing lines under each message header when available.",
        &[option("hidden", "Hidden"), option("under_header", "Under header")],
    ),
    boolean("render_markdown", "Render markdown", "Enable markdown rendering for message and reasoning text."),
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
    boolean("highlight_code_syntax", "Code block syntax highlighting", "Enable syntax highlighting for code blocks."),
];

pub fn appearance_fields() -> &'static [AppearanceField] {
    APPEARANCE_FIELDS
}

pub fn appearance_values(ui: &Map<String, Value>) -> Vec<(&'static AppearanceField, ItemValue)> {
    (APPEARANCE_FIELDS.iter())
        .map(|field| {
            let value = ui.get(field.key).cloned().unwrap_or(Value::Null);
            (
                field,
                ItemValue {
                    display: display(&value, field.control, field.options, &[]),
                    value,
                    entries: Vec::new(),
                    choices: None,
                },
            )
        })
        .collect()
}
