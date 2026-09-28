
use ashyo::config::Kind;
use ashyo::runtime::Runtime;
use ashyo::view::{Control, LibraryItem, LibraryKind, library_kinds};
use ratatui::text::Line;
use serde_json::{Value, json};

use super::app::Action;
use super::board::{Act, Ask, Board, Content, Mode, Run, removal, removals};
use super::field::{self, Field, Row, Target, limits};
use super::theme::P;

pub const DELETE_ITEM: &str = "Delete this item?";

/// The line under an empty kind's name.
pub const EMPTY: &str = "This collection is empty.";

pub const NEW_ITEM: &str = "New item";

/// The library: each kind's items, the one shown, and its rows.
pub struct Library {
    pub kinds: Vec<LibraryKind>,
    /// Each kind's items by name, in the config's order.
    pub names: Vec<Vec<String>>,
    pub shown: Vec<Option<String>>,
    /// The rows of each kind's item shown.
    items: Vec<Vec<Row>>,
}

impl Board<Library> {
    /// The library as the box opens on it: the connection presets highlighted, their first
    /// item shown. A failure to read an item leaves its rows empty, and is reported by the
    /// refresh that follows the box opening.
    pub fn library(runtime: &Runtime) -> Self {
        let kinds = library_kinds();
        let count = kinds.len();
        let mut library = Library {
            kinds,
            names: vec![Vec::new(); count],
            shown: vec![None; count],
            items: vec![Vec::new(); count],
        };
        let _ = library.load(runtime);
        Board::new(library)
    }

    pub fn refresh(&mut self, runtime: &Runtime) -> Result<(), String> {
        let loaded = self.content.load(runtime);
        self.rebuild();
        loaded
    }

    /// Show the item of `kind` named `name` once the items are re-read, the highlight on the
    /// row naming it.
    pub fn show(&mut self, kind: Kind, name: String) {
        if let Some(index) = self.content.kinds.iter().position(|k| k.key == kind) {
            self.content.shown[index] = Some(name);
            self.cursor = 0;
        }
    }
}

impl Library {
    /// Re-read every kind's items and the rows of the one each shows, the first failure to
    /// read one returned.
    fn load(&mut self, runtime: &Runtime) -> Result<(), String> {
        let config = runtime.config();
        let mut failure = None;
        for (index, kind) in self.kinds.iter().enumerate() {
            let names = config.item_names(kind.key);
            let shown = (self.shown[index].take())
                .filter(|name| names.contains(name))
                .or_else(|| names.first().cloned());
            self.items[index] = match &shown {
                None => Vec::new(),
                Some(name) => match runtime.library_item(kind.key, Some(name), None, None) {
                    Ok(item) => item_rows(kind.key, name, &item),
                    Err(error) => {
                        failure.get_or_insert(error.to_string());
                        Vec::new()
                    }
                },
            };
            self.names[index] = names;
            self.shown[index] = shown;
        }
        failure.map_or(Ok(()), Err)
    }

    /// The singular of `kind`'s items.
    fn singular(&self, kind: Kind) -> &'static str {
        (self.kinds.iter())
            .find(|k| k.key == kind)
            .map_or("item", |k| k.singular)
    }
}

/// The item `row` shows, when it is the row naming the item of its kind: its kind and name.
fn naming(row: &Row) -> Option<(Kind, String)> {
    let field = row.field.as_ref()?;
    match (&field.target, &field.value) {
        (Target::Shown(kind), Value::String(name)) => Some((*kind, name.clone())),
        _ => None,
    }
}

impl Content for Library {
    const NAME: &'static str = "library";

    fn categories(&self) -> Vec<&'static str> {
        self.kinds.iter().map(|kind| kind.label).collect()
    }

    fn offered(&self, _: usize) -> bool {
        true
    }

    fn rows(&self, index: usize) -> Vec<Row> {
        let kind = &self.kinds[index];
        let Some(name) = &self.shown[index] else {
            return vec![
                Row::heading(format!("No {}", kind.label.to_lowercase())),
                Row::heading(EMPTY).color(P.muted),
                Row::info(NEW_ITEM, "").kind(kind.key),
            ];
        };
        let options = (self.names[index].iter())
            .map(|name| (Value::String(name.clone()), name.clone()))
            .collect();
        let item = Row::field(
            kind.singular,
            name.clone(),
            Field {
                options,
                ..Field::new(
                    Target::Shown(kind.key),
                    Control::Enum,
                    Value::String(name.clone()),
                )
            },
        )
        .kind(kind.key);
        let mut rows = vec![item];
        rows.extend(self.items[index].iter().cloned());
        rows
    }

    fn status(&self, _: usize) -> Option<Line<'static>> {
        None
    }

    fn actions(&self, row: &Row) -> Vec<Act> {
        match (row.kind, &row.field) {
            (Some(kind), Some(_)) => {
                let mut acts = vec![Act::New];
                if kind == Kind::Character {
                    acts.push(Act::ImportCard);
                }
                acts.extend([Act::Rename, Act::Delete]);
                acts
            }
            (Some(_), None) => vec![Act::New],
            (None, Some(field)) => removals(field),
            (None, None) => Vec::new(),
        }
    }

    fn run(&self, row: &Row, act: Act) -> Option<Run> {
        let name = |ask, text| Some(Run::Ask(Mode::Name { ask, text }));
        match act {
            Act::New => name(Ask::New(self.singular(row.kind?)), String::new()),
            Act::ImportCard => name(Ask::Import, String::new()),
            Act::Rename => name(Ask::Rename, naming(row)?.1),
            Act::Delete => Some(Run::Ask(Mode::Delete)),
            Act::Remove(id) => Some(Run::Do(removal(row.field.as_ref()?, &id))),
            _ => None,
        }
    }

    fn named(&self, row: &Row, ask: Ask, text: String) -> Option<Action> {
        match ask {
            Ask::New(_) => Some(Action::NewItem(row.kind?, text)),
            Ask::Rename => {
                let (kind, name) = naming(row)?;
                Some(Action::RenamePreset(kind, name, text))
            }
            Ask::Import => Some(Action::ImportCard(text)),
            Ask::SaveAs => None,
        }
    }

    fn deletion(&self, row: &Row) -> Option<(String, Option<String>, Action)> {
        let (kind, name) = naming(row)?;
        let action = Action::DeletePreset(kind, name.clone());
        Some((DELETE_ITEM.to_owned(), Some(name), action))
    }
}

/// The rows of `item`, the item of `kind` named `name`.
fn item_rows(kind: Kind, name: &str, item: &LibraryItem) -> Vec<Row> {
    let target = |key: &str| Target::Item(kind, name.to_owned(), key.to_owned());
    let mut rows = Vec::new();
    match item {
        LibraryItem::Fields(item) => {
            for field in &item.fields {
                let mut value = field.value.value.clone();
                let shown = match field.control {
                    Control::TextArea => field::show(&value),
                    Control::TextList => {
                        let entry = field.entry_label.unwrap_or("Entry");
                        let entries: Vec<String> = (value.as_array().into_iter().flatten())
                            .enumerate()
                            .map(|(index, text)| {
                                format!(
                                    "{entry} {}: {}",
                                    index + 1,
                                    text.as_str().unwrap_or_default()
                                )
                            })
                            .collect();
                        if entries.is_empty() {
                            "None".to_owned()
                        } else {
                            entries.join("\n")
                        }
                    }
                    _ => field.value.display.clone(),
                };
                if field.control == Control::ContextRows {
                    value = (value.as_array().into_iter().flatten())
                        .map(|row| json!({"section": row["section"], "prefix": row["prefix"], "enabled": row["enabled"]}))
                        .collect();
                }
                let options = (field.options.iter())
                    .map(|option| (json!(option.value), option.label.to_owned()))
                    .collect();
                rows.push(Row::field(
                    field.label,
                    shown,
                    Field {
                        options,
                        ..Field::new(target(field.key), field.control, value)
                    },
                ));
            }
        }
        LibraryItem::Samplers(item) => {
            let fields = &item.fields.sampler_fields;
            for group in &item.fields.sampler_groups {
                rows.push(Row::heading(group.title));
                for field in fields
                    .iter()
                    .filter(|field| group.keys.contains(&field.key))
                {
                    let mut options: Vec<(Value, String)> = Vec::new();
                    if !field.options.is_empty() {
                        if field.nullable {
                            options.push((Value::Null, "Unset".to_owned()));
                        }
                        options.extend(field::named_options(field.options.iter().copied()));
                    }
                    let edit = Field {
                        integer: field.integer,
                        options,
                        ..Field::new(target(field.key), field.control, field.value.value.clone())
                    };
                    let mut row =
                        Row::field(field.label.clone(), field.value.display.clone(), edit);
                    if let Some(note) = limits(field.min, field.max, field.step) {
                        row = row.note(note);
                    }
                    rows.push(row);
                }
            }
        }
        LibraryItem::Connection(item) => {
            rows.push(Row::heading("Route"));
            let mut providers = vec![(Value::Null, "None".to_owned())];
            providers.extend(
                (item.connection_providers.iter())
                    .map(|option| (json!(option.value), option.name.to_owned())),
            );
            rows.push(Row::field(
                "Provider",
                item.connection_provider_label.unwrap_or("None"),
                Field {
                    options: providers,
                    ..Field::new(
                        target("provider"),
                        Control::Enum,
                        json!(item.connection_provider),
                    )
                },
            ));
            if let Some(label) = item.connection_protocol_label {
                let protocols = (item.connection_protocols.iter())
                    .map(|option| (json!(option.value), option.name.to_owned()))
                    .collect();
                rows.push(Row::field(
                    "Protocol",
                    label,
                    Field {
                        options: protocols,
                        ..Field::new(
                            target("protocol"),
                            Control::Enum,
                            json!(item.connection_protocol),
                        )
                    },
                ));
            }
            let fields = &item.fields.connection_fields;
            for group in &item.fields.connection_groups {
                rows.push(Row::heading(group.title));
                for field in fields
                    .iter()
                    .filter(|field| group.keys.contains(&field.key))
                {
                    let options = (field.options.iter())
                        .map(|option| (json!(option.value), option.name.to_owned()))
                        .collect();
                    let edit = Field {
                        integer: field.integer,
                        options,
                        ..Field::new(target(field.key), field.control, field.value.value.clone())
                    };
                    let shown = match field.control {
                        Control::ModelProviderPicker
                            if field.value.value.as_array().is_none_or(Vec::is_empty) =>
                        {
                            field::ANY_PROVIDER.to_owned()
                        }
                        _ => field.value.display.clone(),
                    };
                    let mut row = Row::field(field.label, shown, edit);
                    if let Some(note) = limits(field.min, field.max, field.step) {
                        row = row.note(note);
                    }
                    rows.push(row);
                }
            }
        }
    }
    rows
}
