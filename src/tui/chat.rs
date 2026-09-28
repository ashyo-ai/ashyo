
use std::collections::{BTreeSet, HashSet};
use std::ops::Range;

use ashyo::chat::Role;
use ashyo::runtime::{Direction, Runtime};
use ashyo::view::{ChatSettings, ChatView, ContextUsage, MessageView, TurnView};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};

use super::app::{Action, Command, Generate, Live, Modal, Report, Submit};
use super::format::{self, wrap_ranges};
use super::theme::{P, bold, fg};

/// A row of the transcript as drawn, with where its text came from, which is what a selection
/// over it copies.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub line: Line<'static>,
    /// The text the row shows, none for a row nothing is copied from: a header, a footer, a
    /// blank between cards.
    pub source: Option<Source>,
    /// Whether the row is the selected turn's, down which the transcript draws its mark.
    pub marked: bool,
}

/// The slice of a copied text a row shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Which of the transcript's texts.
    pub text: usize,
    /// The bytes of it the row shows.
    pub range: Range<usize>,
    /// The columns the row draws before them.
    pub indent: usize,
}

/// The transcript as drawn: its rows, and the texts they show slices of.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rows {
    pub rows: Vec<Row>,
    pub texts: Vec<String>,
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
                }),
                marked: false,
            });
        }
        self.texts.push(text);
    }
}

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

pub struct Chat {
    pub id: String,
    /// The chat as read when it opened, patched since.
    pub view: ChatView,
    /// The character a reply is stamped with.
    pub character: String,
    /// The selected turn's index.
    pub cursor: usize,
    /// Whether a send, a swipe that generates, and a continue show their prompt first.
    pub inspector: bool,
    /// The turns whose reasoning is shown.
    pub expanded: HashSet<String>,
    /// The turns selected for deletion, while selecting.
    pub selection: Option<BTreeSet<String>>,
    pub notes: Vec<Note>,
    pub status: Status,
    /// The generation streaming into the chat.
    pub live: Option<Live>,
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
            cursor: 0,
            inspector: false,
            expanded: HashSet::new(),
            selection: None,
            notes: Vec::new(),
            status: Status::default(),
            live: None,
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

    fn turns(&self) -> &[TurnView] {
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

    /// Take the turn with `id` out of the transcript.
    pub fn remove(&mut self, id: &str) {
        self.view.turns.retain(|turn| turn.id != id);
        self.reindex();
    }

    /// Number the turns by their place, and keep the cursor on one.
    fn reindex(&mut self) {
        for (index, turn) in self.view.turns.iter_mut().enumerate() {
            turn.index = index;
        }
        self.cursor = self.cursor.min(self.view.turns.len().saturating_sub(1));
    }

    /// The shown message with `id`.
    fn message_mut(&mut self, id: &str) -> Option<&mut MessageView> {
        (self.view.turns.iter_mut())
            .filter_map(|turn| turn.message.as_mut())
            .find(|message| message.id == id)
    }

    /// Add a continue's delta to the active message of the turn with `turn_id`: its text and
    /// reasoning, and its durations so far.
    pub fn append_delta(
        &mut self,
        turn_id: &str,
        (content, reasoning): (&str, &str),
        (content_duration, reasoning_duration): (f64, f64),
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
        }
    }

    fn selected(&self) -> Option<&TurnView> {
        self.turns().get(self.cursor)
    }

    pub fn end_selection(&mut self) {
        self.selection = None;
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

    /// A key while selecting turns for deletion: Esc stops, the arrows move, Space ticks, and
    /// Enter deletes the ticked turns.
    pub fn selection_key(&mut self, key: KeyEvent) -> Command {
        let count = self.view.turns.len();
        let Some(selection) = &mut self.selection else {
            return Command::None;
        };
        match key.code {
            KeyCode::Esc => self.selection = None,
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(count.saturating_sub(1));
            }
            KeyCode::Char(' ') => {
                if let Some(turn) = self.view.turns.get(self.cursor)
                    && !selection.remove(&turn.id)
                {
                    selection.insert(turn.id.clone());
                }
            }
            KeyCode::Enter if !selection.is_empty() => {
                return Command::Do(Action::DeleteTurns(selection.iter().cloned().collect()));
            }
            _ => {}
        }
        Command::None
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

    /// A key with the transcript focused.
    pub fn transcript_key(&mut self, key: KeyEvent) -> Command {
        let live = self.live.is_some();
        let count = self.turns().len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(count.saturating_sub(1));
            }
            KeyCode::Home | KeyCode::Char('g') => self.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.cursor = count.saturating_sub(1),
            KeyCode::Char('z') => {
                if let Some(turn) = self.selected().map(|turn| turn.id.clone())
                    && !self.expanded.remove(&turn)
                {
                    self.expanded.insert(turn);
                }
            }
            KeyCode::Char('p') => self.inspector = !self.inspector,
            KeyCode::Char('s') => return Command::Do(Action::OpenSettings),
            KeyCode::Char('q') => return Command::Do(Action::CloseChat),
            KeyCode::Char('n') if !self.view.temporary => {
                let name = self.view.name.clone().unwrap_or_default();
                return Command::Modal(Modal::prompt("Rename chat", name, Submit::RenameChat));
            }
            _ if live => {}
            KeyCode::Char('v') => self.selection = Some(BTreeSet::new()),
            KeyCode::Left | KeyCode::Char('h') => return self.swipe(Direction::Left),
            KeyCode::Right | KeyCode::Char('l') => return self.swipe(Direction::Right),
            _ => return self.turn_key(key),
        }
        Command::None
    }

    /// A key acting on the selected turn.
    fn turn_key(&self, key: KeyEvent) -> Command {
        let Some(turn) = self.selected() else {
            return Command::None;
        };
        let message = turn.message.as_ref();
        let footer = self.swipeable().is_some_and(|tail| tail.id == turn.id);
        match key.code {
            KeyCode::Char('t') => Command::Do(Action::ToggleTurn(turn.id.clone())),
            KeyCode::Char('d') => Command::Modal(Modal::Confirm {
                text: "Delete?".to_owned(),
                detail: Some("The whole turn, every swipe.".to_owned()),
                action: Action::DeleteTurn(turn.id.clone()),
            }),
            KeyCode::Char('x') if footer && turn.message_count > 1 => {
                let Some(message) = message else {
                    return Command::None;
                };
                Command::Modal(Modal::Confirm {
                    text: "Delete?".to_owned(),
                    detail: Some("This swipe.".to_owned()),
                    action: Action::DeleteMessage(message.id.clone()),
                })
            }
            KeyCode::Char('K') if self.cursor > 0 => {
                Command::Do(Action::MoveTurn(turn.id.clone(), self.cursor - 1))
            }
            KeyCode::Char('J') if self.cursor + 1 < self.turns().len() => {
                Command::Do(Action::MoveTurn(turn.id.clone(), self.cursor + 1))
            }
            KeyCode::Char('e') => match message {
                Some(message) => Command::Modal(Modal::prompt(
                    "Edit message",
                    message.content.clone(),
                    Submit::EditMessage(message.id.clone()),
                )),
                None => Command::None,
            },
            KeyCode::Char('R') => {
                match message.and_then(|m| m.model.as_ref().map(|model| (m, model))) {
                    Some((message, model)) => Command::Modal(Modal::prompt(
                        "Edit reasoning",
                        model.reasoning.clone(),
                        Submit::EditReasoning(message.id.clone()),
                    )),
                    None => Command::None,
                }
            }
            KeyCode::Char('c') if self.continuable(turn) => {
                self.generate(Generate::Continue(turn.id.clone()))
            }
            KeyCode::Char('i') => match message.filter(|m| m.role == Role::Assistant) {
                Some(message) => Command::Do(Action::Itemization(message.id.clone())),
                None => Command::None,
            },
            _ => Command::None,
        }
    }

    /// What the composer's place reads while selecting turns for deletion.
    pub fn selection_lines(&self) -> Option<[Line<'static>; 2]> {
        let count = self.selection.as_ref()?.len();
        Some([
            Line::from(format!(
                "{count} selected. Space toggles the selected message."
            )),
            Line::styled(
                format!(
                    "Enter Delete {} · Esc Cancel",
                    format::count(count, "message")
                ),
                fg(P.muted),
            ),
        ])
    }

    /// The transcript's rows at `width` columns: the cards, one blank row between, a live send's
    /// card after them, and each note after the turn it followed; the selected turn's rows marked,
    /// its header reversed while `focused`.
    pub fn rows(&self, width: usize, focused: bool) -> Rows {
        let live = self.live.as_ref();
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
            let swiping = live.filter(|live| live.generate == Generate::Swipe(turn.id.clone()));
            let shown = swiping.and_then(|live| live.turn.as_ref()).unwrap_or(turn);
            self.card(&mut rows, shown, number, swiping, width, focused);
            if index == self.cursor {
                for row in &mut rows.rows[start..] {
                    row.marked = true;
                }
            }
            rows.push(Line::default());
            notes(&mut rows, index + 1);
        }
        if let Some(live) = live.filter(|live| matches!(live.generate, Generate::Send(_))) {
            number += 1;
            match &live.turn {
                Some(turn) => self.card(&mut rows, turn, number, Some(live), width, focused),
                None => {
                    rows.push(Line::from(vec![
                        Span::styled(format!("#{number} "), fg(P.muted)),
                        Span::styled(self.character.clone(), bold(P.assistant)),
                    ]));
                    body(&mut rows, live_text(live), width);
                }
            }
        }
        if self.turns().is_empty() && live.is_none() {
            rows.push(Line::styled("No messages yet.", fg(P.muted)));
        }
        rows
    }

    /// The card of `turn`, the `number`th with a message, its reply from `swiping` while that
    /// generates it: a swipe's preview, or a sent reply's new turn, once the generation started.
    fn card(
        &self,
        rows: &mut Rows,
        turn: &TurnView,
        number: usize,
        swiping: Option<&Live>,
        width: usize,
        focused: bool,
    ) {
        let focused = focused || self.selection.is_some();
        let selected = focused && self.selected().is_some_and(|t| t.id == turn.id);
        let marked = self.selection.as_ref().map(|selection| {
            if selection.contains(&turn.id) {
                "[x] "
            } else {
                "[ ] "
            }
        });
        let Some(message) = &turn.message else {
            rows.push(Line::styled("(no message)", fg(P.muted)));
            return;
        };
        let role_style = match message.role {
            Role::User => bold(P.user),
            Role::Assistant => bold(P.assistant),
        };
        let mut header = vec![];
        if let Some(marked) = marked {
            header.push(Span::raw(marked));
        }
        header.push(Span::styled(format!("#{number} "), fg(P.muted)));
        if !message.participant.is_empty() {
            header.push(Span::styled(message.participant.clone(), role_style));
        }
        let edited = if message.time_modified.is_some() {
            "*"
        } else {
            ""
        };
        let time = format::time(message.time_modified.unwrap_or(message.time_created));
        header.push(Span::styled(format!(" · {time}{edited}"), fg(P.muted)));
        if let Some(model) = &message.model
            && let (Some(provider), Some(name)) = (&model.provider, &model.model)
        {
            header.push(Span::styled(format!(" · {provider} - {name}"), fg(P.muted)));
        }
        if !turn.enabled {
            header.push(Span::styled(" · Disabled", fg(P.warning)));
        }
        let mut header = Line::from(header);
        if selected {
            header = header.reversed();
        }
        rows.push(header);
        let (content, reasoning, durations) = match swiping {
            Some(live) => (
                live_text(live),
                live.reasoning.clone(),
                (live.content_duration, live.reasoning_duration),
            ),
            None => {
                let model = message.model.as_ref();
                (
                    message.content.clone(),
                    model.map_or_else(String::new, |model| model.reasoning.clone()),
                    model.map_or((0.0, 0.0), |m| (m.content_duration, m.reasoning_duration)),
                )
            }
        };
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
            let open = self.expanded.contains(&turn.id);
            let toggle = if open { "▾" } else { "▸" };
            rows.push(Line::styled(
                format!("  {toggle} {summary}"),
                fg(P.muted).add_modifier(Modifier::ITALIC),
            ));
            if open {
                rows.text(reasoning, 4, width, fg(P.muted));
            }
        }
        body(rows, content, width);
        if self.swipeable().is_some_and(|tail| tail.id == turn.id) && self.selection.is_none() {
            let (active, count) = match swiping {
                Some(live) if live.turn.is_none() => {
                    (turn.message_count + 1, turn.message_count + 1)
                }
                _ => (turn.active_message.map_or(0, |a| a + 1), turn.message_count),
            };
            let mut footer = format!("  ‹ {active}/{count} ›");
            if count > 1 && swiping.is_none() {
                footer.push_str(" · x Delete swipe");
            }
            if swiping.is_none() && self.continuable(turn) {
                footer.push_str(" · c Continue");
            }
            rows.push(Line::styled(footer, fg(P.muted)));
        }
    }
}

/// What a live generation shows: its text, or while nothing has come, how long it has waited.
fn live_text(live: &Live) -> String {
    if live.received {
        return live.content.clone();
    }
    let seconds = live.started.elapsed().as_secs();
    match seconds {
        0..3 => String::new(),
        3..8 => format!("Waiting for model... ({seconds}s)"),
        8..30 => format!("Still waiting for first response... ({seconds}s)"),
        _ => format!("Provider is taking unusually long... ({seconds}s)"),
    }
}

/// Add `content` to `rows`, indented and wrapped to `width`; nothing when it is blank.
fn body(rows: &mut Rows, content: String, width: usize) {
    if blank(&content) {
        return;
    }
    rows.text(content, 2, width, Style::new());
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
