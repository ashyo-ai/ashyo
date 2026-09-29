
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::time::Instant;

use ashyo::chat::{Role, Timestamp};
use ashyo::config::{MessageTimingDisplay, ReasoningDisplay, Ui};
use ashyo::runtime::{Direction, Runtime};
use ashyo::view::{ChatSettings, ChatView, ContextUsage, MessageView, ModelView, TurnView};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::app::{Action, Command, Generate, Live, Report};
use super::editor::Editor;
use super::format::{self, wrap_ranges};
use super::markdown::{self, Flags, Rendering};
use super::theme::{P, bold, fg};

/// What an in-place edit says under its field.
pub const EDIT_HINT: &str = "editing (enter: save, esc: cancel)";

/// A ticked message's mark in the selection mode, and an unticked one's blank.
const TICK: &str = "✔ ";
const TICK_BLANK: &str = "  ";

/// A row of the transcript as drawn, with where its text came from, which is what a selection
/// over it copies.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub line: Line<'static>,
    /// The text the row shows, none for a row nothing is copied from: a header, a footer, a
    /// blank between cards.
    pub source: Option<Source>,
    /// Whether the row is the marked message's, down which the transcript draws its mark.
    pub marked: bool,
}

/// The slice of a copied text a row shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Which of the transcript's texts.
    pub text: usize,
    /// The bytes of it the row shows; for a rendered row, from where a selection beginning
    /// before the row's text begins to where one ending past it ends.
    pub range: Range<usize>,
    /// The columns the row draws before them.
    pub indent: usize,
    /// For a row rendered from the text, where each character it draws was said.
    pub rendered: Option<Rendered>,
}

/// Where the characters a rendered row draws were said in its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// Each character, its width and the bytes of the text it was rendered from; none for one
    /// not said there as it is drawn.
    pub cells: Vec<(usize, Option<Range<usize>>)>,
    /// The whole lines of the text the row's line came from, which a character said nowhere
    /// stands for.
    pub line: Range<usize>,
}

impl Rendered {
    /// The bytes of the text the character drawn at `column` of the row's text came from: its
    /// own, or its whole lines for one said nowhere; none past the row's last character.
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

/// The transcript as drawn: its rows, the texts they show slices of, the rows each turn's card
/// takes, in the turns' order, and the row an in-place edit's cursor is on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rows {
    pub rows: Vec<Row>,
    pub texts: Vec<String>,
    pub spans: Vec<Range<usize>>,
    pub cursor: Option<usize>,
}

impl Rows {
    fn push(&mut self, line: Line<'static>) {
        self.rows.push(Row {
            line,
            source: None,
            marked: false,
        });
    }

    /// `text` wrapped to `width` less `indent`, each row indented by `indent` columns and drawn in
    /// `style`, every row copying its slice of it.
    fn text(&mut self, text: String, indent: usize, width: usize, style: Style) {
        let index = self.texts.len();
        for range in wrap_ranges(&text, width.saturating_sub(indent)) {
            let shown = format!("{}{}", " ".repeat(indent), &text[range.clone()]);
            self.rows.push(Row {
                line: Line::styled(shown, style),
                source: Some(Source {
                    text: index,
                    range,
                    indent,
                    rendered: None,
                }),
                marked: false,
            });
        }
        self.texts.push(text);
    }

    /// Rendered `lines` of `text` wrapped to `width` less `indent` and each line's lead, each
    /// row indented by `indent` columns and its line's lead or hang; a rule drawn across the
    /// width, a fence's rows painted in its background to the width. Every row knows where in
    /// `text` each character it draws was said, so a selection copies the text between the
    /// first selected character and the last; a row whose line came from none copies nothing.
    fn lines(&mut self, text: &str, lines: &[&markdown::Line], indent: usize, width: usize) {
        let index = self.texts.len();
        for line in lines {
            let said = line.text();
            let lead = line.lead_width();
            let columns = width.saturating_sub(indent + lead);
            let margin = Span::raw(" ".repeat(indent));
            let source = line
                .source
                .clone()
                .filter(|source| text.get(source.clone()).is_some());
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
            for (row, range) in ranges.into_iter().enumerate() {
                let mut spans = vec![margin.clone()];
                spans.extend(
                    if row == 0 { &line.lead } else { &line.hang }
                        .iter()
                        .cloned(),
                );
                let shown = slice(&line.spans, range.clone());
                let taken: usize = shown.iter().map(|span| format::width(&span.content)).sum();
                spans.extend(shown);
                if let Some(fill) = line.fill {
                    let pad = columns.saturating_sub(taken);
                    spans.push(Span::styled(" ".repeat(pad), Style::new().bg(fill)));
                }
                let source = source.as_ref().map(|line_source| {
                    let cells: Vec<(usize, Option<Range<usize>>)> = (chars.iter())
                        .zip(&line.map)
                        .filter(|((at, _), _)| range.contains(at))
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
                        rendered: Some(Rendered {
                            cells,
                            line: line_source.clone(),
                        }),
                    }
                });
                self.rows.push(Row {
                    line: Line::from(spans),
                    source,
                    marked: false,
                });
            }
        }
        self.texts.push(text.to_owned());
    }

    /// `edit`'s field wrapped to `width` less `indent`, its cursor drawn if `cursor`, then the
    /// muted line saying what Enter and Esc do; nothing in it is copied.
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

/// The spans of `spans` that the bytes `range` of what they say fall in, cut to them.
fn slice(spans: &[Span<'static>], range: Range<usize>) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut at = 0;
    for span in spans {
        let end = at + span.content.len();
        let (from, to) = (range.start.max(at), range.end.min(end));
        if from < to {
            out.push(Span::styled(
                span.content[from - at..to - at].to_owned(),
                span.style,
            ));
        }
        at = end;
    }
    out
}

/// Which text a rendering is of: the content or the reasoning (`true`) of the message with an id,
/// or with none of the generation streaming into the chat.
type Which = (Option<String>, bool);

/// A failure or a notice reported while the chat was open, after the turn it followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// How many turns the transcript held when it was reported.
    pub after: usize,
    pub report: Report,
}

/// What the status line reads of the chat.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    /// Its persona and character, which name an unnamed chat.
    pub participants: String,
    /// Its connection's provider and model, as `<provider>/<model>`.
    pub provider: Option<String>,
    pub model: Option<String>,
    pub usage: Option<ContextUsage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageAction {
    /// Enable or disable the turn, as it is enabled or not.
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
    /// Its name.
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

/// A message's content, or its reasoning, being edited in its card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub turn: String,
    pub message: String,
    pub reasoning: bool,
    pub editor: Editor,
}

impl Edit {
    /// The columns its field is drawn after in the card: the content's, or the reasoning's.
    pub fn indent(&self) -> usize {
        if self.reasoning { 4 } else { 2 }
    }
}

/// The messages ticked for deletion, and the one ticked last, which a range is taken from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selecting {
    pub ticked: BTreeSet<String>,
    pub anchor: Option<String>,
}

pub struct Chat {
    pub id: String,
    /// The chat as read when it opened, patched since.
    pub view: ChatView,
    /// The character a reply is stamped with.
    pub character: String,
    /// The index of the message a jump marked; none while the mark follows the newest.
    pub mark: Option<usize>,
    /// Whether a send, a swipe that generates, and a continue show their prompt first.
    pub inspector: bool,
    /// Whether Ctrl-O opened every reasoning block, or folded every one; none while each opens
    /// as the reasoning display has it.
    pub open: Option<bool>,
    /// The messages ticked for deletion, while selecting.
    pub selecting: Option<Selecting>,
    /// The message being edited in its card.
    pub edit: Option<Edit>,
    pub notes: Vec<Note>,
    pub status: Status,
    /// The generation streaming into the chat.
    pub live: Option<Live>,
    /// The messages' contents and reasoning as last rendered, before wrapping.
    renders: RefCell<HashMap<Which, Rendering>>,
}

/// Whether `text` holds nothing but whitespace.
fn blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// The connection's provider as its key names it, and its model, in `settings`.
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
    /// The open chat with `id`: the one read of its view.
    pub fn open(runtime: &Runtime, id: String) -> Result<Chat, String> {
        let view = runtime.chat_view(&id).map_err(|e| e.to_string())?;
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

    /// Re-read what the settings decide: the character a reply is stamped with, whether a
    /// message can be continued, and what the status line reads. The transcript is not re-read.
    pub fn refresh(&mut self, runtime: &Runtime) -> Result<(), String> {
        let settings = runtime.chat_settings(&self.id).map_err(|e| e.to_string())?;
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

    /// The chat's name as the status line reads it: its own, else its persona and character.
    pub fn name(&self) -> &str {
        self.view
            .name
            .as_deref()
            .unwrap_or(&self.status.participants)
    }

    /// Read the path afresh, each report kept, at most after its last turn.
    pub fn reproject(&mut self, runtime: &Runtime) -> Result<(), String> {
        self.view = runtime.chat_view(&self.id).map_err(|e| e.to_string())?;
        let turns = self.view.turns.len();
        for note in &mut self.notes {
            note.after = note.after.min(turns);
        }
        Ok(())
    }

    pub fn turns(&self) -> &[TurnView] {
        &self.view.turns
    }

    /// Put `turn` in the transcript at its index, in place of the turn with its id, shifting the
    /// turns after it.
    pub fn put(&mut self, turn: TurnView) {
        let turns = &mut self.view.turns;
        if let Some(at) = turns.iter().position(|t| t.id == turn.id) {
            turns.remove(at);
        }
        let index = turn.index.min(turns.len());
        turns.insert(index, turn);
        self.reindex();
    }

    /// Put `turn` in place of the turn with its id, if the transcript shows one.
    pub fn replace(&mut self, turn: TurnView) {
        if self.turns().iter().any(|t| t.id == turn.id) {
            self.put(turn);
        }
    }

    /// Take the turn with `id` out of the transcript, and its edit and its tick with it.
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

    /// Number the turns by their place.
    fn reindex(&mut self) {
        for (index, turn) in self.view.turns.iter_mut().enumerate() {
            turn.index = index;
        }
    }

    /// The index of the marked message: the one a jump marked while there is one, else the
    /// newest; none on an empty transcript.
    pub fn marked(&self) -> Option<usize> {
        let last = self.turns().len().checked_sub(1)?;
        Some(self.mark.filter(|&mark| mark < last).unwrap_or(last))
    }

    pub fn marked_turn(&self) -> Option<&TurnView> {
        self.turns().get(self.marked()?)
    }

    /// Mark the message at `index`, the newest followed rather than indexed, so the mark stays on
    /// whatever is said last.
    pub fn set_mark(&mut self, index: usize) {
        self.mark = (index + 1 < self.turns().len()).then_some(index);
    }

    /// The shown message with `id`.
    fn message_mut(&mut self, id: &str) -> Option<&mut MessageView> {
        (self.view.turns.iter_mut())
            .filter_map(|turn| turn.message.as_mut())
            .find(|message| message.id == id)
    }

    /// Add a continue's delta to the active message of the turn with `turn_id`: its text and
    /// reasoning, its durations so far, and when its reply was received.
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

    /// Open every reasoning block, or fold every one: the opposite of what Ctrl-O last did, or
    /// of `display`'s blocks when it did nothing since the display last changed, opened unless
    /// they are all expanded.
    pub fn toggle_reasoning(&mut self, display: ReasoningDisplay) {
        let open = (self.open).unwrap_or(display == ReasoningDisplay::AlwaysExpanded);
        self.open = Some(!open);
    }

    /// The tail turn, if its active message is the assistant's: the turn the swipe footer is on.
    fn swipeable(&self) -> Option<&TurnView> {
        self.turns().last().filter(|turn| {
            turn.message
                .as_ref()
                .is_some_and(|m| m.role == Role::Assistant)
        })
    }

    /// Whether the continue the footer offers applies to `turn`: the connection continues a
    /// message, the tail turn's active message was generated, and it holds more than whitespace.
    fn continuable(&self, turn: &TurnView) -> bool {
        self.view.can_continue
            && self.turns().last().is_some_and(|last| last.id == turn.id)
            && turn
                .message
                .as_ref()
                .is_some_and(|message| message.generated && !blank(&message.content))
    }

    /// Generate `generate`, or inspect its prompt first with the inspector on.
    pub fn generate(&self, generate: Generate) -> Command {
        Command::Do(if self.inspector {
            Action::Inspect(generate)
        } else {
            Action::Generate(generate)
        })
    }

    /// Swipe the footer's turn: to the previous alternate, or the next, generating a new one past
    /// the last.
    pub fn swipe(&self, direction: Direction) -> Command {
        let Some(turn) = self.swipeable() else {
            return Command::None;
        };
        let last = turn
            .active_message
            .is_some_and(|active| active + 1 == turn.message_count);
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

    /// Run `action` on the message of the turn with `turn_id`, but a deletion, which asks first:
    /// an edit opens in the card, the rest ask the runtime.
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

    /// What deleting as `action` asks the runtime for: the turn, or the swipe shown.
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
        let Some(message) = (self.turns().iter())
            .find(|turn| turn.id == turn_id)
            .and_then(|turn| turn.message.as_ref())
        else {
            return;
        };
        let text = if reasoning {
            message
                .model
                .as_ref()
                .map_or_else(String::new, |model| model.reasoning.clone())
        } else {
            message.content.clone()
        };
        self.edit = Some(Edit {
            turn: turn_id.to_owned(),
            message: message.id.clone(),
            reasoning,
            editor: Editor::new(text),
        });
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

    /// Start selecting messages for deletion, nothing ticked, any edit put back.
    pub fn start_selecting(&mut self) {
        self.edit = None;
        self.selecting = Some(Selecting::default());
    }

    fn selectable(&self) -> Vec<String> {
        (self.turns().iter())
            .filter(|turn| turn.message.is_some())
            .map(|turn| turn.id.clone())
            .collect()
    }

    /// Tick the marked message, or untick it, and make it the anchor.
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

    /// Delete the ticked messages, when any is.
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

    /// A key the composer answers for the chat: Enter sends its `text`, ignored while a
    /// generation streams into the chat, and Left and Right on an empty composer swipe. None for
    /// any other key, which edits.
    pub fn composer_key(&self, key: KeyEvent, text: &str) -> Option<Command> {
        let live = self.live.is_some();
        match key.code {
            KeyCode::Enter if key.modifiers.is_empty() => Some(if live {
                Command::None
            } else {
                self.generate(Generate::Send(text.to_owned()))
            }),
            KeyCode::Left if key.modifiers.is_empty() && text.is_empty() && !live => {
                Some(self.swipe(Direction::Left))
            }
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
            Line::styled(
                format!(
                    "enter: Delete {}   esc: Cancel",
                    format::count(count, "message")
                ),
                fg(P.muted),
            ),
        ])
    }

    /// The transcript's rows at `width` columns at `now`, the cards drawn as the appearance
    /// preferences `ui` have them: the cards, one blank row between, a live send's card after
    /// them, and each note after the turn it followed; the marked message's rows marked, an
    /// in-place edit's cursor drawn while `focused`. The renderings of messages no longer shown
    /// are dropped.
    pub fn rows(&self, width: usize, focused: bool, now: Instant, ui: &Ui) -> Rows {
        let live = self.live.as_ref();
        let flags = Flags::new(ui);
        let marked = self.marked();
        let swiping =
            |turn: &TurnView| live.filter(|live| live.generate == Generate::Swipe(turn.id.clone()));
        let sending =
            live.filter(|live| matches!(live.generate, Generate::Send(_)) && live.turn.is_some());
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
            for note in self
                .notes
                .iter()
                .filter(|note| note.after.min(self.turns().len()) == after)
            {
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
            let card = Card {
                turn: shown,
                number,
                swiping,
                width,
                focused,
                now,
                ui,
                last: last == Some(index),
            };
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
        let shown: Vec<&str> = (self.turns().iter())
            .filter_map(|turn| turn.message.as_ref())
            .map(|message| message.id.as_str())
            .collect();
        self.renders.borrow_mut().retain(|(id, _), _| match id {
            Some(id) => shown.contains(&id.as_str()),
            None => live.is_some(),
        });
        rows
    }

    /// Add `said`'s rows to `rows`, rendered under `flags` and wrapped to `width` after `indent`
    /// columns, its rendering kept, and fed only what it adds while it streams.
    fn render(&self, rows: &mut Rows, said: Said, indent: usize, width: usize, flags: Flags) {
        let mut renders = self.renders.borrow_mut();
        let rendering =
            (renders.entry(said.which)).or_insert_with(|| Rendering::new(flags, said.base));
        rendering.update(said.text, said.base, flags, said.streaming);
        rows.lines(said.text, &rendering.lines(), indent, width);
    }

    /// Add a message's content to `rows`, as [`Chat::render`] renders it, at the card's indent;
    /// nothing when it is blank, and a waiting label, which is not the message's, as it is.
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

    /// The card of `card`'s turn.
    fn card(&self, rows: &mut Rows, card: &Card) {
        let Card {
            turn,
            number,
            swiping,
            width,
            focused,
            now,
            ui,
            last,
        } = *card;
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
        // What the header holds before its first ` · `, which a later piece is set apart from.
        let lead = header.len();
        let apart = |header: &Vec<Span<'static>>| if header.len() > lead { " · " } else { "" };
        if ui.show_message_indices {
            header.push(Span::styled(format!("#{number} "), fg(P.muted)));
        }
        if !message.participant.is_empty() {
            header.push(Span::styled(message.participant.clone(), role_style));
        }
        if ui.show_message_timestamps {
            let edited = if message.time_modified.is_some() {
                "*"
            } else {
                ""
            };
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
            header.push(Span::styled(
                format!("{}Disabled", apart(&header)),
                fg(P.warning),
            ));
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
        // The texts a generation streams into: a swipe's preview, a send's reply, or the message
        // a continue appends to.
        let continued = Generate::Continue(turn.id.clone());
        let streaming = match swiping {
            Some(live) => live.received,
            None => self
                .live
                .as_ref()
                .is_some_and(|live| live.generate == continued),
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
            rows.push(Line::styled(
                format!("  {toggle} {summary}"),
                fg(P.muted).add_modifier(Modifier::ITALIC),
            ));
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
                let said = Said {
                    which: (id, false),
                    text: &content,
                    streaming,
                    base: Style::new(),
                };
                self.body(rows, said, width, flags);
            }
        }
        if self.swipeable().is_some_and(|tail| tail.id == turn.id) && self.selecting.is_none() {
            let (active, count) = match swiping {
                Some(live) if live.turn.is_none() => {
                    (turn.message_count + 1, turn.message_count + 1)
                }
                _ => (turn.active_message.map_or(0, |a| a + 1), turn.message_count),
            };
            rows.push(Line::styled(format!("  ‹ {active}/{count} ›"), fg(P.muted)));
        }
    }
}

/// A card to draw: its turn, the `number`th with a message, its reply from `swiping` while that
/// generates it (a swipe's preview, or a sent reply's new turn, once the generation started), at
/// `width` columns and `now`, the edit's cursor drawn while `focused`, drawn as the appearance
/// preferences `ui` have it, `last` if it is the last card with reasoning.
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

/// `seconds` when they are above zero.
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

/// What a message's timing lines read: when it was queued and its reply received, its content's
/// and reasoning's durations, and the tokens its generation produced.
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
            format!(
                "Generation queued: {}",
                format::timestamp(Some(self.queued))
            ),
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

/// A text to render: which it is, what it says so far, whether a generation is streaming into
/// it, and the style it is drawn in before markdown styles it.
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
