
use ashyo::config::{ColorScheme, Kind};
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime;
use ashyo::view::Control;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use serde_json::Value;

use super::app::{Action, Command, Report};
use super::completion::{CURRENT_MODEL, LOADING_MODELS, MODEL_ROWS, NO_MODELS};
use super::editor::Editor;
use super::field::{self, Field, Row, Target};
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

pub const LOADING: &str = "Loading...";

pub const NAME_REQUIRED: &str = "Name is required.";

pub const CARD_PATH: &str = "Path to a .json or .png file.";

/// The appearance preference whose list previews each scheme as its highlight moves.
const COLOR_SCHEME: &str = "color_scheme";

/// What a box holds: its categories, each category's rows, and what a row offers on Tab.
pub trait Content {
    /// The box's name, first in its title.
    const NAME: &'static str;

    /// The categories' names, in the order they are listed.
    fn categories(&self) -> Vec<&'static str>;

    /// Whether the category at `index` can be highlighted.
    fn offered(&self, index: usize) -> bool;

    /// The rows of the category at `index`.
    fn rows(&self, index: usize) -> Vec<Row>;

    /// The line over the rows of the category at `index`, if any.
    fn status(&self, index: usize) -> Option<Line<'static>>;

    /// What `row` offers on Tab, in the order Tab cycles it.
    fn actions(&self, row: &Row) -> Vec<Act>;

    /// What running `act` on `row` does: asks something in the title row, or asks the application.
    fn run(&self, row: &Row, act: Act) -> Option<Run>;

    /// What `text`, not blank, given for `ask` on `row` asks the application.
    fn named(&self, row: &Row, ask: Ask, text: String) -> Option<Action>;

    /// The question deleting what `row` names asks, the line under it, and the deletion.
    fn deletion(&self, row: &Row) -> Option<(String, Option<String>, Action)>;
}

/// What running an action does.
pub enum Run {
    /// Ask this in the title row.
    Ask(Mode),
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
    Test,
    Reset,
    New,
    ImportCard,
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
            Act::New => "New".to_owned(),
            Act::ImportCard => "Import card".to_owned(),
            Act::Remove(id) => format!("Remove {id}"),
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

/// Setting `field` to its list less the model provider with `id`.
pub fn removal(field: &Field, id: &str) -> Action {
    let mut listed = field.value.as_array().cloned().unwrap_or_default();
    listed.retain(|value| value.as_str() != Some(id));
    Action::Set(field.target.clone(), Value::Array(listed))
}

/// What a name or a path is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// The name to save the settings selection as.
    SaveAs,
    /// The name to rename the selection, or the library item, to.
    Rename,
    /// The name of a new library item of the kind with this singular.
    New(&'static str),
    /// The path of a character card to import.
    Import,
}

impl Ask {
    /// The prompt's words in the title row, and the verb Enter does.
    fn words(self) -> (String, &'static str) {
        match self {
            Ask::SaveAs => ("save as".to_owned(), "save"),
            Ask::Rename => ("rename".to_owned(), "rename"),
            Ask::New(singular) => (format!("new {}", singular.to_lowercase()), "create"),
            Ask::Import => ("import card".to_owned(), "import"),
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
/// row of those shown, and the first in the window; and the number of the listing it waits for,
/// its choices empty meanwhile.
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
            loading: None,
        }
    }

    /// The list of `choosing` for `field` waiting for the listing numbered `request`.
    fn loading(field: Field, choosing: Choosing, request: u64) -> List {
        List {
            field,
            choosing,
            choices: Vec::new(),
            text: String::new(),
            cursor: 0,
            offset: 0,
            loading: Some(request),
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
            loading: None,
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
            loading: None,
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

    fn lines(&self, columns: usize) -> (Vec<Line<'static>>, Option<usize>) {
        let shown = self.shown();
        if shown.is_empty() {
            let why = match (self.choosing, self.loading) {
                (Choosing::Providers, Some(_)) => LOADING,
                (_, Some(_)) => LOADING_MODELS,
                (Choosing::Providers, None) => NOTHING_TO_ADD,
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
    /// Asking in the title row for a name or a path.
    Name { ask: Ask, text: String },
    /// Asking in the title row whether to delete what the highlighted row names.
    Delete,
    /// Asking in the title row what to do with the unsaved changes of the item of `kind` before
    /// switching to the one named `name`, or none: the answer at this index of `answers`.
    Switch {
        kind: Kind,
        name: Option<String>,
        answers: Vec<Answer>,
        answer: usize,
    },
    /// Listing what the highlighted row's value is chosen from in place of the rows.
    List(List),
    /// Editing the highlighted row's value in the row.
    Edit(Editor),
}

/// The box over `content`.
pub struct Board<C> {
    pub content: C,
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
    pub mode: Mode,
}

/// The rows the lists take in a window of `height` rows.
fn body(height: usize) -> usize {
    height.saturating_sub(usize::from(CHROME)).max(1)
}

fn row_name(row: &Row) -> String {
    let marker = if row.overridden { "* " } else { "  " };
    format!("{marker}{}", row.label)
}

fn row_line(row: &Row, columns: usize) -> Line<'static> {
    let Some(value) = &row.value else {
        let style = row.color.map_or_else(|| bold(P.text), fg);
        return Line::styled(format::truncate(&row.label, columns), style);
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

impl<C: Content> Board<C> {
    /// The box over `content`: its first category highlighted, that category's first row too,
    /// the categories focused.
    pub fn new(content: C) -> Board<C> {
        let mut this = Board {
            content,
            category: 0,
            category_offset: 0,
            on_rows: false,
            rows: Vec::new(),
            cursor: 0,
            offset: 0,
            follow: true,
            mode: Mode::Rows,
        };
        this.rebuild();
        this.cursor = this.first();
        this
    }

    /// Build the highlighted category's rows afresh from the content, the highlight kept on its
    /// row, or the nearest one before it that can take it.
    pub fn rebuild(&mut self) {
        self.rows = self.content.rows(self.category);
        if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
            let last = self.rows.len().saturating_sub(1);
            self.cursor = field::step(&self.rows, self.cursor.min(last), false);
            if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
                self.cursor = self.first();
            }
        }
    }

    /// Highlight the category at `index`, its rows shown from the first.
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

    /// The highlighted row.
    pub fn current(&self) -> Option<&Row> {
        self.rows.get(self.cursor).filter(|row| !row.is_heading())
    }

    /// What the highlighted row offers on Tab.
    pub fn actions(&self) -> Vec<Act> {
        (self.current()).map_or_else(Vec::new, |row| self.content.actions(row))
    }

    /// Put the list of `choosing` for the highlighted row in place of the rows, waiting for the
    /// listing numbered `request`.
    pub fn list_loading(&mut self, choosing: Choosing, request: u64) {
        if let Some(field) = self.current().and_then(|row| row.field.clone()) {
            self.mode = Mode::List(List::loading(field, choosing, request));
            self.follow = true;
        }
    }

    /// Whether a list up in place of the rows waits for the listing numbered `request`.
    pub fn awaits(&self, request: u64) -> bool {
        matches!(&self.mode, Mode::List(list) if list.loading == Some(request))
    }

    /// Fill the list waiting for its listing with `answer`: the models, or the providers the
    /// row does not list, what was typed kept; a refusal takes the list down and is returned.
    pub fn answer(&mut self, answer: Result<runtime::Answer, String>) -> Result<(), String> {
        let Mode::List(list) = std::mem::replace(&mut self.mode, Mode::Rows) else {
            return Ok(());
        };
        let mut filled = match answer? {
            runtime::Answer::Models(models) => List::models(list.field, models),
            runtime::Answer::ModelProviders(providers) => List::providers(list.field, providers),
            runtime::Answer::ConnectionTested | runtime::Answer::Inspection(_) => return Ok(()),
        };
        if !list.text.is_empty() {
            filled.text = list.text;
            filled.cursor = 0;
        }
        self.mode = Mode::List(filled);
        self.follow = true;
        Ok(())
    }

    /// The color scheme the Theme colors list highlights while it is up, which the frame is
    /// drawn in until the list closes.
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

    /// Whether typing goes to the box as text: to the row's field, the name or path asked for,
    /// or the models' filter.
    pub fn takes_text(&self) -> bool {
        match &self.mode {
            Mode::Edit(_) | Mode::Name { .. } => true,
            Mode::List(list) => list.choosing == Choosing::Models,
            _ => false,
        }
    }

    /// Put `text` where typing goes: in the row's field, or on one line in the name or path
    /// asked for or the models' filter.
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
            Mode::Name { ask, text } => self.name_key(key, ask, text),
            Mode::Delete => self.delete_key(key),
            Mode::Switch {
                kind,
                name,
                answers,
                answer,
            } => self.switch_key(key, kind, name, answers, answer),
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
        let count = self.content.categories().len();
        let next = nearest_row(target, delta, count, |i| self.content.offered(i));
        if next != self.category && self.content.offered(next) {
            self.highlight(next);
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
    /// place of the rows; anything else is typed in the row. A row with no value runs its first
    /// action.
    fn change(&mut self) -> Command {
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

    /// Run `act` on the highlighted row: what it asks goes in the title row.
    fn run(&mut self, act: Act) -> Command {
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

    fn name_key(&mut self, key: KeyEvent, ask: Ask, mut text: String) -> Command {
        let Some(row) = self.current() else {
            return Command::None;
        };
        match key.code {
            KeyCode::Esc => return Command::None,
            KeyCode::Enter => {
                let given = text.trim().to_owned();
                if given.is_empty() && ask == Ask::Import {
                    return Command::None;
                }
                let action = if given.is_empty() {
                    Some(Action::Report(Report::Failure(NAME_REQUIRED.to_owned())))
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

    /// A key while the title row asks whether to delete what the highlighted row names: `y`
    /// deletes it, `n` and Esc keep it.
    fn delete_key(&mut self, key: KeyEvent) -> Command {
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Char('y') if plain => {
                let deletion = self.current().and_then(|row| self.content.deletion(row));
                if let Some((_, _, action)) = deletion {
                    return Command::Do(action);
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
        answers: Vec<Answer>,
        answer: usize,
    ) -> Command {
        let answer = answer % answers.len().max(1);
        match key.code {
            KeyCode::Tab if key.modifiers.is_empty() => {
                let answer = (answer + 1) % answers.len().max(1);
                self.mode = Mode::Switch {
                    kind,
                    name,
                    answers,
                    answer,
                };
            }
            KeyCode::Enter if key.modifiers.is_empty() => match answers.get(answer) {
                Some(Answer::Discard) => return Command::Do(Action::Select(kind, name, true)),
                Some(Answer::SaveThen) => return Command::Do(Action::SaveThenSelect(kind, name)),
                _ => {}
            },
            KeyCode::Esc => {}
            _ => {
                self.mode = Mode::Switch {
                    kind,
                    name,
                    answers,
                    answer,
                }
            }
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
        let longest = self.content.categories().into_iter().map(width).max();
        let wanted = longest.unwrap_or(0) as u16 + LIST_CHROME;
        wanted.clamp(LIST_CHROME + 1, (columns / 2).max(LIST_CHROME + 1))
    }

    /// The title row at `columns` wide: the keys the box answers, the action shown, or what it
    /// asks, the box's name dropped first, then the topic.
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
            Mode::Name { ask, text } => {
                let (noun, verb) = ask.words();
                (
                    Some(format!("{noun}: {text}")),
                    format!("enter: {verb}, esc: cancel"),
                )
            }
            Mode::Delete => {
                let deletion = self.current().and_then(|row| self.content.deletion(row));
                let question = deletion.map(|(question, _, _)| question);
                (
                    Some(format!("{} [y/N]", question.unwrap_or_default())),
                    "y: delete, n / esc: keep".to_owned(),
                )
            }
            Mode::Switch {
                answers, answer, ..
            } => {
                let answer = answers.get(answer % answers.len().max(1));
                (
                    Some(format!(
                        "Unsaved changes: {}",
                        answer.map_or("", |answer| answer.label())
                    )),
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
        let name = C::NAME;
        let candidates = match topic {
            Some(topic) => vec![
                format!("{name} — {topic} — {keys}"),
                format!("{topic} — {keys}"),
                keys,
            ],
            None => vec![format!("{name} — {keys}"), keys],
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
            Mode::Delete => (self.current())
                .and_then(|row| self.content.deletion(row))
                .and_then(|(_, line, _)| line)
                .unwrap_or_default(),
            Mode::Switch { name, answers, .. } => {
                let name = name.as_deref().unwrap_or("None");
                if answers.contains(&Answer::SaveThen) {
                    format!(
                        "Switching to {name} will discard the current changes unless you save them first."
                    )
                } else {
                    format!(
                        "Switching to {name} will discard the current changes. No selected item to save into."
                    )
                }
            }
            Mode::Name {
                ask: Ask::Import, ..
            } => CARD_PATH.to_owned(),
            _ => (self.current())
                .and_then(|row| row.note.clone())
                .unwrap_or_default(),
        }
    }

    /// The rows' lines at `columns` wide: the content's status line, then each row, the one
    /// edited as its field; with the first line of the highlighted row, and the line its window
    /// follows, the field's cursor's while it is edited.
    fn row_lines(&mut self, columns: usize) -> (Vec<Line<'static>>, usize, usize) {
        let mut lines: Vec<Line<'static>> =
            self.content.status(self.category).into_iter().collect();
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
        let names: Vec<Line> = (self.content.categories().into_iter().enumerate())
            .map(|(i, name)| {
                if self.content.offered(i) {
                    Line::raw(name)
                } else {
                    Line::styled(name, fg(P.muted))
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
