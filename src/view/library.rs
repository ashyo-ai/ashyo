
use log::warn;
use serde::Serialize;
use serde_json::{Map, Value};

use super::connection::{self, ConnectionFields, LibraryValue};
use super::field::{Control, LabeledOption, NamedOption, display, is_false};
use super::sampler::{self, SamplerFields, SamplerLibraryValue};
use crate::chat::Result;
use crate::config::node::load_vec;
use crate::config::value::Scalar;
use crate::config::{Config, ContextRow, ContextSection, Kind, Protocol, Provider, ProviderKey};

/// A kind of item the library holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LibraryKind {
    pub key: Kind,
    /// The kind's items, as a heading.
    pub label: &'static str,
    /// One item of the kind.
    pub singular: &'static str,
    /// Whether its items are sampler presets.
    pub sampler: bool,
}

/// The kinds, in the order the library lists them.
pub fn library_kinds() -> Vec<LibraryKind> {
    let kind = |key, label, singular, sampler| LibraryKind {
        key,
        label,
        singular,
        sampler,
    };
    vec![
        kind(
            Kind::Connection,
            "Connection presets",
            "Connection preset",
            false,
        ),
        kind(
            Kind::ChatCompletions,
            "Sampler presets (chat)",
            "Sampler preset",
            true,
        ),
        kind(
            Kind::TextCompletions,
            "Sampler presets (text)",
            "Sampler preset",
            true,
        ),
        kind(Kind::SystemPrompt, "System prompts", "System prompt", false),
        kind(
            Kind::ContextTemplate,
            "Context templates",
            "Context template",
            false,
        ),
        kind(
            Kind::InstructTemplate,
            "Instruct templates",
            "Instruct template",
            false,
        ),
        kind(Kind::Persona, "Personas", "Persona", false),
        kind(Kind::Character, "Characters", "Character", false),
    ]
}

impl ContextSection {
    /// The section's name as a frontend shows it.
    pub fn label(self) -> &'static str {
        match self {
            ContextSection::SystemPrompt => "System prompt",
            ContextSection::LoreEarly => "Lore (early)",
            ContextSection::Persona => "Persona",
            ContextSection::Character => "Character",
            ContextSection::Scenario => "Scenario",
            ContextSection::LoreLate => "Lore (late)",
        }
    }

    /// Whether a row of the section cannot be moved or disabled.
    pub fn locked(self) -> bool {
        matches!(self, ContextSection::LoreEarly | ContextSection::LoreLate)
    }
}

/// A context-template row with its section's label and whether it is locked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContextRowView {
    pub section: ContextSection,
    pub section_label: &'static str,
    pub prefix: String,
    pub enabled: bool,
    pub locked: bool,
}

/// A template's rows, each with its section's label and whether it is locked.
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

/// A field of a library item and, as `V`, its value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LibraryField<V> {
    pub key: &'static str,
    pub label: &'static str,
    pub control: Control,
    /// What one entry of a text list is called.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_label: Option<&'static str>,
    /// Whether it applies to text completions alone.
    #[serde(skip_serializing_if = "is_false")]
    pub text_only: bool,
    /// Whether it applies to chat completions alone.
    #[serde(skip_serializing_if = "is_false")]
    pub chat_only: bool,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub options: &'static [LabeledOption],
    #[serde(flatten)]
    pub value: V,
}

/// A library item field's value and its display text.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ItemValue {
    pub value: Value,
    pub display: String,
}

fn field(key: &'static str, label: &'static str, control: Control) -> LibraryField<()> {
    LibraryField {
        key,
        label,
        control,
        entry_label: None,
        text_only: false,
        chat_only: false,
        options: &[],
        value: (),
    }
}

fn text_only(field: LibraryField<()>) -> LibraryField<()> {
    LibraryField {
        text_only: true,
        ..field
    }
}

fn chat_only(field: LibraryField<()>) -> LibraryField<()> {
    LibraryField {
        chat_only: true,
        ..field
    }
}

fn text_list(key: &'static str, label: &'static str, entry: &'static str) -> LibraryField<()> {
    LibraryField {
        entry_label: Some(entry),
        ..field(key, label, Control::TextList)
    }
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

const INCLUDE_NAMES: &[LabeledOption] = &[
    option("always", "Always"),
    option("never", "Never"),
    option("past_participants", "Past participants"),
];

/// The fields of `kind` the library edits field by field; none for a connection or sampler
/// preset, which have their own specs.
pub(super) fn library_fields(kind: Kind) -> Vec<LibraryField<()>> {
    use Control::{Boolean, Enum, Text, TextArea};
    match kind {
        Kind::Connection | Kind::ChatCompletions | Kind::TextCompletions => Vec::new(),
        Kind::SystemPrompt => vec![field("content", "System prompt", TextArea)],
        Kind::ContextTemplate => vec![
            field("rows", "Rows", Control::ContextRows),
            chat_only(field(
                "squash_system_messages",
                "Squash system messages",
                Boolean,
            )),
            chat_only(LibraryField {
                options: PROMPT_POST_PROCESSING,
                ..field("prompt_post_processing", "Prompt post-processing", Enum)
            }),
            text_only(field("example_separator", "Example separator", Text)),
            text_only(field("chat_start", "Chat start", Text)),
            text_only(field(
                "separators_as_stop_strings",
                "Separators as stop strings",
                Boolean,
            )),
            text_only(field(
                "names_as_stop_strings",
                "Names as stop strings",
                Boolean,
            )),
            field("normalize_whitespace", "Normalize whitespace", Boolean),
            field("trim_spaces", "Trim spaces", Boolean),
            field(
                "trim_incomplete_sentences",
                "Trim incomplete sentences",
                Boolean,
            ),
        ],
        Kind::Persona => vec![field("description", "Description", TextArea)],
        Kind::Character => vec![
            field("description", "Description", TextArea),
            field("personality", "Personality", TextArea),
            field("scenario", "Scenario", TextArea),
            text_list("greetings", "Greetings", "Greeting"),
            text_list("example_messages", "Example messages", "Example"),
        ],
        Kind::InstructTemplate => vec![
            field(
                "sequences_as_stop_strings",
                "Sequences as stop strings",
                Boolean,
            ),
            field(
                "wrap_sequences_with_newlines",
                "Wrap sequences in newlines",
                Boolean,
            ),
            LibraryField {
                options: INCLUDE_NAMES,
                ..field("include_names", "Include names", Enum)
            },
            field(
                "system_uses_user_format",
                "System uses the same format as user",
                Boolean,
            ),
            field("user_prefix", "User prefix", Text),
            field("user_suffix", "User suffix", Text),
            field("user_filler_message", "User filler message", TextArea),
            field("assistant_prefix", "Assistant prefix", Text),
            field("assistant_suffix", "Assistant suffix", Text),
            field(
                "turn_end_assistant_prefix",
                "Assistant prefix for turn end",
                Text,
            ),
            field("system_prefix", "System prefix", Text),
            field("system_suffix", "System suffix", Text),
            field("story_string_prefix", "Story string prefix", Text),
            field("story_string_suffix", "Story string suffix", Text),
            field("stop_sequence", "Stop sequence", Text),
            field("reasoning_prefix", "Reasoning prefix", Text),
            field("reasoning_suffix", "Reasoning suffix", Text),
            field("reasoning_separator", "Reasoning separator", Text),
            field(
                "generation_emits_empty_reasoning",
                "Emit empty reasoning at turn end",
                Boolean,
            ),
        ],
    }
}

impl LibraryField<()> {
    /// The field with `value`.
    fn with_value<V>(self, value: V) -> LibraryField<V> {
        LibraryField {
            key: self.key,
            label: self.label,
            control: self.control,
            entry_label: self.entry_label,
            text_only: self.text_only,
            chat_only: self.chat_only,
            options: self.options,
            value,
        }
    }
}

/// The value of `field` in an item's `fields`: the rows of a context template, shown as how many
/// are enabled, or else the value as a library row shows it.
fn item_value(fields: &Map<String, Value>, field: &LibraryField<()>) -> ItemValue {
    let value = fields.get(field.key).cloned().unwrap_or(Value::Null);
    if field.control == Control::ContextRows {
        let rows: Vec<ContextRow> = load_vec(&value, "rows").unwrap_or_else(|error| {
            warn!("Showing no context rows: they do not load: {error}");
            Vec::new()
        });
        let rows = context_rows(&rows);
        let enabled = rows.iter().filter(|row| row.enabled).count();
        return ItemValue {
            display: format!("{enabled} of {} enabled", rows.len()),
            value: serde_json::to_value(rows).expect("rows encode as JSON"),
        };
    }
    ItemValue {
        display: display(&value, Some(field.control), field.options),
        value,
    }
}

/// A connection preset as the library edits it: its provider and protocol with their labels,
/// the providers and the provider's protocols to choose from, and the fields the provider takes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LibraryConnection {
    pub name: Option<String>,
    pub connection_provider: Option<ProviderKey>,
    pub connection_provider_label: Option<&'static str>,
    pub connection_protocol: Option<Protocol>,
    pub connection_protocol_label: Option<&'static str>,
    pub connection_providers: Vec<NamedOption<ProviderKey>>,
    pub connection_protocols: Vec<NamedOption<Protocol>>,
    #[serde(flatten)]
    pub fields: ConnectionFields<LibraryValue>,
}

/// A sampler preset as the library edits it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LibrarySamplers {
    pub name: Option<String>,
    #[serde(flatten)]
    pub fields: SamplerFields<SamplerLibraryValue>,
}

/// An item of any other kind as the library edits it, field by field.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LibraryFields {
    pub name: Option<String>,
    pub fields: Vec<LibraryField<ItemValue>>,
}

/// An item as the library edits it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum LibraryItem {
    Connection(LibraryConnection),
    Samplers(LibrarySamplers),
    Fields(LibraryFields),
}

/// A connection preset's choices: every provider, by label.
pub(super) fn provider_options(config: &Config) -> Vec<NamedOption<ProviderKey>> {
    config
        .providers
        .iter()
        .map(|provider| NamedOption {
            value: provider.key,
            name: provider.key.label(),
        })
        .collect()
}

/// A connection preset's choices of protocol: those `provider` speaks, by label.
pub(super) fn protocol_options(provider: Option<&Provider>) -> Vec<NamedOption<Protocol>> {
    provider
        .map(Provider::protocols)
        .unwrap_or_default()
        .into_iter()
        .map(|protocol| NamedOption {
            value: protocol,
            name: protocol.label(),
        })
        .collect()
}

/// The item of `kind` named `name`, or the kind's default without one, as the library edits it.
/// A connection preset shows the fields of `provider` in place of its own, none when that is
/// none, and speaks `protocol` if that provider does.
pub(crate) fn library_item(
    config: &Config,
    kind: Kind,
    name: Option<&str>,
    provider: Option<Option<ProviderKey>>,
    protocol: Option<Protocol>,
) -> Result<LibraryItem> {
    if let Some(name) = name
        && !config.item_exists(kind, name)
    {
        return Err(crate::config::Error::UnknownItem {
            kind,
            name: name.to_owned(),
        }
        .into());
    }
    let fields = config.current_fields(kind, name)?;
    let item_name = fields
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match kind {
        Kind::Connection => {
            let own = Option::<ProviderKey>::decode(&fields["provider"]).flatten();
            let key = provider.unwrap_or(own);
            let provider = key.map(|key| config.provider(key));
            let preset_protocol = Option::<Protocol>::decode(&fields["protocol"]).flatten();
            let protocol =
                provider.and_then(|provider| provider.protocol(protocol.or(preset_protocol)));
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
