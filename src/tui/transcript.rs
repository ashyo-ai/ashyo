//! Transcript mechanics: jumps, search, keys, the dock, and in-place edits.

use std::ops::Range;

use ashyo::runtime::Direction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;

use super::app::{App, Docked, Focus};
use super::chat::{MessageAction, Rows};
use super::editor::Editor;

pub const DELETE_QUESTION: &str = "Delete? [y/N]";
pub const DELETE_KEYS: &str = "  y: delete   n / esc: keep";

/// Case-folded `text`, with the source byte of each folded byte, then `text`'s end.
fn fold(text: &str) -> (String, Vec<usize>) {
    let mut folded = String::with_capacity(text.len());
    let mut origins = Vec::with_capacity(text.len() + 1);
    for (at, c) in text.char_indices() {
        for lower in c.to_lowercase() {
            folded.push(lower);
            origins.extend(std::iter::repeat_n(at, lower.len_utf8()));
        }
    }
    origins.push(text.len());
    (folded, origins)
}

/// Case-insensitive, non-overlapping byte ranges, left to right; none for an empty query.
pub fn matches(text: &str, query: &str) -> Vec<Range<usize>> {
    let (needle, _) = fold(query);
    if needle.is_empty() {
        return Vec::new();
    }
    let (folded, origins) = fold(text);
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(i) = folded[at..].find(&needle) {
        let start = at + i;
        let end = start + needle.len();
        found.push(origins[start]..origins[end]);
        at = end;
    }
    found
}

pub fn line_text(line: &Line) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

pub fn find(rows: &Rows, query: &str) -> Vec<usize> {
    (rows.rows.iter().enumerate())
        .filter(|(_, row)| !matches(&line_text(&row.line), query).is_empty())
        .map(|(index, _)| index)
        .collect()
}

fn plain(key: &KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

impl App {
    pub fn transcript_rows(&self) -> Rows {
        match &self.chat {
            Some(chat) => chat.rows(
                self.text_width(),
                self.focus == Focus::Transcript,
                self.now(),
                &self.ui,
            ),
            None => Rows::default(),
        }
    }

    /// Kept inside `rows`, pinned when that is the bottom.
    fn place_window(&mut self, rows: Rows, offset: usize) {
        let visible = usize::from(self.layout.transcript);
        let last = rows.rows.len().saturating_sub(visible);
        self.transcript.offset = offset.min(last);
        self.transcript.pinned = self.transcript.offset >= last;
        self.transcript.rows = rows;
    }

    /// Counts from the window's top when the mark is off screen.
    pub fn jump_message(&mut self, delta: isize) {
        let rows = self.transcript_rows();
        let top = self.transcript.offset;
        let visible = usize::from(self.layout.transcript);
        let Some(chat) = &mut self.chat else {
            return;
        };
        let spans = &rows.spans;
        let Some(marked) = chat.marked().filter(|&marked| marked < spans.len()) else {
            return;
        };
        let on_screen = |span: &Range<usize>| span.start < top + visible && span.end > top;
        let from = if on_screen(&spans[marked]) {
            marked
        } else {
            let after = (spans.iter())
                .position(|span| span.start > top)
                .unwrap_or(spans.len());
            let anchor = after.saturating_sub(1);
            if delta < 0 && spans[anchor].start < top {
                anchor + 1
            } else {
                anchor
            }
        };
        let next = from.saturating_add_signed(delta).min(spans.len() - 1);
        chat.set_mark(next);
        let offset = spans[next].start;
        self.place_window(rows, offset);
    }

    /// Mark the first message at the top, or follow the newest.
    pub fn jump_end(&mut self, first: bool) {
        let Some(chat) = &mut self.chat else {
            return;
        };
        chat.mark = None;
        if first {
            chat.set_mark(0);
            let rows = self.transcript_rows();
            self.place_window(rows, 0);
        } else {
            self.transcript.pinned = true;
        }
    }

    /// The mark stays where it is.
    fn scroll_end(&mut self, top: bool) {
        if top {
            let rows = self.transcript_rows();
            self.place_window(rows, 0);
        } else {
            self.transcript.pinned = true;
        }
    }

    /// Scroll, search, swipe, Tab for actions; while selecting, Space ticks and Enter deletes.
    pub fn transcript_key(&mut self, key: KeyEvent) {
        let Some(chat) = &mut self.chat else {
            return;
        };
        if !plain(&key) {
            return;
        }
        let selecting = chat.selecting.is_some();
        let live = chat.live.is_some();
        let command = match key.code {
            KeyCode::Up => return self.scroll_transcript(-1),
            KeyCode::Down => return self.scroll_transcript(1),
            KeyCode::Home | KeyCode::Char('g') => return self.scroll_end(true),
            KeyCode::End | KeyCode::Char('G') => return self.scroll_end(false),
            KeyCode::Char('/') => {
                self.search = Some(Editor::default());
                return;
            }
            KeyCode::Char('n') => return self.jump_match(1),
            KeyCode::Char('N') => return self.jump_match(-1),
            KeyCode::Char(' ') if selecting => {
                chat.tick();
                return;
            }
            KeyCode::Enter if selecting => chat.delete_ticked(),
            KeyCode::Left if !selecting && !live => chat.swipe(Direction::Left),
            KeyCode::Right if !selecting && !live => chat.swipe(Direction::Right),
            KeyCode::Tab | KeyCode::BackTab if !selecting => return self.open_actions(),
            _ => return,
        };
        self.run(command);
    }

    /// Move the mark; while selecting, tick every message between the anchor and it.
    pub fn shift_mark(&mut self, delta: isize) {
        self.jump_message(delta);
        if let Some(chat) = &mut self.chat
            && chat.selecting.is_some()
        {
            chat.tick_range();
        }
    }

    /// Owns every key while open; the composer's keys edit it except newline chords.
    pub fn search_key(&mut self, key: KeyEvent) {
        let Some(editor) = &mut self.search else {
            return;
        };
        let control = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Esc if key.modifiers.is_empty() => self.search = None,
            KeyCode::Enter if key.modifiers.is_empty() => self.commit_search(),
            KeyCode::Char('v') if control => self.paste_key(),
            KeyCode::Enter | KeyCode::Char('j') if control || key.code == KeyCode::Enter => {}
            _ => {
                editor.handle_key(key);
            }
        }
    }

    /// Every row saying it is a match; a search for nothing clears the highlights.
    fn commit_search(&mut self) {
        let query = (self.search.take())
            .map(|editor| editor.text().to_owned())
            .unwrap_or_default();
        let rows = self.transcript_rows();
        self.transcript.matches = find(&rows, &query);
        self.transcript.query = query;
        self.transcript.current = 0;
        match self.transcript.matches.first() {
            Some(&first) => self.place_window(rows, first),
            None => self.transcript.rows = rows,
        }
    }

    /// Wraps, bringing the window to the match.
    fn jump_match(&mut self, delta: isize) {
        let count = self.transcript.matches.len();
        if count == 0 {
            return;
        }
        let current = self.transcript.current as isize + delta;
        self.transcript.current = current.rem_euclid(count as isize) as usize;
        let rows = self.transcript_rows();
        self.transcript.matches = find(&rows, &self.transcript.query);
        if let Some(&row) = self.transcript.matches.get(self.transcript.current) {
            self.place_window(rows, row);
        }
    }

    pub fn docked_actions(&self, turn: &str) -> Vec<MessageAction> {
        (self.chat.as_ref()).map_or_else(Vec::new, |chat| chat.actions(turn))
    }

    /// Keeps the focus it came from to return to.
    fn dock_up(&mut self, docked: Docked) {
        if self.docked.is_none() && self.focus != Focus::Prompt {
            self.docked_return = self.focus;
        }
        self.docked = Some(docked);
        self.prompt_offset = 0;
        self.set_focus(Focus::Prompt);
    }

    /// Focus returns where it came from unless the user moved it or the quit prompt holds it.
    pub fn close_docked(&mut self) {
        if self.docked.take().is_some() && self.focus == Focus::Prompt && self.quit_prompt.is_none()
        {
            self.set_focus(self.docked_return);
        }
    }

    /// Nothing when the message offers no actions.
    fn open_actions(&mut self) {
        let Some(chat) = &self.chat else {
            return;
        };
        let Some(turn) = chat.marked_turn().map(|turn| turn.id.clone()) else {
            return;
        };
        if self.docked_actions(&turn).is_empty() {
            return;
        }
        self.dock_up(Docked::Actions { turn, cursor: 0 });
    }

    /// Cycles wrapping through the option rows; returns whether it took the key.
    pub fn docked_key(&mut self, key: &KeyEvent) -> bool {
        let plain = key.modifiers.is_empty();
        match self.docked.clone() {
            Some(Docked::Actions { turn, cursor }) => {
                let actions = self.docked_actions(&turn);
                match key.code {
                    KeyCode::Tab | KeyCode::Down | KeyCode::Up if plain && !actions.is_empty() => {
                        let count = actions.len();
                        let step = if key.code == KeyCode::Up {
                            count - 1
                        } else {
                            1
                        };
                        self.docked = Some(Docked::Actions {
                            turn,
                            cursor: (cursor + step) % count,
                        });
                    }
                    KeyCode::Enter if plain => match actions.get(cursor) {
                        Some(&action) => self.run_action(&turn, action),
                        None => self.close_docked(),
                    },
                    KeyCode::Esc if plain => self.close_docked(),
                    _ => return false,
                }
                true
            }
            Some(Docked::Delete(action)) => {
                match key.code {
                    KeyCode::Char('y') if plain => {
                        self.close_docked();
                        self.perform(action);
                    }
                    KeyCode::Char('n') | KeyCode::Esc if plain => self.close_docked(),
                    _ => return false,
                }
                true
            }
            None => false,
        }
    }

    /// A deletion asks first in the dock's place; an edit opens in the card.
    fn run_action(&mut self, turn: &str, action: MessageAction) {
        let Some(chat) = &mut self.chat else {
            return;
        };
        if matches!(action, MessageAction::Delete | MessageAction::DeleteSwipe) {
            if let Some(deletion) = chat.deletion(turn, action) {
                self.docked = Some(Docked::Delete(deletion));
                self.prompt_offset = 0;
            }
            return;
        }
        let command = chat.act(turn, action);
        self.close_docked();
        if matches!(action, MessageAction::Edit | MessageAction::EditReasoning) {
            self.set_focus(Focus::Transcript);
            self.transcript.follow = true;
        }
        self.run(command);
    }

    /// Enter saves, Esc puts the text back; returns whether it took the key.
    pub fn edit_key(&mut self, key: &KeyEvent) -> bool {
        let width = self.text_width();
        let Some(chat) = &mut self.chat else {
            return false;
        };
        let Some(edit) = &mut chat.edit else {
            return false;
        };
        let indent = edit.indent();
        edit.editor.set_width(width.saturating_sub(indent).max(1));
        match chat.edit_key(*key) {
            Some(command) => {
                self.transcript.follow = true;
                self.run(command);
                true
            }
            None => false,
        }
    }

    /// `/delete`: the selection mode; refused while a generation streams.
    pub fn start_selecting(&mut self) {
        let Some(chat) = &mut self.chat else {
            return;
        };
        if chat.live.is_some() {
            return;
        }
        chat.start_selecting();
        self.close_docked();
        self.set_focus(Focus::Transcript);
    }
}
