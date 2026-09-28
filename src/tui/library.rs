
use ashyo::config::Kind;
use ashyo::runtime::Runtime;
use ashyo::view::{Control, LibraryItem, LibraryKind, library_kinds};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};
use serde_json::{Value, json};

use super::app::{Action, Command, Modal, Submit};
use super::field::{self, Field, Row, Target, limits, notes};
use super::theme::P;

/// The pane the arrows move in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Kinds,
    Items,
    Fields,
}

pub struct Library {
    pub kinds: Vec<LibraryKind>,
    pub kind: usize,
    pub names: Vec<String>,
    pub item: usize,
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub pane: Pane,
    /// Why the selected item could not be read.
    pub error: Option<String>,
    /// The item to select once the names are re-read.
    follow: Option<String>,
}

impl Library {
    pub fn new(runtime: &Runtime) -> Library {
        let mut library = Library {
            kinds: library_kinds(),
            kind: 0,
            names: Vec::new(),
            item: 0,
            rows: Vec::new(),
            cursor: 0,
            pane: Pane::Kinds,
            error: None,
            follow: None,
        };
        library.load(runtime);
        library
    }

    pub fn kind(&self) -> &LibraryKind {
        &self.kinds[self.kind]
    }

    pub fn name(&self) -> Option<&String> {
        self.names.get(self.item)
    }

    /// Select the item named `name` once the names are re-read.
    pub fn follow(&mut self, name: String) {
        self.follow = Some(name);
    }

    pub fn refresh(&mut self, runtime: &Runtime) -> Result<(), String> {
        self.load(runtime);
        match self.error.take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn load(&mut self, runtime: &Runtime) {
        let kind = self.kind().key;
        self.names = runtime.config().item_names(kind);
        if let Some(name) = self.follow.take() {
            self.item = self
                .names
                .iter()
                .position(|n| *n == name)
                .unwrap_or(self.item);
        }
        self.item = self.item.min(self.names.len().saturating_sub(1));
        self.rows = match self.name() {
            None => Vec::new(),
            Some(name) => match runtime.library_item(kind, Some(name), None, None) {
                Ok(item) => item_rows(kind, name, &item),
                Err(error) => {
                    self.error = Some(error.to_string());
                    Vec::new()
                }
            },
        };
        if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
            self.cursor = field::first(&self.rows);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Command {
        let kind = self.kind();
        let row = self
            .rows
            .get(self.cursor)
            .filter(|_| self.pane == Pane::Fields);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Command::Back,
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                self.pane = match self.pane {
                    Pane::Fields => Pane::Items,
                    _ => Pane::Kinds,
                };
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                self.pane = match self.pane {
                    Pane::Kinds => Pane::Items,
                    _ => Pane::Fields,
                };
            }
            KeyCode::Up | KeyCode::Char('k') => return self.step(false),
            KeyCode::Down | KeyCode::Char('j') => return self.step(true),
            KeyCode::Enter => match (self.pane, row) {
                (Pane::Fields, Some(row)) => {
                    if let Some(field) = &row.field {
                        return field::edit(&row.label, field);
                    }
                }
                (Pane::Kinds, _) => self.pane = Pane::Items,
                _ => self.pane = Pane::Fields,
            },
            KeyCode::Char('m') => {
                if let Some(field) = row.and_then(|row| row.field.as_ref()) {
                    return field::pick(field);
                }
            }
            KeyCode::Char('n') => {
                let title = format!("New {}", kind.singular.to_lowercase());
                return Command::Modal(Modal::prompt(title, "", Submit::NewItem(kind.key)));
            }
            KeyCode::Char('i') if kind.key == Kind::Character => {
                return Command::Modal(Modal::prompt(
                    "Import card: path to a .json or .png file",
                    "",
                    Submit::ImportCard,
                ));
            }
            KeyCode::Char('r') => {
                if let Some(name) = self.name() {
                    let submit = Submit::RenamePreset(kind.key, name.clone());
                    return Command::Modal(Modal::prompt("Rename", name.clone(), submit));
                }
            }
            KeyCode::Char('x') => {
                if let Some(name) = self.name() {
                    return Command::Modal(Modal::Confirm {
                        text: "Delete this item?".to_owned(),
                        detail: Some(name.clone()),
                        action: Action::DeletePreset(kind.key, name.clone()),
                    });
                }
            }
            _ => {}
        }
        Command::None
    }

    /// Move in the pane, re-reading what the move selects.
    fn step(&mut self, forward: bool) -> Command {
        let next = |index: usize, count: usize| {
            if forward {
                (index + 1).min(count.saturating_sub(1))
            } else {
                index.saturating_sub(1)
            }
        };
        match self.pane {
            Pane::Kinds => {
                self.kind = next(self.kind, self.kinds.len());
                self.item = 0;
                Command::Refresh
            }
            Pane::Items => {
                self.item = next(self.item, self.names.len());
                Command::Refresh
            }
            Pane::Fields => {
                self.cursor = field::step(&self.rows, self.cursor, forward);
                Command::None
            }
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let [kinds_area, items_area, preview_area] = Layout::horizontal([
            Constraint::Length(26),
            Constraint::Length(30),
            Constraint::Fill(1),
        ])
        .areas(area);
        let focused = |pane: Pane| {
            if self.pane == pane {
                Style::new().bold()
            } else {
                Style::new().fg(P.muted)
            }
        };
        let kinds: Vec<ListItem> = (self.kinds.iter())
            .map(|kind| ListItem::new(kind.label))
            .collect();
        frame.render_stateful_widget(
            List::new(kinds)
                .block(
                    Block::bordered()
                        .title("Library")
                        .border_style(focused(Pane::Kinds)),
                )
                .highlight_style(Style::new().reversed()),
            kinds_area,
            &mut ListState::default().with_selected(Some(self.kind)),
        );
        let kind = self.kind();
        let items_block = Block::bordered()
            .title(kind.label)
            .title_bottom(if kind.key == Kind::Character {
                " n New · i Import card "
            } else {
                " n New "
            })
            .border_style(focused(Pane::Items));
        if self.names.is_empty() {
            let text = Text::from(vec![
                Line::from(format!("No {}", kind.label.to_lowercase())).bold(),
                Line::from("This collection is empty."),
                Line::from("n New item").fg(P.muted),
            ]);
            frame.render_widget(Paragraph::new(text).block(items_block), items_area);
        } else {
            let names: Vec<ListItem> = self
                .names
                .iter()
                .map(|n| ListItem::new(n.as_str()))
                .collect();
            frame.render_stateful_widget(
                List::new(names)
                    .block(items_block)
                    .highlight_style(Style::new().reversed()),
                items_area,
                &mut ListState::default().with_selected(Some(self.item)),
            );
        }
        let preview = Block::bordered()
            .title(self.name().map_or("", String::as_str))
            .title_bottom(" Enter edit · r Rename · x Delete ")
            .border_style(focused(Pane::Fields));
        let cursor = (self.pane == Pane::Fields).then_some(self.cursor);
        field::render_rows(frame, preview_area, &self.rows, cursor, preview);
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
                    let (shown, hint) = match field.control {
                        Control::ModelPicker => (
                            field.value.display.clone(),
                            Some("m Select model".to_owned()),
                        ),
                        Control::ModelProviderPicker => {
                            let empty = field.value.value.as_array().is_none_or(Vec::is_empty);
                            let shown = if empty {
                                field::ANY_PROVIDER.to_owned()
                            } else {
                                field.value.display.clone()
                            };
                            (shown, Some(field::MODEL_PROVIDER_HINT.to_owned()))
                        }
                        _ => (field.value.display.clone(), None),
                    };
                    let mut row = Row::field(field.label, shown, edit);
                    if let Some(note) = notes([limits(field.min, field.max, field.step), hint]) {
                        row = row.note(note);
                    }
                    rows.push(row);
                }
            }
        }
    }
    rows
}
