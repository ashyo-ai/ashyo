
use std::collections::{BTreeSet, HashSet};

use ashyo::chat::Role;
use ashyo::runtime::Runtime;
use ashyo::view::{ChatView, MessageView, TurnView};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Paragraph, Wrap};

use super::app::{Action, Command, Generate, Live, Modal, Submit};
use super::editor::Editor;
use super::format::{self, wrap};

/// Where the keys go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Composer,
    Transcript,
}

pub struct Chat {
    pub id: String,
    /// The chat as read when the screen opened, patched since.
    pub view: ChatView,
    /// The character a reply is stamped with.
    pub character: String,
    pub composer: Editor,
    pub focus: Focus,
    /// The selected turn's index.
    pub cursor: usize,
    /// Whether a send, a swipe that generates, and a continue show their prompt first.
    pub inspector: bool,
    /// The turns whose reasoning is shown.
    pub expanded: HashSet<String>,
    /// The turns selected for deletion, while selecting.
    pub selection: Option<BTreeSet<String>>,
}

/// Whether `text` holds nothing but whitespace.
fn blank(text: &str) -> bool {
    text.trim().is_empty()
}

impl Chat {
    /// The screen of the open chat with `id`: the one read of its view.
    pub fn open(runtime: &Runtime, id: String) -> Result<Chat, String> {
        let view = runtime.chat_view(&id).map_err(|e| e.to_string())?;
        let mut chat = Chat {
            id,
            view,
            character: String::new(),
            composer: Editor::default(),
            focus: Focus::Composer,
            cursor: 0,
            inspector: false,
            expanded: HashSet::new(),
            selection: None,
        };
        chat.refresh(runtime)?;
        Ok(chat)
    }

    /// Re-read what the settings decide: the character a reply is stamped with, and whether a
    /// message can be continued. The transcript is not re-read.
    pub fn refresh(&mut self, runtime: &Runtime) -> Result<(), String> {
        let settings = runtime.chat_settings(&self.id).map_err(|e| e.to_string())?;
        self.character = settings.character;
        self.view.can_continue = settings.can_continue;
        Ok(())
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

    /// The id of the turn showing the message with `id`.
    pub fn turn_of(&self, id: &str) -> Option<String> {
        (self.turns().iter())
            .find(|turn| turn.message.as_ref().is_some_and(|m| m.id == id))
            .map(|turn| turn.id.clone())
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
    fn generate(&self, generate: Generate) -> Command {
        Command::Do(if self.inspector {
            Action::Inspect(generate)
        } else {
            Action::Generate(generate)
        })
    }

    /// Swipe the footer's turn: to the previous alternate, or the next, generating a new one past
    /// the last.
    fn swipe(&self, right: bool) -> Command {
        let Some(turn) = self.swipeable() else {
            return Command::None;
        };
        let last = turn
            .active_message
            .is_some_and(|active| active + 1 == turn.message_count);
        if right && last {
            self.generate(Generate::Swipe(turn.id.clone()))
        } else {
            Command::Do(Action::CycleTurn(turn.id.clone(), right))
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, live: bool) -> Command {
        if let Some(selection) = &mut self.selection {
            let count = self.view.turns.len();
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
            return Command::None;
        }
        match (self.focus, key.code) {
            (_, KeyCode::Esc) if live => Command::Do(Action::Stop),
            (_, KeyCode::Tab) | (Focus::Composer, KeyCode::Esc) => {
                self.focus = match self.focus {
                    Focus::Composer => Focus::Transcript,
                    Focus::Transcript => Focus::Composer,
                };
                Command::None
            }
            (Focus::Composer, _) => self.composer_key(key, live),
            (Focus::Transcript, _) => self.transcript_key(key, live),
        }
    }

    fn composer_key(&mut self, key: KeyEvent, live: bool) -> Command {
        match key.code {
            KeyCode::Enter if key.modifiers.is_empty() => {
                if live {
                    return Command::None;
                }
                self.generate(Generate::Send(self.composer.text().to_owned()))
            }
            KeyCode::Left | KeyCode::Right if self.composer.text().is_empty() && !live => {
                self.swipe(key.code == KeyCode::Right)
            }
            _ => {
                self.composer.handle_key(key);
                Command::None
            }
        }
    }

    fn transcript_key(&mut self, key: KeyEvent, live: bool) -> Command {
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
            KeyCode::Char('q') => return Command::Back,
            KeyCode::Char('n') if !self.view.temporary => {
                let name = self.view.name.clone();
                let submit = Submit::RenameChat(self.id.clone());
                return Command::Modal(Modal::prompt(
                    "Rename chat",
                    name.unwrap_or_default(),
                    submit,
                ));
            }
            _ if live => {}
            KeyCode::Char('v') => self.selection = Some(BTreeSet::new()),
            KeyCode::Left | KeyCode::Char('h') => return self.swipe(false),
            KeyCode::Right | KeyCode::Char('l') => return self.swipe(true),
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

    pub fn render(&self, frame: &mut Frame, area: Rect, live: Option<&Live>) {
        let composer_lines = if self.selection.is_some() {
            2
        } else {
            self.composer.rows(area.width.saturating_sub(2) as usize) as u16
        };
        let [transcript, composer] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(composer_lines.clamp(1, 6) + 2),
        ])
        .areas(area);
        self.render_transcript(frame, transcript, live);
        self.render_composer(frame, composer, live);
    }

    fn render_composer(&self, frame: &mut Frame, area: Rect, live: Option<&Live>) {
        if let Some(selection) = &self.selection {
            let count = selection.len();
            let text = Text::from(vec![
                Line::from(format!(
                    "{count} selected. Space toggles the selected message."
                )),
                Line::from(format!(
                    "Enter Delete {} · Esc Cancel",
                    format::count(count, "message")
                ))
                .dim(),
            ]);
            frame.render_widget(Paragraph::new(text).block(Block::bordered()), area);
            return;
        }
        let title = match &self.view {
            view if view.temporary => "Temporary chat".to_owned(),
            ChatView {
                name: Some(name), ..
            } => name.clone(),
            _ => "Untitled chat".to_owned(),
        };
        let inspector = if self.inspector { "On" } else { "Off" };
        let hint = match live {
            Some(live) if live.stopping => " Stopping generation ".to_owned(),
            Some(_) => " Esc Stop generation ".to_owned(),
            None => " Enter Send message · Alt+Enter newline · Tab transcript ".to_owned(),
        };
        let mut block = Block::bordered()
            .title(format!(" {title} · Prompt inspector: {inspector} "))
            .title_bottom(hint);
        if self.focus == Focus::Composer {
            block = block.border_style(Style::new().bold());
        }
        let text = if self.composer.text().is_empty() && self.focus != Focus::Composer {
            Text::from("Type a message.").dim()
        } else if self.focus == Focus::Composer {
            self.composer.view(false)
        } else {
            Text::from(self.composer.text())
        };
        let width = area.width.saturating_sub(2) as usize;
        let visible = area.height.saturating_sub(2) as usize;
        let scroll = (self.composer.cursor_row(width) + 1).saturating_sub(visible);
        frame.render_widget(
            Paragraph::new(text)
                .block(block)
                .wrap(Wrap { trim: false })
                .scroll((scroll as u16, 0)),
            area,
        );
    }

    fn render_transcript(&self, frame: &mut Frame, area: Rect, live: Option<&Live>) {
        let width = area.width.saturating_sub(2) as usize;
        let mut lines: Vec<Line> = Vec::new();
        let mut selected = (0, 0);
        let mut number = 0;
        for (index, turn) in self.turns().iter().enumerate() {
            if turn.message.is_some() {
                number += 1;
            }
            let start = lines.len();
            let swiping = live.filter(|live| live.generate == Generate::Swipe(turn.id.clone()));
            let shown = swiping.and_then(|live| live.turn.as_ref()).unwrap_or(turn);
            self.card(&mut lines, shown, number, swiping, width);
            if index == self.cursor {
                selected = (start, lines.len());
            }
            lines.push(Line::default());
        }
        if let Some(live) = live.filter(|live| matches!(live.generate, Generate::Send(_))) {
            number += 1;
            match &live.turn {
                Some(turn) => self.card(&mut lines, turn, number, Some(live), width),
                None => {
                    let header = Line::from(vec![
                        format!("#{number} ").dim(),
                        Span::styled(self.character.clone(), Style::new().magenta().bold()),
                    ]);
                    lines.push(header);
                    body(&mut lines, live_text(live), width);
                }
            }
        }
        if self.turns().is_empty() && live.is_none() {
            lines.push(Line::from("No messages yet.").dim());
        }
        let height = area.height as usize;
        let scroll = if self.focus == Focus::Transcript || self.selection.is_some() {
            let (start, end) = selected;
            if end.saturating_sub(start) > height {
                start
            } else {
                end.saturating_sub(height).min(start)
            }
        } else {
            lines.len().saturating_sub(height)
        };
        let block = Block::new()
            .borders(ratatui::widgets::Borders::LEFT | ratatui::widgets::Borders::RIGHT);
        frame.render_widget(
            Paragraph::new(Text::from(lines))
                .block(block)
                .scroll((scroll as u16, 0)),
            area,
        );
    }

    /// The card of `turn`, the `number`th with a message, its reply from `swiping` while that
    /// generates it: a swipe's preview, or a sent reply's new turn, once the generation started.
    fn card<'a>(
        &'a self,
        lines: &mut Vec<Line<'a>>,
        turn: &'a TurnView,
        number: usize,
        swiping: Option<&'a Live>,
        width: usize,
    ) {
        let focused = self.focus == Focus::Transcript || self.selection.is_some();
        let selected = focused && self.selected().is_some_and(|t| t.id == turn.id);
        let marked = self.selection.as_ref().map(|selection| {
            if selection.contains(&turn.id) {
                "[x] "
            } else {
                "[ ] "
            }
        });
        let Some(message) = &turn.message else {
            lines.push(Line::from("(no message)").dim());
            return;
        };
        let role_style = match message.role {
            Role::User => Style::new().cyan().bold(),
            Role::Assistant => Style::new().magenta().bold(),
        };
        let mut header = vec![];
        if let Some(marked) = marked {
            header.push(Span::raw(marked));
        }
        header.push(format!("#{number} ").dim());
        if !message.participant.is_empty() {
            header.push(Span::styled(message.participant.as_str(), role_style));
        }
        let edited = if message.time_modified.is_some() {
            "*"
        } else {
            ""
        };
        let time = format::time(message.time_modified.unwrap_or(message.time_created));
        header.push(format!(" · {time}{edited}").dim());
        if let Some(model) = &message.model
            && let (Some(provider), Some(name)) = (&model.provider, &model.model)
        {
            header.push(format!(" · {provider} - {name}").dim());
        }
        if !turn.enabled {
            header.push(" · Disabled".yellow());
        }
        let mut header = Line::from(header);
        if selected {
            header = header.reversed();
        }
        lines.push(header);
        let (content, reasoning, durations) = match swiping {
            Some(live) => (
                live_text(live),
                live.reasoning.as_str(),
                (live.content_duration, live.reasoning_duration),
            ),
            None => {
                let model = message.model.as_ref();
                (
                    message.content.clone(),
                    model.map_or("", |model| model.reasoning.as_str()),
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
            lines.push(Line::from(format!("  {toggle} {summary}")).italic().dim());
            if open {
                for line in wrap(reasoning, width.saturating_sub(4)) {
                    lines.push(Line::from(format!("    {line}")).dim());
                }
            }
        }
        body(lines, content, width);
        if self.swipeable().is_some_and(|tail| tail.id == turn.id) && self.selection.is_none() {
            let (active, count) = match swiping {
                Some(live) if live.turn.is_none() => {
                    (turn.message_count + 1, turn.message_count + 1)
                }
                _ => (turn.active_message.map_or(0, |a| a + 1), turn.message_count),
            };
            let mut footer = vec![format!("  ‹ {active}/{count} ›").dim()];
            if count > 1 && swiping.is_none() {
                footer.push(" · x Delete swipe".dim());
            }
            if swiping.is_none() && self.continuable(turn) {
                footer.push(" · c Continue".dim());
            }
            lines.push(Line::from(footer));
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

/// Add `content` to `lines`, indented and wrapped to `width`; nothing when it is blank.
fn body(lines: &mut Vec<Line>, content: String, width: usize) {
    if blank(&content) {
        return;
    }
    for line in wrap(&content, width.saturating_sub(2)) {
        lines.push(Line::from(format!("  {line}")));
    }
}
