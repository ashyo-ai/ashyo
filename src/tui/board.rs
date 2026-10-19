use std::any::Any;
use std::borrow::Cow;

use ashyo::auth::Method;
use ashyo::config::{ColorScheme, Kind, ProviderKey};
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime::{self, Runtime};
use ashyo::view::{Control, EntryAction, ListEntry};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use serde_json::{Value, json};
use strum::IntoStaticStr;

use super::app::{Action, Command, Failure};
use super::completion::{CURRENT_MODEL, LOADING_MODELS, MODEL_ROWS, NO_MODELS};
use super::editor::{Editor, inserted, line_breaks};
use super::field::{self, Field, Row, Section, Target};
use super::format::{self, width};
use super::frame::Footer;
use super::popup::{self, Outcome, Popup};
use super::scroll::{LIST_CHROME, MARKER_WIDTH, box_columns, draw_list, fitted, follow_row, nearest_row};
use super::search::Search;
use super::settings::{LOGIN_BLOCKED, LOGIN_DONE, LOGIN_PENDING, Login};
use super::text_editor::{TextEditor, Typed};
use super::theme::{P, band, bold, fg};

pub const NOTHING_TO_ADD: &str = "Nothing left to add.";

pub const LOADING: &str = "Loading...";

pub const NAME_REQUIRED: &str = "Name is required.";

pub const USE_MODEL: &str = "Use";

pub const DELETE_ENTRY: &str = "Delete this entry?";

pub const NO_BOOKS: &str = "No lore book matches.";

const INDENT: &str = "  ";

const CHANGED: &str = "∗ ";

pub const ADD_ACCOUNT: &str = "Add account…";

pub const LOG_IN_BROWSER: &str = "Log in with the browser";

pub const LOG_IN_DEVICE: &str = "Log in with a device code";

pub const LOG_OUT: &str = "Log out";

pub const NOTHING_TO_START: &str = "Nothing to start while another login is pending.";

pub const CANCEL_LOGIN: &str = "Cancel login";

pub const ACCOUNT_DELETION: &str = "Presets and chats using this account will have none.";

const COLOR_SCHEME: &str = "color_scheme";

#[cfg(test)]
thread_local! {
    pub static LINED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub trait Content: Any {
    fn name(&self, index: usize) -> Cow<'static, str>;

    fn categories(&self) -> Vec<&'static str>;

    fn offered(&self, index: usize) -> bool;

    fn sections(&self, index: usize) -> Vec<Section>;

    fn status(&self, index: usize) -> Option<Line<'static>>;

    fn actions(&self, row: &Row) -> Vec<Act>;

    fn run(&self, row: &Row, act: Act) -> Option<Run>;

    fn named(&self, row: &Row, ask: Ask, text: String) -> Option<Action>;

    fn deletion(&self, row: &Row) -> Option<(String, Option<String>, Action)>;

    fn provider(&self) -> Option<ProviderKey>;

    fn open(&mut self, _index: usize) {}

    fn opened(&self) -> Option<usize> {
        None
    }

    fn back(&mut self) -> Option<usize> {
        None
    }

    fn chat_id(&self) -> Option<&str> {
        None
    }

    fn refresh(&mut self, _runtime: &Runtime) -> Reread {
        Reread::Cleanly
    }

    fn tick(&mut self, _runtime: &Runtime) -> bool {
        false
    }

    fn show(&mut self, _kind: Kind, _name: String) -> bool {
        false
    }

    fn renamed(&mut self, kind: Kind, new_name: String) -> bool {
        self.show(kind, new_name)
    }

    fn reveal(&self, _kind: Kind) -> Option<usize> {
        None
    }

    fn dirty(&self, _kind: Kind) -> bool {
        false
    }

    fn ask_switch(&self, _kind: Kind, _name: Option<String>) -> Option<Mode> {
        None
    }

    fn show_login(&mut self, _login: Option<&Login>) -> bool {
        false
    }

    fn testing(&mut self) -> Option<&mut Option<u64>> {
        None
    }

    fn logging_out(&mut self) -> Option<&mut Option<u64>> {
        None
    }

    fn judge(&mut self, _verdict: Result<(), String>) {}

    fn sort(&self, _index: usize, _reverse: bool) -> Option<Action> {
        None
    }

    fn filter(&self) -> Option<&Search> {
        None
    }

    fn filter_mut(&mut self) -> Option<&mut Search> {
        None
    }

    fn filters(&self, _field: &Field) -> bool {
        false
    }
}

pub enum Reread {
    Nothing(runtime::Error),
    WithFailure(runtime::Error),
    Cleanly,
}

pub enum Run {
    Name(Ask, String),
    Delete,
    Do(Action),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Save,
    SaveAs,
    Rename,
    Delete,
    ResetAll,
    Neutralize,
    Reset,
    New,
    Import,
    Export,
    RenameAccount,
    DeleteAccount,
    Remove(String),
    Entry(EntryAction),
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
            Act::Reset => "Reset".to_owned(),
            Act::New => "New".to_owned(),
            Act::Import => "Import".to_owned(),
            Act::Export => "Export".to_owned(),
            Act::RenameAccount => "Rename account".to_owned(),
            Act::DeleteAccount => "Delete account".to_owned(),
            Act::Remove(id) => format!("Remove {id}"),
            Act::Entry(action) => action.label().to_owned(),
        }
    }
}

pub fn removals(field: &Field) -> Vec<Act> {
    if field.control != Control::ModelProviderPicker {
        return Vec::new();
    }
    let listed = field.value.as_array().into_iter().flatten();
    let ids = listed.filter_map(Value::as_str);
    ids.map(|id| Act::Remove(id.to_owned())).collect()
}

pub fn account(row: &Row) -> Option<(&Field, &str)> {
    let field = row.field.as_ref().filter(|f| f.control == Control::Account)?;
    Some((field, field.value.as_str()?))
}

pub fn account_actions(row: &Row) -> Vec<Act> {
    match account(row) {
        Some(_) => vec![Act::RenameAccount, Act::DeleteAccount],
        None => Vec::new(),
    }
}

pub fn account_run(row: &Row, act: &Act) -> Option<Run> {
    let (_, name) = account(row)?;
    match act {
        Act::RenameAccount => Some(Run::Name(Ask::Rename, name.to_owned())),
        Act::DeleteAccount => Some(Run::Delete),
        _ => None,
    }
}

pub fn account_named(row: &Row, provider: Option<ProviderKey>, ask: Ask, text: String) -> Option<Action> {
    let field = row.field.as_ref().filter(|f| f.control == Control::Account)?;
    let provider = provider?;
    match ask {
        Ask::Account => Some(Action::AddAccount(provider, text, field.target.clone())),
        Ask::Rename => {
            let (_, name) = account(row)?;
            Some(Action::RenameAccount(provider, name.to_owned(), text))
        }
        _ => None,
    }
}

pub fn account_deletion(row: &Row, provider: Option<ProviderKey>) -> Option<(String, Option<String>, Action)> {
    let (_, name) = account(row)?;
    let action = Action::DeleteAccount(provider?, name.to_owned());
    Some((format!("Delete {name}?"), Some(ACCOUNT_DELETION.to_owned()), action))
}

pub fn removal(field: &Field, id: &str) -> Action {
    let mut listed = field.value.as_array().cloned().unwrap_or_default();
    listed.retain(|value| value.as_str() != Some(id));
    Action::Set(field.target.clone(), Value::Array(listed))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    SaveAs,
    Rename,
    New(&'static str),
    Account,
}

impl Ask {
    fn title(self) -> String {
        match self {
            Ask::SaveAs => "Save as".to_owned(),
            Ask::Rename => "Rename".to_owned(),
            Ask::New(singular) => format!("New {}", singular.to_lowercase()),
            Ask::Account => "Account".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
pub enum Answer {
    #[strum(serialize = "Discard and switch")]
    Discard,
    #[strum(serialize = "Save then switch")]
    SaveThen,
    Cancel,
}

impl Answer {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choosing {
    Options,
    Models,
    Additions,
    Accounts,
    Login,
    Books { index: usize, moving: bool, back: Option<usize> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub value: Value,
    pub label: String,
    pub description: String,
    pub tail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub field: Field,
    pub choosing: Choosing,
    pub choices: Vec<Choice>,
    pub search: Search,
    pub cursor: usize,
    pub offset: usize,
    pub loading: Option<u64>,
    pub typed: bool,
    pub note: Option<String>,
}

impl List {
    fn new(field: Field, choosing: Choosing, choices: Vec<Choice>, cursor: usize) -> List {
        let search = Search::default();
        List { field, choosing, choices, search, cursor, offset: 0, loading: None, typed: false, note: None }
    }

    fn options(field: Field) -> List {
        let choices = (field.options.iter())
            .map(|(value, label)| Choice {
                value: value.clone(),
                label: label.clone(),
                description: String::new(),
                tail: String::new(),
            })
            .collect();
        let cursor = (field.options.iter()).position(|(value, _)| *value == field.value).unwrap_or(0);
        List::new(field, Choosing::Options, choices, cursor)
    }

    fn loading(field: Field, choosing: Choosing, request: u64) -> List {
        List { loading: Some(request), ..List::new(field, choosing, Vec::new(), 0) }
    }

    fn accounts(field: Field, accounts: Vec<String>) -> List {
        let choice = |value: Value, label: &str| Choice {
            value,
            label: label.to_owned(),
            description: String::new(),
            tail: String::new(),
        };
        let mut choices: Vec<Choice> =
            (accounts.iter()).map(|name| choice(Value::String(name.clone()), name)).collect();
        choices.push(choice(Value::Null, "None"));
        choices.push(choice(Value::Null, ADD_ACCOUNT));
        let cursor = (choices.iter()).position(|choice| choice.value == field.value).unwrap_or(0);
        List::new(field, Choosing::Accounts, choices, cursor)
    }

    fn login(field: Field) -> List {
        let choice = |value: &str, label: &str| Choice {
            value: Value::from(value),
            label: label.to_owned(),
            description: String::new(),
            tail: String::new(),
        };
        let choices = match field.value.as_str() {
            Some(LOGIN_PENDING) => vec![choice("cancel", CANCEL_LOGIN)],
            Some(LOGIN_DONE) => vec![choice("logout", LOG_OUT)],
            Some(LOGIN_BLOCKED) => Vec::new(),
            _ => vec![choice("browser", LOG_IN_BROWSER), choice("device", LOG_IN_DEVICE)],
        };
        List::new(field, Choosing::Login, choices, 0)
    }

    fn books(field: Field, choosing: Choosing) -> List {
        List { choosing, cursor: 0, ..List::options(field) }
    }

    pub fn narrows(&self) -> bool {
        matches!(self.choosing, Choosing::Models | Choosing::Books { .. })
    }

    fn adds_account(&self) -> bool {
        self.choosing == Choosing::Accounts && self.cursor + 1 == self.choices.len()
    }

    fn models(field: Field, models: Vec<Model>, typed: bool) -> List {
        let current = field.value.as_str().unwrap_or_default().to_owned();
        let choices: Vec<Choice> = (models.into_iter())
            .map(|model| {
                let mark = if model.id == current { CURRENT_MODEL } else { "" };
                Choice {
                    label: format!("{}{mark}", model.name),
                    tail: (model.context_length).map(|length| format!("{length} context")).unwrap_or_default(),
                    value: Value::String(model.id.clone()),
                    description: if model.name == model.id { String::new() } else { model.id },
                }
            })
            .collect();
        let cursor = (choices.iter().take(MODEL_ROWS))
            .position(|choice| choice.value == Value::String(current.clone()))
            .unwrap_or(0);
        List { typed, ..List::new(field, Choosing::Models, choices, cursor) }
    }

    fn adding(field: Field, options: impl IntoIterator<Item = (Value, String)>) -> List {
        let listed: Vec<Value> = field.value.as_array().cloned().unwrap_or_default();
        let choices = (options.into_iter())
            .filter(|(value, _)| !listed.contains(value))
            .map(|(value, label)| {
                let mut list = listed.clone();
                list.push(value);
                Choice { value: Value::Array(list), label, description: String::new(), tail: String::new() }
            })
            .collect();
        List::new(field, Choosing::Additions, choices, 0)
    }

    fn providers(field: Field, providers: Vec<ModelProvider>) -> List {
        let options = providers.into_iter().map(|provider| {
            let label = if provider.id == provider.name {
                provider.name
            } else {
                format!("{} · {}", provider.name, provider.id)
            };
            (Value::from(provider.id), label)
        });
        List::adding(field, options)
    }

    pub fn shown(&self) -> Vec<Cow<'_, Choice>> {
        if !self.narrows() {
            return self.choices.iter().map(Cow::Borrowed).collect();
        }
        let typed = self.search.text().trim();
        let text = typed.to_lowercase();
        let rows = if self.choosing == Choosing::Models { MODEL_ROWS } else { usize::MAX };
        let listed = || self.choices.iter().any(|choice| choice.value == typed);
        let offered = (self.typed && !typed.is_empty() && !listed()).then(|| Choice {
            value: Value::from(typed),
            label: format!("{USE_MODEL} {typed}"),
            description: String::new(),
            tail: String::new(),
        });
        let matching = (self.choices.iter()).filter(|choice| {
            choice.label.to_lowercase().contains(&text) || choice.description.to_lowercase().contains(&text)
        });
        offered.map(Cow::Owned).into_iter().chain(matching.take(rows).map(Cow::Borrowed)).collect()
    }

    fn previews(&self) -> bool {
        self.field.target == Target::Ui(COLOR_SCHEME)
    }

    fn lines(&self, columns: usize) -> (Vec<Line<'static>>, Option<usize>) {
        let note = self.note.iter().map(|note| Line::styled(format::truncate(note, columns), fg(P.error)));
        let mut lines: Vec<Line<'static>> = note.collect();
        let shown = self.shown();
        if shown.is_empty() {
            let why = match (self.choosing, self.loading) {
                (Choosing::Additions, Some(_)) => LOADING,
                (_, Some(_)) => LOADING_MODELS,
                (Choosing::Additions, None) => NOTHING_TO_ADD,
                (Choosing::Login, None) => NOTHING_TO_START,
                (Choosing::Books { .. }, _) => NO_BOOKS,
                _ => NO_MODELS,
            };
            if lines.is_empty() {
                lines.push(Line::styled(why, fg(P.muted)));
            }
            return (lines, None);
        }
        let lead = lines.len();
        lines.extend(shown.iter().map(|choice| {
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
        }));
        (lines, Some(lead + self.cursor))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Rows,
    Act(Popup),
    Name { ask: Ask, popup: Popup, back: Option<usize> },
    Delete { popup: Popup, back: Option<usize> },
    Switch { kind: Kind, name: Option<String>, answers: Vec<Answer>, popup: Popup },
    List(List),
    Edit(Editor),
    Text(Box<TextEditor>),
}

pub struct Board {
    pub content: Box<dyn Content>,
    pub category: usize,
    pub category_offset: usize,
    pub on_rows: bool,
    pub rows: Vec<Row>,
    nested: Vec<bool>,
    pub cursor: usize,
    pub offset: usize,
    follow: bool,
    pub mode: Mode,
    pub refusal: Option<String>,
    pub notice: Option<&'static str>,
    landing: Option<usize>,
}

fn lay_out(sections: Vec<Section>) -> (Vec<Row>, Vec<bool>) {
    let mut laid = Vec::new();
    for section in sections.into_iter().filter(|s| s.heading.is_some() || !s.rows.is_empty()) {
        if !laid.is_empty() {
            laid.push((Row::heading(""), false));
        }
        let nested = section.heading.is_some();
        laid.extend(section.heading.map(|heading| (Row::heading(heading), false)));
        laid.extend(section.rows.into_iter().map(|row| (row, nested)));
    }
    laid.into_iter().unzip()
}

fn row_name(row: &Row, nested: bool) -> String {
    let indent = if nested { INDENT } else { "" };
    if let Some(entry) = &row.entry {
        return format!("{indent}{INDENT}{}", entry.checkbox);
    }
    let marker = if row.overridden { CHANGED } else { indent };
    format!("{marker}{}", row.label)
}

fn name_spans(row: &Row, name: String) -> Vec<Span<'static>> {
    match name.strip_prefix(CHANGED) {
        Some(label) if row.overridden => vec![Span::styled(CHANGED, fg(P.warning)), Span::raw(label.to_owned())],
        _ => vec![Span::raw(name)],
    }
}

fn lists(control: Control) -> bool {
    matches!(control, Control::CheckboxList | Control::Checkboxes | Control::TextList) || adds_names(control)
}

fn adds_names(control: Control) -> bool {
    matches!(control, Control::LoreBooks | Control::RegexScripts | Control::Characters)
}

fn toggle(field: &Field, index: usize) -> Option<Action> {
    let (toggled, _) = field.options.get(index)?;
    let listed = field.value.as_array().map_or(&[][..], Vec::as_slice);
    let checked = (field.options.iter())
        .map(|(option, _)| option)
        .filter(|&option| listed.contains(option) != (option == toggled))
        .cloned()
        .collect();
    Some(Action::Set(field.target.clone(), Value::Array(checked)))
}

fn put(item: &mut Value, key: &str, text: String) {
    match item {
        Value::String(held) => *held = text,
        item => item[key] = Value::String(text),
    }
}

fn text_title(row: &Row, field: &Field) -> String {
    let described = match &field.target {
        Target::Participant(kind, "description") => Some(*kind),
        Target::Item(kind, _, key) if key == "description" => Some(*kind),
        _ => None,
    };
    match described {
        Some(Kind::Persona) => "Persona description".to_owned(),
        Some(Kind::Character) => "Character description".to_owned(),
        _ => row.label.clone(),
    }
}

fn row_line(row: &Row, nested: bool, columns: usize) -> Line<'static> {
    #[cfg(test)]
    LINED_ROWS.with(|count| count.set(count.get() + 1));
    if let Some(entry) = &row.entry {
        let text = entry.text.lines().collect::<Vec<_>>().join(" ");
        let name = row_name(row, nested);
        let gap = if entry.checkbox.is_empty() { "" } else { " " };
        let line = format::truncate(&format!("{name}{gap}{text}"), columns);
        let end = line.floor_char_boundary(name.len());
        if entry.index.is_none() && !text.is_empty() {
            return Line::from(vec![
                Span::raw(line[..end].to_owned()),
                Span::styled(line[end..].to_owned(), fg(P.muted)),
            ]);
        }
        if !entry.locked {
            return Line::raw(line);
        }
        let lead = line.floor_char_boundary(name.len() - entry.checkbox.len());
        return Line::from(vec![
            Span::raw(line[..lead].to_owned()),
            Span::styled(line[lead..end].to_owned(), fg(P.muted)),
            Span::raw(line[end..].to_owned()),
        ]);
    }
    let Some(value) = &row.value else {
        let style = row.color.map_or_else(|| bold(P.text), fg);
        return Line::styled(format::truncate(&row.label, columns), style);
    };
    let name = row_name(row, nested);
    let name_width = width(&name);
    let value = value.lines().collect::<Vec<_>>().join(" ");
    if name_width + 2 >= columns || value.is_empty() {
        return Line::from(name_spans(row, format::truncate(&name, columns)));
    }
    let value = format::truncate(&value, columns - name_width - 1);
    let gap = columns - name_width - width(&value);
    let style = row.color.map_or_else(Default::default, fg);
    let mut spans = name_spans(row, name);
    spans.extend([Span::raw(" ".repeat(gap)), Span::styled(value, style)]);
    Line::from(spans)
}

impl Board {
    pub fn new(content: impl Content) -> Board {
        let mut this = Board {
            content: Box::new(content),
            category: 0,
            category_offset: 0,
            on_rows: false,
            rows: Vec::new(),
            nested: Vec::new(),
            cursor: 0,
            offset: 0,
            follow: true,
            mode: Mode::Rows,
            refusal: None,
            notice: None,
            landing: None,
        };
        this.rebuild();
        this.cursor = this.first();
        this
    }

    pub fn rebuild(&mut self) {
        (self.rows, self.nested) = lay_out(self.content.sections(self.category));
        if let Some(row) = self.landing.take().and_then(|index| self.entry_row(Some(index))) {
            self.cursor = row;
            self.follow = true;
        }
        if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
            let last = self.rows.len().saturating_sub(1);
            self.cursor = field::step(&self.rows, self.cursor.min(last), false);
            if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
                self.cursor = self.first();
            }
        }
    }

    pub fn highlight(&mut self, index: usize) {
        self.content.back();
        if let Some(filter) = self.content.filter_mut() {
            filter.clear();
        }
        self.category = index;
        self.cursor = 0;
        self.offset = 0;
        self.rebuild();
        self.cursor = self.first();
    }

    pub fn refresh(&mut self, runtime: &Runtime) -> runtime::Result<()> {
        let reread = match self.content.refresh(runtime) {
            Reread::Nothing(error) => return Err(error),
            Reread::WithFailure(error) => Err(error),
            Reread::Cleanly => Ok(()),
        };
        if self.content.offered(self.category) {
            self.rebuild();
        } else {
            let above = (0..self.category).rev().find(|&index| self.content.offered(index));
            self.highlight(above.unwrap_or(0));
        }
        reread
    }

    pub fn tick(&mut self, runtime: &Runtime) {
        if self.content.tick(runtime) {
            self.rebuild();
        }
    }

    pub fn show(&mut self, kind: Kind, name: String) {
        if self.content.show(kind, name) {
            self.cursor = 0;
        }
    }

    pub fn renamed(&mut self, kind: Kind, new_name: String) {
        if self.content.renamed(kind, new_name) {
            self.cursor = 0;
        }
    }

    pub fn reveal(&mut self, kind: Kind, name: String) {
        if let Some(index) = self.content.reveal(kind) {
            self.highlight(index);
            self.show(kind, name);
        }
    }

    pub fn ask_switch(&mut self, kind: Kind, name: Option<String>) {
        if let Some(mode) = self.content.ask_switch(kind, name) {
            self.mode = mode;
        }
    }

    pub fn show_login(&mut self, login: Option<&Login>) {
        if self.content.show_login(login) {
            self.rebuild();
        }
    }

    pub fn tested(&mut self, request: u64, verdict: &Result<(), String>) {
        let testing = self.content.testing();
        if testing.is_some_and(|testing| testing.take_if(|testing| *testing == request).is_some()) {
            self.content.judge(verdict.clone());
            self.rebuild();
        }
    }

    fn first(&self) -> usize {
        field::first(&self.rows)
    }

    pub fn current(&self) -> Option<&Row> {
        self.rows.get(self.cursor).filter(|row| !row.is_heading())
    }

    pub fn actions(&self) -> Vec<Act> {
        match self.current() {
            Some(Row { entry: Some(entry), .. }) => entry.actions.iter().copied().map(Act::Entry).collect(),
            Some(row) => self.content.actions(row),
            None => Vec::new(),
        }
    }

    fn field(&self) -> Option<&Field> {
        self.current()?;
        self.rows[..=self.cursor].iter().rev().find(|row| row.entry.is_none())?.field.as_ref()
    }

    fn entry(&self) -> Option<(&ListEntry, &Field)> {
        Some((self.current()?.entry.as_ref()?, self.field()?))
    }

    fn set_entry(&self, change: impl FnOnce(&mut Vec<Value>, usize)) -> Option<Action> {
        let (entry, field) = self.entry()?;
        let index = entry.index?;
        let mut list = field.value.as_array().cloned().unwrap_or_default();
        if index >= list.len() {
            return None;
        }
        change(&mut list, index);
        Some(Action::Set(field.target.clone(), Value::Array(list)))
    }

    fn edit(&mut self, text: String) {
        self.mode = Mode::Edit(Editor::new(text));
        self.follow = true;
    }

    pub fn open_text(&mut self, key: Option<&'static str>, text: String) {
        let title = match self.current() {
            Some(Row { entry: Some(entry), .. }) => entry.title.clone(),
            Some(row) => row.field.as_ref().map_or_else(|| row.label.clone(), |field| text_title(row, field)),
            None => return,
        };
        self.mode = Mode::Text(Box::new(TextEditor::new(title, key, text)));
    }

    fn text_editor(&mut self) -> Option<&mut TextEditor> {
        match &mut self.mode {
            Mode::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn selected_text(&self) -> Option<&str> {
        match &self.mode {
            Mode::Text(text) => text.selected_text(),
            _ => None,
        }
    }

    pub fn clear_selection(&mut self) {
        if let Some(text) = self.text_editor() {
            text.clear_selection();
        }
    }

    pub fn cut(&mut self) -> Option<String> {
        self.text_editor()?.cut()
    }

    pub fn click(&mut self, x: u16, y: u16) -> bool {
        self.text_editor().is_some_and(|text| text.click(x, y))
    }

    pub fn drag(&mut self, x: u16, y: u16) {
        if let Some(text) = self.text_editor() {
            text.drag(x, y);
        }
    }

    pub fn list_loading(&mut self, choosing: Choosing, request: u64) {
        if let Some(field) = self.current().and_then(|row| row.field.clone()) {
            self.mode = Mode::List(List::loading(field, choosing, request));
            self.follow = true;
        }
    }

    pub fn list_accounts(&mut self, field: Field, accounts: Vec<String>) {
        self.mode = Mode::List(List::accounts(field, accounts));
        self.follow = true;
    }

    pub fn settle(&mut self, asking: impl Fn(&Mode) -> bool) {
        if asking(&self.mode) {
            self.mode = Mode::Rows;
        }
    }

    pub fn awaits(&self, request: u64) -> bool {
        matches!(&self.mode, Mode::List(list) if list.loading == Some(request))
    }

    pub fn answer(&mut self, answer: runtime::Result<runtime::Answer>) -> runtime::Result<()> {
        let Mode::List(list) = std::mem::replace(&mut self.mode, Mode::Rows) else {
            return Ok(());
        };
        let typed = list.choosing == Choosing::Models
            && self.content.provider().is_some_and(|key| key.adapter().takes_typed_model());
        let mut filled = match answer {
            Ok(runtime::Answer::Models(models)) => List::models(list.field, models, typed),
            Ok(runtime::Answer::ModelProviders(providers)) => List::providers(list.field, providers),
            Ok(
                runtime::Answer::ConnectionTested
                | runtime::Answer::Inspection(_)
                | runtime::Answer::LoggedIn
                | runtime::Answer::LoggedOut
                | runtime::Answer::Branched(_)
                | runtime::Answer::Listed(_)
                | runtime::Answer::Saved(_)
                | runtime::Answer::Transcribed(_)
                | runtime::Answer::Read(..)
                | runtime::Answer::Tail { .. }
                | runtime::Answer::Searched(_)
                | runtime::Answer::Alerted,
            ) => return Ok(()),
            Err(error) if typed => {
                List { note: Some(error.to_string()), ..List::models(list.field, Vec::new(), typed) }
            }
            Err(error) => return Err(error),
        };
        if !list.search.is_empty() {
            filled.search = list.search;
            filled.cursor = 0;
        }
        self.mode = Mode::List(filled);
        self.follow = true;
        Ok(())
    }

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

    pub fn popup(&self) -> Option<&Popup> {
        match &self.mode {
            Mode::Act(popup) | Mode::Name { popup, .. } | Mode::Delete { popup, .. } | Mode::Switch { popup, .. } => {
                Some(popup)
            }
            Mode::Text(text) => text.asking.as_ref(),
            _ => None,
        }
    }

    fn popup_mut(&mut self) -> Option<&mut Popup> {
        match &mut self.mode {
            Mode::Act(popup) | Mode::Name { popup, .. } | Mode::Delete { popup, .. } | Mode::Switch { popup, .. } => {
                Some(popup)
            }
            _ => None,
        }
    }

    pub fn takes_input(&self) -> bool {
        match &self.mode {
            Mode::Edit(_) | Mode::Name { .. } | Mode::Text(_) => true,
            Mode::List(list) => matches!(list.choosing, Choosing::Books { .. }),
            _ => false,
        }
    }

    pub fn refuse(&mut self, text: &str) -> bool {
        match &mut self.mode {
            Mode::Edit(_) | Mode::Text(_) | Mode::List(_) => self.refusal = Some(text.to_owned()),
            Mode::Name { popup, .. } => popup.error = Some(text.to_owned()),
            _ => return false,
        }
        true
    }

    pub fn takes_text(&self) -> bool {
        match &self.mode {
            Mode::Rows => self.filtering(),
            Mode::Edit(_) => self.field().is_some_and(Field::pastes),
            Mode::Name { popup, .. } => popup.takes_text(),
            Mode::List(list) => list.narrows(),
            Mode::Text(text) => text.asking.is_none(),
            _ => false,
        }
    }

    pub fn paste(&mut self, text: &str) {
        let pastes = self.takes_text();
        match &mut self.mode {
            Mode::Rows if pastes => {
                if let Some(filter) = self.content.filter_mut() {
                    filter.paste(text);
                    self.refilter();
                }
            }
            Mode::Edit(editor) if pastes => editor.insert_str(&line_breaks(text)),
            Mode::Text(written) if pastes => written.paste(text),
            Mode::Name { popup, .. } => popup.paste(text),
            Mode::List(list) if list.narrows() => {
                list.search.paste(text);
                list.cursor = 0;
                list.offset = 0;
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, height: usize) -> Command {
        let visible = height.max(1);
        let command = match std::mem::replace(&mut self.mode, Mode::Rows) {
            Mode::Rows => self.rows_key(key, visible),
            Mode::Act(popup) => self.act_key(key, popup),
            Mode::Name { ask, popup, back } => self.name_key(key, ask, popup, back),
            Mode::Delete { popup, back } => self.delete_key(key, popup, back),
            Mode::Switch { kind, name, answers, popup } => self.switch_key(key, kind, name, answers, popup),
            Mode::List(list) => self.list_key(key, list, visible),
            Mode::Edit(editor) => self.edit_key(key, editor),
            Mode::Text(text) => self.text_key(key, text, visible),
        };
        let submits = key.modifiers.is_empty()
            && match self.mode {
                Mode::Text(_) => key.code == KeyCode::Esc,
                _ => matches!(key.code, KeyCode::Enter | KeyCode::Esc),
            };
        if submits || !matches!(self.mode, Mode::Edit(_) | Mode::Text(_)) {
            self.refusal = None;
        }
        command
    }

    pub fn open_entry(&mut self, index: usize) {
        self.content.open(index);
        self.cursor = 0;
        self.offset = 0;
        self.follow = true;
        self.rebuild();
    }

    fn close_entry(&mut self) -> bool {
        let Some(index) = self.content.back() else {
            return false;
        };
        self.rebuild();
        let row = self.entry_row(Some(index)).or_else(|| self.rows.iter().position(|row| row.entry.is_some()));
        self.cursor = row.unwrap_or_else(|| self.first());
        self.follow = true;
        true
    }

    fn entry_row(&self, index: Option<usize>) -> Option<usize> {
        self.rows.iter().position(|row| row.entry.as_ref().is_some_and(|entry| entry.index == index))
    }

    fn filtering(&self) -> bool {
        self.on_rows && self.content.opened().is_none() && self.field().is_some_and(|field| self.content.filters(field))
    }

    fn filter_text(&self) -> Option<&str> {
        if self.content.opened().is_some() {
            return None;
        }
        self.content.filter().map(Search::text).filter(|text| !text.is_empty())
    }

    fn refilter(&mut self) {
        let was = self.entry().map(|(entry, _)| entry.index);
        self.rebuild();
        if let Some(was) = was {
            let row = self.entry_row(was).or_else(|| self.rows.iter().position(|row| row.entry.is_some()));
            self.cursor = row.unwrap_or(self.cursor);
        }
        self.follow = true;
    }

    fn clear_filter(&mut self) -> bool {
        if self.filter_text().is_none() {
            return false;
        }
        if let Some(filter) = self.content.filter_mut() {
            filter.clear();
        }
        self.refilter();
        true
    }

    pub fn cover(&mut self) {
        if let Some(filter) = self.content.filter_mut().filter(|filter| !filter.is_empty()) {
            filter.clear();
            self.rebuild();
        }
    }

    fn sort(&mut self, reverse: bool) -> Command {
        let Some(action) = self.content.sort(self.category, reverse) else {
            return Command::None;
        };
        self.landing = self.entry().and_then(|(entry, _)| entry.index);
        Command::Do(action)
    }

    fn rows_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let chord = key.modifiers == KeyModifiers::CONTROL;
        let visible = visible.saturating_sub(usize::from(self.filter_text().is_some())).max(1);
        match key.code {
            KeyCode::Char('o') if chord => return self.sort(false),
            KeyCode::Char('t') if chord => return self.sort(true),
            KeyCode::Esc if self.close_entry() => {}
            KeyCode::Esc if self.clear_filter() => {}
            KeyCode::Esc => return Command::Back,
            KeyCode::Left => self.on_rows = false,
            KeyCode::Right => self.on_rows = true,
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.page(-(visible as isize)),
            KeyCode::PageDown => self.page(visible as isize),
            KeyCode::Enter if self.on_rows => return self.change(),
            KeyCode::Tab if self.on_rows && key.modifiers.is_empty() => self.mode = self.menu(0),
            _ if self.filtering() => {
                let typed = self.content.filter_mut().is_some_and(|filter| filter.handle_key(key) == Some(true));
                if typed {
                    self.refilter();
                }
            }
            _ => {}
        }
        Command::None
    }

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
        let count = self.content.categories().len();
        let next = nearest_row(target, delta, count, |i| self.content.offered(i));
        if next != self.category && self.content.offered(next) {
            self.highlight(next);
        }
    }

    fn page(&mut self, rows: isize) {
        let offset = if self.on_rows { &mut self.offset } else { &mut self.category_offset };
        *offset = offset.saturating_add_signed(rows);
    }

    pub fn wheel(&mut self, x: u16, y: u16, rows: isize, window: Rect) {
        if self.popup().is_some() {
            return;
        }
        if !(window.y..window.bottom()).contains(&y) {
            return;
        }
        if let Some(text) = self.text_editor() {
            return text.scroll(rows);
        }
        let categories = x < window.x + self.category_width(window.width);
        let offset = match &mut self.mode {
            _ if categories => &mut self.category_offset,
            Mode::List(list) => &mut list.offset,
            _ => &mut self.offset,
        };
        *offset = offset.saturating_add_signed(rows);
    }

    fn change_entry(&mut self) -> Command {
        let Some((entry, field)) = self.entry() else {
            return Command::None;
        };
        if field.control == Control::Checkboxes {
            return entry.index.and_then(|index| toggle(field, index)).map_or(Command::None, Command::Do);
        }
        if adds_names(field.control) {
            self.mode = match entry.index {
                Some(_) => self.menu(0),
                None => Mode::List(List::adding(field.clone(), field.options.clone())),
            };
            self.follow = true;
            return Command::None;
        }
        if entry.index.is_none() {
            let mut list = field.value.as_array().cloned().unwrap_or_default();
            let blank = match (&field.target, field.control) {
                (Target::Item(Kind::LoreBook, ..), _) => json!({}),
                (_, Control::TextList) => json!(""),
                _ => json!({"text": "", "enabled": true}),
            };
            list.push(blank);
            return Command::Do(Action::AddEntry(field.target.clone(), Value::Array(list)));
        }
        if entry.checkbox.is_empty() {
            return match entry.actions.first() {
                Some(&action) => self.run_entry(action, None),
                None => Command::None,
            };
        }
        if entry.locked {
            return Command::None;
        }
        let flip = |list: &mut Vec<Value>, index: usize| {
            let enabled = list[index]["enabled"] == Value::Bool(true);
            list[index]["enabled"] = Value::Bool(!enabled);
        };
        self.set_entry(flip).map_or(Command::None, Command::Do)
    }

    fn run_entry(&mut self, action: EntryAction, back: Option<usize>) -> Command {
        let text = |key: &str| {
            let (entry, field) = self.entry()?;
            let item = field.value.get(entry.index?)?;
            let value = if item.is_string() { item } else { item.get(key)? };
            Some(value.as_str().unwrap_or_default().to_owned())
        };
        match action {
            EntryAction::Edit => {
                if let Some(index) = self.entry().and_then(|(entry, _)| entry.index) {
                    self.open_entry(index);
                }
            }
            EntryAction::Duplicate => {
                let duplicated = self.set_entry(|list, index| {
                    let mut copy = list[index].clone();
                    if let Value::Object(fields) = &mut copy {
                        fields.shift_remove("uid");
                    }
                    list.insert(index + 1, copy);
                });
                let Some(action) = duplicated else {
                    return Command::None;
                };
                self.landing = self.entry().and_then(|(entry, _)| entry.index).map(|index| index + 1);
                return Command::Do(action);
            }
            EntryAction::MoveToBook | EntryAction::CopyToBook => {
                if let Some((entry, field)) = self.entry()
                    && let Some(index) = entry.index
                {
                    let moving = action == EntryAction::MoveToBook;
                    self.mode = Mode::List(List::books(field.clone(), Choosing::Books { index, moving, back }));
                    self.follow = true;
                }
            }
            EntryAction::MoveUp | EntryAction::MoveDown => {
                let up = action == EntryAction::MoveUp;
                let moved = self.set_entry(|list, index| {
                    let other = if up { index.checked_sub(1) } else { Some(index + 1) };
                    if let Some(other) = other.filter(|&other| other < list.len()) {
                        list.swap(index, other);
                    }
                });
                let Some(action) = moved else {
                    return Command::None;
                };
                self.cursor = if up { self.cursor.saturating_sub(1) } else { self.cursor + 1 };
                self.follow = true;
                return Command::Do(action);
            }
            EntryAction::EditPrefix | EntryAction::EditText => {
                let key = if action == EntryAction::EditPrefix { "prefix" } else { "text" };
                if let Some(text) = text(key) {
                    self.open_text(Some(key), text);
                }
            }
            EntryAction::Delete => self.ask_delete(back),
            EntryAction::Remove => {
                let removed = self.set_entry(|list, index| {
                    list.remove(index);
                });
                return removed.map_or(Command::None, Command::Do);
            }
        }
        Command::None
    }

    fn change(&mut self) -> Command {
        if self.entry().is_some() {
            return self.change_entry();
        }
        if let Some(action) = self.current().and_then(|row| row.runs.clone()) {
            return Command::Do(action);
        }
        let Some(field) = self.current().and_then(|row| row.field.clone()) else {
            return match self.actions().into_iter().next() {
                Some(act) => self.run(act, None),
                None => Command::None,
            };
        };
        match field.control {
            Control::Boolean => {
                let flipped = !field.value.as_bool().unwrap_or(false);
                Command::Do(Action::Set(field.target, Value::Bool(flipped)))
            }
            control if lists(control) => Command::None,
            Control::ModelPicker => Command::Do(Action::PickModel(field.target)),
            Control::ModelProviderPicker => Command::Do(Action::PickModelProvider(Box::new(field))),
            Control::Account => match self.content.provider() {
                Some(provider) => Command::Do(Action::PickAccount(provider, Box::new(field))),
                None => Command::None,
            },
            Control::Login => {
                self.mode = Mode::List(List::login(field));
                self.follow = true;
                Command::None
            }
            _ if field.picks() => {
                self.mode = Mode::List(List::options(field));
                self.follow = true;
                Command::None
            }
            Control::TextArea => {
                self.open_text(None, field.text());
                Command::None
            }
            _ => {
                self.edit(field.text());
                Command::None
            }
        }
    }

    fn menu(&self, cursor: usize) -> Mode {
        let labels: Vec<String> = self.actions().iter().map(Act::label).collect();
        if labels.is_empty() {
            return Mode::Rows;
        }
        let cursor = cursor.min(labels.len() - 1);
        Mode::Act(Popup { cursor, ..Popup::menu(labels) })
    }

    fn back(&mut self, back: Option<usize>) {
        self.mode = back.map_or(Mode::Rows, |at| self.menu(at));
    }

    fn ask_name(&mut self, ask: Ask, text: String, back: Option<usize>) {
        self.mode = Mode::Name { ask, popup: Popup::field(ask.title(), text), back };
    }

    fn ask_delete(&mut self, back: Option<usize>) {
        if let Some((question, line, _)) = self.deletion() {
            self.mode = Mode::Delete { popup: Popup::confirm(question, line), back };
        }
    }

    fn act_key(&mut self, key: KeyEvent, mut popup: Popup) -> Command {
        let acts = self.actions();
        if acts.is_empty() {
            return Command::None;
        }
        popup.items = acts.iter().map(Act::label).collect();
        popup.cursor = popup.cursor.min(acts.len() - 1);
        match popup.handle_key(key) {
            Outcome::Chose(at) => return self.run(acts[at].clone(), Some(at)),
            Outcome::Back => {}
            Outcome::None | Outcome::Gave(_) => self.mode = Mode::Act(popup),
        }
        Command::None
    }

    fn run(&mut self, act: Act, back: Option<usize>) -> Command {
        if let Act::Entry(action) = act {
            return self.run_entry(action, back);
        }
        let Some(row) = self.current() else {
            return Command::None;
        };
        match self.content.run(row, act) {
            Some(Run::Name(ask, text)) => self.ask_name(ask, text, back),
            Some(Run::Delete) => self.ask_delete(back),
            Some(Run::Do(action)) => return Command::Do(action),
            None => {}
        }
        Command::None
    }

    fn name_key(&mut self, key: KeyEvent, ask: Ask, mut popup: Popup, back: Option<usize>) -> Command {
        let outcome = popup.handle_key(key);
        let Some(row) = self.current() else {
            return Command::None;
        };
        let action = match outcome {
            Outcome::Back => {
                self.back(back);
                return Command::None;
            }
            Outcome::Gave(text) => {
                let given = text.trim().to_owned();
                if given.is_empty() {
                    Some(Action::Fail(Failure::refusal(NAME_REQUIRED)))
                } else {
                    self.content.named(row, ask, given)
                }
            }
            Outcome::None | Outcome::Chose(_) => None,
        };
        self.mode = Mode::Name { ask, popup, back };
        action.map_or(Command::None, Command::Do)
    }

    fn delete_key(&mut self, key: KeyEvent, mut popup: Popup, back: Option<usize>) -> Command {
        match popup.handle_key(key) {
            Outcome::Chose(popup::DELETE) => return self.delete(),
            Outcome::Chose(_) => {}
            Outcome::Back => self.back(back),
            Outcome::None | Outcome::Gave(_) => self.mode = Mode::Delete { popup, back },
        }
        Command::None
    }

    fn delete(&self) -> Command {
        match self.deletion() {
            Some((_, _, action)) => Command::Do(action),
            None => Command::None,
        }
    }

    fn deletion(&self) -> Option<(String, Option<String>, Action)> {
        if let Some((entry, _)) = self.entry() {
            let text = entry.text.clone();
            let action = self.set_entry(|list, index| {
                list.remove(index);
            })?;
            return Some((DELETE_ENTRY.to_owned(), Some(text), action));
        }
        self.current().and_then(|row| self.content.deletion(row))
    }

    fn switch_key(
        &mut self,
        key: KeyEvent,
        kind: Kind,
        name: Option<String>,
        answers: Vec<Answer>,
        mut popup: Popup,
    ) -> Command {
        match popup.handle_key(key) {
            Outcome::Chose(at) => match answers.get(at) {
                Some(Answer::Discard) => return Command::Do(Action::Select(kind, name, true)),
                Some(Answer::SaveThen) => return Command::Do(Action::SaveThenSelect(kind, name)),
                _ => {}
            },
            Outcome::Back => {}
            Outcome::None | Outcome::Gave(_) => self.mode = Mode::Switch { kind, name, answers, popup },
        }
        Command::None
    }

    fn list_key(&mut self, key: KeyEvent, mut list: List, visible: usize) -> Command {
        let visible = list.search.listed(visible).max(1);
        let shown = list.shown().len();
        let narrows = list.narrows();
        match key.code {
            KeyCode::Up => list.cursor = list.cursor.saturating_sub(1),
            KeyCode::Down => list.cursor = (list.cursor + 1).min(shown.saturating_sub(1)),
            KeyCode::PageUp => list.offset = list.offset.saturating_sub(visible),
            KeyCode::PageDown => list.offset += visible,
            KeyCode::Enter if list.adds_account() => {
                self.ask_name(Ask::Account, String::new(), None);
                return Command::None;
            }
            KeyCode::Enter => {
                let Some(choice) = list.shown().get(list.cursor).map(|choice| choice.value.clone()) else {
                    self.mode = Mode::List(list);
                    return Command::None;
                };
                if list.choosing == Choosing::Login {
                    return login(list.field, &choice);
                }
                if let Choosing::Books { index, moving, .. } = list.choosing {
                    let command = send(&list.field, index, &choice, moving);
                    self.mode = Mode::List(list);
                    return command;
                }
                return choose(list.field, choice);
            }
            KeyCode::Esc if narrows && !list.search.is_empty() => {
                list.search.clear();
                list.cursor = 0;
                list.offset = 0;
            }
            KeyCode::Esc => {
                if let Choosing::Books { back, .. } = list.choosing {
                    self.back(back);
                }
                return Command::None;
            }
            _ if narrows && list.search.handle_key(key) == Some(true) => {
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

    fn text_key(&mut self, key: KeyEvent, mut text: Box<TextEditor>, visible: usize) -> Command {
        let command = match text.handle_key(key, visible) {
            Typed::Close => return Command::None,
            Typed::Save => {
                self.refusal = None;
                self.save(&text)
            }
            Typed::None => Command::None,
        };
        self.mode = Mode::Text(text);
        command
    }

    fn save(&self, text: &TextEditor) -> Command {
        let written = text.text().to_owned();
        if let Some(key) = text.key {
            let set = self.set_entry(|list, index| put(&mut list[index], key, written));
            return set.map_or(Command::None, Command::Do);
        }
        let Some(field) = self.field() else {
            return Command::None;
        };
        Command::Do(match field.parse(&written) {
            Ok(value) => Action::Set(field.target.clone(), value),
            Err(reason) => Action::Fail(Failure::refusal(reason)),
        })
    }

    fn edit_key(&mut self, key: KeyEvent, mut editor: Editor) -> Command {
        let Some(field) = self.field().cloned() else {
            return Command::None;
        };
        match key.code {
            KeyCode::Enter if key.modifiers.is_empty() => {
                let text = editor.text().to_owned();
                self.mode = Mode::Edit(editor);
                return Command::Do(match (field.parse(&text), field.target) {
                    (_, Target::Credential(provider, account)) => Action::SetCredential(provider, account, text),
                    (Ok(value), target) => Action::Set(target, value),
                    (Err(reason), _) => Action::Fail(Failure::refusal(reason)),
                });
            }
            KeyCode::Esc => return Command::None,
            KeyCode::Tab | KeyCode::BackTab => {}
            KeyCode::Up | KeyCode::Down if key.modifiers.is_empty() && field.step.is_some() => {
                if let Some(text) = field.stepped(editor.text(), key.code == KeyCode::Up) {
                    let end = text.len();
                    editor.set(text, end);
                }
            }
            _ if inserted(&key).is_some_and(|c| {
                let (at, after) = editor.insertion();
                !field.admits(c, at, after)
            }) => {}
            _ => {
                editor.handle_key(key);
                self.follow = true;
            }
        }
        self.mode = Mode::Edit(editor);
        Command::None
    }

    fn category_width(&self, columns: u16) -> u16 {
        let longest = self.content.categories().into_iter().map(width).max();
        let wanted = longest.unwrap_or(0) as u16 + LIST_CHROME;
        wanted.clamp(LIST_CHROME + 1, (columns / 2).max(LIST_CHROME + 1))
    }

    pub fn name(&self) -> Cow<'_, str> {
        match &self.mode {
            Mode::Text(text) => Cow::Borrowed(&text.title),
            _ => self.content.name(self.category),
        }
    }

    pub fn footer(&self) -> Footer {
        let keys = match &self.mode {
            Mode::Rows => {
                let keys = if !self.on_rows {
                    "← →: switch pane"
                } else if self.entry().is_some_and(|(entry, _)| entry.locked) {
                    "tab: actions"
                } else if !self.actions().is_empty() {
                    "enter: change, tab: actions"
                } else if (self.field()).is_some_and(|field| !lists(field.control) || self.entry().is_some())
                    || self.current().is_some_and(|row| row.runs.is_some())
                {
                    "enter: change"
                } else {
                    "← →: switch pane"
                };
                let escape = if self.content.opened().is_some() {
                    "back"
                } else if self.filter_text().is_some() {
                    "clear"
                } else {
                    "close"
                };
                return Footer { note: self.note(), keys: format!("{keys}, esc: {escape}") };
            }
            Mode::Act(popup) | Mode::Name { popup, .. } | Mode::Delete { popup, .. } | Mode::Switch { popup, .. } => {
                popup.keys()
            }
            Mode::List(list) => match list.choosing {
                _ if list.previews() => "↑↓: preview, enter: choose, esc: cancel",
                Choosing::Models if !list.search.is_empty() => "enter: set, esc: clear",
                Choosing::Models => "enter: set, esc: back",
                Choosing::Additions => "enter: add, esc: back",
                Choosing::Books { .. } if !list.search.is_empty() => "enter: choose, esc: clear",
                Choosing::Options | Choosing::Accounts | Choosing::Login | Choosing::Books { .. } => {
                    "enter: choose, esc: back"
                }
            },
            Mode::Edit(_) => "enter: save, esc: cancel",
            Mode::Text(text) => text.keys(),
        };
        Footer { note: self.note(), keys: keys.to_owned() }
    }

    fn note(&self) -> Option<Line<'static>> {
        if let Some(refusal) = &self.refusal {
            return Some(Line::styled(refusal.clone(), fg(P.error)));
        }
        let note = self.current().and_then(|row| row.note.clone()).filter(|note| !note.is_empty());
        note.map(Line::raw)
    }

    fn row_lines(&mut self, columns: usize) -> (Vec<Line<'static>>, usize, usize) {
        let status = self.content.status(self.category);
        let mut lines: Vec<Line<'static>> = status.into_iter().flat_map(|line| [line, Line::default()]).collect();
        let (mut marked, mut followed) = (0, 0);
        let secret = self.field().is_some_and(|field| field.control == Control::Secret);
        for (i, (row, &nested)) in self.rows.iter().zip(&self.nested).enumerate() {
            if i != self.cursor {
                lines.push(row_line(row, nested, columns));
                continue;
            }
            marked = lines.len();
            followed = marked;
            let Mode::Edit(editor) = &mut self.mode else {
                lines.push(row_line(row, nested, columns));
                continue;
            };
            let name = row_name(row, nested);
            let inline = width(&name) + 2;
            let (x, below) = if columns >= inline + 8 { (inline, false) } else { (4, true) };
            let field_width = columns.saturating_sub(x).max(1);
            editor.set_width(field_width);
            let shown = if secret { editor.masked() } else { editor.clone() };
            if below {
                lines.push(Line::raw(name.clone()));
            }
            followed = lines.len() + shown.cursor_row(field_width);
            for (r, range) in shown.layout(field_width).into_iter().enumerate() {
                let lead = if r == 0 && !below { format!("{name}  ") } else { " ".repeat(x) };
                let mut line = shown.row(range, true);
                line.spans.insert(0, Span::raw(lead));
                lines.push(line);
            }
        }
        (lines, marked, followed)
    }

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        if let Some(text) = self.text_editor() {
            return text.render(buffer, window);
        }
        let lists = window.height;
        let category_width = self.category_width(window.width);
        let categories = Rect::new(window.x, window.y, category_width, lists);
        let divider = window.x + category_width;
        let right = Rect::new(divider + 1, window.y, window.width.saturating_sub(category_width + 1), lists);
        let visible = usize::from(lists);
        let names: Vec<Line> = (self.content.categories().into_iter().enumerate())
            .map(|(i, name)| if self.content.offered(i) { Line::raw(name) } else { Line::styled(name, fg(P.muted)) })
            .collect();
        let follow = std::mem::take(&mut self.follow) || self.popup().is_some();
        if follow && !self.on_rows {
            self.category_offset = follow_row(self.category_offset, self.category, visible, names.len());
        }
        self.category_offset = (self.category_offset).min(names.len().saturating_sub(visible));
        draw_list(buffer, categories, &names, self.category_offset, Some(self.category), Some(band()), false);
        let row = self.category.wrapping_sub(self.category_offset);
        if self.on_rows && row < visible {
            let blank = " ".repeat(usize::from(MARKER_WIDTH));
            buffer.set_string(categories.x, categories.y + row as u16, blank, band());
        }
        for y in window.y..window.y + lists {
            buffer[(divider, y)].set_symbol("│").set_style(fg(P.border));
        }
        let right = match &mut self.mode {
            Mode::List(list) => list.search.draw(buffer, right),
            _ if self.content.opened().is_some() => right,
            _ => self.content.filter_mut().map_or(right, |filter| filter.draw(buffer, right)),
        };
        let visible = usize::from(right.height);
        let (lines, marked, followed, banded) = if matches!(self.mode, Mode::Edit(_) | Mode::List(_)) {
            fitted(
                right,
                |columns| {
                    let columns = columns.saturating_sub(usize::from(MARKER_WIDTH));
                    if let Mode::List(list) = &self.mode {
                        let (lines, cursor) = list.lines(columns);
                        (lines, cursor, cursor, true)
                    } else {
                        let (lines, marked, followed) = self.row_lines(columns);
                        (lines, Some(marked), Some(followed), false)
                    }
                },
                |built| built.0.len(),
            )
        } else {
            let total = 2 * usize::from(self.content.status(self.category).is_some()) + self.rows.len();
            let columns = usize::from(box_columns(right, total).saturating_sub(MARKER_WIDTH));
            let (lines, marked, followed) = self.row_lines(columns);
            (lines, Some(marked), Some(followed), true)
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
        draw_list(buffer, right, &lines, *offset, marked, banded.then(band), true);
        let anchor = marked.and_then(|marked| marked.checked_sub(*offset)).filter(|&row| row < visible);
        if let (Some(row), Some(popup)) = (anchor, self.popup_mut()) {
            popup.draw(buffer, window, (right.x + MARKER_WIDTH, right.y + row as u16));
        }
    }
}

fn login(field: Field, choice: &Value) -> Command {
    let Target::Login(provider, account) = field.target else {
        return Command::None;
    };
    let method = |method| Action::Login { provider, account: account.clone(), method };
    Command::Do(match choice.as_str() {
        Some("browser") => method(Method::Browser),
        Some("device") => method(Method::Device),
        Some("logout") => Action::Logout { provider, account },
        Some("cancel") => Action::CancelLogin,
        _ => return Command::None,
    })
}

fn send(field: &Field, index: usize, to: &Value, moving: bool) -> Command {
    match (&field.target, to.as_str()) {
        (Target::Item(Kind::LoreBook, book, _), Some(to)) => {
            Command::Do(Action::SendLoreEntry { book: book.clone(), index, to: to.to_owned(), moving })
        }
        _ => Command::None,
    }
}

fn choose(field: Field, value: Value) -> Command {
    if let Target::Select(kind) = field.target
        && value == field.value
        && kind != Kind::Character
    {
        return Command::None;
    }
    Command::Do(Action::Set(field.target, value))
}
