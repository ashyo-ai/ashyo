use log::warn;
use serde_json::{Map, Value, json};

use super::connection::{self, ConnectionFields, LibraryValue};
use super::field::{Control, EntryAction, LabeledOption, ListEntry, NamedOption, Valued, display, valued};
use super::sampler::{self, SamplerFields, SamplerLibraryValue};
use crate::chat::Result;
use crate::config::node::{fields, load_vec};
use crate::config::registry::Field;
use crate::config::value as v;
use crate::config::{
    Config, ContextRow, ContextSection, Greeting, Kind, LoreEntry, Number, Protocol, Provider, ProviderKey,
};

pub const NEW_EXAMPLE: &str = "New example";

pub const NEW_ENTRY: &str = "New entry";

pub const ADD_LORE_BOOK: &str = "Add lore book";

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
    pub label: String,
    pub control: Control,
    pub text_only: bool,
    pub chat_only: bool,
    pub options: Vec<LabeledOption>,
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

const TEXT_ONLY: &[&str] = &["example_separator", "chat_start", "separators_as_stop_strings", "names_as_stop_strings"];

const CHAT_ONLY: &[&str] = &["squash_system_messages", "prompt_post_processing"];

fn shown(fields: &[Field]) -> Vec<LibraryField<()>> {
    (fields.iter().filter(|field| field.shown()))
        .map(|field| LibraryField {
            key: field.key,
            label: field.label(),
            control: field.control,
            text_only: TEXT_ONLY.contains(&field.key),
            chat_only: CHAT_ONLY.contains(&field.key),
            options: field.options(),
            min: field.min,
            value: (),
        })
        .collect()
}

pub(super) fn library_fields(kind: Kind) -> Vec<LibraryField<()>> {
    match kind {
        Kind::Connection | Kind::ChatCompletions | Kind::TextCompletions => Vec::new(),
        _ => shown(kind.fields()),
    }
}

valued! { LibraryField { key, label, control, text_only, chat_only, options, min } }

pub(super) fn item_value(config: &Config, fields: &Map<String, Value>, field: &LibraryField<()>) -> ItemValue {
    let value = fields.get(field.key).cloned().unwrap_or(Value::Null);
    let (value, entries) = match (field.control, field.key) {
        (Control::CheckboxList, "rows") => context_row_entries(&value),
        (Control::CheckboxList, "entries") => lore_entries(&value),
        (Control::CheckboxList, _) => greeting_entries(&value),
        (Control::TextList, _) => example_entries(&value),
        (Control::LoreBooks, _) => {
            let books: Vec<String> = serde_json::from_value(value).unwrap_or_else(|error| {
                warn!("Showing no lore books: they do not load: {error}");
                Vec::new()
            });
            return lore_books_value(config, &books);
        }
        _ => (value, Vec::new()),
    };
    ItemValue { display: display(&value, field.control, &field.options, &[]), value, entries, choices: None }
}

fn moves(index: usize, last: usize) -> impl Iterator<Item = EntryAction> {
    [(index > 0, EntryAction::MoveUp), (index < last, EntryAction::MoveDown)]
        .into_iter()
        .filter_map(|(offered, act)| offered.then_some(act))
}

pub(super) fn lore_books_value(config: &Config, books: &[String]) -> ItemValue {
    let last = books.len().saturating_sub(1);
    let title = |index: usize| format!("Lore book {}", index + 1);
    let mut entries: Vec<ListEntry> = (books.iter().enumerate())
        .map(|(index, book)| {
            let mut actions: Vec<EntryAction> = moves(index, last).collect();
            actions.push(EntryAction::Remove);
            ListEntry::new(Some(index), book.clone(), title(index), actions)
        })
        .collect();
    entries.push(ListEntry::new(None, ADD_LORE_BOOK.to_owned(), title(books.len()), Vec::new()));
    let value = json!(books);
    let display = display(&value, Control::LoreBooks, &[], &[]);
    ItemValue { value, display, entries, choices: Some(config.item_names(Kind::LoreBook)) }
}

pub fn lore_entry_fields(entry: &Value) -> Vec<LibraryField<ItemValue>> {
    (shown(LoreEntry::FIELDS).into_iter())
        .map(|field| {
            let value = entry.get(field.key).cloned().unwrap_or(Value::Null);
            let display = display(&value, field.control, &field.options, &[]);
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
            let mut actions: Vec<EntryAction> = moves(index, last).collect();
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
            let mut actions = vec![EntryAction::Edit];
            actions.extend(moves(index, last));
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
