use log::warn;
use serde_json::{Map, Value, json};

use super::connection::{self, ConnectionFields, LibraryValue};
use super::field::{
    ALL_GENERATION_TYPES, Control, DEFAULT, EntryAction, LabeledOption, ListEntry, NamedOption, Valued, display, valued,
};
use super::listing::folded;
use super::sampler::{self, SamplerFields, SamplerLibraryValue};
use crate::chat::Result;
use crate::config::node::{fields, load_vec};
use crate::config::registry::Field;
use crate::config::value as v;
use crate::config::{
    Config, ContextRow, ContextSection, Greeting, Kind, LoreEntry, LoreEntrySortBy, Number, Protocol, Provider,
    ProviderKey, Ui,
};

pub const NEW_EXAMPLE: &str = "New example";

pub const NEW_ENTRY: &str = "New entry";

pub const ADD_LORE_BOOK: &str = "Add lore book";

pub const ADD_CHARACTER: &str = "Add character";

pub const ADD_REGEX_SCRIPT: &str = "Add regex script";

pub const NEW_TRIM_STRING: &str = "New trim string";

const EXCLUDE_LISTED_CHARACTERS: &str = "Exclude listed characters";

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
        kind(Kind::RegexScript, "Regex scripts", "Regex script"),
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
    pub description: Option<&'static str>,
    pub control: Control,
    pub text_only: bool,
    pub chat_only: bool,
    pub options: Vec<LabeledOption>,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub value: V,
}

#[derive(Debug, Clone, Default, PartialEq)]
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
            description: field.description,
            control: field.control,
            text_only: TEXT_ONLY.contains(&field.key),
            chat_only: CHAT_ONLY.contains(&field.key),
            options: field.options(),
            min: field.min,
            max: field.max,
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

valued! { LibraryField { key, label, description, control, text_only, chat_only, options, min, max } }

pub(super) fn item_value(config: &Config, fields: &Map<String, Value>, field: &LibraryField<()>) -> ItemValue {
    let value = fields.get(field.key).cloned().unwrap_or(Value::Null);
    let (value, entries) = match (field.control, field.key) {
        (Control::CheckboxList, "rows") => context_row_entries(&value),
        (Control::CheckboxList, "entries") => {
            let book = fields.get("name").and_then(Value::as_str).unwrap_or_default();
            return lore_entries(config, book, &value);
        }
        (Control::CheckboxList, _) => greeting_entries(&value),
        (Control::TextList, "trim_strings") => text_entries(&value, ("Trim string", NEW_TRIM_STRING)),
        (Control::TextList, _) => text_entries(&value, ("Example", NEW_EXAMPLE)),
        (Control::LoreBooks | Control::RegexScripts, _) => {
            let names: Vec<String> = serde_json::from_value(value).unwrap_or_else(|error| {
                warn!("Showing no {}: they do not load: {error}", field.label.to_lowercase());
                Vec::new()
            });
            let kind = if field.control == Control::LoreBooks { Kind::LoreBook } else { Kind::RegexScript };
            return names_value(field.control, &names, config.item_names(kind));
        }
        (Control::Checkboxes, _) => {
            let entries = checkbox_entries(&value, &field.options);
            (value, entries)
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

fn names_value(control: Control, names: &[String], choices: Vec<String>) -> ItemValue {
    let (title, add, ordered) = match control {
        Control::LoreBooks => ("Lore book", ADD_LORE_BOOK, true),
        Control::RegexScripts => ("Regex script", ADD_REGEX_SCRIPT, true),
        _ => ("Character", ADD_CHARACTER, false),
    };
    let last = names.len().saturating_sub(1);
    let title = |index: usize| format!("{title} {}", index + 1);
    let mut entries: Vec<ListEntry> = (names.iter().enumerate())
        .map(|(index, name)| {
            let mut actions: Vec<EntryAction> = moves(index, last).filter(|_| ordered).collect();
            actions.push(EntryAction::Remove);
            ListEntry::new(Some(index), name.clone(), title(index), actions)
        })
        .collect();
    entries.push(ListEntry::new(None, add.to_owned(), title(names.len()), Vec::new()));
    let value = json!(names);
    let display = display(&value, control, &[], &[]);
    ItemValue { value, display, entries, choices: Some(choices) }
}

pub(super) fn lore_books_value(config: &Config, books: &[String]) -> ItemValue {
    names_value(Control::LoreBooks, books, config.item_names(Kind::LoreBook))
}

fn character_filter_fields(
    field: LibraryField<()>,
    filter: &Value,
    characters: &[String],
) -> [LibraryField<ItemValue>; 2] {
    let names: Vec<String> =
        (filter["names"].as_array().into_iter().flatten()).filter_map(|name| Some(name.as_str()?.to_owned())).collect();
    let list = names_value(Control::Characters, &names, characters.to_vec());
    let exclude = Value::Bool(filter["exclude"] == Value::Bool(true));
    let switch =
        ItemValue { display: display(&exclude, Control::Boolean, &[], &[]), value: exclude, ..ItemValue::default() };
    let label = EXCLUDE_LISTED_CHARACTERS.to_owned();
    let excluding = LibraryField { key: "character_filter.exclude", label, control: Control::Boolean, ..field.clone() };
    [LibraryField { key: "character_filter.names", ..field }.with_value(list), excluding.with_value(switch)]
}

fn checkbox_entries(value: &Value, options: &[LabeledOption]) -> Vec<ListEntry> {
    let listed = value.as_array().map_or(&[][..], Vec::as_slice);
    (options.iter().enumerate())
        .map(|(index, option)| {
            let checked = listed.iter().any(|item| item.as_str() == Some(&option.value));
            ListEntry::new(Some(index), option.label.to_owned(), option.label.to_owned(), Vec::new()).checked(checked)
        })
        .collect()
}

pub fn lore_entry_fields(entry: &Value, characters: &[String]) -> Vec<LibraryField<ItemValue>> {
    let selective = entry["selective"] == Value::Bool(true);
    let position = entry.get("position").and_then(Value::as_str).unwrap_or_default();
    let mut fields = Vec::new();
    for field in shown(LoreEntry::FIELDS) {
        let value = entry.get(field.key).cloned().unwrap_or(Value::Null);
        match (field.key, field.control) {
            ("selective_logic", _) if !selective => {}
            ("depth" | "role", _) if position != "at_depth" => {}
            ("outlet_name", _) if position != "outlet" => {}
            (_, Control::Characters) => fields.extend(character_filter_fields(field, &value, characters)),
            (key, control) => {
                let display = match (key, &value) {
                    ("scan_depth", Value::Null) => DEFAULT.to_owned(),
                    ("triggers", Value::Array(types)) if types.is_empty() => ALL_GENERATION_TYPES.to_owned(),
                    _ => display(&value, control, &field.options, &[]),
                };
                let entries =
                    if control == Control::Checkboxes { checkbox_entries(&value, &field.options) } else { Vec::new() };
                fields.push(field.with_value(ItemValue { value, display, entries, choices: None }));
            }
        }
    }
    fields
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

fn lore_order(entries: &[LoreEntry], ui: &Ui) -> Vec<usize> {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|&a, &b| {
        let (x, y) = (&entries[a], &entries[b]);
        let order = match ui.lore_entry_sort_by {
            LoreEntrySortBy::BookOrder => a.cmp(&b),
            LoreEntrySortBy::Comment => folded(&x.label()).cmp(folded(&y.label())),
            LoreEntrySortBy::InsertionOrder => x.insertion_order.cmp(&y.insertion_order),
            LoreEntrySortBy::Priority => x.priority.unwrap_or(0).cmp(&y.priority.unwrap_or(0)),
        };
        if ui.lore_entry_sort_ascending { order } else { order.reverse() }
    });
    order
}

fn lore_entries(config: &Config, book: &str, value: &Value) -> ItemValue {
    let entries: Vec<LoreEntry> = load_vec(value, "entries").unwrap_or_else(|error| {
        warn!("Showing no lore entries: they do not load: {error}");
        Vec::new()
    });
    let others: Vec<String> = (config.item_names(Kind::LoreBook).into_iter()).filter(|name| name != book).collect();
    let ui = &config.ui;
    let ordered = ui.lore_entry_sort_by == LoreEntrySortBy::BookOrder && ui.lore_entry_sort_ascending;
    let last = entries.len().saturating_sub(1);
    let title = |index: usize| format!("Entry {}", index + 1);
    let mut rows: Vec<ListEntry> = (lore_order(&entries, ui).into_iter())
        .map(|index| {
            let entry = &entries[index];
            let mut actions = vec![EntryAction::Edit, EntryAction::Duplicate];
            actions.extend(moves(index, last).filter(|_| ordered));
            if !others.is_empty() {
                actions.extend([EntryAction::MoveToBook, EntryAction::CopyToBook]);
            }
            actions.push(EntryAction::Delete);
            ListEntry::new(Some(index), entry.label(), title(index), actions).checked(entry.enabled)
        })
        .collect();
    rows.push(ListEntry::new(None, NEW_ENTRY.to_owned(), title(entries.len()), Vec::new()));
    let value = entries.iter().map(|entry| Value::Object(fields(entry))).collect();
    let display = display(&value, Control::CheckboxList, &[], &[]);
    ItemValue { value, display, entries: rows, choices: Some(others) }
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

fn text_entries(value: &Value, (title, new): (&str, &str)) -> (Value, Vec<ListEntry>) {
    let texts: Vec<String> = serde_json::from_value(value.clone()).unwrap_or_else(|error| {
        warn!("Showing no {} entries: they do not load: {error}", title.to_lowercase());
        Vec::new()
    });
    let actions = vec![EntryAction::EditText, EntryAction::Delete];
    let title = |index: usize| format!("{title} {}", index + 1);
    let mut entries: Vec<ListEntry> = (texts.iter().enumerate())
        .map(|(index, text)| ListEntry::new(Some(index), text.clone(), title(index), actions.clone()))
        .collect();
    entries.push(ListEntry::new(None, new.to_owned(), title(texts.len()), Vec::new()));
    (json!(texts), entries)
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
