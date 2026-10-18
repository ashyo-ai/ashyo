use std::borrow::Cow;

use ashyo::config::{Kind, LoreEntrySortBy, ProviderKey, join_keys};
use ashyo::runtime::{self, Runtime};
use ashyo::view::{
    Control, EntryAction, ItemValue, LibraryField, LibraryItem, LibraryKind, Number, library_kinds, lore_entry_fields,
    tristate_options,
};
use ratatui::text::Line;
use serde_json::{Value, json};

use super::app::Action;
use super::board::{
    Act, Ask, Board, Content, Reread, Run, account_actions, account_deletion, account_named, account_run, removal,
    removals,
};
use super::field::{self, Field, Row, Section, Target, limits, notes};
use super::files::Pick;
use super::search::Search;
use super::theme::P;

pub const DELETE_ITEM: &str = "Delete this item?";

pub const EMPTY: &str = "This collection is empty.";

pub const NEW_ITEM: &str = "New item";

const LORE_SORT_BY: &str = "lore_entry_sort_by";

const LORE_ASCENDING: &str = "lore_entry_sort_ascending";

pub struct Library {
    pub kinds: Vec<LibraryKind>,
    pub provider: Option<ProviderKey>,
    pub names: Vec<Vec<String>>,
    pub shown: Vec<Option<String>>,
    items: Vec<Vec<Section>>,
    entries: Vec<Value>,
    entry: Option<usize>,
    filter: Search,
    sort: (LoreEntrySortBy, bool),
}

impl Board {
    pub fn library(runtime: &Runtime) -> Self {
        let kinds = library_kinds();
        let count = kinds.len();
        let mut library = Library {
            kinds,
            provider: None,
            names: vec![Vec::new(); count],
            shown: vec![None; count],
            items: vec![Vec::new(); count],
            entries: Vec::new(),
            entry: None,
            filter: Search::default(),
            sort: (LoreEntrySortBy::BookOrder, true),
        };
        let _ = library.load(runtime);
        Board::new(library)
    }
}

impl Library {
    fn load(&mut self, runtime: &Runtime) -> runtime::Result<()> {
        let config = runtime.config();
        let mut failure = None;
        self.provider = None;
        self.entries = Vec::new();
        self.sort = (config.ui.lore_entry_sort_by, config.ui.lore_entry_sort_ascending);
        for (index, kind) in self.kinds.iter().enumerate() {
            let names = config.item_names(kind.key);
            let was = self.shown[index].take();
            let shown = was.clone().filter(|name| names.contains(name)).or_else(|| names.first().cloned());
            if kind.key == Kind::LoreBook && shown != was {
                self.filter.clear();
            }
            self.items[index] = match &shown {
                None => Vec::new(),
                Some(name) => match runtime.library_item(kind.key, Some(name), None, None) {
                    Ok(item) => {
                        match &item {
                            LibraryItem::Connection(item) => self.provider = item.connection_provider,
                            LibraryItem::Fields(item) if kind.key == Kind::LoreBook => {
                                let entries = item.fields.iter().find(|field| field.key == "entries");
                                let entries = entries.and_then(|field| field.value.value.as_array());
                                self.entries = entries.cloned().unwrap_or_default();
                            }
                            _ => {}
                        }
                        item_sections(kind.key, name, &item)
                    }
                    Err(error) => {
                        failure.get_or_insert(error);
                        Vec::new()
                    }
                },
            };
            self.names[index] = names;
            self.shown[index] = shown;
        }
        self.entry = self.entry.filter(|&index| index < self.entries.len());
        failure.map_or(Ok(()), Err)
    }

    fn singular(&self, kind: Kind) -> &'static str {
        (self.kinds.iter()).find(|k| k.key == kind).map_or("item", |k| k.singular)
    }

    fn lists_entries(&self, index: usize) -> bool {
        self.kinds[index].key == Kind::LoreBook && self.shown[index].is_some() && self.entry.is_none()
    }

    fn filtered(&self, mut sections: Vec<Section>) -> Vec<Section> {
        let needle = self.filter.text().to_lowercase();
        if needle.is_empty() {
            return sections;
        }
        let kept =
            |index: Option<usize>| index.is_none_or(|at| self.entries.get(at).is_some_and(|e| mentions(e, &needle)));
        for section in &mut sections {
            section.rows.retain(|row| row.entry.as_ref().is_none_or(|entry| kept(entry.index)));
            for entry in section.rows.iter_mut().filter_map(|row| row.entry.as_mut()) {
                entry.actions.retain(|action| !matches!(action, EntryAction::MoveUp | EntryAction::MoveDown));
            }
        }
        sections
    }
}

fn mentions(entry: &Value, needle: &str) -> bool {
    let text = |key: &str| entry[key].as_str().unwrap_or_default().to_lowercase();
    let keys = |key: &str| join_keys(entry[key].as_array().into_iter().flatten().filter_map(Value::as_str));
    let fields = [text("comment"), keys("keys").to_lowercase(), keys("secondary_keys").to_lowercase(), text("content")];
    fields.iter().any(|field| field.contains(needle))
}

fn naming(row: &Row) -> Option<(Kind, String)> {
    let field = row.field.as_ref()?;
    match (&field.target, &field.value) {
        (Target::Shown(kind), Value::String(name)) => Some((*kind, name.clone())),
        _ => None,
    }
}

impl Content for Library {
    fn name(&self, index: usize) -> Cow<'static, str> {
        if !self.lists_entries(index) {
            return Cow::Borrowed("Library");
        }
        let (by, ascending) = self.sort;
        let arrow = if ascending { '↑' } else { '↓' };
        Cow::Owned(format!("Library — {} {arrow}", <&str>::from(by)))
    }

    fn categories(&self) -> Vec<&'static str> {
        self.kinds.iter().map(|kind| kind.label).collect()
    }

    fn offered(&self, _: usize) -> bool {
        true
    }

    fn sections(&self, index: usize) -> Vec<Section> {
        let kind = &self.kinds[index];
        if kind.key == Kind::LoreBook
            && let (Some(name), Some(entry)) = (&self.shown[index], self.entry)
            && let Some(value) = self.entries.get(entry)
        {
            let characters = self.reveal(Kind::Character).map_or(&[][..], |at| &self.names[at]);
            return entry_sections(name, entry, value, characters);
        }
        let Some(name) = &self.shown[index] else {
            return vec![
                Section::top(vec![
                    Row::heading(format!("No {}", kind.label.to_lowercase())),
                    Row::heading(EMPTY).color(P.muted),
                ]),
                Section::top(vec![Row::info(NEW_ITEM, "").kind(kind.key)]),
            ];
        };
        let options = (self.names[index].iter()).map(|name| (Value::String(name.clone()), name.clone())).collect();
        let item = Row::field(
            kind.singular,
            name.clone(),
            Field::new(Target::Shown(kind.key), Control::Enum, Value::String(name.clone())).options(options),
        )
        .kind(kind.key);
        let rows = if kind.key == Kind::LoreBook {
            self.filtered(self.items[index].clone())
        } else {
            self.items[index].clone()
        };
        [vec![Section::top(vec![item])], rows].concat()
    }

    fn status(&self, _: usize) -> Option<Line<'static>> {
        None
    }

    fn actions(&self, row: &Row) -> Vec<Act> {
        match (row.kind, &row.field) {
            (Some(_), Some(_)) => vec![Act::New, Act::Import, Act::Export, Act::Rename, Act::Delete],
            (Some(_), None) => vec![Act::New, Act::Import],
            (None, Some(field)) => [account_actions(row), removals(field)].concat(),
            (None, None) => Vec::new(),
        }
    }

    fn run(&self, row: &Row, act: Act) -> Option<Run> {
        let name = |ask, text| Some(Run::Name(ask, text));
        match act {
            Act::New => name(Ask::New(self.singular(row.kind?)), String::new()),
            Act::Import => Some(Run::Do(Action::OpenFiles(Pick::Import))),
            Act::Export => {
                let (kind, name) = naming(row)?;
                Some(Run::Do(Action::OpenFiles(Pick::Export(kind, name))))
            }
            Act::Rename => name(Ask::Rename, naming(row)?.1),
            Act::Delete => Some(Run::Delete),
            Act::RenameAccount | Act::DeleteAccount => account_run(row, &act),
            Act::Remove(id) => Some(Run::Do(removal(row.field.as_ref()?, &id))),
            _ => None,
        }
    }

    fn named(&self, row: &Row, ask: Ask, text: String) -> Option<Action> {
        if let Some(action) = account_named(row, self.provider, ask, text.clone()) {
            return Some(action);
        }
        match ask {
            Ask::New(_) => Some(Action::NewItem(row.kind?, text)),
            Ask::Rename => {
                let (kind, name) = naming(row)?;
                Some(Action::RenamePreset(kind, name, text))
            }
            Ask::SaveAs | Ask::Account => None,
        }
    }

    fn deletion(&self, row: &Row) -> Option<(String, Option<String>, Action)> {
        let Some((kind, name)) = naming(row) else {
            return account_deletion(row, self.provider);
        };
        let action = Action::DeletePreset(kind, name.clone());
        Some((DELETE_ITEM.to_owned(), Some(name), action))
    }

    fn provider(&self) -> Option<ProviderKey> {
        self.provider
    }

    fn open(&mut self, index: usize) {
        self.entry = Some(index);
    }

    fn opened(&self) -> Option<usize> {
        self.entry
    }

    fn back(&mut self) -> Option<usize> {
        self.entry.take()
    }

    fn refresh(&mut self, runtime: &Runtime) -> Reread {
        match self.load(runtime) {
            Ok(()) => Reread::Cleanly,
            Err(error) => Reread::WithFailure(error),
        }
    }

    fn show(&mut self, kind: Kind, name: String) -> bool {
        let Some(index) = self.reveal(kind) else {
            return false;
        };
        if kind == Kind::LoreBook && self.shown[index].as_ref() != Some(&name) {
            self.filter.clear();
        }
        self.shown[index] = Some(name);
        self.entry = None;
        true
    }

    fn renamed(&mut self, kind: Kind, new_name: String) -> bool {
        let Some(index) = self.reveal(kind) else {
            return false;
        };
        self.shown[index] = Some(new_name);
        self.entry = None;
        true
    }

    fn reveal(&self, kind: Kind) -> Option<usize> {
        self.kinds.iter().position(|k| k.key == kind)
    }

    fn sort(&self, index: usize, reverse: bool) -> Option<Action> {
        if !self.lists_entries(index) {
            return None;
        }
        let (by, ascending) = self.sort;
        Some(match reverse {
            false => Action::Set(Target::Ui(LORE_SORT_BY), json!(by.next())),
            true => Action::Set(Target::Ui(LORE_ASCENDING), Value::Bool(!ascending)),
        })
    }

    fn filter(&self) -> Option<&Search> {
        Some(&self.filter)
    }

    fn filter_mut(&mut self) -> Option<&mut Search> {
        Some(&mut self.filter)
    }

    fn filters(&self, field: &Field) -> bool {
        matches!(&field.target, Target::Item(Kind::LoreBook, _, key) if key == "entries")
    }
}

fn number_field(field: Field, (min, max): (Option<Number>, Option<Number>)) -> (Field, Option<String>) {
    let step = Some(Number::Integer(1));
    (field.integer(true, min, max, step), limits(min, max, step))
}

fn field_rows(target: Target, field: &LibraryField<ItemValue>) -> Vec<Row> {
    let options = match (&field.value.choices, field.control) {
        (Some(choices), _) => choices.iter().map(|name| (Value::String(name.clone()), name.clone())).collect(),
        (None, Control::Tristate) => tristate_options().map(|(value, label)| (value, label.to_owned())).to_vec(),
        (None, _) => field::choices(&field.options),
    };
    let edit = Field::new(target, field.control, field.value.value.clone()).options(options);
    let (edit, limits) = match field.control {
        Control::Number => number_field(edit, (field.min, field.max)),
        _ => (edit, None),
    };
    let note = notes([field.description.map(str::to_owned), limits]);
    Row::field(field.label.clone(), field.value.display.clone(), edit).note_if(note).with_entries(&field.value.entries)
}

fn entry_sections(book: &str, index: usize, entry: &Value, characters: &[String]) -> Vec<Section> {
    let fields = lore_entry_fields(entry, characters);
    let rows = fields.iter().flat_map(|field| field_rows(Target::LoreEntry(book.to_owned(), index, field.key), field));
    vec![Section::new(format!("Entry {}", index + 1), rows.collect())]
}

fn item_sections(kind: Kind, name: &str, item: &LibraryItem) -> Vec<Section> {
    let target = |key: &str| Target::Item(kind, name.to_owned(), key.to_owned());
    let mut sections = Vec::new();
    match item {
        LibraryItem::Fields(item) => {
            let rows = item.fields.iter().flat_map(|field| field_rows(target(field.key), field));
            sections.push(Section::top(rows.collect()));
        }
        LibraryItem::Samplers(item) => {
            let fields = &item.fields.sampler_fields;
            for group in &item.fields.sampler_groups {
                let mut rows = Vec::new();
                for field in fields.iter().filter(|field| group.keys.contains(&field.key)) {
                    let edit = Field::new(target(field.key), field.control, field.value.value.clone())
                        .integer(field.integer, field.min, field.max, field.step)
                        .options(field::sampler_options(field));
                    let row = Row::field(field.label.clone(), field.value.display.clone(), edit);
                    rows.push(row.note_if(limits(field.min, field.max, field.step)));
                }
                sections.push(Section::new(group.title, rows));
            }
        }
        LibraryItem::Connection(item) => {
            let mut route = Vec::new();
            let mut providers = vec![(Value::Null, "None".to_owned())];
            providers.extend(field::choices(&item.connection_providers));
            let provider = Field::new(target("provider"), Control::Enum, json!(item.connection_provider));
            route.push(Row::field(
                "Provider",
                item.connection_provider_label.unwrap_or("None"),
                provider.options(providers),
            ));
            if let Some(label) = item.connection_protocol_label {
                let protocol = Field::new(target("protocol"), Control::Enum, json!(item.connection_protocol));
                let protocols = field::choices(&item.connection_protocols);
                route.push(Row::field("Protocol", label, protocol.options(protocols)));
            }
            sections.push(Section::new("Route", route));
            let fields = &item.fields.connection_fields;
            for group in &item.fields.connection_groups {
                let mut rows = Vec::new();
                for field in fields.iter().filter(|field| group.keys.contains(&field.key)) {
                    let edit = Field::new(target(field.key), field.control, field.value.value.clone())
                        .integer(field.integer, field.min, field.max, field.step)
                        .options(field::choices(&field.options));
                    let row = Row::field(field.label.clone(), field.value.display.clone(), edit);
                    rows.push(row.note_if(limits(field.min, field.max, field.step)));
                }
                sections.push(Section::new(group.title, rows));
            }
        }
    }
    sections
}
