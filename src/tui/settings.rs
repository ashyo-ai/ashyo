
use ashyo::chat::Setting;
use ashyo::config::{ColorScheme, Kind};
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime::Runtime;
use ashyo::transport::Status;
use ashyo::view::{
    ChatSettings, Control, Direction, LibraryField, SamplerChatValue, SamplerField, TransportView,
    appearance_fields,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use serde_json::{Map, Value, json};

use super::app::{Action, Command, Report};
use super::completion::{CURRENT_MODEL, MODEL_ROWS, NO_MODELS};
use super::editor::Editor;
use super::field::{self, Field, Row, Target, limits, notes, show, truncate};
use super::format::{self, fitting, width, wrap_words};
use super::scroll::{follow_row, nearest_row, scrollbar};
use super::theme::{P, band, bold, fg};

const DESCRIPTION_ROWS: u16 = 2;

/// The window's rows neither list takes: the rule over the description rows, and those.
const CHROME: u16 = 1 + DESCRIPTION_ROWS;

/// The chevron before the chosen row, and the columns it takes on every row.
const MARKER: &str = "❯ ";
const MARKER_WIDTH: u16 = 2;

/// The columns a list keeps besides its text: the marker's, the blank before the bar, the bar's.
const LIST_CHROME: u16 = MARKER_WIDTH + 2;

pub const NOTHING_TO_ADD: &str = "Nothing left to add.";

pub const NAME_REQUIRED: &str = "Name is required.";

/// The appearance preference whose list previews each scheme as its highlight moves.
const COLOR_SCHEME: &str = "color_scheme";

/// The categories, in the order they are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Appearance,
    Connection,
    Samplers,
    Prompt,
    Participants,
}

pub const CATEGORIES: [Category; 5] = [
    Category::Appearance,
    Category::Connection,
    Category::Samplers,
    Category::Prompt,
    Category::Participants,
];

impl Category {
    pub fn name(self) -> &'static str {
        match self {
            Category::Appearance => "Appearance",
            Category::Connection => "Connection",
            Category::Samplers => "Samplers",
            Category::Prompt => "Prompt",
            Category::Participants => "Participants",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Save,
    SaveAs,
    Rename,
    Delete,
    ResetAll,
    Neutralize,
    Test,
    Reset,
    /// Take the model provider with this id out of the list.
    Remove(String),
}

impl Act {
    pub fn label(&self) -> String {
        match self {
            Act::Save => "Save".to_owned(),
            Act::SaveAs => "Save as".to_owned(),
            Act::Rename => "Rename".to_owned(),
            Act::Delete => "Delete".to_owned(),
            Act::ResetAll => "Reset all".to_owned(),
            Act::Neutralize => "Neutralize".to_owned(),
            Act::Test => "Test connection".to_owned(),
            Act::Reset => "Reset".to_owned(),
            Act::Remove(id) => format!("Remove {id}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Discard,
    SaveThen,
    Cancel,
}

impl Answer {
    fn label(self) -> &'static str {
        match self {
            Answer::Discard => "Discard and switch",
            Answer::SaveThen => "Save then switch",
            Answer::Cancel => "Cancel",
        }
    }
}

/// What a list in place of the rows chooses from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choosing {
    /// A value's options.
    Options,
    /// The connection's models, narrowed by what is typed, as the model picker lists them.
    Models,
    /// The model providers not yet listed.
    Providers,
}

/// A row of a list in place of the rows: the value choosing it sets, what it shows, the muted
/// words beside that, and the muted words at its end.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub value: Value,
    pub label: String,
    pub description: String,
    pub tail: String,
}

/// A list in place of the rows: the field it sets, its choices, what was typed, the highlighted
/// row of those shown, and the first in the window.
#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub field: Field,
    pub choosing: Choosing,
    pub choices: Vec<Choice>,
    pub text: String,
    pub cursor: usize,
    pub offset: usize,
}

impl List {
    /// The options of `field`, the highlight on its value.
    fn options(field: Field) -> List {
        let choices = (field.options.iter())
            .map(|(value, label)| Choice {
                value: value.clone(),
                label: label.clone(),
                description: String::new(),
                tail: String::new(),
            })
            .collect();
        let cursor = (field.options.iter())
            .position(|(value, _)| *value == field.value)
            .unwrap_or(0);
        List {
            field,
            choosing: Choosing::Options,
            choices,
            text: String::new(),
            cursor,
            offset: 0,
        }
    }

    /// `models` for the model `field`: each its name, marked when it is the field's, its id, and
    /// its context length when known; the highlight on the field's.
    fn models(field: Field, models: Vec<Model>) -> List {
        let current = field.value.as_str().unwrap_or_default().to_owned();
        let choices: Vec<Choice> = (models.into_iter())
            .map(|model| {
                let mark = if model.id == current {
                    CURRENT_MODEL
                } else {
                    ""
                };
                Choice {
                    label: format!("{}{mark}", model.name),
                    tail: (model.context_length)
                        .map(|length| format!("{length} context"))
                        .unwrap_or_default(),
                    value: Value::String(model.id.clone()),
                    description: model.id,
                }
            })
            .collect();
        let cursor = (choices.iter().take(MODEL_ROWS))
            .position(|choice| choice.value == Value::String(current.clone()))
            .unwrap_or(0);
        List {
            field,
            choosing: Choosing::Models,
            choices,
            text: String::new(),
            cursor,
            offset: 0,
        }
    }

    fn providers(field: Field, providers: Vec<ModelProvider>) -> List {
        let listed: Vec<Value> = field.value.as_array().cloned().unwrap_or_default();
        let choices = (providers.into_iter())
            .filter(|provider| !listed.contains(&Value::from(provider.id.as_str())))
            .map(|provider| {
                let mut list = listed.clone();
                list.push(Value::from(provider.id.as_str()));
                let description = if provider.id == provider.name {
                    String::new()
                } else {
                    provider.id
                };
                Choice {
                    value: Value::Array(list),
                    label: provider.name,
                    description,
                    tail: String::new(),
                }
            })
            .collect();
        List {
            field,
            choosing: Choosing::Providers,
            choices,
            text: String::new(),
            cursor: 0,
            offset: 0,
        }
    }

    pub fn shown(&self) -> Vec<&Choice> {
        if self.choosing != Choosing::Models {
            return self.choices.iter().collect();
        }
        let text = self.text.trim().to_lowercase();
        (self.choices.iter())
            .filter(|choice| {
                choice.label.to_lowercase().contains(&text)
                    || choice.description.to_lowercase().contains(&text)
            })
            .take(MODEL_ROWS)
            .collect()
    }

    /// Whether it lists the color schemes, each previewed as the highlight moves.
    fn previews(&self) -> bool {
        self.field.target == Target::Ui(COLOR_SCHEME)
    }

    /// The list's lines at `columns` wide, and the highlighted one's; with no choice, why not.
    fn lines(&self, columns: usize) -> (Vec<Line<'static>>, Option<usize>) {
        let shown = self.shown();
        if shown.is_empty() {
            let why = match self.choosing {
                Choosing::Providers => NOTHING_TO_ADD,
                _ => NO_MODELS,
            };
            return (vec![Line::styled(why, fg(P.muted))], None);
        }
        let lines = shown
            .iter()
            .map(|choice| {
                let tail = width(&choice.tail);
                let room = columns.saturating_sub(if tail > 0 { tail + 2 } else { 0 });
                let label = format::truncate(&choice.label, room);
                let mut taken = width(&label);
                let mut spans = vec![Span::raw(label)];
                if !choice.description.is_empty() && room > taken + 2 {
                    let description = format::truncate(&choice.description, room - taken - 2);
                    taken += 2 + width(&description);
                    spans.push(Span::raw("  "));
                    spans.push(Span::styled(description, fg(P.muted)));
                }
                if tail > 0 && columns >= taken + tail {
                    spans.push(Span::raw(" ".repeat(columns - taken - tail)));
                    spans.push(Span::styled(choice.tail.clone(), fg(P.muted)));
                }
                Line::from(spans)
            })
            .collect();
        (lines, Some(self.cursor))
    }
}

/// What the box is doing.
#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    /// Listing the rows.
    Rows,
    /// Showing the highlighted row's action at this index of its actions in the title row.
    Act(usize),
    /// Asking in the title row for the name to save the selection as, or rename it to.
    Name { rename: bool, text: String },
    /// Asking in the title row whether to delete the selected item.
    Delete,
    /// Asking in the title row what to do with the unsaved changes of the item of `kind` before
    /// switching to the one named `name`, or none: the answer at this index of the answers.
    Switch {
        kind: Kind,
        name: Option<String>,
        answer: usize,
    },
    /// Listing what the highlighted row's value is chosen from in place of the rows.
    List(List),
    /// Editing the highlighted row's value in the row.
    Edit(Editor),
}

pub struct Settings {
    /// The open chat whose settings the box edits; none edits the chat defaults.
    pub chat_id: Option<String>,
    pub settings: ChatSettings,
    /// The persona's and the character's description as the chat, or the defaults, read it.
    pub descriptions: [Setting; 2],
    pub transport: TransportView,
    /// Each appearance preference's value.
    pub ui: Map<String, Value>,
    /// The highlighted category, and the first in its window.
    pub category: usize,
    pub category_offset: usize,
    /// Whether the rows have the focus rather than the categories.
    pub on_rows: bool,
    pub rows: Vec<Row>,
    /// The highlighted row, and the first line of the rows' window.
    pub cursor: usize,
    pub offset: usize,
    /// Whether the next draw brings the focused list's highlight into its window.
    follow: bool,
    /// Whether the last connection test passed since the settings last changed.
    pub connected: bool,
    pub mode: Mode,
}

/// What the box reads: the settings, the persona's and the character's description, and the
/// appearance preferences.
type Read = (ChatSettings, [Setting; 2], Map<String, Value>);

/// What the box reads of the chat with `chat_id`, or of the chat defaults with none.
fn read(runtime: &Runtime, chat_id: Option<&str>) -> Result<Read, String> {
    let config = runtime.config();
    let settings = match chat_id {
        Some(id) => runtime.chat_settings(id),
        None => runtime.default_settings(),
    }
    .map_err(|e| e.to_string())?;
    let description = |kind: Kind| -> Result<Setting, String> {
        match chat_id {
            Some(id) => runtime
                .with_chat(id, |chat| chat.setting(&config, kind, "description"))
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string()),
            None => (config.defaults)
                .setting(&config, kind, "description")
                .map_err(|e| e.to_string()),
        }
    };
    let descriptions = [description(Kind::Persona)?, description(Kind::Character)?];
    Ok((settings, descriptions, config.ui.values()))
}

/// The rows the lists take in a window of `height` rows.
fn body(height: usize) -> usize {
    height.saturating_sub(usize::from(CHROME)).max(1)
}

fn status_line(changes: usize) -> Line<'static> {
    match changes {
        0 => Line::styled("No unsaved changes.", fg(P.muted)),
        1 => Line::styled("1 unsaved change.", fg(P.warning)),
        n => Line::styled(format!("{n} unsaved changes."), fg(P.warning)),
    }
}

fn row_name(row: &Row) -> String {
    let marker = if row.overridden { "* " } else { "  " };
    format!("{marker}{}", row.label)
}

fn row_line(row: &Row, columns: usize) -> Line<'static> {
    let Some(value) = &row.value else {
        return Line::styled(format::truncate(&row.label, columns), bold(P.text));
    };
    let name = row_name(row);
    let name_width = width(&name);
    let value = value.lines().collect::<Vec<_>>().join(" ");
    if name_width + 2 >= columns || value.is_empty() {
        return Line::raw(format::truncate(&name, columns));
    }
    let value = format::truncate(&value, columns - name_width - 1);
    let gap = columns - name_width - width(&value);
    let style = row.color.map_or_else(Default::default, fg);
    Line::from(vec![
        Span::raw(name),
        Span::raw(" ".repeat(gap)),
        Span::styled(value, style),
    ])
}

fn draw_list(
    buffer: &mut Buffer,
    area: Rect,
    lines: &[Line],
    offset: usize,
    cursor: Option<usize>,
    banded: bool,
) {
    let visible = usize::from(area.height);
    let text = area.width.saturating_sub(LIST_CHROME);
    for (i, line) in lines.iter().enumerate().skip(offset).take(visible) {
        let y = area.y + (i - offset) as u16;
        if cursor == Some(i) {
            if banded {
                let row = Rect::new(area.x, y, area.width.saturating_sub(1), 1);
                buffer.set_style(row, band());
            }
            let marker = Line::styled(MARKER, bold(P.accent));
            buffer.set_line(area.x, y, &marker, MARKER_WIDTH);
        }
        buffer.set_line(area.x + MARKER_WIDTH, y, line, text);
    }
    scrollbar(buffer, area, offset, lines.len());
}

impl Settings {
    /// The settings of the chat with `chat_id`, or of the chat defaults with none, as the box
    /// opens on them: Appearance highlighted, its first row too, the categories focused.
    pub fn new(runtime: &Runtime, chat_id: Option<String>) -> Result<Settings, String> {
        let (settings, descriptions, ui) = read(runtime, chat_id.as_deref())?;
        let mut this = Settings {
            chat_id,
            settings,
            descriptions,
            transport: runtime.transport_view(),
            ui,
            category: 0,
            category_offset: 0,
            on_rows: false,
            rows: Vec::new(),
            cursor: 0,
            offset: 0,
            follow: true,
            connected: false,
            mode: Mode::Rows,
        };
        this.rebuild();
        this.cursor = this.first();
        Ok(this)
    }

    pub fn refresh(&mut self, runtime: &Runtime) -> Result<(), String> {
        let (settings, descriptions, ui) = read(runtime, self.chat_id.as_deref())?;
        if settings != self.settings {
            self.connected = false;
        }
        self.settings = settings;
        self.descriptions = descriptions;
        self.ui = ui;
        self.transport = runtime.transport_view();
        if !self.offered(self.category) {
            self.category = 1;
            self.cursor = 0;
            self.offset = 0;
        }
        self.rebuild();
        Ok(())
    }

    /// Re-read the transport status, which changes on its own.
    pub fn tick(&mut self, runtime: &Runtime) {
        let transport = runtime.transport_view();
        if transport != self.transport {
            self.transport = transport;
            self.rebuild();
        }
    }

    /// The highlighted category.
    pub fn category(&self) -> Category {
        CATEGORIES[self.category]
    }

    fn offered(&self, index: usize) -> bool {
        CATEGORIES[index] != Category::Samplers || self.settings.connection_protocol.is_some()
    }

    fn rebuild(&mut self) {
        self.rows = match self.category() {
            Category::Appearance => self.appearance_rows(),
            Category::Connection => self.connection_rows(),
            Category::Samplers => self.sampler_rows(),
            Category::Prompt => self.prompt_rows(),
            Category::Participants => self.participant_rows(),
        };
        if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
            let last = self.rows.len().saturating_sub(1);
            self.cursor = field::step(&self.rows, self.cursor.min(last), false);
            if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
                self.cursor = self.first();
            }
        }
    }

    /// The first row that is not a heading.
    fn first(&self) -> usize {
        field::first(&self.rows)
    }

    /// The highlighted row.
    pub fn current(&self) -> Option<&Row> {
        self.rows.get(self.cursor).filter(|row| !row.is_heading())
    }

    /// How many values the highlighted chat category's selections differ by, as its status row
    /// counts them; none for Appearance.
    pub fn status(&self) -> Option<usize> {
        let s = &self.settings;
        Some(match self.category() {
            Category::Appearance => return None,
            Category::Connection => self.changes(Kind::Connection),
            Category::Samplers => {
                (s.connection_protocol).map_or(0, |protocol| self.changes(Kind::samplers(protocol)))
            }
            Category::Prompt => self.changes(Kind::SystemPrompt),
            Category::Participants => self.changes(Kind::Persona) + self.changes(Kind::Character),
        })
    }

    /// The Appearance rows: each preference its label and its value, described.
    fn appearance_rows(&self) -> Vec<Row> {
        (appearance_fields().iter())
            .map(|spec| {
                let value = self.ui.get(spec.key).cloned().unwrap_or(Value::Null);
                let options: Vec<(Value, String)> = (spec.options.iter())
                    .map(|option| (json!(option.value), option.label.to_owned()))
                    .collect();
                let shown = (options.iter())
                    .find(|(option, _)| *option == value)
                    .map_or_else(|| show(&value), |(_, label)| label.clone());
                let edit = Field {
                    options,
                    ..Field::new(Target::Ui(spec.key), spec.control, value)
                };
                Row::field(spec.label, shown, edit).note(spec.description)
            })
            .collect()
    }

    pub fn actions(&self) -> Vec<Act> {
        let Some(row) = self.current() else {
            return Vec::new();
        };
        let Some(field) = &row.field else {
            return Vec::new();
        };
        match &field.target {
            Target::Select(kind) => self.preset_actions(*kind),
            Target::Ui(_) | Target::Item(..) | Target::HiddenGroup(_) | Target::GlobalBans => {
                Vec::new()
            }
            _ => {
                let mut acts = Vec::new();
                if row.overridden {
                    acts.push(Act::Reset);
                }
                if field.control == Control::ModelProviderPicker {
                    let listed = field.value.as_array().into_iter().flatten();
                    let ids = listed.filter_map(Value::as_str);
                    acts.extend(ids.map(|id| Act::Remove(id.to_owned())));
                }
                acts
            }
        }
    }

    fn preset_actions(&self, kind: Kind) -> Vec<Act> {
        let selected = self.selected(kind);
        let templates = matches!(kind, Kind::ContextTemplate | Kind::InstructTemplate);
        let mut acts = Vec::new();
        if !templates && selected.is_some() && self.dirty(kind) {
            acts.push(Act::Save);
        }
        acts.push(Act::SaveAs);
        if selected.is_some() {
            acts.push(Act::Rename);
        }
        let default = matches!(kind, Kind::Persona | Kind::Character)
            && selected.as_deref() == kind.default_name();
        if selected.is_some() && !default {
            acts.push(Act::Delete);
        }
        match kind {
            Kind::ChatCompletions | Kind::TextCompletions => {
                if self.dirty(kind) {
                    acts.push(Act::ResetAll);
                }
                if !self.settings.samplers.sampler_fields.is_empty() {
                    acts.push(Act::Neutralize);
                }
            }
            Kind::Connection => acts.push(Act::Test),
            _ => {}
        }
        acts
    }

    /// The kind whose selection the highlighted row chooses.
    fn selecting(&self) -> Option<Kind> {
        match self.current()?.field.as_ref()?.target {
            Target::Select(kind) => Some(kind),
            _ => None,
        }
    }

    fn delete_question(&self, kind: Kind) -> (String, Option<String>) {
        let name = self.selected(kind).unwrap_or_default();
        let noun = match kind {
            Kind::Persona => Some("persona"),
            Kind::Character => Some("character"),
            _ => None,
        };
        match (noun, kind.default_name()) {
            (Some(noun), Some(default)) => (
                format!("Delete {name}?"),
                Some(format!("Chats using this {noun} will switch to {default}.")),
            ),
            _ => ("Delete preset?".to_owned(), None),
        }
    }

    fn savable(&self, kind: Kind) -> bool {
        kind == Kind::Connection || self.selected(kind).is_some()
    }

    /// The answers switching the selection of `kind` with unsaved changes offers.
    fn answers(&self, kind: Kind) -> Vec<Answer> {
        if self.savable(kind) {
            vec![Answer::Discard, Answer::SaveThen, Answer::Cancel]
        } else {
            vec![Answer::Discard, Answer::Cancel]
        }
    }

    /// Ask what to do with the unsaved changes of `kind` before switching to `name`.
    pub fn ask_switch(&mut self, kind: Kind, name: Option<String>) {
        self.mode = Mode::Switch {
            kind,
            name,
            answer: 0,
        };
    }

    /// List `models` for the highlighted model row in place of the rows.
    pub fn list_models(&mut self, models: Vec<Model>) {
        if let Some(field) = self.current().and_then(|row| row.field.clone()) {
            self.mode = Mode::List(List::models(field, models));
            self.follow = true;
        }
    }

    /// List the providers of `providers` the highlighted model-providers row does not list in
    /// place of the rows.
    pub fn list_providers(&mut self, providers: Vec<ModelProvider>) {
        if let Some(field) = self.current().and_then(|row| row.field.clone()) {
            self.mode = Mode::List(List::providers(field, providers));
            self.follow = true;
        }
    }

    /// The color scheme the Theme colors list highlights while it is up, which the screen is to
    /// be drawn in until the list closes: the hook [Color schemes] fills, painting nothing yet.
    pub fn previewed_scheme(&self) -> Option<ColorScheme> {
        let Mode::List(list) = &self.mode else {
            return None;
        };
        if !list.previews() {
            return None;
        }
        let choice = list.shown().into_iter().nth(list.cursor)?;
        serde_json::from_value(choice.value.clone()).ok()
    }

    /// Whether typing goes to the box as text: to the row's field, the name asked for, or the
    /// models' filter.
    pub fn takes_text(&self) -> bool {
        match &self.mode {
            Mode::Edit(_) | Mode::Name { .. } => true,
            Mode::List(list) => list.choosing == Choosing::Models,
            _ => false,
        }
    }

    /// Put `text` where typing goes: in the row's field, or on one line in the name asked for
    /// or the models' filter.
    pub fn paste(&mut self, text: &str) {
        let line = text.replace(['\r', '\n'], " ");
        match &mut self.mode {
            Mode::Edit(editor) => editor.insert_str(text),
            Mode::Name { text, .. } => text.push_str(&line),
            Mode::List(list) if list.choosing == Choosing::Models => {
                list.text.push_str(&line);
                list.cursor = 0;
                list.offset = 0;
            }
            _ => {}
        }
    }

    /// A key, with a window of `height` rows. The box owns every key; what it asks owns every key
    /// while it asks.
    pub fn handle_key(&mut self, key: KeyEvent, height: usize) -> Command {
        let visible = body(height);
        match std::mem::replace(&mut self.mode, Mode::Rows) {
            Mode::Rows => self.rows_key(key, visible),
            Mode::Act(at) => self.act_key(key, at),
            Mode::Name { rename, text } => self.name_key(key, rename, text),
            Mode::Delete => self.delete_key(key),
            Mode::Switch { kind, name, answer } => self.switch_key(key, kind, name, answer),
            Mode::List(list) => self.list_key(key, list, visible),
            Mode::Edit(editor) => self.edit_key(key, editor),
        }
    }

    /// A key while the rows are listed: Esc closes; ← and → move the focus between the lists,
    /// ↑ and ↓ the highlight within the focused one; the pages move its window, leaving its
    /// highlight; Enter changes the highlighted row and Tab shows what it offers.
    fn rows_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        match key.code {
            KeyCode::Esc => return Command::Back,
            KeyCode::Left => self.on_rows = false,
            KeyCode::Right => self.on_rows = true,
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.page(-(visible as isize)),
            KeyCode::PageDown => self.page(visible as isize),
            KeyCode::Enter if self.on_rows => return self.change(),
            KeyCode::Tab
                if self.on_rows && key.modifiers.is_empty() && !self.actions().is_empty() =>
            {
                self.mode = Mode::Act(0);
            }
            _ => {}
        }
        Command::None
    }

    /// Move the focused list's highlight by `delta` onto a row it can take, stopping at either
    /// end; a new category shows its rows from the first.
    fn step(&mut self, delta: isize) {
        self.follow = true;
        if self.on_rows {
            let rows = &self.rows;
            let target = self.cursor.saturating_add_signed(delta);
            let next = nearest_row(target, delta, rows.len(), |i| !rows[i].is_heading());
            if !rows.get(next).is_none_or(Row::is_heading) {
                self.cursor = next;
            }
            return;
        }
        let target = self.category.saturating_add_signed(delta);
        let next = nearest_row(target, delta, CATEGORIES.len(), |i| self.offered(i));
        if next != self.category && self.offered(next) {
            self.category = next;
            self.cursor = 0;
            self.offset = 0;
            self.rebuild();
            self.cursor = self.first();
        }
    }

    fn page(&mut self, rows: isize) {
        let offset = match &mut self.mode {
            Mode::List(list) => &mut list.offset,
            _ if self.on_rows => &mut self.offset,
            _ => &mut self.category_offset,
        };
        *offset = offset.saturating_add_signed(rows);
    }

    /// The wheel at `x`, `y` in the box's `window`: the list under the pointer scrolls by
    /// `rows`, its highlight left where it is; nothing under the lists.
    pub fn wheel(&mut self, x: u16, y: u16, rows: isize, window: Rect) {
        let lists = body(usize::from(window.height)) as u16;
        if !(window.y..window.y + lists).contains(&y) {
            return;
        }
        let categories = x < window.x + self.category_width(window.width);
        let offset = match &mut self.mode {
            _ if categories => &mut self.category_offset,
            Mode::List(list) => &mut list.offset,
            _ => &mut self.offset,
        };
        *offset = offset.saturating_add_signed(rows);
    }

    /// Enter on the highlighted row: a boolean flips; a model lists the connection's models, a
    /// model-provider list the providers it does not list; a value with options lists them in
    /// place of the rows; anything else is typed in the row.
    fn change(&mut self) -> Command {
        let Some(field) = self.current().and_then(|row| row.field.clone()) else {
            return Command::None;
        };
        match field.control {
            Control::Boolean => {
                let flipped = !field.value.as_bool().unwrap_or(false);
                Command::Do(Action::Set(field.target, Value::Bool(flipped)))
            }
            Control::ModelPicker => Command::Do(Action::PickModel(field.target)),
            Control::ModelProviderPicker => Command::Do(Action::PickModelProvider(field)),
            _ if field.picks() => {
                self.mode = Mode::List(List::options(field));
                self.follow = true;
                Command::None
            }
            _ => {
                self.mode = Mode::Edit(Editor::new(field.text()));
                self.follow = true;
                Command::None
            }
        }
    }

    /// A key while the title row shows the action at `at`: Tab shows the next, Enter runs it,
    /// Esc backs out; every other key is ignored.
    fn act_key(&mut self, key: KeyEvent, at: usize) -> Command {
        let acts = self.actions();
        if acts.is_empty() {
            return Command::None;
        }
        let at = at % acts.len();
        match key.code {
            KeyCode::Tab if key.modifiers.is_empty() => {
                self.mode = Mode::Act((at + 1) % acts.len())
            }
            KeyCode::Enter if key.modifiers.is_empty() => return self.run(acts[at].clone()),
            KeyCode::Esc => {}
            _ => self.mode = Mode::Act(at),
        }
        Command::None
    }

    /// Run `act` on the highlighted row.
    fn run(&mut self, act: Act) -> Command {
        let Some(field) = self.current().and_then(|row| row.field.clone()) else {
            return Command::None;
        };
        let kind = self.selecting();
        let action = match (act, kind) {
            (Act::Save, Some(kind)) => Action::SavePreset(kind),
            (Act::SaveAs, Some(_)) => {
                self.mode = Mode::Name {
                    rename: false,
                    text: "Untitled".to_owned(),
                };
                return Command::None;
            }
            (Act::Rename, Some(kind)) => {
                self.mode = Mode::Name {
                    rename: true,
                    text: self.selected(kind).unwrap_or_default(),
                };
                return Command::None;
            }
            (Act::Delete, Some(_)) => {
                self.mode = Mode::Delete;
                return Command::None;
            }
            (Act::ResetAll, _) => Action::ResetSamplers,
            (Act::Neutralize, _) => Action::Neutralize,
            (Act::Test, _) => Action::TestConnection,
            (Act::Reset, _) => Action::Reset(field.target),
            (Act::Remove(id), _) => {
                let mut listed = field.value.as_array().cloned().unwrap_or_default();
                listed.retain(|value| value.as_str() != Some(&id));
                Action::Set(field.target, Value::Array(listed))
            }
            _ => return Command::None,
        };
        Command::Do(action)
    }

    fn name_key(&mut self, key: KeyEvent, rename: bool, mut text: String) -> Command {
        let Some(kind) = self.selecting() else {
            return Command::None;
        };
        match key.code {
            KeyCode::Esc => return Command::None,
            KeyCode::Enter => {
                let name = text.trim().to_owned();
                self.mode = Mode::Name { rename, text };
                if name.is_empty() {
                    let refusal = Report::Failure(NAME_REQUIRED.to_owned());
                    return Command::Do(Action::Report(refusal));
                }
                return Command::Do(match self.selected(kind) {
                    Some(old) if rename => Action::RenamePreset(kind, old, name),
                    _ => Action::SavePresetAs(kind, name),
                });
            }
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => text.push(c),
            _ => {}
        }
        self.mode = Mode::Name { rename, text };
        Command::None
    }

    /// A key while the title row asks whether to delete the selected item: `y` deletes it, `n`
    /// and Esc keep it.
    fn delete_key(&mut self, key: KeyEvent) -> Command {
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Char('y') if plain => {
                let kind = self.selecting();
                if let Some((kind, name)) = kind.and_then(|kind| Some((kind, self.selected(kind)?)))
                {
                    return Command::Do(Action::DeletePreset(kind, name));
                }
            }
            KeyCode::Char('n') if plain => {}
            KeyCode::Esc => {}
            _ => self.mode = Mode::Delete,
        }
        Command::None
    }

    /// A key while the title row asks what to do with the unsaved changes: Tab shows the next
    /// answer, Enter gives the one shown, Esc cancels.
    fn switch_key(
        &mut self,
        key: KeyEvent,
        kind: Kind,
        name: Option<String>,
        answer: usize,
    ) -> Command {
        let answers = self.answers(kind);
        let answer = answer % answers.len();
        match key.code {
            KeyCode::Tab if key.modifiers.is_empty() => {
                let answer = (answer + 1) % answers.len();
                self.mode = Mode::Switch { kind, name, answer };
            }
            KeyCode::Enter if key.modifiers.is_empty() => match answers[answer] {
                Answer::Discard => return Command::Do(Action::Select(kind, name, true)),
                Answer::SaveThen => return Command::Do(Action::SaveThenSelect(kind, name)),
                Answer::Cancel => {}
            },
            KeyCode::Esc => {}
            _ => self.mode = Mode::Switch { kind, name, answer },
        }
        Command::None
    }

    /// A key while a list is up in place of the rows: ↑ and ↓ move the highlight, the pages the
    /// window; Enter chooses the highlighted row, and Esc returns to the rows, the models' filter
    /// cleared first; typing narrows the models, Backspace widening.
    fn list_key(&mut self, key: KeyEvent, mut list: List, visible: usize) -> Command {
        let shown = list.shown().len();
        let narrows = list.choosing == Choosing::Models;
        match key.code {
            KeyCode::Up => list.cursor = list.cursor.saturating_sub(1),
            KeyCode::Down => list.cursor = (list.cursor + 1).min(shown.saturating_sub(1)),
            KeyCode::PageUp => list.offset = list.offset.saturating_sub(visible),
            KeyCode::PageDown => list.offset += visible,
            KeyCode::Enter => {
                let Some(choice) = list
                    .shown()
                    .get(list.cursor)
                    .map(|choice| choice.value.clone())
                else {
                    self.mode = Mode::List(list);
                    return Command::None;
                };
                return self.choose(list.field, choice);
            }
            KeyCode::Esc if narrows && !list.text.is_empty() => {
                list.text.clear();
                list.cursor = 0;
                list.offset = 0;
            }
            KeyCode::Esc => return Command::None,
            KeyCode::Backspace if narrows => {
                list.text.pop();
                list.cursor = 0;
                list.offset = 0;
            }
            KeyCode::Char(c) if narrows && (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                list.text.push(c);
                list.cursor = 0;
                list.offset = 0;
            }
            _ => {}
        }
        if matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.follow = true;
        }
        self.mode = Mode::List(list);
        Command::None
    }

    fn choose(&mut self, field: Field, value: Value) -> Command {
        if let Target::Select(kind) = field.target
            && value == field.value
            && kind != Kind::Character
        {
            return Command::None;
        }
        Command::Do(Action::Set(field.target, value))
    }

    /// A key while the highlighted row's value is edited in the row: Enter saves it, the field
    /// staying until the value is taken and a value it refuses reported; Esc puts the value
    /// back; Tab does nothing; the composer's keys edit.
    fn edit_key(&mut self, key: KeyEvent, mut editor: Editor) -> Command {
        let Some(field) = self.current().and_then(|row| row.field.clone()) else {
            return Command::None;
        };
        match key.code {
            KeyCode::Enter if key.modifiers.is_empty() => {
                let parsed = field.parse(editor.text());
                self.mode = Mode::Edit(editor);
                return Command::Do(match parsed {
                    Ok(value) => Action::Set(field.target, value),
                    Err(reason) => Action::Report(Report::Failure(reason)),
                });
            }
            KeyCode::Esc => return Command::None,
            KeyCode::Tab | KeyCode::BackTab => {}
            _ => {
                editor.handle_key(key);
                self.follow = true;
            }
        }
        self.mode = Mode::Edit(editor);
        Command::None
    }

    fn category_width(&self, columns: u16) -> u16 {
        let longest = CATEGORIES.iter().map(|c| width(c.name())).max();
        let wanted = longest.unwrap_or(0) as u16 + LIST_CHROME;
        wanted.clamp(LIST_CHROME + 1, (columns / 2).max(LIST_CHROME + 1))
    }

    /// The title row at `columns` wide: the keys the box answers, the action shown, or what it
    /// asks, the noun dropped first.
    pub fn title(&self, columns: usize) -> String {
        let label = self.current().map_or("", |row| row.label.as_str());
        let (topic, keys) = match &self.mode {
            Mode::Rows => {
                let keys = if !self.on_rows {
                    "← →: switch pane, esc: close"
                } else if !self.actions().is_empty() {
                    "enter: change, tab: actions, esc: close"
                } else if self.current().is_some_and(|row| row.field.is_some()) {
                    "enter: change, esc: close"
                } else {
                    "← →: switch pane, esc: close"
                };
                (None, keys.to_owned())
            }
            Mode::Act(at) => {
                let acts = self.actions();
                let act = acts.get(at % acts.len().max(1)).map(Act::label);
                let keys = if acts.len() > 1 {
                    "enter: run, tab: next, esc: back"
                } else {
                    "enter: run, esc: back"
                };
                let act = act.unwrap_or_default();
                (Some(format!("{label}: {act}")), keys.to_owned())
            }
            Mode::Name { rename, text } => {
                let (noun, verb) = if *rename {
                    ("rename", "rename")
                } else {
                    ("save as", "save")
                };
                (
                    Some(format!("{noun}: {text}")),
                    format!("enter: {verb}, esc: cancel"),
                )
            }
            Mode::Delete => {
                let question = self.selecting().map(|kind| self.delete_question(kind).0);
                (
                    Some(format!("{} [y/N]", question.unwrap_or_default())),
                    "y: delete, n / esc: keep".to_owned(),
                )
            }
            Mode::Switch { kind, answer, .. } => {
                let answers = self.answers(*kind);
                let answer = answers[answer % answers.len()].label();
                (
                    Some(format!("Unsaved changes: {answer}")),
                    "enter: answer, tab: next, esc: cancel".to_owned(),
                )
            }
            Mode::List(list) => {
                let keys = match list.choosing {
                    _ if list.previews() => "↑↓: preview, enter: choose, esc: cancel",
                    Choosing::Models if !list.text.is_empty() => "enter: set, esc: clear",
                    Choosing::Models => "enter: set, esc: back",
                    Choosing::Providers => "enter: add, esc: back",
                    Choosing::Options => "enter: choose, esc: back",
                };
                let topic = if list.text.is_empty() {
                    label.to_owned()
                } else {
                    format!("{label} — search: {}", list.text)
                };
                (Some(topic), keys.to_owned())
            }
            Mode::Edit(_) => (
                Some(format!("{label}: editing")),
                "enter: save, esc: cancel".to_owned(),
            ),
        };
        let candidates = match topic {
            Some(topic) => vec![
                format!("settings — {topic} — {keys}"),
                format!("{topic} — {keys}"),
                keys,
            ],
            None => vec![format!("settings — {keys}"), keys],
        };
        fitting(columns, &candidates)
    }

    pub fn description(&self) -> String {
        match &self.mode {
            Mode::List(list) if self.previewed_scheme().is_some() => {
                let chosen = list.shown().into_iter().nth(list.cursor);
                let name = chosen.map_or("", |choice| choice.label.as_str());
                let before = self.current().and_then(|row| row.value.as_deref());
                format!(
                    "Previewing {name}. Enter keeps it and writes it to your config file; esc puts {} back.",
                    before.unwrap_or_default()
                )
            }
            Mode::Delete => (self.selecting())
                .and_then(|kind| self.delete_question(kind).1)
                .unwrap_or_default(),
            Mode::Switch { kind, name, .. } => {
                let name = name.as_deref().unwrap_or("None");
                if self.savable(*kind) {
                    format!(
                        "Switching to {name} will discard the current changes unless you save them first."
                    )
                } else {
                    format!(
                        "Switching to {name} will discard the current changes. No selected item to save into."
                    )
                }
            }
            _ => (self.current())
                .and_then(|row| row.note.clone())
                .unwrap_or_default(),
        }
    }

    /// The rows' lines at `columns` wide: the status row of a chat category, then each row, the
    /// one edited as its field; with the first line of the highlighted row, and the line its
    /// window follows, the field's cursor's while it is edited.
    fn row_lines(&mut self, columns: usize) -> (Vec<Line<'static>>, usize, usize) {
        let mut lines: Vec<Line<'static>> = self.status().map(status_line).into_iter().collect();
        let (mut marked, mut followed) = (0, 0);
        for (i, row) in self.rows.iter().enumerate() {
            if i != self.cursor {
                lines.push(row_line(row, columns));
                continue;
            }
            marked = lines.len();
            followed = marked;
            let Mode::Edit(editor) = &mut self.mode else {
                lines.push(row_line(row, columns));
                continue;
            };
            let name = row_name(row);
            let inline = width(&name) + 2;
            let (x, below) = if columns >= inline + 8 {
                (inline, false)
            } else {
                (4, true)
            };
            let field_width = columns.saturating_sub(x).max(1);
            editor.set_width(field_width);
            let secret = (row.field.as_ref()).is_some_and(|field| field.control == Control::Secret);
            let shown = if secret {
                editor.masked()
            } else {
                editor.clone()
            };
            if below {
                lines.push(Line::raw(name.clone()));
            }
            followed = lines.len() + shown.cursor_row(field_width);
            for (r, range) in shown.layout(field_width).into_iter().enumerate() {
                let lead = if r == 0 && !below {
                    format!("{name}  ")
                } else {
                    " ".repeat(x)
                };
                let mut line = shown.row(range, true);
                line.spans.insert(0, Span::raw(lead));
                lines.push(line);
            }
        }
        (lines, marked, followed)
    }

    /// Draw the box's window, `window`: the categories, a divider, and the rows or the list in
    /// their place, over a rule and the description rows.
    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let lists = body(usize::from(window.height)) as u16;
        let category_width = self.category_width(window.width);
        let categories = Rect::new(window.x, window.y, category_width, lists);
        let divider = window.x + category_width;
        let right = Rect::new(
            divider + 1,
            window.y,
            window.width.saturating_sub(category_width + 1),
            lists,
        );
        let visible = usize::from(lists);
        let names: Vec<Line> = (CATEGORIES.iter().enumerate())
            .map(|(i, category)| {
                if self.offered(i) {
                    Line::raw(category.name())
                } else {
                    Line::styled(category.name(), fg(P.muted))
                }
            })
            .collect();
        let follow = std::mem::take(&mut self.follow);
        if follow && !self.on_rows {
            self.category_offset =
                follow_row(self.category_offset, self.category, visible, names.len());
        }
        self.category_offset = (self.category_offset).min(names.len().saturating_sub(visible));
        let chosen = (!self.on_rows).then_some(self.category);
        draw_list(
            buffer,
            categories,
            &names,
            self.category_offset,
            chosen,
            true,
        );
        for y in window.y..window.y + lists {
            buffer[(divider, y)].set_symbol("│").set_style(fg(P.border));
        }
        let columns = usize::from(right.width.saturating_sub(LIST_CHROME));
        let (lines, marked, followed, banded) = if let Mode::List(list) = &self.mode {
            let (lines, cursor) = list.lines(columns);
            (lines, cursor, cursor, true)
        } else {
            let banded = !matches!(self.mode, Mode::Edit(_));
            let (lines, marked, followed) = self.row_lines(columns);
            (lines, Some(marked), Some(followed), banded)
        };
        let on_rows = self.on_rows;
        let total = lines.len();
        let offset = match &mut self.mode {
            Mode::List(list) => &mut list.offset,
            _ => &mut self.offset,
        };
        if let Some(followed) = followed.filter(|_| follow && on_rows) {
            *offset = follow_row(*offset, followed, visible, total);
        }
        *offset = (*offset).min(total.saturating_sub(visible));
        let marked = marked.filter(|_| on_rows);
        draw_list(buffer, right, &lines, *offset, marked, banded);
        let rule = Line::styled("─".repeat(usize::from(window.width)), fg(P.border));
        buffer.set_line(window.x, window.y + lists, &rule, window.width);
        let text = usize::from(window.width.saturating_sub(2)).max(1);
        let mut wrapped = wrap_words(&self.description(), text);
        let rows = usize::from(DESCRIPTION_ROWS);
        if wrapped.len() > rows {
            let rest = wrapped.split_off(rows - 1).join(" ");
            wrapped.push(format::truncate(&rest, text));
        }
        for (i, line) in wrapped.iter().enumerate() {
            let y = window.y + lists + 1 + i as u16;
            buffer.set_line(window.x + 1, y, &Line::raw(line.clone()), text as u16);
        }
    }

    /// The name of the item of `kind` the chat selects.
    pub fn selected(&self, kind: Kind) -> Option<String> {
        let s = &self.settings;
        match kind {
            Kind::Connection => s.connection_preset.clone(),
            Kind::ChatCompletions | Kind::TextCompletions => s.sampler_preset.clone(),
            Kind::SystemPrompt => s.system_prompt_preset.clone(),
            Kind::ContextTemplate => Some(s.context_template.clone()),
            Kind::InstructTemplate => Some(s.instruct_template.clone()),
            Kind::Persona => Some(s.persona.clone()),
            Kind::Character => Some(s.character.clone()),
        }
    }

    /// How many values of `kind` the chat changes from its selection.
    fn changes(&self, kind: Kind) -> usize {
        let s = &self.settings;
        match kind {
            Kind::Connection => {
                let fields = s.connection.connection_fields.iter();
                let (provider, protocol) = self.route_overridden();
                fields.filter(|field| field.value.overridden).count()
                    + usize::from(provider)
                    + usize::from(protocol)
            }
            Kind::ChatCompletions | Kind::TextCompletions => (s.samplers.sampler_fields.iter())
                .filter(|field| field.value.overridden)
                .count(),
            Kind::SystemPrompt => usize::from(s.system_prompt.is_some()),
            Kind::ContextTemplate | Kind::InstructTemplate => 0,
            Kind::Persona => usize::from(self.descriptions[0].value != self.descriptions[0].base),
            Kind::Character => usize::from(self.descriptions[1].value != self.descriptions[1].base),
        }
    }

    /// Whether the chat changes values of `kind` from its selection.
    pub fn dirty(&self, kind: Kind) -> bool {
        self.changes(kind) > 0
    }

    /// Whether the chat's provider and protocol differ from its preset's.
    fn route_overridden(&self) -> (bool, bool) {
        let s = &self.settings;
        let preset = (s.connection_presets.iter())
            .find(|preset| Some(&preset.name) == s.connection_preset.as_ref());
        match preset {
            Some(preset) => (
                s.connection_provider != Some(preset.provider),
                s.connection_protocol.is_some() && s.connection_protocol != Some(preset.protocol),
            ),
            None => (s.connection_provider.is_some(), false),
        }
    }

    /// The row choosing the item of `kind`, from `names`, with none offered as `none`.
    fn selector(&self, kind: Kind, names: Vec<(String, String)>, none: Option<&str>) -> Row {
        let selected = self.selected(kind);
        let mut options: Vec<(Value, String)> = none
            .map(|none| (Value::Null, none.to_owned()))
            .into_iter()
            .collect();
        options.extend(
            names
                .into_iter()
                .map(|(name, label)| (Value::String(name), label)),
        );
        let value = selected.clone().map_or(Value::Null, Value::String);
        let shown = selected.unwrap_or_else(|| none.unwrap_or("None").to_owned());
        let empty = options.iter().all(|(value, _)| value.is_null());
        let row = Row::field(
            "Preset",
            shown,
            Field {
                options,
                ..Field::new(Target::Select(kind), Control::Enum, value)
            },
        )
        .kind(kind);
        if empty {
            row.note("No saved presets.")
        } else {
            row
        }
    }

    fn connection_rows(&self) -> Vec<Row> {
        let s = &self.settings;
        let mut rows = vec![Row::heading("Preset")];
        let presets = (s.connection_presets.iter())
            .map(|p| {
                let label = format!("{} · {} · {}", p.name, p.provider_label, p.protocol_label);
                (p.name.clone(), label)
            })
            .collect();
        rows.push(self.selector(Kind::Connection, presets, Some("None")));
        rows.push(Row::heading("Route"));
        let (provider_overridden, protocol_overridden) = self.route_overridden();
        let preset = (s.connection_presets.iter())
            .find(|preset| Some(&preset.name) == s.connection_preset.as_ref());
        let mut providers = vec![(Value::Null, "No provider selected".to_owned())];
        providers.extend(
            (s.connection_providers.iter())
                .map(|option| (json!(option.value), option.name.to_owned())),
        );
        let provider_label = s
            .connection_provider
            .map_or("No provider selected", |p| p.label());
        let mut provider = Row::field(
            "Provider",
            provider_label,
            Field {
                options: providers,
                ..Field::new(
                    Target::Provider,
                    Control::Enum,
                    json!(s.connection_provider),
                )
            },
        )
        .kind(Kind::Connection)
        .overridden(provider_overridden);
        if let Some(preset) = preset.filter(|_| provider_overridden) {
            provider = provider.note(format!("Inherits: {}", preset.provider_label));
        }
        rows.push(provider);
        if let Some(protocol) = s.connection_protocol {
            let protocols = (s.connection_protocols.iter())
                .map(|option| (json!(option.value), option.name.to_owned()))
                .collect();
            let mut row = Row::field(
                "Protocol",
                protocol.label(),
                Field {
                    options: protocols,
                    ..Field::new(Target::Protocol, Control::Enum, json!(protocol))
                },
            )
            .kind(Kind::Connection)
            .overridden(protocol_overridden);
            if let Some(preset) = preset.filter(|_| protocol_overridden) {
                row = row.note(format!("Inherits: {}", preset.protocol_label));
            }
            rows.push(row);
        }
        let fields = &s.connection.connection_fields;
        for group in &s.connection.connection_groups {
            rows.push(Row::heading(group.title));
            for field in fields
                .iter()
                .filter(|field| group.keys.contains(&field.key))
            {
                let value = &field.value;
                let secret = field.control == Control::Secret;
                let key_text = |present: bool| if present { "Saved key" } else { "No key" };
                let shown = if secret {
                    key_text(value.secret_present).to_owned()
                } else {
                    field::show_field(field.control, &value.value)
                };
                let inherited = value.overridden.then(|| {
                    let inherited = if secret {
                        key_text(value.inherited_secret_present).to_owned()
                    } else {
                        truncate(&field::show_field(field.control, &value.inherited_value))
                    };
                    format!("Inherits: {inherited}")
                });
                let options: Vec<(Value, String)> = (field.options.iter())
                    .map(|option| (json!(option.value), option.name.to_owned()))
                    .collect();
                let hint = (field.control == Control::MultiSelect).then(|| {
                    let labels: Vec<&str> =
                        options.iter().map(|(_, label)| label.as_str()).collect();
                    format!("one per line, of: {}", labels.join(", "))
                });
                let edit = Field {
                    integer: field.integer,
                    options,
                    ..Field::new(
                        Target::Connection(field.key),
                        field.control,
                        if secret {
                            Value::Null
                        } else {
                            value.value.clone()
                        },
                    )
                };
                let mut row = Row::field(field.label, shown, edit)
                    .kind(Kind::Connection)
                    .overridden(value.overridden);
                if let Some(note) =
                    notes([inherited, limits(field.min, field.max, field.step), hint])
                {
                    row = row.note(note);
                }
                rows.push(row);
            }
        }
        rows.push(Row::heading("Test"));
        let (connected, color) = if self.connected {
            ("Connected", P.success)
        } else {
            ("Disconnected", P.error)
        };
        rows.push(Row::info("Connection", connected).color(color));
        if !self.transport.endpoints.is_empty() {
            rows.push(Row::heading("Endpoints"));
        }
        for endpoint in &self.transport.endpoints {
            let detail = match (
                endpoint.detail_template,
                endpoint.detail_anchor,
                endpoint.detail_direction,
            ) {
                (Some(template), Some(anchor), Some(direction)) => {
                    let now = self.transport.now as i64;
                    let anchor = anchor as i64;
                    let millis = match direction {
                        Direction::Since => now - anchor,
                        Direction::Until => anchor - now,
                    };
                    let seconds = (millis as f64 / 1000.0).round().max(0.0);
                    format!(" — {}", template.replace("{seconds}", &seconds.to_string()))
                }
                _ => String::new(),
            };
            let color = match endpoint.status {
                Status::Connected => P.success,
                Status::Probing | Status::Unverified => P.warning,
                Status::Refused | Status::NoAnswer => P.error,
            };
            let status = format!("{}{detail}", endpoint.status_label);
            rows.push(Row::info(endpoint.label.clone(), status).color(color));
        }
        for endpoint in &self.transport.endpoints {
            if let Some(cause) = &endpoint.cause {
                let row = Row::info(endpoint.label.clone(), cause.clone());
                rows.push(row.color(P.warning));
            }
        }
        rows
    }

    fn sampler_rows(&self) -> Vec<Row> {
        let s = &self.settings;
        let Some(protocol) = s.connection_protocol else {
            return vec![Row::heading("Select a provider to set its samplers.")];
        };
        let kind = Kind::samplers(protocol);
        let mut rows = vec![Row::heading(format!("Preset ({})", protocol.label()))];
        let presets = (s.sampler_presets.iter())
            .map(|name| (name.clone(), name.clone()))
            .collect();
        rows.push(self.selector(kind, presets, Some("None")));
        let fields = &s.samplers.sampler_fields;
        for group in &s.samplers.sampler_groups {
            let hidden = s
                .sampler_hidden_groups
                .iter()
                .any(|title| title == group.title);
            let count = group.keys.len();
            rows.push(Row::heading(group.title));
            rows.push(Row::field(
                format!("{count} fields"),
                if hidden { "Hidden" } else { "Shown" },
                Field::new(
                    Target::HiddenGroup(group.title),
                    Control::Boolean,
                    Value::Bool(hidden),
                ),
            ));
            if hidden {
                continue;
            }
            for field in fields
                .iter()
                .filter(|field| group.keys.contains(&field.key))
            {
                rows.push(sampler_row(kind, field));
                for related in &field.value.related {
                    let value = json!(s.global_banned_tokens);
                    rows.push(
                        Row::field(
                            related.label,
                            show(&value),
                            Field::new(Target::GlobalBans, related.control, value),
                        )
                        .note("applied under every text-completions sampler preset"),
                    );
                }
            }
        }
        rows
    }

    fn prompt_rows(&self) -> Vec<Row> {
        let s = &self.settings;
        let mut rows = vec![Row::heading("System prompt")];
        let prompts = (s.system_prompts.iter())
            .map(|p| (p.name.clone(), p.name.clone()))
            .collect();
        rows.push(self.selector(Kind::SystemPrompt, prompts, Some("None")));
        let content = s
            .system_prompt
            .as_deref()
            .unwrap_or(&s.system_prompt_default);
        let preview = if content.is_empty() {
            "No system prompt.".to_owned()
        } else {
            content.lines().take(6).collect::<Vec<_>>().join("\n")
        };
        let mut row = Row::field(
            "System prompt",
            preview,
            Field::new(Target::SystemPrompt, Control::TextArea, json!(content)),
        )
        .kind(Kind::SystemPrompt)
        .overridden(s.system_prompt.is_some());
        if s.system_prompt.is_some() {
            let count = s.system_prompt_default.chars().count();
            let preset = if count == 0 {
                "None".to_owned()
            } else {
                format!("{count} characters")
            };
            row = row.note(format!("Preset: {preset}"));
        }
        rows.push(row);
        rows.push(Row::heading("Context template"));
        let templates = (s.context_templates.iter())
            .filter_map(|t| t.fields.get("name").and_then(Value::as_str))
            .map(|name| (name.to_owned(), name.to_owned()))
            .collect();
        rows.push(self.selector(Kind::ContextTemplate, templates, None));
        if let Some(template) = (s.context_templates.iter())
            .find(|t| t.fields.get("name").and_then(Value::as_str) == Some(&s.context_template))
        {
            let mut fields = template.fields.clone();
            let config_rows: Vec<Value> = (template.rows.iter())
                .map(|row| json!({"section": row.section, "prefix": row.prefix, "enabled": row.enabled}))
                .collect();
            fields.insert("rows".to_owned(), Value::Array(config_rows));
            let context_rows = (template.rows.iter())
                .map(|row| {
                    let state = if row.enabled { "enabled" } else { "disabled" };
                    let locked = if row.locked { ", locked" } else { "" };
                    format!("{}: {:?} ({state}{locked})", row.section_label, row.prefix)
                })
                .collect::<Vec<_>>()
                .join("\n");
            for spec in &s.context_template_fields {
                let mut row =
                    template_row(Kind::ContextTemplate, &s.context_template, spec, &fields);
                if spec.control == Control::ContextRows {
                    row.value = Some(context_rows.clone());
                }
                rows.push(row);
            }
        }
        if s.prompt_serialized {
            rows.push(Row::heading("Instruct template"));
            let templates = (s.instruct_templates.iter())
                .filter_map(|t| t.get("name").and_then(Value::as_str))
                .map(|name| (name.to_owned(), name.to_owned()))
                .collect();
            rows.push(self.selector(Kind::InstructTemplate, templates, None));
            if let Some(fields) = (s.instruct_templates.iter())
                .find(|t| t.get("name").and_then(Value::as_str) == Some(&s.instruct_template))
            {
                for spec in &s.instruct_template_fields {
                    rows.push(template_row(
                        Kind::InstructTemplate,
                        &s.instruct_template,
                        spec,
                        fields,
                    ));
                }
            }
        }
        rows
    }

    fn participant_rows(&self) -> Vec<Row> {
        let s = &self.settings;
        let mut rows = Vec::new();
        for (index, (kind, title, options)) in [
            (Kind::Persona, "Persona", &s.personas),
            (Kind::Character, "Character", &s.characters),
        ]
        .into_iter()
        .enumerate()
        {
            rows.push(Row::heading(title));
            let names = options
                .iter()
                .map(|o| (o.name.clone(), o.name.clone()))
                .collect();
            rows.push(self.selector(kind, names, None));
            let setting = &self.descriptions[index];
            let overridden = setting.value != setting.base;
            let mut row = Row::field(
                "Description",
                show(&setting.value),
                Field::new(
                    Target::Participant(kind, "description"),
                    Control::TextArea,
                    setting.value.clone(),
                ),
            )
            .kind(kind)
            .overridden(overridden);
            if overridden {
                row = row.note(format!("Preset: {}", truncate(&show(&setting.base))));
            }
            rows.push(row);
        }
        rows
    }
}

/// The row of a sampler `field` of the samplers of `kind`.
fn sampler_row(kind: Kind, field: &SamplerField<SamplerChatValue>) -> Row {
    let value = &field.value;
    let shown = if field.order.is_empty() {
        show(&value.value)
    } else {
        (value.value.as_array().into_iter().flatten())
            .filter_map(|index| field.order.get(index.as_u64()? as usize))
            .copied()
            .collect::<Vec<_>>()
            .join(" > ")
    };
    let mut options: Vec<(Value, String)> = Vec::new();
    if !field.options.is_empty() {
        if field.nullable {
            options.push((Value::Null, "Unset".to_owned()));
        }
        options.extend(field::named_options(field.options.iter().copied()));
    }
    let order = (!field.order.is_empty()).then(|| {
        let entries: Vec<String> = (field.order.iter().enumerate())
            .map(|(index, label)| format!("{index} {label}"))
            .collect();
        format!("a JSON list of: {}", entries.join(", "))
    });
    let default = value
        .overridden
        .then(|| format!("Default: {}", truncate(&show(&value.default_value))));
    let edit = Field {
        integer: field.integer,
        options,
        ..Field::new(
            Target::Sampler(field.key),
            field.control,
            value.value.clone(),
        )
    };
    let row = Row::field(field.label.clone(), shown, edit)
        .kind(kind)
        .overridden(value.overridden);
    match notes([default, limits(field.min, field.max, field.step), order]) {
        Some(note) => row.note(note),
        None => row,
    }
}

/// The row of the template field `spec` of the template of `kind` named `name`, whose fields are
/// `fields`, edited in the library.
fn template_row(
    kind: Kind,
    name: &str,
    spec: &LibraryField<()>,
    fields: &Map<String, Value>,
) -> Row {
    let value = fields.get(spec.key).cloned().unwrap_or(Value::Null);
    let options = (spec.options.iter())
        .map(|option| (json!(option.value), option.label.to_owned()))
        .collect();
    let shown = spec
        .options
        .iter()
        .find(|option| value.as_str() == Some(option.value))
        .map_or_else(|| show(&value), |option| option.label.to_owned());
    let applies = if spec.text_only {
        Some("Text completions only".to_owned())
    } else if spec.chat_only {
        Some("Chat completions only".to_owned())
    } else {
        None
    };
    let row = Row::field(
        spec.label,
        shown,
        Field {
            options,
            ..Field::new(
                Target::Item(kind, name.to_owned(), spec.key.to_owned()),
                spec.control,
                value,
            )
        },
    )
    .kind(kind);
    match applies {
        Some(note) => row.note(note),
        None => row,
    }
}
