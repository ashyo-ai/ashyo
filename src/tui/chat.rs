use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::time::Instant;

use ashyo::chat::{Role, Timestamp};
use ashyo::config::{MessageTimingDisplay, ReasoningDisplay, Ui};
use ashyo::runtime::{self, Direction, Runtime};
use ashyo::view::{ChatSettings, ChatView, ContextUsage, MessageView, ModelView, TurnView};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::app::{Action, Command, Generate, Live, Report};
use super::editor::Editor;
use super::format::{self, wrap_ranges};
use super::markdown::{self, Flags, Rendering};
use super::theme::{P, bold, fg};

pub const EDIT_HINT: &str = "editing (enter: save, esc: cancel)";

const TICK: &str = "✔ ";
const TICK_BLANK: &str = "  ";

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub line: Line<'static>,
    pub source: Option<Source>,
    pub marked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub text: usize,
    pub range: Range<usize>,
    pub indent: usize,
    pub rendered: Option<Rendered>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub cells: Vec<(usize, Option<Range<usize>>)>,
    pub line: Range<usize>,
}

impl Rendered {
    pub fn at(&self, column: usize) -> Option<Range<usize>> {
        let mut x = 0;
        for (width, said) in &self.cells {
            x += width;
            if column < x {
                return Some(said.clone().unwrap_or_else(|| self.line.clone()));
            }
        }
        None
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rows {
    pub rows: Vec<Row>,
    pub texts: Vec<String>,
    pub spans: Vec<Range<usize>>,
    pub cursor: Option<usize>,
}

impl Rows {
    fn push(&mut self, line: Line<'static>) {
        self.rows.push(Row { line, source: None, marked: false });
    }

    fn text(&mut self, text: String, indent: usize, width: usize, style: Style) {
        let index = self.texts.len();
        for range in wrap_ranges(&text, width.saturating_sub(indent)) {
            let shown = format!("{}{}", " ".repeat(indent), &text[range.clone()]);
            self.rows.push(Row {
                line: Line::styled(shown, style),
                source: Some(Source { text: index, range, indent, rendered: None }),
                marked: false,
            });
        }
        self.texts.push(text);
    }

    fn lines(&mut self, text: &str, lines: &[&markdown::Line], indent: usize, width: usize) {
        let index = self.texts.len();
        for line in lines {
            let said = line.text();
            let lead = line.lead_width();
            let columns = width.saturating_sub(indent + lead);
            let margin = Span::raw(" ".repeat(indent));
            let source = line.source.clone().filter(|source| text.get(source.clone()).is_some());
            if line.rule {
                let mut spans = vec![margin];
                spans.extend(line.lead.iter().cloned());
                spans.push(Span::styled("─".repeat(columns), fg(P.border)));
                self.push(Line::from(spans));
                continue;
            }
            let chars: Vec<(usize, char)> = said.char_indices().collect();
            let ranges = wrap_ranges(&said, columns);
            let last = ranges.len().saturating_sub(1);
            let mut next = 0;
            for (row, range) in ranges.into_iter().enumerate() {
                let from = next + chars[next..].partition_point(|&(at, _)| at < range.start);
                next = from + chars[from..].partition_point(|&(at, _)| at < range.end);
                let mapped = |at: usize| at.min(line.map.len());
                let (row_chars, row_map) = (&chars[from..next], &line.map[mapped(from)..mapped(next)]);
                let mut spans = vec![margin.clone()];
                spans.extend(if row == 0 { &line.lead } else { &line.hang }.iter().cloned());
                let shown = slice(&line.spans, range.clone());
                let taken = format::spans_width(&shown);
                spans.extend(shown);
                if let Some(fill) = line.fill {
                    let pad = columns.saturating_sub(taken);
                    spans.push(Span::styled(" ".repeat(pad), Style::new().bg(fill)));
                }
                let source = source.as_ref().map(|line_source| {
                    let cells: Vec<(usize, Option<Range<usize>>)> = (row_chars.iter())
                        .zip(row_map)
                        .map(|(&(_, c), said)| {
                            let said = said.map(|at| at..at + c.len_utf8());
                            (format::char_width(c), said)
                        })
                        .collect();
                    let first = cells.iter().find_map(|(_, said)| said.clone());
                    let final_ = cells.iter().rev().find_map(|(_, said)| said.clone());
                    let start = match first {
                        Some(said) if row > 0 => said.start,
                        _ => line_source.start,
                    };
                    let end = match final_ {
                        Some(said) if row < last => said.end,
                        _ => line_source.end,
                    };
                    Source {
                        text: index,
                        range: start..end.max(start),
                        indent: indent + lead,
                        rendered: Some(Rendered { cells, line: line_source.clone() }),
                    }
                });
                self.rows.push(Row { line: Line::from(spans), source, marked: false });
            }
        }
        self.texts.push(text.to_owned());
    }

    fn field(&mut self, edit: &Edit, indent: usize, width: usize, cursor: bool) {
        let editor = &edit.editor;
        let columns = width.saturating_sub(indent).max(1);
        let at = editor.cursor_row(columns);
        for (row, range) in editor.layout(columns).into_iter().enumerate() {
            if row == at {
                self.cursor = Some(self.rows.len());
            }
            let mut line = editor.row(range, cursor);
            line.spans.insert(0, Span::raw(" ".repeat(indent)));
            self.push(line);
        }
        let hint = format!("{}{EDIT_HINT}", " ".repeat(indent));
        self.push(Line::styled(hint, fg(P.muted)));
    }
}

fn slice(spans: &[Span<'static>], range: Range<usize>) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut at = 0;
    for span in spans {
        let end = at + span.content.len();
        let (from, to) = (range.start.max(at), range.end.min(end));
        if from < to {
            out.push(Span::styled(span.content[from - at..to - at].to_owned(), span.style));
        }
        at = end;
    }
    out
}

type Which = (Option<String>, bool);

struct Wrapped {
    indent: usize,
    width: usize,
    rows: Vec<Row>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub after: usize,
    pub report: Report,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub participants: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub usage: Option<ContextUsage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageAction {
    Toggle(bool),
    Delete,
    MoveUp,
    MoveDown,
    Edit,
    EditReasoning,
    Itemization,
    DeleteSwipe,
    PreviousSwipe,
    NextSwipe,
    Continue,
}

impl MessageAction {
    pub fn label(self) -> &'static str {
        match self {
            MessageAction::Toggle(true) => "Disable",
            MessageAction::Toggle(false) => "Enable",
            MessageAction::Delete => "Delete",
            MessageAction::MoveUp => "Move up",
            MessageAction::MoveDown => "Move down",
            MessageAction::Edit => "Edit",
            MessageAction::EditReasoning => "Edit reasoning",
            MessageAction::Itemization => "Itemization",
            MessageAction::DeleteSwipe => "Delete swipe",
            MessageAction::PreviousSwipe => "Previous swipe",
            MessageAction::NextSwipe => "Next swipe",
            MessageAction::Continue => "Continue",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub turn: String,
    pub message: String,
    pub reasoning: bool,
    pub editor: Editor,
}

impl Edit {
    pub fn indent(&self) -> usize {
        if self.reasoning { 4 } else { 2 }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selecting {
    pub ticked: BTreeSet<String>,
    pub anchor: Option<String>,
}

pub struct Chat {
    pub id: String,
    pub view: ChatView,
    pub character: String,
    pub mark: Option<usize>,
    pub inspector: bool,
    pub open: Option<bool>,
    pub selecting: Option<Selecting>,
    pub edit: Option<Edit>,
    pub notes: Vec<Note>,
    pub status: Status,
    pub live: Option<Live>,
    renders: RefCell<HashMap<Which, (Rendering, Option<Wrapped>)>>,
}

fn blank(text: &str) -> bool {
    text.trim().is_empty()
}

fn connection(settings: &ChatSettings) -> (Option<String>, Option<String>) {
    let provider = settings
        .connection_provider
        .and_then(|key| serde_json::to_value(key).ok())
        .and_then(|key| key.as_str().map(str::to_owned));
    let model = (settings.connection.connection_fields.iter())
        .find(|field| field.key == "model")
        .and_then(|field| field.value.value.as_str())
        .filter(|model| !model.is_empty())
        .map(str::to_owned);
    (provider, model)
}

impl Chat {
    pub fn open(runtime: &Runtime, id: String) -> runtime::Result<Chat> {
        let view = runtime.chat_view(&id)?;
        let mut chat = Chat {
            id,
            view,
            character: String::new(),
            mark: None,
            inspector: false,
            open: None,
            selecting: None,
            edit: None,
            notes: Vec::new(),
            status: Status::default(),
            live: None,
            renders: RefCell::default(),
        };
        chat.refresh(runtime)?;
        Ok(chat)
    }

    pub fn refresh(&mut self, runtime: &Runtime) -> runtime::Result<()> {
        let settings = runtime.chat_settings(&self.id)?;
        let (provider, model) = connection(&settings);
        self.status = Status {
            participants: format!("{} / {}", settings.persona, settings.character),
            provider,
            model,
            usage: runtime.context_usage(&self.id).ok(),
        };
        self.character = settings.character;
        self.view.can_continue = settings.can_continue;
        Ok(())
    }

    pub fn name(&self) -> &str {
        self.view.name.as_deref().unwrap_or(&self.status.participants)
    }

    pub fn reproject(&mut self, runtime: &Runtime) -> runtime::Result<()> {
        self.view = runtime.chat_view(&self.id)?;
        let turns = self.view.turns.len();
        for note in &mut self.notes {
            note.after = note.after.min(turns);
        }
        Ok(())
    }

    pub fn turns(&self) -> &[TurnView] {
        &self.view.turns
    }

    pub fn put(&mut self, turn: TurnView) {
        let turns = &mut self.view.turns;
        if let Some(at) = turns.iter().position(|t| t.id == turn.id) {
            turns.remove(at);
        }
        let index = turn.index.min(turns.len());
        turns.insert(index, turn);
        self.reindex();
    }

    pub fn replace(&mut self, turn: TurnView) {
        if self.turns().iter().any(|t| t.id == turn.id) {
            self.put(turn);
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.view.turns.retain(|turn| turn.id != id);
        if self.edit.as_ref().is_some_and(|edit| edit.turn == id) {
            self.edit = None;
        }
        if let Some(selecting) = &mut self.selecting {
            selecting.ticked.remove(id);
            if selecting.anchor.as_deref() == Some(id) {
                selecting.anchor = None;
            }
        }
        self.reindex();
    }

    fn reindex(&mut self) {
        for (index, turn) in self.view.turns.iter_mut().enumerate() {
            turn.index = index;
        }
    }

    pub fn marked(&self) -> Option<usize> {
        let last = self.turns().len().checked_sub(1)?;
        Some(self.mark.filter(|&mark| mark < last).unwrap_or(last))
    }

    pub fn marked_turn(&self) -> Option<&TurnView> {
        self.turns().get(self.marked()?)
    }

    pub fn set_mark(&mut self, index: usize) {
        self.mark = (index + 1 < self.turns().len()).then_some(index);
    }

    fn message_mut(&mut self, id: &str) -> Option<&mut MessageView> {
        (self.view.turns.iter_mut()).filter_map(|turn| turn.message.as_mut()).find(|message| message.id == id)
    }

    pub fn append_delta(
        &mut self,
        turn_id: &str,
        (content, reasoning): (&str, &str),
        (content_duration, reasoning_duration): (f64, f64),
        received: Option<Timestamp>,
    ) {
        let message = (self.view.turns.iter())
            .find(|turn| turn.id == turn_id)
            .and_then(|turn| turn.message.as_ref())
            .map(|message| message.id.clone());
        let Some(message) = message.and_then(|id| self.message_mut(&id)) else {
            return;
        };
        message.content.push_str(content);
        if let Some(model) = &mut message.model {
            model.reasoning.push_str(reasoning);
            model.content_duration = content_duration;
            model.reasoning_duration = reasoning_duration;
            model.reply_received_time = received.or(model.reply_received_time);
        }
    }

    pub fn toggle_reasoning(&mut self, display: ReasoningDisplay) {
        let open = (self.open).unwrap_or(display == ReasoningDisplay::AlwaysExpanded);
        self.open = Some(!open);
    }

    fn swipeable(&self) -> Option<&TurnView> {
        self.turns().last().filter(|turn| turn.message.as_ref().is_some_and(|m| m.role == Role::Assistant))
    }

    fn continuable(&self, turn: &TurnView) -> bool {
        self.view.can_continue
            && self.turns().last().is_some_and(|last| last.id == turn.id)
            && turn.message.as_ref().is_some_and(|message| message.generated && !blank(&message.content))
    }

    pub fn generate(&self, generate: Generate) -> Command {
        Command::Do(if self.inspector { Action::Inspect(generate) } else { Action::Generate(generate) })
    }

    pub fn swipe(&self, direction: Direction) -> Command {
        let Some(turn) = self.swipeable() else {
            return Command::None;
        };
        let last = turn.active_message.is_some_and(|active| active + 1 == turn.message_count);
        if direction == Direction::Right && last {
            self.generate(Generate::Swipe(turn.id.clone()))
        } else {
            Command::Do(Action::CycleTurn(turn.id.clone(), direction))
        }
    }

    pub fn actions(&self, turn_id: &str) -> Vec<MessageAction> {
        let Some(turn) = self.turns().iter().find(|turn| turn.id == turn_id) else {
            return Vec::new();
        };
        if self.live.is_some() || self.selecting.is_some() {
            return Vec::new();
        }
        let mut actions = vec![MessageAction::Toggle(turn.enabled), MessageAction::Delete];
        if turn.index > 0 {
            actions.push(MessageAction::MoveUp);
        }
        if turn.index + 1 < self.turns().len() {
            actions.push(MessageAction::MoveDown);
        }
        let Some(message) = &turn.message else {
            return actions;
        };
        actions.push(MessageAction::Edit);
        if message.model.is_some() {
            actions.push(MessageAction::EditReasoning);
        }
        if message.role == Role::Assistant {
            actions.push(MessageAction::Itemization);
        }
        if self.swipeable().is_some_and(|tail| tail.id == turn.id) {
            if turn.message_count > 1 {
                actions.push(MessageAction::DeleteSwipe);
            }
            actions.extend([MessageAction::PreviousSwipe, MessageAction::NextSwipe]);
            if self.continuable(turn) {
                actions.push(MessageAction::Continue);
            }
        }
        actions
    }

    pub fn act(&mut self, turn_id: &str, action: MessageAction) -> Command {
        let Some(turn) = self.turns().iter().find(|turn| turn.id == turn_id) else {
            return Command::None;
        };
        let (id, index) = (turn.id.clone(), turn.index);
        let message = turn.message.as_ref().map(|message| message.id.clone());
        match action {
            MessageAction::Toggle(_) => Command::Do(Action::ToggleTurn(id)),
            MessageAction::MoveUp => Command::Do(Action::MoveTurn(id, index.saturating_sub(1))),
            MessageAction::MoveDown => Command::Do(Action::MoveTurn(id, index + 1)),
            MessageAction::Edit => {
                self.start_edit(&id, false);
                Command::None
            }
            MessageAction::EditReasoning => {
                self.start_edit(&id, true);
                Command::None
            }
            MessageAction::Itemization => match message {
                Some(message) => Command::Do(Action::Itemization(message)),
                None => Command::None,
            },
            MessageAction::PreviousSwipe => self.swipe(Direction::Left),
            MessageAction::NextSwipe => self.swipe(Direction::Right),
            MessageAction::Continue => self.generate(Generate::Continue(id)),
            MessageAction::Delete | MessageAction::DeleteSwipe => Command::None,
        }
    }

    pub fn deletion(&self, turn_id: &str, action: MessageAction) -> Option<Action> {
        let turn = self.turns().iter().find(|turn| turn.id == turn_id)?;
        match action {
            MessageAction::Delete => Some(Action::DeleteTurn(turn.id.clone())),
            MessageAction::DeleteSwipe => {
                (turn.message.as_ref()).map(|message| Action::DeleteMessage(message.id.clone()))
            }
            _ => None,
        }
    }

    fn start_edit(&mut self, turn_id: &str, reasoning: bool) {
        let Some(message) =
            (self.turns().iter()).find(|turn| turn.id == turn_id).and_then(|turn| turn.message.as_ref())
        else {
            return;
        };
        let text = if reasoning {
            message.model.as_ref().map_or_else(String::new, |model| model.reasoning.clone())
        } else {
            message.content.clone()
        };
        self.edit =
            Some(Edit { turn: turn_id.to_owned(), message: message.id.clone(), reasoning, editor: Editor::new(text) });
    }

    pub fn edit_key(&mut self, key: KeyEvent) -> Option<Command> {
        let edit = self.edit.as_mut()?;
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Enter if plain => {
                let text = edit.editor.text().to_owned();
                let message = edit.message.clone();
                Some(Command::Do(if edit.reasoning {
                    Action::EditReasoning(message, text)
                } else {
                    Action::EditMessage(message, text)
                }))
            }
            KeyCode::Esc if plain => {
                self.edit = None;
                Some(Command::None)
            }
            KeyCode::Tab | KeyCode::BackTab => Some(Command::None),
            _ => edit.editor.handle_key(key).map(|_| Command::None),
        }
    }

    pub fn start_selecting(&mut self) {
        self.edit = None;
        self.selecting = Some(Selecting::default());
    }

    fn selectable(&self) -> Vec<String> {
        (self.turns().iter()).filter(|turn| turn.message.is_some()).map(|turn| turn.id.clone()).collect()
    }

    pub fn tick(&mut self) {
        let Some(id) = self.marked_turn().map(|turn| turn.id.clone()) else {
            return;
        };
        if !self.selectable().contains(&id) {
            return;
        }
        let Some(selecting) = &mut self.selecting else {
            return;
        };
        if !selecting.ticked.remove(&id) {
            selecting.ticked.insert(id.clone());
        }
        selecting.anchor = Some(id);
    }

    pub fn tick_range(&mut self) {
        let ids = self.selectable();
        let marked = self.marked_turn().map(|turn| turn.id.clone());
        let Some(selecting) = &mut self.selecting else {
            return;
        };
        let at = |id: &Option<String>| ids.iter().position(|each| Some(each) == id.as_ref());
        let (Some(anchor), Some(target)) = (at(&selecting.anchor), at(&marked)) else {
            return;
        };
        for id in &ids[anchor.min(target)..=anchor.max(target)] {
            selecting.ticked.insert(id.clone());
        }
    }

    pub fn delete_ticked(&self) -> Command {
        match &self.selecting {
            Some(selecting) if !selecting.ticked.is_empty() => {
                let ids = (self.turns().iter())
                    .filter(|turn| selecting.ticked.contains(&turn.id))
                    .map(|turn| turn.id.clone())
                    .collect();
                Command::Do(Action::DeleteTurns(ids))
            }
            _ => Command::None,
        }
    }

    pub fn composer_key(&self, key: KeyEvent, text: &str) -> Option<Command> {
        let live = self.live.is_some();
        match key.code {
            KeyCode::Enter if key.modifiers.is_empty() => {
                Some(if live { Command::None } else { self.generate(Generate::Send(text.to_owned())) })
            }
            KeyCode::Left if key.modifiers.is_empty() && text.is_empty() && !live => Some(self.swipe(Direction::Left)),
            KeyCode::Right if key.modifiers.is_empty() && text.is_empty() && !live => {
                Some(self.swipe(Direction::Right))
            }
            _ => None,
        }
    }

    pub fn selection_lines(&self) -> Option<[Line<'static>; 2]> {
        let count = self.selecting.as_ref()?.ticked.len();
        Some([
            Line::from(format!("{count} selected.")),
            Line::styled(format!("enter: Delete {}   esc: Cancel", format::count(count, "message")), fg(P.muted)),
        ])
    }

    pub fn rows(&self, width: usize, focused: bool, now: Instant, ui: &Ui) -> Rows {
        let live = self.live.as_ref();
        let flags = Flags::new(ui);
        let marked = self.marked();
        let swiping = |turn: &TurnView| live.filter(|live| live.generate == Generate::Swipe(turn.id.clone()));
        let sending = live.filter(|live| matches!(live.generate, Generate::Send(_)) && live.turn.is_some());
        let last = match sending {
            Some(live) if !live.reasoning.is_empty() => Some(self.turns().len()),
            _ => (self.turns().iter()).rposition(|turn| match swiping(turn) {
                Some(live) => !live.reasoning.is_empty(),
                None => (turn.message.as_ref())
                    .and_then(|message| message.model.as_ref())
                    .is_some_and(|model| !model.reasoning.is_empty()),
            }),
        };
        let mut rows = Rows::default();
        let mut number = 0;
        let notes = |rows: &mut Rows, after: usize| {
            for note in self.notes.iter().filter(|note| note.after.min(self.turns().len()) == after) {
                note_rows(rows, &note.report, width);
                rows.push(Line::default());
            }
        };
        notes(&mut rows, 0);
        for (index, turn) in self.turns().iter().enumerate() {
            if turn.message.is_some() {
                number += 1;
            }
            let start = rows.rows.len();
            let swiping = swiping(turn);
            let shown = swiping.and_then(|live| live.turn.as_ref()).unwrap_or(turn);
            let card = Card { turn: shown, number, swiping, width, focused, now, ui, last: last == Some(index) };
            self.card(&mut rows, &card);
            if marked == Some(index) {
                for row in &mut rows.rows[start..] {
                    row.marked = true;
                }
            }
            rows.spans.push(start..rows.rows.len());
            rows.push(Line::default());
            notes(&mut rows, index + 1);
        }
        if let Some(live) = live.filter(|live| matches!(live.generate, Generate::Send(_))) {
            number += 1;
            match &live.turn {
                Some(turn) => {
                    let card = Card {
                        turn,
                        number,
                        swiping: Some(live),
                        width,
                        focused,
                        now,
                        ui,
                        last: last == Some(self.turns().len()),
                    };
                    self.card(&mut rows, &card);
                }
                None => {
                    let mut header = Vec::new();
                    if ui.show_message_indices {
                        header.push(Span::styled(format!("#{number} "), fg(P.muted)));
                    }
                    header.push(Span::styled(self.character.clone(), bold(P.assistant)));
                    rows.push(Line::from(header));
                    let said = Said {
                        which: (None, false),
                        text: &live_text(live, now),
                        streaming: live.received,
                        base: Style::new(),
                    };
                    self.body(&mut rows, said, width, flags);
                }
            }
        }
        if self.turns().is_empty() && live.is_none() {
            rows.push(Line::styled("No messages yet.", fg(P.muted)));
        }
        let shown: Vec<&str> =
            (self.turns().iter()).filter_map(|turn| turn.message.as_ref()).map(|message| message.id.as_str()).collect();
        self.renders.borrow_mut().retain(|(id, _), _| match id {
            Some(id) => shown.contains(&id.as_str()),
            None => live.is_some(),
        });
        rows
    }

    fn render(&self, rows: &mut Rows, said: Said, indent: usize, width: usize, flags: Flags) {
        let mut renders = self.renders.borrow_mut();
        let (rendering, wrapped) =
            (renders.entry(said.which)).or_insert_with(|| (Rendering::new(flags, said.base), None));
        if rendering.update(said.text, said.base, flags, said.streaming) {
            *wrapped = None;
        }
        let index = rows.texts.len();
        match wrapped.as_ref().filter(|wrapped| (wrapped.indent, wrapped.width) == (indent, width)) {
            Some(wrapped) => {
                rows.rows.extend(wrapped.rows.iter().cloned().map(|mut row| {
                    if let Some(source) = &mut row.source {
                        source.text = index;
                    }
                    row
                }));
                rows.texts.push(said.text.to_owned());
            }
            None => {
                let start = rows.rows.len();
                rows.lines(said.text, &rendering.lines(), indent, width);
                *wrapped = Some(Wrapped { indent, width, rows: rows.rows[start..].to_vec() });
            }
        }
    }

    fn body(&self, rows: &mut Rows, said: Said, width: usize, flags: Flags) {
        if blank(said.text) {
            return;
        }
        if said.which.0.is_none() && !said.streaming {
            rows.text(said.text.to_owned(), 2, width, said.base);
            return;
        }
        self.render(rows, said, 2, width, flags);
    }

    fn card(&self, rows: &mut Rows, card: &Card) {
        let Card { turn, number, swiping, width, focused, now, ui, last } = *card;
        let flags = Flags::new(ui);
        let Some(message) = &turn.message else {
            rows.push(Line::styled("(no message)", fg(P.muted)));
            return;
        };
        let edit = self.edit.as_ref().filter(|edit| edit.turn == turn.id);
        let role_style = match message.role {
            Role::User => bold(P.user),
            Role::Assistant => bold(P.assistant),
        };
        let mut header = vec![];
        if let Some(selecting) = &self.selecting {
            header.push(if selecting.ticked.contains(&turn.id) {
                Span::styled(TICK, fg(P.success))
            } else {
                Span::raw(TICK_BLANK)
            });
        }
        let lead = header.len();
        let apart = |header: &Vec<Span<'static>>| if header.len() > lead { " · " } else { "" };
        if ui.show_message_indices {
            header.push(Span::styled(format!("#{number} "), fg(P.muted)));
        }
        if !message.participant.is_empty() {
            header.push(Span::styled(message.participant.clone(), role_style));
        }
        if ui.show_message_timestamps {
            let edited = if message.time_modified.is_some() { "*" } else { "" };
            let time = format::time(message.time_modified.unwrap_or(message.time_created));
            let piece = format!("{}{time}{edited}", apart(&header));
            header.push(Span::styled(piece, fg(P.muted)));
        }
        if let Some(model) = &message.model
            && let (Some(provider), Some(name)) = (&model.provider, &model.model)
        {
            let piece = format!("{}{provider} - {name}", apart(&header));
            header.push(Span::styled(piece, fg(P.muted)));
        }
        let (content, reasoning, durations, received) = match swiping {
            Some(live) => (
                live_text(live, now),
                live.reasoning.clone(),
                (live.content_duration, live.reasoning_duration),
                live.reply_received_time,
            ),
            None => {
                let model = message.model.as_ref();
                (
                    message.content.clone(),
                    model.map_or_else(String::new, |model| model.reasoning.clone()),
                    model.map_or((0.0, 0.0), |m| (m.content_duration, m.reasoning_duration)),
                    model.and_then(|model| model.reply_received_time),
                )
            }
        };
        let measured = measured(durations);
        let mut figures = Vec::new();
        if ui.show_message_token_count
            && let Some(tokens) = token_count(message)
        {
            figures.push(format!("{tokens}t"));
        }
        if ui.show_message_duration
            && let Some(seconds) = measured
        {
            figures.push(format::seconds(Some(seconds)));
        }
        if !figures.is_empty() {
            let piece = format!("{}{}", apart(&header), figures.join(" · "));
            header.push(Span::styled(piece, fg(P.muted)));
        }
        if !turn.enabled {
            header.push(Span::styled(format!("{}Disabled", apart(&header)), fg(P.warning)));
        }
        rows.push(Line::from(header));
        if ui.message_timing_display == MessageTimingDisplay::UnderHeader && measured.is_some() {
            let timing = Timing {
                queued: message.time_created,
                received,
                durations,
                tokens: generation_tokens(message.model.as_ref()),
            };
            for line in timing.lines() {
                rows.push(Line::styled(format!("  {line}"), fg(P.dim)));
            }
        }
        let continued = Generate::Continue(turn.id.clone());
        let streaming = match swiping {
            Some(live) => live.received,
            None => self.live.as_ref().is_some_and(|live| live.generate == continued),
        };
        let id = swiping.is_none().then(|| message.id.clone());
        let editing_reasoning = edit.filter(|edit| edit.reasoning);
        if !reasoning.is_empty() {
            let (content_duration, reasoning_duration) = durations;
            let summary = if swiping.is_some() && blank(&content) {
                "Thinking...".to_owned()
            } else if reasoning_duration > 0.0 {
                let seconds = reasoning_duration.round() as usize;
                format!("Thought for {}", format::count(seconds, "second"))
            } else if content_duration > 0.0 {
                "Thought for some time".to_owned()
            } else {
                "Thinking...".to_owned()
            };
            let by_display = match ui.reasoning_display {
                ReasoningDisplay::AlwaysExpanded => true,
                ReasoningDisplay::AlwaysCollapsed => false,
                ReasoningDisplay::LastExpanded => last,
            };
            let open = self.open.unwrap_or(by_display) || editing_reasoning.is_some();
            let toggle = if open { "▾" } else { "▸" };
            rows.push(Line::styled(format!("  {toggle} {summary}"), fg(P.muted).add_modifier(Modifier::ITALIC)));
            if open && editing_reasoning.is_none() {
                let said = Said {
                    which: (id.clone(), true),
                    text: &reasoning,
                    streaming: swiping.is_some() || streaming,
                    base: fg(P.muted),
                };
                self.render(rows, said, 4, width, flags);
            }
        }
        if let Some(edit) = editing_reasoning {
            rows.field(edit, edit.indent(), width, focused);
        }
        match edit.filter(|edit| !edit.reasoning) {
            Some(edit) => rows.field(edit, edit.indent(), width, focused),
            None => {
                let said = Said { which: (id, false), text: &content, streaming, base: Style::new() };
                self.body(rows, said, width, flags);
            }
        }
        if self.swipeable().is_some_and(|tail| tail.id == turn.id) && self.selecting.is_none() {
            let (active, count) = match swiping {
                Some(live) if live.turn.is_none() => (turn.message_count + 1, turn.message_count + 1),
                _ => (turn.active_message.map_or(0, |a| a + 1), turn.message_count),
            };
            rows.push(Line::styled(format!("  ‹ {active}/{count} ›"), fg(P.muted)));
        }
    }
}

#[derive(Clone, Copy)]
struct Card<'a> {
    turn: &'a TurnView,
    number: usize,
    swiping: Option<&'a Live>,
    width: usize,
    focused: bool,
    now: Instant,
    ui: &'a Ui,
    last: bool,
}

fn positive(seconds: f64) -> Option<f64> {
    (seconds > 0.0).then_some(seconds)
}

fn measured((content, reasoning): (f64, f64)) -> Option<f64> {
    let total = positive(content).unwrap_or(0.0) + positive(reasoning).unwrap_or(0.0);
    positive(total)
}

fn generation_tokens(model: Option<&ModelView>) -> Option<u64> {
    let model = model?;
    let completion = model.completion_tokens.filter(|&tokens| tokens > 0)?;
    Some(completion + model.reasoning_tokens.unwrap_or(0))
}

fn token_count(message: &MessageView) -> Option<u64> {
    let model = message.model.as_ref();
    match message.content_tokens.filter(|&tokens| tokens > 0) {
        Some(content) => Some(content + model.and_then(|m| m.reasoning_tokens).unwrap_or(0)),
        None => generation_tokens(model),
    }
}

struct Timing {
    queued: Timestamp,
    received: Option<Timestamp>,
    durations: (f64, f64),
    tokens: Option<u64>,
}

impl Timing {
    fn lines(&self) -> Vec<String> {
        let (content, reasoning) = self.durations;
        let first_token = (self.received)
            .map(|received| received.0.duration_since(self.queued.0).as_secs_f64())
            .filter(|&seconds| seconds >= 0.0);
        let mut lines = vec![
            format!("Generation queued: {}", format::timestamp(Some(self.queued))),
            format!("Reply received: {}", format::timestamp(self.received)),
            format!("Time to first token: {}", format::seconds(first_token)),
            format!("Generation time: {}", format::seconds(positive(content))),
            format!("Thinking time: {}", format::seconds(positive(reasoning))),
        ];
        if let (Some(tokens), Some(seconds)) = (self.tokens, measured(self.durations)) {
            let rate = format::fixed(tokens as f64 / seconds, 1);
            lines.push(format!("Token rate: {rate} t/s"));
        }
        lines
    }
}

struct Said<'a> {
    which: Which,
    text: &'a str,
    streaming: bool,
    base: Style,
}

fn live_text(live: &Live, now: Instant) -> String {
    if live.received {
        return live.content.clone();
    }
    let seconds = now.saturating_duration_since(live.started).as_secs();
    match seconds {
        0..3 => String::new(),
        3..8 => format!("Waiting for model... ({seconds}s)"),
        8..30 => format!("Still waiting for first response... ({seconds}s)"),
        _ => format!("Provider is taking unusually long... ({seconds}s)"),
    }
}

fn note_rows(rows: &mut Rows, report: &Report, width: usize) {
    match report {
        Report::Failure(message) => {
            rows.text(format!("error: {message}"), 0, width, fg(P.error));
        }
        Report::Notice(message) => {
            let label = "── ashyo ";
            let rule = "─".repeat(width.saturating_sub(format::width(label)));
            rows.push(Line::styled(format!("{label}{rule}"), bold(P.muted)));
            rows.text(message.clone(), 0, width, Style::new());
        }
    }
}
