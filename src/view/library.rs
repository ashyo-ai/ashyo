use log::warn;
use serde_json::{Map, Value, json};

use super::connection::{self, ConnectionFields, LibraryValue};
use super::field::{Control, EntryAction, LabeledOption, ListEntry, NamedOption, Valued, display, valued};
use super::sampler::{self, SamplerFields, SamplerLibraryValue};
use crate::chat::Result;
use crate::config::node::{fields, load_vec};
use crate::config::value as v;
use crate::config::{
    Config, ContextRow, ContextSection, Greeting, Kind, LORE_BOOK, LoreEntry, Number, Protocol, Provider, ProviderKey,
};

pub const NEW_EXAMPLE: &str = "New example";

pub const NEW_ENTRY: &str = "New entry";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryKind {
    pub key: Kind,
    pub label: &'static str,
    pub singular: &'static str,
}

pub fn library_kinds() -> Vec<LibraryKind> {
    let kind = |key, label, singular| LibraryKind { key, label, singular };
    vec![
        kind(Kind::Connection, "Connection presets", "Connection preset"),
        kind(Kind::ChatCompletions, "Sampler presets (chat)", "Sampler preset"),
        kind(Kind::TextCompletions, "Sampler presets (text)", "Sampler preset"),
        kind(Kind::SystemPrompt, "System prompts", "System prompt"),
        kind(Kind::ContextTemplate, "Context templates", "Context template"),
        kind(Kind::InstructTemplate, "Instruct templates", "Instruct template"),
        kind(Kind::Persona, "Personas", "Persona"),
        kind(Kind::Character, "Characters", "Character"),
        kind(Kind::LoreBook, "Lore books", "Lore book"),
    ]
}

impl ContextSection {
    pub fn label(self) -> &'static str {
        self.into()
    }

    pub fn locked(self) -> bool {
        self.is_lore()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryField<V> {
    pub key: &'static str,
    pub label: &'static str,
    pub control: Control,
    pub text_only: bool,
    pub chat_only: bool,
    pub options: &'static [LabeledOption],
    pub min: Option<Number>,
    pub value: V,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemValue {
    pub value: Value,
    pub display: String,
    pub entries: Vec<ListEntry>,
    pub choices: Option<Vec<String>>,
}

fn field(key: &'static str, label: &'static str, control: Control) -> LibraryField<()> {
    LibraryField { key, label, control, text_only: false, chat_only: false, options: &[], min: None, value: () }
}

fn text_only(field: LibraryField<()>) -> LibraryField<()> {
    LibraryField { text_only: true, ..field }
}

fn chat_only(field: LibraryField<()>) -> LibraryField<()> {
    LibraryField { chat_only: true, ..field }
}

const fn option(value: &'static str, label: &'static str) -> LabeledOption {
    LabeledOption { value, label }
}

const PROMPT_POST_PROCESSING: &[LabeledOption] = &[
    option("none", "None"),
    option("merge_consecutive", "Merge consecutive"),
    option("semi_strict", "Semi-strict"),
    option("strict", "Strict"),
    option("single_user", "Single user message"),
];

const INCLUDE_NAMES: &[LabeledOption] =
    &[option("always", "Always"), option("never", "Never"), option("past_participants", "Past participants")];

const LORE_POSITIONS: &[LabeledOption] =
    &[option("before_char", "Before character"), option("after_char", "After character")];

pub(super) fn library_fields(kind: Kind) -> Vec<LibraryField<()>> {
    use Control::{Boolean, Enum, Text, TextArea};
    match kind {
        Kind::Connection | Kind::ChatCompletions | Kind::TextCompletions => Vec::new(),
        Kind::SystemPrompt => vec![field("content", "System prompt", TextArea)],
        Kind::ContextTemplate => vec![
            field("rows", "Rows", Control::CheckboxList),
            chat_only(field("squash_system_messages", "Squash system messages", Boolean)),
            chat_only(LibraryField {
                options: PROMPT_POST_PROCESSING,
                ..field("prompt_post_processing", "Prompt post-processing", Enum)
            }),
            text_only(field("example_separator", "Example separator", Text)),
            text_only(field("chat_start", "Chat start", Text)),
            text_only(field("separators_as_stop_strings", "Separators as stop strings", Boolean)),
            text_only(field("names_as_stop_strings", "Names as stop strings", Boolean)),
            field("normalize_whitespace", "Normalize whitespace", Boolean),
            field("trim_spaces", "Trim spaces", Boolean),
            field("trim_incomplete_sentences", "Trim incomplete sentences", Boolean),
        ],
        Kind::Persona => vec![field("display_name", "Name", Text), field("description", "Description", TextArea)],
        Kind::Character => vec![
            field("display_name", "Name", Text),
            field("description", "Description", TextArea),
            field("personality", "Personality", TextArea),
            field("scenario", "Scenario", TextArea),
            field("greetings", "Greetings", Control::CheckboxList),
            field("example_messages", "Example messages", Control::TextList),
            field(LORE_BOOK, "Lore book", Enum),
        ],
        Kind::LoreBook => vec![
            LibraryField { min: Some(Number::Integer(0)), ..field("scan_depth", "Scan depth", Control::Number) },
            field("entries", "Entries", Control::CheckboxList),
        ],
        Kind::InstructTemplate => vec![
            field("sequences_as_stop_strings", "Sequences as stop strings", Boolean),
            field("wrap_sequences_with_newlines", "Wrap sequences in newlines", Boolean),
            LibraryField { options: INCLUDE_NAMES, ..field("include_names", "Include names", Enum) },
            field("system_uses_user_format", "System uses the same format as user", Boolean),
            field("user_prefix", "User prefix", Text),
            field("user_suffix", "User suffix", Text),
            field("user_filler_message", "User filler message", TextArea),
            field("assistant_prefix", "Assistant prefix", Text),
            field("assistant_suffix", "Assistant suffix", Text),
            field("turn_end_assistant_prefix", "Assistant prefix for turn end", Text),
            field("system_prefix", "System prefix", Text),
            field("system_suffix", "System suffix", Text),
            field("story_string_prefix", "Story string prefix", Text),
            field("story_string_suffix", "Story string suffix", Text),
            field("stop_sequence", "Stop sequence", Text),
            field("reasoning_prefix", "Reasoning prefix", Text),
            field("reasoning_suffix", "Reasoning suffix", Text),
            field("generation_emits_empty_reasoning", "Emit empty reasoning at turn end", Boolean),
        ],
    }
}

pub(super) fn lore_entry_spec() -> Vec<LibraryField<()>> {
    use Control::{Boolean, Enum, Keys, Number, Text, TextArea};
    vec![
        field("comment", "Comment", Text),
        field("keys", "Keys", Keys),
        field("secondary_keys", "Secondary keys", Keys),
        field("selective", "Selective", Boolean),
        field("constant", "Constant", Boolean),
        field("case_sensitive", "Case-sensitive", Boolean),
        field("enabled", "Enabled", Boolean),
        field("insertion_order", "Insertion order", Number),
        field("priority", "Priority", Number),
        LibraryField { options: LORE_POSITIONS, ..field("position", "Position", Enum) },
        field("content", "Content", TextArea),
    ]
}

valued! { LibraryField { key, label, control, text_only, chat_only, options, min } }

pub(super) fn item_value(config: &Config, fields: &Map<String, Value>, field: &LibraryField<()>) -> ItemValue {
    let value = fields.get(field.key).cloned().unwrap_or(Value::Null);
    let (value, entries) = match (field.control, field.key) {
        (Control::CheckboxList, "rows") => context_row_entries(&value),
        (Control::CheckboxList, "entries") => lore_entries(&value),
        (Control::CheckboxList, _) => greeting_entries(&value),
        (Control::TextList, _) => example_entries(&value),
        _ => (value, Vec::new()),
    };
    let choices = (field.key == LORE_BOOK).then(|| config.item_names(Kind::LoreBook));
    ItemValue { display: display(&value, field.control, field.options, &[]), value, entries, choices }
}

pub fn lore_entry_fields(entry: &Value) -> Vec<LibraryField<ItemValue>> {
    (lore_entry_spec().into_iter())
        .map(|field| {
            let value = entry.get(field.key).cloned().unwrap_or(Value::Null);
            let display = display(&value, field.control, field.options, &[]);
            field.with_value(ItemValue { value, display, entries: Vec::new(), choices: None })
        })
        .collect()
}

fn context_row_entries(value: &Value) -> (Value, Vec<ListEntry>) {
    let rows: Vec<ContextRow> = load_vec(value, "rows").unwrap_or_else(|error| {
        warn!("Showing no context rows: they do not load: {error}");
        Vec::new()
    });
    let last = rows.len().saturating_sub(1);
    let entries = (rows.iter().enumerate())
        .map(|(index, row)| {
            let label = row.section.label();
            let text = if row.prefix.is_empty() { label.to_owned() } else { format!("{label} · {}", row.prefix) };
            let moves = [(index > 0, EntryAction::MoveUp), (index < last, EntryAction::MoveDown)];
            let mut actions: Vec<EntryAction> =
                moves.into_iter().filter(|(offered, _)| *offered).map(|(_, act)| act).collect();
            actions.push(EntryAction::EditPrefix);
            let entry = ListEntry::new(Some(index), text, format!("{label} prefix"), actions).checked(row.is_on());
            ListEntry { locked: row.section.locked(), ..entry }
        })
        .collect();
    let value = (rows.iter())
        .map(|row| json!({"section": row.section, "prefix": row.prefix, "enabled": row.is_on()}))
        .collect();
    (value, entries)
}

fn lore_entries(value: &Value) -> (Value, Vec<ListEntry>) {
    let entries: Vec<LoreEntry> = load_vec(value, "entries").unwrap_or_else(|error| {
        warn!("Showing no lore entries: they do not load: {error}");
        Vec::new()
    });
    let last = entries.len().saturating_sub(1);
    let title = |index: usize| format!("Entry {}", index + 1);
    let mut rows: Vec<ListEntry> = (entries.iter().enumerate())
        .map(|(index, entry)| {
            let moves = [(index > 0, EntryAction::MoveUp), (index < last, EntryAction::MoveDown)];
            let mut actions = vec![EntryAction::Edit];
            actions.extend(moves.into_iter().filter(|(offered, _)| *offered).map(|(_, act)| act));
            actions.push(EntryAction::Delete);
            ListEntry::new(Some(index), entry.label(), title(index), actions).checked(entry.enabled)
        })
        .collect();
    rows.push(ListEntry::new(None, NEW_ENTRY.to_owned(), title(entries.len()), Vec::new()));
    let value = entries.iter().map(|entry| Value::Object(fields(entry))).collect();
    (value, rows)
}

fn greeting_entries(value: &Value) -> (Value, Vec<ListEntry>) {
    let greetings: Vec<Greeting> = serde_json::from_value(value.clone()).unwrap_or_else(|error| {
        warn!("Showing no greetings: they do not load: {error}");
        Vec::new()
    });
    let actions = vec![EntryAction::EditText, EntryAction::Delete];
    let title = |index: usize| format!("Greeting {}", index + 1);
    let mut entries: Vec<ListEntry> = (greetings.iter().enumerate())
        .map(|(index, greeting)| {
            ListEntry::new(Some(index), greeting.text.clone(), title(index), actions.clone()).checked(greeting.enabled)
        })
        .collect();
    entries.push(ListEntry::new(None, String::new(), title(greetings.len()), Vec::new()).checked(false));
    let value =
        (greetings.iter()).map(|greeting| json!({"text": greeting.text, "enabled": greeting.enabled})).collect();
    (value, entries)
}

fn example_entries(value: &Value) -> (Value, Vec<ListEntry>) {
    let examples: Vec<String> = serde_json::from_value(value.clone()).unwrap_or_else(|error| {
        warn!("Showing no example messages: they do not load: {error}");
        Vec::new()
    });
    let actions = vec![EntryAction::EditText, EntryAction::Delete];
    let title = |index: usize| format!("Example {}", index + 1);
    let mut entries: Vec<ListEntry> = (examples.iter().enumerate())
        .map(|(index, example)| ListEntry::new(Some(index), example.clone(), title(index), actions.clone()))
        .collect();
    entries.push(ListEntry::new(None, NEW_EXAMPLE.to_owned(), title(examples.len()), Vec::new()));
    (json!(examples), entries)
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryConnection {
    pub connection_provider: Option<ProviderKey>,
    pub connection_provider_label: Option<&'static str>,
    pub connection_protocol: Option<Protocol>,
    pub connection_protocol_label: Option<&'static str>,
    pub connection_providers: Vec<NamedOption<ProviderKey>>,
    pub connection_protocols: Vec<NamedOption<Protocol>>,
    pub fields: ConnectionFields<LibraryValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibrarySamplers {
    pub fields: SamplerFields<SamplerLibraryValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryFields {
    pub fields: Vec<LibraryField<ItemValue>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LibraryItem {
    Connection(LibraryConnection),
    Samplers(LibrarySamplers),
    Fields(LibraryFields),
}

pub(super) fn provider_options(config: &Config) -> Vec<NamedOption<ProviderKey>> {
    config.providers.iter().map(|provider| NamedOption { value: provider.key, name: provider.key.label() }).collect()
}

pub(super) fn protocol_options(provider: Option<&Provider>) -> Vec<NamedOption<Protocol>> {
    provider
        .map(Provider::protocols)
        .unwrap_or_default()
        .into_iter()
        .map(|protocol| NamedOption { value: protocol, name: protocol.label() })
        .collect()
}

pub(crate) fn library_item(
    config: &Config,
    kind: Kind,
    name: Option<&str>,
    provider: Option<Option<ProviderKey>>,
    protocol: Option<Protocol>,
) -> Result<LibraryItem> {
    config.check_item(kind, name)?;
    let fields = config.current_fields(kind, name)?;
    match kind {
        Kind::Connection => {
            let own = v::decode::<Option<ProviderKey>>(&fields["provider"]).flatten();
            let key = provider.unwrap_or(own);
            let provider = key.map(|key| config.provider(key));
            let preset_protocol = v::decode::<Option<Protocol>>(&fields["protocol"]).flatten();
            let protocol = provider.and_then(|provider| provider.protocol(protocol.or(preset_protocol)));
            let mut fields = fields;
            if key != own {
                fields.insert("account".to_owned(), Value::Null);
            }
            let own = own.map(|key| config.provider(key));
            Ok(LibraryItem::Connection(LibraryConnection {
                connection_provider: key,
                connection_provider_label: key.map(ProviderKey::label),
                connection_protocol: protocol,
                connection_protocol_label: protocol.map(Protocol::label),
                connection_providers: provider_options(config),
                connection_protocols: protocol_options(provider),
                fields: connection::connection_fields(provider, |field| {
                    Ok(connection::library_value(&fields, own, field))
                })?,
            }))
        }
        Kind::ChatCompletions | Kind::TextCompletions => {
            let protocol = match kind {
                Kind::ChatCompletions => Protocol::ChatCompletions,
                _ => Protocol::TextCompletions,
            };
            Ok(LibraryItem::Samplers(LibrarySamplers {
                fields: sampler::sampler_fields(protocol, |field| {
                    Ok(sampler::library_value(protocol, &fields, field))
                })?,
            }))
        }
        _ => Ok(LibraryItem::Fields(LibraryFields {
            fields: library_fields(kind)
                .into_iter()
                .map(|field| {
                    let value = item_value(config, &fields, &field);
                    field.with_value(value)
                })
                .collect(),
        })),
    }
}
