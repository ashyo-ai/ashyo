//! The settings and library box.

use ashyo::auth::Method;
use ashyo::config::{ColorScheme, Kind, ProviderKey};
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime;
use ashyo::view::{Control, EntryAction, ListEntry};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use serde_json::{Value, json};
use strum::IntoStaticStr;

use super::app::{Action, Command, Failure};
use super::completion::{CURRENT_MODEL, LOADING_MODELS, MODEL_ROWS, NO_MODELS};
use super::editor::{Editor, inserted};
use super::field::{self, Field, Row, Section, Target};
use super::format::{self, fitting, width, wrap_words};
use super::scroll::{LIST_CHROME, MARKER_WIDTH, draw_list, fitted, follow_row, nearest_row};
use super::settings::{LOGIN_BLOCKED, LOGIN_DONE, LOGIN_PENDING};
use super::theme::{P, band, bold, fg};

/// The two rows describing the highlighted row.
const DESCRIPTION_ROWS: u16 = 2;

/// The keys of a box's delete question in its title row.
pub const DELETE_KEYS: &str = "enter: answer, tab: next, esc: keep";

/// The answer a box's delete question shows, keep first as `[y/N]` defaults to it.
pub fn delete_answer(yes: bool) -> &'static str {
    if yes { "delete" } else { "keep" }
}

/// The rule over the description rows, and those.
const CHROME: u16 = 1 + DESCRIPTION_ROWS;

/// When every provider is listed already.
pub const NOTHING_TO_ADD: &str = "Nothing left to add.";

/// While the providers are listed.
pub const LOADING: &str = "Loading...";

pub const NAME_REQUIRED: &str = "Name is required.";

pub const CARD_PATH: &str = "Path to a .json or .png file.";

/// The question a checkbox list's entry's Delete asks, its text under it.
pub const DELETE_ENTRY: &str = "Delete this entry?";

/// A child's blanks: a row's under its section's heading's text, a checkbox list's entry's under its row's name.
const INDENT: &str = "  ";

/// The last choice of the Account row's list, asking the new account's name.
pub const ADD_ACCOUNT: &str = "Add account…";

/// The Login row's list for an account logged out.
pub const LOG_IN_BROWSER: &str = "Log in with the browser";

pub const LOG_IN_DEVICE: &str = "Log in with a device code";

/// The Login row's list for an account logged in.
pub const LOG_OUT: &str = "Log out";

/// The Login row's empty list while another account's login is pending.
pub const NOTHING_TO_START: &str = "Nothing to start while another login is pending.";

/// The Login row's list while a login is pending.
pub const CANCEL_LOGIN: &str = "Cancel login";

/// What deleting an account does, under its question.
pub const ACCOUNT_DELETION: &str = "Presets and chats using this account will have none.";

/// The appearance preference whose list previews each scheme as its highlight moves.
const COLOR_SCHEME: &str = "color_scheme";

pub trait Content {
    const NAME: &'static str;

    fn categories(&self) -> Vec<&'static str>;

    /// Whether the category at `index` can be highlighted.
    fn offered(&self, index: usize) -> bool;

    /// The tab at `index`, which only the board lays out.
    fn sections(&self, index: usize) -> Vec<Section>;

    /// The line over the rows of the category at `index`, if any.
    fn status(&self, index: usize) -> Option<Line<'static>>;

    /// In the order Tab cycles it.
    fn actions(&self, row: &Row) -> Vec<Act>;

    fn run(&self, row: &Row, act: Act) -> Option<Run>;

    /// `text` is never blank.
    fn named(&self, row: &Row, ask: Ask, text: String) -> Option<Action>;

    /// The question, the line under it, and the deletion.
    fn deletion(&self, row: &Row) -> Option<(String, Option<String>, Action)>;

    /// The provider whose accounts an Account row lists.
    fn provider(&self) -> Option<ProviderKey>;
}

pub enum Run {
    Ask(Mode),
    Do(Action),
}

/// In Tab's cycling order; a selection's preset actions appear only where they apply.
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
    New,
    ImportCard,
    RenameAccount,
    DeleteAccount,
    /// The model provider id to take out of the list.
    Remove(String),
    /// What a checkbox list's entry offers.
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
            Act::Test => "Test connection".to_owned(),
            Act::Reset => "Reset".to_owned(),
            Act::New => "New".to_owned(),
            Act::ImportCard => "Import card".to_owned(),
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

/// The account an Account row names, if any.
pub fn account(row: &Row) -> Option<(&Field, &str)> {
    let field = row.field.as_ref().filter(|f| f.control == Control::Account)?;
    Some((field, field.value.as_str()?))
}

/// Renaming and deleting the account the row names.
pub fn account_actions(row: &Row) -> Vec<Act> {
    match account(row) {
        Some(_) => vec![Act::RenameAccount, Act::DeleteAccount],
        None => Vec::new(),
    }
}

/// Rename asks the new name, Delete asks first.
pub fn account_run(row: &Row, act: &Act) -> Option<Run> {
    let (_, name) = account(row)?;
    match act {
        Act::RenameAccount => Some(Run::Ask(Mode::Name { ask: Ask::Rename, text: name.to_owned() })),
        Act::DeleteAccount => Some(Run::Ask(Mode::Delete(false))),
        _ => None,
    }
}

/// An account renamed, or one added and named in the row's field.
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

/// The question, by the account's name, with what presets and chats naming it are left with.
pub fn account_deletion(row: &Row, provider: Option<ProviderKey>) -> Option<(String, Option<String>, Action)> {
    let (_, name) = account(row)?;
    let action = Action::DeleteAccount(provider?, name.to_owned());
    Some((format!("Delete {name}?"), Some(ACCOUNT_DELETION.to_owned()), action))
}

/// Sets `field` to its list less the model provider with `id`.
pub fn removal(field: &Field, id: &str) -> Action {
    let mut listed = field.value.as_array().cloned().unwrap_or_default();
    listed.retain(|value| value.as_str() != Some(id));
    Action::Set(field.target.clone(), Value::Array(listed))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    SaveAs,
    Rename,
    /// A new library item of the kind with this singular.
    New(&'static str),
    /// The path of a character card to import.
    Import,
    /// A new account of the row's provider, named in its field once added.
    Account,
    /// The prefix of a checkbox list's entry, kept as typed, blank or not.
    Prefix,
}

impl Ask {
    /// The prompt's words in the title row, and the verb Enter does.
    fn words(self) -> (String, &'static str) {
        match self {
            Ask::SaveAs => ("save as".to_owned(), "save"),
            Ask::Rename => ("rename".to_owned(), "rename"),
            Ask::New(singular) => (format!("new {}", singular.to_lowercase()), "create"),
            Ask::Import => ("import card".to_owned(), "import"),
            Ask::Account => ("account".to_owned(), "add"),
            Ask::Prefix => ("prefix".to_owned(), "set"),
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
    fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choosing {
    Options,
    /// Narrowed by what is typed, as the model picker lists them.
    Models,
    /// The model providers not yet listed.
    Providers,
    /// The provider's accounts, none, and adding one, last.
    Accounts,
    /// What an account's login can do in its state.
    Login,
}

/// `description` is muted beside the label, `tail` muted at the end.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub value: Value,
    pub label: String,
    pub description: String,
    pub tail: String,
}

/// `loading` is the number of the listing awaited, `choices` empty meanwhile.
#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub field: Field,
    pub choosing: Choosing,
    pub choices: Vec<Choice>,
    pub text: String,
    pub cursor: usize,
    pub offset: usize,
    pub loading: Option<u64>,
}

impl List {
    /// The narrowing text empty and nothing loading.
    fn new(field: Field, choosing: Choosing, choices: Vec<Choice>, cursor: usize) -> List {
        List { field, choosing, choices, text: String::new(), cursor, offset: 0, loading: None }
    }

    /// The highlight on the field's value.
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

    /// The accounts, `None`, then [`ADD_ACCOUNT`]; the highlight on the field's.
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

    /// Logging in two ways when logged out, out when logged in, or cancelling a pending login.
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

    /// Whether the highlight is on [`ADD_ACCOUNT`].
    fn adds_account(&self) -> bool {
        self.choosing == Choosing::Accounts && self.cursor + 1 == self.choices.len()
    }

    /// Each marked when it is the field's, with its id and its context length when known.
    fn models(field: Field, models: Vec<Model>) -> List {
        let current = field.value.as_str().unwrap_or_default().to_owned();
        let choices: Vec<Choice> = (models.into_iter())
            .map(|model| {
                let mark = if model.id == current { CURRENT_MODEL } else { "" };
                Choice {
                    label: format!("{}{mark}", model.name),
                    tail: (model.context_length).map(|length| format!("{length} context")).unwrap_or_default(),
                    value: Value::String(model.id.clone()),
                    description: model.id,
                }
            })
            .collect();
        let cursor = (choices.iter().take(MODEL_ROWS))
            .position(|choice| choice.value == Value::String(current.clone()))
            .unwrap_or(0);
        List::new(field, Choosing::Models, choices, cursor)
    }

    /// Each choice, labeled `name · id`, appends its provider at the end.
    fn providers(field: Field, providers: Vec<ModelProvider>) -> List {
        let listed: Vec<Value> = field.value.as_array().cloned().unwrap_or_default();
        let choices = (providers.into_iter())
            .filter(|provider| !listed.contains(&Value::from(provider.id.as_str())))
            .map(|provider| {
                let mut list = listed.clone();
                list.push(Value::from(provider.id.as_str()));
                let label = if provider.id == provider.name {
                    provider.name
                } else {
                    format!("{} · {}", provider.name, provider.id)
                };
                Choice { value: Value::Array(list), label, description: String::new(), tail: String::new() }
            })
            .collect();
        List::new(field, Choosing::Providers, choices, 0)
    }

    /// Models matching the trimmed text by name or id, ignoring case, at most a hundred.
    pub fn shown(&self) -> Vec<&Choice> {
        if self.choosing != Choosing::Models {
            return self.choices.iter().collect();
        }
        let text = self.text.trim().to_lowercase();
        (self.choices.iter())
            .filter(|choice| {
                choice.label.to_lowercase().contains(&text) || choice.description.to_lowercase().contains(&text)
            })
            .take(MODEL_ROWS)
            .collect()
    }

    /// Whether it lists the color schemes, each previewed as the highlight moves.
    fn previews(&self) -> bool {
        self.field.target == Target::Ui(COLOR_SCHEME)
    }

    /// With the highlighted line; with no choice, why not, the loading row while waiting.
    fn lines(&self, columns: usize) -> (Vec<Line<'static>>, Option<usize>) {
        let shown = self.shown();
        if shown.is_empty() {
            let why = match (self.choosing, self.loading) {
                (Choosing::Providers, Some(_)) => LOADING,
                (_, Some(_)) => LOADING_MODELS,
                (Choosing::Providers, None) => NOTHING_TO_ADD,
                (Choosing::Login, None) => NOTHING_TO_START,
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

#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Rows,
    /// Showing the highlighted row's action at this index in the title row.
    Act(usize),
    /// Asking for a name or a path in the title row.
    Name {
        ask: Ask,
        text: String,
    },
    /// Asking whether to delete, the answer shown deleting if true.
    Delete(bool),
    /// Asking what to do with unsaved changes of `kind` before switching to `name`, if any.
    Switch {
        kind: Kind,
        name: Option<String>,
        answers: Vec<Answer>,
        answer: usize,
    },
    List(List),
    Edit(Editor),
}

pub struct Board<C> {
    pub content: C,
    pub category: usize,
    pub category_offset: usize,
    pub on_rows: bool,
    /// The tab's sections laid out, a blank line between two an empty heading.
    pub rows: Vec<Row>,
    /// Per row, whether it sits under a heading.
    nested: Vec<bool>,
    pub cursor: usize,
    pub offset: usize,
    /// Whether the next draw brings the focused list's highlight into its window.
    follow: bool,
    pub mode: Mode,
}

fn body(height: usize) -> usize {
    height.saturating_sub(usize::from(CHROME)).max(1)
}

/// The sections' headings and rows, a blank line between two; a section with neither is left out.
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

/// `* ` before an overridden row's name, [`INDENT`] under a heading; a sub-row's checkbox
/// [`INDENT`] past its row's.
fn row_name(row: &Row, nested: bool) -> String {
    let indent = if nested { INDENT } else { "" };
    if let Some(entry) = &row.entry {
        return format!("{indent}{INDENT}{}", entry.checkbox);
    }
    let marker = if row.overridden { "* " } else { indent };
    format!("{marker}{}", row.label)
}

/// Name left, value right in its role, cut to fit; a sub-row's
/// checkbox and its entry's text, cut to fit.
fn row_line(row: &Row, nested: bool, columns: usize) -> Line<'static> {
    if let Some(entry) = &row.entry {
        let text = entry.text.lines().collect::<Vec<_>>().join(" ");
        return Line::raw(format::truncate(&format!("{} {text}", row_name(row, nested)), columns));
    }
    let Some(value) = &row.value else {
        let style = row.color.map_or_else(|| bold(P.text), fg);
        return Line::styled(format::truncate(&row.label, columns), style);
    };
    let name = row_name(row, nested);
    let name_width = width(&name);
    let value = value.lines().collect::<Vec<_>>().join(" ");
    if name_width + 2 >= columns || value.is_empty() {
        return Line::raw(format::truncate(&name, columns));
    }
    let value = format::truncate(&value, columns - name_width - 1);
    let gap = columns - name_width - width(&value);
    let style = row.color.map_or_else(Default::default, fg);
    Line::from(vec![Span::raw(name), Span::raw(" ".repeat(gap)), Span::styled(value, style)])
}

impl<C: Content> Board<C> {
    pub fn new(content: C) -> Board<C> {
        let mut this = Board {
            content,
            category: 0,
            category_offset: 0,
            on_rows: false,
            rows: Vec::new(),
            nested: Vec::new(),
            cursor: 0,
            offset: 0,
            follow: true,
            mode: Mode::Rows,
        };
        this.rebuild();
        this.cursor = this.first();
        this
    }

    /// The highlight stays on its row, or the nearest one before it that can take it.
    pub fn rebuild(&mut self) {
        (self.rows, self.nested) = lay_out(self.content.sections(self.category));
        if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
            let last = self.rows.len().saturating_sub(1);
            self.cursor = field::step(&self.rows, self.cursor.min(last), false);
            if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
                self.cursor = self.first();
            }
        }
    }

    pub fn highlight(&mut self, index: usize) {
        self.category = index;
        self.cursor = 0;
        self.offset = 0;
        self.rebuild();
        self.cursor = self.first();
    }

    /// The first row that is not a heading.
    fn first(&self) -> usize {
        field::first(&self.rows)
    }

    pub fn current(&self) -> Option<&Row> {
        self.rows.get(self.cursor).filter(|row| !row.is_heading())
    }

    /// A sub-row offers its entry's actions.
    pub fn actions(&self) -> Vec<Act> {
        match self.current() {
            Some(Row { entry: Some(entry), .. }) => entry.actions.iter().copied().map(Act::Entry).collect(),
            Some(row) => self.content.actions(row),
            None => Vec::new(),
        }
    }

    /// The highlighted sub-row's entry and its list's field.
    fn entry(&self) -> Option<(&ListEntry, &Field)> {
        let row = self.current()?;
        Some((row.entry.as_ref()?, row.field.as_ref()?))
    }

    /// The highlighted sub-row's list with its entry changed by `change`, saved to the list's target.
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

    /// Opens the highlighted row's text in its editor.
    pub fn edit(&mut self, text: String) {
        self.mode = Mode::Edit(Editor::new(text));
        self.follow = true;
    }

    pub fn list_loading(&mut self, choosing: Choosing, request: u64) {
        if let Some(field) = self.current().and_then(|row| row.field.clone()) {
            self.mode = Mode::List(List::loading(field, choosing, request));
            self.follow = true;
        }
    }

    /// Lists in place the accounts `field`'s provider has.
    pub fn list_accounts(&mut self, field: Field, accounts: Vec<String>) {
        self.mode = Mode::List(List::accounts(field, accounts));
        self.follow = true;
    }

    pub fn awaits(&self, request: u64) -> bool {
        matches!(&self.mode, Mode::List(list) if list.loading == Some(request))
    }

    /// Keeps what was typed; a refusal takes the list down and is returned.
    pub fn answer(&mut self, answer: runtime::Result<runtime::Answer>) -> runtime::Result<()> {
        let Mode::List(list) = std::mem::replace(&mut self.mode, Mode::Rows) else {
            return Ok(());
        };
        let mut filled = match answer? {
            runtime::Answer::Models(models) => List::models(list.field, models),
            runtime::Answer::ModelProviders(providers) => List::providers(list.field, providers),
            runtime::Answer::ConnectionTested
            | runtime::Answer::Inspection(_)
            | runtime::Answer::LoggedIn
            | runtime::Answer::LoggedOut => return Ok(()),
        };
        if !list.text.is_empty() {
            filled.text = list.text;
            filled.cursor = 0;
        }
        self.mode = Mode::List(filled);
        self.follow = true;
        Ok(())
    }

    /// The frame is drawn in the Theme colors list's highlighted scheme until the list closes.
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

    pub fn takes_text(&self) -> bool {
        match &self.mode {
            Mode::Edit(_) => self.current().and_then(|row| row.field.as_ref()).is_some_and(Field::pastes),
            Mode::Name { .. } => true,
            Mode::List(list) => list.choosing == Choosing::Models,
            _ => false,
        }
    }

    /// One line only in the name or path asked for or the models' filter; none in a number.
    pub fn paste(&mut self, text: &str) {
        let line = text.replace(['\r', '\n'], " ");
        let pastes = self.takes_text();
        match &mut self.mode {
            Mode::Edit(editor) if pastes => editor.insert_str(text),
            Mode::Name { text, .. } => text.push_str(&line),
            Mode::List(list) if list.choosing == Choosing::Models => {
                list.text.push_str(&line);
                list.cursor = 0;
                list.offset = 0;
            }
            _ => {}
        }
    }

    /// The box owns every key; what it asks owns every key while it asks.
    pub fn handle_key(&mut self, key: KeyEvent, height: usize) -> Command {
        let visible = body(height);
        match std::mem::replace(&mut self.mode, Mode::Rows) {
            Mode::Rows => self.rows_key(key, visible),
            Mode::Act(at) => self.act_key(key, at),
            Mode::Name { ask, text } => self.name_key(key, ask, text),
            Mode::Delete(yes) => self.delete_key(key, yes),
            Mode::Switch { kind, name, answers, answer } => self.switch_key(key, kind, name, answers, answer),
            Mode::List(list) => self.list_key(key, list, visible),
            Mode::Edit(editor) => self.edit_key(key, editor),
        }
    }

    /// Esc closes; ← → move focus, ↑ ↓ the highlight, pages the window; Enter changes, Tab offers.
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
            KeyCode::Tab if self.on_rows && key.modifiers.is_empty() && !self.actions().is_empty() => {
                self.mode = Mode::Act(0);
            }
            _ => {}
        }
        Command::None
    }

    /// Skips rows that cannot take the highlight and stops at either end.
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

    /// Leaves the highlight in place; the draw clamps the window.
    fn page(&mut self, rows: isize) {
        let offset = match &mut self.mode {
            Mode::List(list) => &mut list.offset,
            _ if self.on_rows => &mut self.offset,
            _ => &mut self.category_offset,
        };
        *offset = offset.saturating_add_signed(rows);
    }

    /// Scrolls the list under the pointer, its highlight left in place; nothing under the lists.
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

    /// An entry's flag flips, but a locked one's; the blank last entry adds one and opens its text.
    fn change_entry(&self) -> Command {
        let Some((entry, field)) = self.entry() else {
            return Command::None;
        };
        if entry.index.is_none() {
            let mut list = field.value.as_array().cloned().unwrap_or_default();
            list.push(json!({"text": "", "enabled": true}));
            return Command::Do(Action::AddEntry(field.target.clone(), Value::Array(list)));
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

    /// Moves the entry, the highlight with it; asks the prefix or opens the text; Delete asks first.
    fn run_entry(&mut self, action: EntryAction) -> Command {
        let text = |key: &str| {
            let (entry, field) = self.entry()?;
            let value = field.value.get(entry.index?)?.get(key)?;
            Some(value.as_str().unwrap_or_default().to_owned())
        };
        match action {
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
            EntryAction::EditPrefix => {
                if let Some(text) = text("prefix") {
                    self.mode = Mode::Name { ask: Ask::Prefix, text };
                }
            }
            EntryAction::EditText => {
                if let Some(text) = text("text") {
                    self.edit(text);
                }
            }
            EntryAction::Delete => self.mode = Mode::Delete(false),
        }
        Command::None
    }

    /// Booleans flip; models, providers, and options list; a checkbox list's row does nothing, its
    /// entries change; others edit; no value runs an action.
    fn change(&mut self) -> Command {
        if self.entry().is_some() {
            return self.change_entry();
        }
        let Some(field) = self.current().and_then(|row| row.field.clone()) else {
            return match self.actions().into_iter().next() {
                Some(act) => self.run(act),
                None => Command::None,
            };
        };
        match field.control {
            Control::Boolean => {
                let flipped = !field.value.as_bool().unwrap_or(false);
                Command::Do(Action::Set(field.target, Value::Bool(flipped)))
            }
            Control::CheckboxList => Command::None,
            Control::ModelPicker => Command::Do(Action::PickModel(field.target)),
            Control::ModelProviderPicker => Command::Do(Action::PickModelProvider(field)),
            Control::Account => match self.content.provider() {
                Some(provider) => Command::Do(Action::PickAccount(provider, field)),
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
            _ => {
                self.edit(field.text());
                Command::None
            }
        }
    }

    /// Tab shows the next, Enter runs it, Esc backs out; every other key is ignored.
    fn act_key(&mut self, key: KeyEvent, at: usize) -> Command {
        let acts = self.actions();
        if acts.is_empty() {
            return Command::None;
        }
        let at = at % acts.len();
        match key.code {
            KeyCode::Tab if key.modifiers.is_empty() => self.mode = Mode::Act((at + 1) % acts.len()),
            KeyCode::Enter if key.modifiers.is_empty() => return self.run(acts[at].clone()),
            KeyCode::Esc => {}
            _ => self.mode = Mode::Act(at),
        }
        Command::None
    }

    fn run(&mut self, act: Act) -> Command {
        if let Act::Entry(action) = act {
            return self.run_entry(action);
        }
        let Some(row) = self.current() else {
            return Command::None;
        };
        match self.content.run(row, act) {
            Some(Run::Ask(mode)) => self.mode = mode,
            Some(Run::Do(action)) => return Command::Do(action),
            None => {}
        }
        Command::None
    }

    /// A blank name is refused; a blank path drops it.
    fn name_key(&mut self, key: KeyEvent, ask: Ask, mut text: String) -> Command {
        let Some(row) = self.current() else {
            return Command::None;
        };
        match key.code {
            KeyCode::Esc => return Command::None,
            KeyCode::Enter if ask == Ask::Prefix => {
                let prefix = text.clone();
                let set = self.set_entry(|list, index| list[index]["prefix"] = Value::String(prefix));
                self.mode = Mode::Name { ask, text };
                return set.map_or(Command::None, Command::Do);
            }
            KeyCode::Enter => {
                let given = text.trim().to_owned();
                if given.is_empty() && ask == Ask::Import {
                    return Command::None;
                }
                let action = if given.is_empty() {
                    Some(Action::Fail(Failure::refusal(NAME_REQUIRED)))
                } else {
                    self.content.named(row, ask, given)
                };
                self.mode = Mode::Name { ask, text };
                return action.map_or(Command::None, Command::Do);
            }
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => text.push(c),
            _ => {}
        }
        self.mode = Mode::Name { ask, text };
        Command::None
    }

    /// Tab shows the other answer, Enter gives the one shown; `y` deletes, `n` and Esc keep.
    fn delete_key(&mut self, key: KeyEvent, yes: bool) -> Command {
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Tab if plain => self.mode = Mode::Delete(!yes),
            KeyCode::Char('y') if plain => return self.delete(),
            KeyCode::Enter if plain && yes => return self.delete(),
            KeyCode::Char('n') | KeyCode::Enter if plain => {}
            KeyCode::Esc => {}
            _ => self.mode = Mode::Delete(yes),
        }
        Command::None
    }

    fn delete(&self) -> Command {
        match self.deletion() {
            Some((_, _, action)) => Command::Do(action),
            None => Command::None,
        }
    }

    /// A sub-row's entry by its text, taken out of its list; else the content's.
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

    /// Tab shows the next answer, Enter gives the one shown, Esc cancels.
    fn switch_key(
        &mut self,
        key: KeyEvent,
        kind: Kind,
        name: Option<String>,
        answers: Vec<Answer>,
        answer: usize,
    ) -> Command {
        let answer = answer % answers.len().max(1);
        match key.code {
            KeyCode::Tab if key.modifiers.is_empty() => {
                let answer = (answer + 1) % answers.len().max(1);
                self.mode = Mode::Switch { kind, name, answers, answer };
            }
            KeyCode::Enter if key.modifiers.is_empty() => match answers.get(answer) {
                Some(Answer::Discard) => return Command::Do(Action::Select(kind, name, true)),
                Some(Answer::SaveThen) => return Command::Do(Action::SaveThenSelect(kind, name)),
                _ => {}
            },
            KeyCode::Esc => {}
            _ => self.mode = Mode::Switch { kind, name, answers, answer },
        }
        Command::None
    }

    /// Esc clears the models' filter before returning to the rows; typing narrows the models.
    fn list_key(&mut self, key: KeyEvent, mut list: List, visible: usize) -> Command {
        let shown = list.shown().len();
        let narrows = list.choosing == Choosing::Models;
        match key.code {
            KeyCode::Up => list.cursor = list.cursor.saturating_sub(1),
            KeyCode::Down => list.cursor = (list.cursor + 1).min(shown.saturating_sub(1)),
            KeyCode::PageUp => list.offset = list.offset.saturating_sub(visible),
            KeyCode::PageDown => list.offset += visible,
            KeyCode::Enter if list.adds_account() => {
                self.mode = Mode::Name { ask: Ask::Account, text: String::new() };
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
                return choose(list.field, choice);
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

    /// Enter saves, a credential to its account, the field staying until the value is taken; Esc
    /// restores; Tab does nothing; a character the field does not admit does nothing.
    fn edit_key(&mut self, key: KeyEvent, mut editor: Editor) -> Command {
        let Some(field) = self.current().and_then(|row| row.field.clone()) else {
            return Command::None;
        };
        match key.code {
            KeyCode::Enter if key.modifiers.is_empty() && self.entry().is_some() => {
                let text = editor.text().to_owned();
                let set = self.set_entry(|list, index| list[index]["text"] = Value::String(text));
                self.mode = Mode::Edit(editor);
                return set.map_or(Command::None, Command::Do);
            }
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

    /// The longest name and its list's chrome.
    fn category_width(&self, columns: u16) -> u16 {
        let longest = self.content.categories().into_iter().map(width).max();
        let wanted = longest.unwrap_or(0) as u16 + LIST_CHROME;
        wanted.clamp(LIST_CHROME + 1, (columns / 2).max(LIST_CHROME + 1))
    }

    /// Only the box's name is dropped when it does not fit; the frame cuts what still overruns.
    pub fn title(&self, columns: usize) -> String {
        let label = self.current().map_or("", |row| row.label.as_str());
        let (topic, keys) = match &self.mode {
            Mode::Rows => {
                let keys = if !self.on_rows {
                    "← →: switch pane, esc: close"
                } else if !self.actions().is_empty() {
                    "enter: change, tab: actions, esc: close"
                } else if (self.current().and_then(|row| row.field.as_ref()))
                    .is_some_and(|field| field.control != Control::CheckboxList || self.entry().is_some())
                {
                    "enter: change, esc: close"
                } else {
                    "← →: switch pane, esc: close"
                };
                (None, keys.to_owned())
            }
            Mode::Act(at) => {
                let acts = self.actions();
                let act = acts.get(at % acts.len().max(1)).map(Act::label);
                let keys = if acts.len() > 1 { "enter: run, tab: next, esc: back" } else { "enter: run, esc: back" };
                let act = act.unwrap_or_default();
                (Some(format!("{label}: {act}")), keys.to_owned())
            }
            Mode::Name { ask, text } => {
                let (noun, verb) = ask.words();
                (Some(format!("{noun}: {text}")), format!("enter: {verb}, esc: cancel"))
            }
            Mode::Delete(yes) => {
                let deletion = self.deletion();
                let question = deletion.map(|(question, _, _)| question);
                let answer = delete_answer(*yes);
                (Some(format!("{} [y/N]: {answer}", question.unwrap_or_default())), DELETE_KEYS.to_owned())
            }
            Mode::Switch { answers, answer, .. } => {
                let answer = answers.get(answer % answers.len().max(1));
                (
                    Some(format!("Unsaved changes: {}", answer.map_or("", |answer| answer.label()))),
                    "enter: answer, tab: next, esc: cancel".to_owned(),
                )
            }
            Mode::List(list) => {
                let keys = match list.choosing {
                    _ if list.previews() => "↑↓: preview, enter: choose, esc: cancel",
                    Choosing::Models if !list.text.is_empty() => "enter: set, esc: clear",
                    Choosing::Models => "enter: set, esc: back",
                    Choosing::Providers => "enter: add, esc: back",
                    Choosing::Options | Choosing::Accounts | Choosing::Login => "enter: choose, esc: back",
                };
                let topic =
                    if list.text.is_empty() { label.to_owned() } else { format!("{label} — search: {}", list.text) };
                (Some(topic), keys.to_owned())
            }
            Mode::Edit(_) => (Some(format!("{label}: editing")), "enter: save, esc: cancel".to_owned()),
        };
        let name = C::NAME;
        let candidates = match topic {
            Some(topic) => vec![format!("{name} — {topic} — {keys}"), format!("{topic} — {keys}")],
            None => vec![format!("{name} — {keys}"), keys],
        };
        fitting(columns, &candidates)
    }

    /// The previewed scheme, a question, or the note.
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
            Mode::Delete(_) => self.deletion().and_then(|(_, line, _)| line).unwrap_or_default(),
            Mode::Switch { name, answers, .. } => {
                let name = name.as_deref().unwrap_or("None");
                if answers.contains(&Answer::SaveThen) {
                    format!("Switching to {name} will discard the current changes unless you save them first.")
                } else {
                    format!("Switching to {name} will discard the current changes. No selected item to save into.")
                }
            }
            Mode::Name { ask: Ask::Import, .. } => CARD_PATH.to_owned(),
            _ => (self.current()).and_then(|row| row.note.clone()).unwrap_or_default(),
        }
    }

    /// The status line, a blank line under it as between two sections, then the rows; also the highlighted row's
    /// first line and the line the window follows, the edit cursor's.
    fn row_lines(&mut self, columns: usize) -> (Vec<Line<'static>>, usize, usize) {
        let status = self.content.status(self.category);
        let mut lines: Vec<Line<'static>> = status.into_iter().flat_map(|line| [line, Line::default()]).collect();
        let (mut marked, mut followed) = (0, 0);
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
            let gap = if row.entry.is_some() { 1 } else { 2 };
            let inline = width(&name) + gap;
            let (x, below) = if columns >= inline + 8 { (inline, false) } else { (4, true) };
            let field_width = columns.saturating_sub(x).max(1);
            editor.set_width(field_width);
            let secret = (row.field.as_ref()).is_some_and(|field| field.control == Control::Secret);
            let shown = if secret { editor.masked() } else { editor.clone() };
            if below {
                lines.push(Line::raw(name.clone()));
            }
            followed = lines.len() + shown.cursor_row(field_width);
            for (r, range) in shown.layout(field_width).into_iter().enumerate() {
                let lead = if r == 0 && !below { format!("{name}{}", " ".repeat(gap)) } else { " ".repeat(x) };
                let mut line = shown.row(range, true);
                line.spans.insert(0, Span::raw(lead));
                lines.push(line);
            }
        }
        (lines, marked, followed)
    }

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let lists = body(usize::from(window.height)) as u16;
        let category_width = self.category_width(window.width);
        let categories = Rect::new(window.x, window.y, category_width, lists);
        let divider = window.x + category_width;
        let right = Rect::new(divider + 1, window.y, window.width.saturating_sub(category_width + 1), lists);
        let visible = usize::from(lists);
        let names: Vec<Line> = (self.content.categories().into_iter().enumerate())
            .map(|(i, name)| if self.content.offered(i) { Line::raw(name) } else { Line::styled(name, fg(P.muted)) })
            .collect();
        let follow = std::mem::take(&mut self.follow);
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
        let (lines, marked, followed, banded) = fitted(
            right,
            |columns| {
                let columns = columns.saturating_sub(usize::from(MARKER_WIDTH));
                if let Mode::List(list) = &self.mode {
                    let (lines, cursor) = list.lines(columns);
                    (lines, cursor, cursor, true)
                } else {
                    let banded = !matches!(self.mode, Mode::Edit(_));
                    let (lines, marked, followed) = self.row_lines(columns);
                    (lines, Some(marked), Some(followed), banded)
                }
            },
            |built| built.0.len(),
        );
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
}

/// The Login row's choice as the action it runs.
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

/// Choosing a selection's current item does nothing, but the character's, which is chosen again.
fn choose(field: Field, value: Value) -> Command {
    if let Target::Select(kind) = field.target
        && value == field.value
        && kind != Kind::Character
    {
        return Command::None;
    }
    Command::Do(Action::Set(field.target, value))
}
