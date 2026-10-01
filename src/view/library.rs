//! The library; unloadable template rows log at `warn`.

use log::warn;
use serde_json::{Map, Value, json};

use super::connection::{self, ConnectionFields, LibraryValue};
use super::field::{Control, EntryAction, LabeledOption, ListEntry, NamedOption, Valued, display, valued};
use super::sampler::{self, SamplerFields, SamplerLibraryValue};
use crate::chat::Result;
use crate::config::node::load_vec;
use crate::config::value as v;
use crate::config::{Config, ContextRow, ContextSection, Greeting, Kind, Protocol, Provider, ProviderKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryKind {
    pub key: Kind,
    /// The kind's items, as a heading.
    pub label: &'static str,
    /// One item of the kind.
    pub singular: &'static str,
    pub sampler: bool,
}

/// In the order the library lists them.
pub fn library_kinds() -> Vec<LibraryKind> {
    let kind = |key, label, singular, sampler| LibraryKind { key, label, singular, sampler };
    vec![
        kind(Kind::Connection, "Connection presets", "Connection preset", false),
        kind(Kind::ChatCompletions, "Sampler presets (chat)", "Sampler preset", true),
        kind(Kind::TextCompletions, "Sampler presets (text)", "Sampler preset", true),
        kind(Kind::SystemPrompt, "System prompts", "System prompt", false),
        kind(Kind::ContextTemplate, "Context templates", "Context template", false),
        kind(Kind::InstructTemplate, "Instruct templates", "Instruct template", false),
        kind(Kind::Persona, "Personas", "Persona", false),
        kind(Kind::Character, "Characters", "Character", false),
    ]
}

impl ContextSection {
    pub fn label(self) -> &'static str {
        self.into()
    }

    /// Whether a row of the section cannot be disabled, its checkbox kept on.
    pub fn locked(self) -> bool {
        matches!(self, ContextSection::LoreEarly | ContextSection::LoreLate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRowView {
    pub section: ContextSection,
    pub section_label: &'static str,
    pub prefix: String,
    pub enabled: bool,
    pub locked: bool,
}

pub(super) fn context_rows(rows: &[ContextRow]) -> Vec<ContextRowView> {
    rows.iter()
        .map(|row| ContextRowView {
            section: row.section,
            section_label: row.section.label(),
            prefix: row.prefix.clone(),
            enabled: row.enabled,
            locked: row.section.locked(),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryField<V> {
    pub key: &'static str,
    pub label: &'static str,
    pub control: Control,
    pub text_only: bool,
    pub chat_only: bool,
    pub options: &'static [LabeledOption],
    pub value: V,
}

/// A checkbox list's `entries` are its sub-rows; none for any other control.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemValue {
    pub value: Value,
    pub display: String,
    pub entries: Vec<ListEntry>,
}

fn field(key: &'static str, label: &'static str, control: Control) -> LibraryField<()> {
    LibraryField { key, label, control, text_only: false, chat_only: false, options: &[], value: () }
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

/// None for a connection or sampler preset, which have their own specs.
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
        Kind::Persona => vec![field("description", "Description", TextArea)],
        Kind::Character => vec![
            field("description", "Description", TextArea),
            field("personality", "Personality", TextArea),
            field("scenario", "Scenario", TextArea),
            field("greetings", "Greetings", Control::CheckboxList),
            field("example_messages", "Example messages", Control::TextList),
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
            field("reasoning_separator", "Reasoning separator", Text),
            field("generation_emits_empty_reasoning", "Emit empty reasoning at turn end", Boolean),
        ],
    }
}

valued! { LibraryField { key, label, control, text_only, chat_only, options } }

/// A checkbox list as the config takes it back, with its entries; unloadable entries as none.
pub(super) fn item_value(fields: &Map<String, Value>, field: &LibraryField<()>) -> ItemValue {
    let mut value = fields.get(field.key).cloned().unwrap_or(Value::Null);
    let mut entries = Vec::new();
    if field.control == Control::CheckboxList {
        (value, entries) = match field.key {
            "rows" => context_row_entries(&value),
            _ => greeting_entries(&value),
        };
    }
    ItemValue { display: display(&value, field.control, field.options, &[]), value, entries }
}

/// Each row's section and any prefix, moved within the list and its prefix edited; locked sections
/// never disabled.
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
            ListEntry { locked: row.section.locked(), ..ListEntry::new(Some(index), row.enabled, text, actions) }
        })
        .collect();
    let value = (rows.iter())
        .map(|row| json!({"section": row.section, "prefix": row.prefix, "enabled": row.enabled}))
        .collect();
    (value, entries)
}

/// Each greeting's text, edited or deleted, then a blank entry adding one.
fn greeting_entries(value: &Value) -> (Value, Vec<ListEntry>) {
    let greetings: Vec<Greeting> = serde_json::from_value(value.clone()).unwrap_or_else(|error| {
        warn!("Showing no greetings: they do not load: {error}");
        Vec::new()
    });
    let actions = vec![EntryAction::EditText, EntryAction::Delete];
    let mut entries: Vec<ListEntry> = (greetings.iter().enumerate())
        .map(|(index, greeting)| ListEntry::new(Some(index), greeting.enabled, greeting.text.clone(), actions.clone()))
        .collect();
    entries.push(ListEntry::new(None, false, String::new(), Vec::new()));
    let value =
        (greetings.iter()).map(|greeting| json!({"text": greeting.text, "enabled": greeting.enabled})).collect();
    (value, entries)
}

/// Also the providers and protocols to choose from, and the fields the provider takes.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryConnection {
    pub name: Option<String>,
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
    pub name: Option<String>,
    pub fields: SamplerFields<SamplerLibraryValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryFields {
    pub name: Option<String>,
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

/// Without `name`, the kind's default; a connection preset shows `provider`'s fields instead, and
/// no account on a provider other than its own, accounts being a provider's.
pub(crate) fn library_item(
    config: &Config,
    kind: Kind,
    name: Option<&str>,
    provider: Option<Option<ProviderKey>>,
    protocol: Option<Protocol>,
) -> Result<LibraryItem> {
    config.check_item(kind, name)?;
    let fields = config.current_fields(kind, name)?;
    let item_name = fields.get("name").and_then(Value::as_str).map(str::to_owned);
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
                name: item_name,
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
                name: item_name,
                fields: sampler::sampler_fields(protocol, |field| {
                    Ok(sampler::library_value(protocol, &fields, field))
                })?,
            }))
        }
        _ => Ok(LibraryItem::Fields(LibraryFields {
            name: item_name,
            fields: library_fields(kind)
                .into_iter()
                .map(|field| {
                    let value = item_value(&fields, &field);
                    field.with_value(value)
                })
                .collect(),
        })),
    }
}
