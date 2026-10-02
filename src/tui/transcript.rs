use std::collections::{HashMap, VecDeque};
use std::ops::Range;

use ashyo::runtime::Direction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;

use super::app::{App, Docked, Focus, Selection};
use super::chat::{Blocks, Chat, Key, Look, MessageAction, Row, Rows};
use super::editor::Editor;
use super::format::spans_text;
use super::scroll::follow_row;

pub const DELETE_QUESTION: &str = "Delete? [y/N]";
pub const DELETE_KEYS: &str = "  y: delete   n / esc: keep";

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
    spans_text(&line.spans)
}

fn plain(key: &KeyEvent) -> bool {
    !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn anchored(old: &Blocks, new: &Blocks, anchor: Option<&(Key, usize)>) -> (usize, usize) {
    let Some((key, row)) = anchor else {
        return (0, 0);
    };
    if let Some(at) = new.position(key) {
        return (at, (*row).min(new.height(at).saturating_sub(1)));
    }
    let Some(was) = old.position(key) else {
        return (0, 0);
    };
    let places: HashMap<&Key, usize> = new.list().iter().enumerate().map(|(at, block)| (&block.key, at)).collect();
    let old = old.list();
    (old[was + 1..].iter().chain(old[..was].iter().rev()))
        .find_map(|block| places.get(&block.key))
        .map_or((0, 0), |&at| (at, 0))
}

pub type Spot = (usize, usize);

fn matching<'a>(rows: &'a Rows, query: &'a str) -> impl Iterator<Item = usize> + 'a {
    (rows.rows.iter().enumerate())
        .filter(move |(_, row)| !matches(&line_text(&row.line), query).is_empty())
        .map(|(at, _)| at)
}

pub type Point = (usize, usize, usize);

fn built(chat: &Chat, blocks: &mut Blocks, at: usize, look: &Look) -> Rows {
    let rows = chat.block_rows(&blocks.list()[at], look);
    blocks.measure(at, rows.rows.len());
    rows
}

impl App {
    pub fn look(&self) -> Look<'_> {
        Look { width: self.text_width(), focused: self.focus == Focus::Transcript, now: self.now(), ui: &self.ui }
    }

    pub fn lay_out_transcript(&mut self) {
        let next = match &self.chat {
            Some(chat) => chat.blocks(&self.look()),
            None => Blocks::default(),
        };
        let visible = usize::from(self.layout.transcript);
        let ends = [&self.selection.anchor, &self.selection.head];
        if ends.iter().any(|end| end.as_ref().is_some_and(|end| next.position(&end.key).is_none())) {
            self.selection = Selection::default();
        }
        let view = &mut self.transcript;
        let (at, row) = anchored(&view.blocks, &next, view.anchor.as_ref());
        view.blocks.adopt(next);
        view.anchor = view.blocks.list().get(at).map(|block| (block.key.clone(), row));
        view.top = match view.anchor {
            Some(_) if !view.pinned => view.blocks.start(at) + row,
            _ => view.blocks.total().saturating_sub(visible),
        };
    }

    pub fn follow(&mut self, visible: usize) {
        self.transcript.follow = false;
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let mut top = None;
        if let Some(chat) = &self.chat {
            let look = self.look();
            let edited = chat.edit.as_ref().map(|edit| (Key::Turn(edit.turn.clone()), true));
            let marked = chat.marked_turn().map(|turn| (Key::Turn(turn.id.clone()), false));
            for (key, edited) in edited.into_iter().chain(marked) {
                let Some(at) = blocks.position(&key) else {
                    continue;
                };
                let rows = built(chat, &mut blocks, at, &look);
                blocks.settle();
                let (start, total, offset) = (blocks.start(at), blocks.total(), self.transcript.top);
                if !edited {
                    let end = start + rows.rows.iter().take_while(|row| row.marked).count();
                    top = Some(if end - start > visible {
                        start
                    } else {
                        offset.min(start).max(end.saturating_sub(visible))
                    });
                    break;
                }
                if let Some(cursor) = rows.cursor {
                    top = Some(follow_row(offset, start + cursor, visible, total));
                    break;
                }
            }
        }
        self.transcript.blocks = blocks;
        if let Some(top) = top {
            self.place_window(top);
        }
    }

    pub fn window(&mut self, visible: usize) -> Vec<(Spot, Row)> {
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let (pinned, top) = (self.transcript.pinned, self.transcript.top);
        let mut shown = VecDeque::new();
        let mut first = None;
        if let Some(chat) = &self.chat
            && blocks.len() > 0
            && visible > 0
        {
            let look = self.look();
            let count = blocks.len();
            let (mut at, row) = if pinned { (count - 1, usize::MAX) } else { blocks.locate(top).unwrap_or((0, 0)) };
            let mut above = built(chat, &mut blocks, at, &look).rows;
            let mut row = row.min(above.len());
            if !pinned {
                row = row.min(above.len().saturating_sub(1));
            }
            shown.extend(above.drain(row..).enumerate().map(|(n, each)| ((at, row + n), each)));
            let mut next = at;
            while shown.len() < visible && next + 1 < count {
                next += 1;
                let rows = built(chat, &mut blocks, next, &look).rows;
                shown.extend(rows.into_iter().enumerate().map(|(n, each)| ((next, n), each)));
            }
            while shown.len() < visible {
                if let Some(each) = above.pop() {
                    row -= 1;
                    shown.push_front(((at, row), each));
                } else if at > 0 {
                    at -= 1;
                    above = built(chat, &mut blocks, at, &look).rows;
                    row = above.len();
                } else {
                    break;
                }
            }
            first = Some((at, row));
        }
        blocks.settle();
        self.transcript.anchor = first.map(|(at, row)| (blocks.list()[at].key.clone(), row));
        self.transcript.top = first.map_or(0, |(at, row)| blocks.start(at) + row);
        self.transcript.blocks = blocks;
        shown.truncate(visible);
        shown.into()
    }

    fn find(&mut self, query: &str) -> Vec<(Key, usize)> {
        self.lay_out_transcript();
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let mut found = Vec::new();
        if let Some(chat) = &self.chat {
            let look = self.look();
            for at in 0..blocks.len() {
                let count = matching(&built(chat, &mut blocks, at, &look), query).count();
                found.extend((0..count).map(|nth| (blocks.list()[at].key.clone(), nth)));
            }
        }
        blocks.settle();
        self.transcript.blocks = blocks;
        found
    }

    fn place_match(&mut self) {
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let found = self.transcript.matches.get(self.transcript.current);
        let mut row = None;
        if let (Some(chat), Some((key, nth))) = (&self.chat, found)
            && let Some(at) = blocks.position(key)
        {
            let rows = built(chat, &mut blocks, at, &self.look());
            blocks.settle();
            row = matching(&rows, &self.transcript.query).nth(*nth).map(|row| blocks.start(at) + row);
        }
        self.transcript.blocks = blocks;
        if let Some(row) = row {
            self.place_window(row);
        }
    }

    pub fn current_match(&self, shown: &[(Spot, Row)]) -> Option<Spot> {
        let (key, nth) = self.transcript.matches.get(self.transcript.current)?;
        let blocks = &self.transcript.blocks;
        let at = blocks.position(key).filter(|&at| shown.iter().any(|((each, _), _)| *each == at))?;
        let rows = self.chat.as_ref()?.block_rows(&blocks.list()[at], &self.look());
        matching(&rows, &self.transcript.query).nth(*nth).map(|row| (at, row))
    }

    pub fn scroll_transcript(&mut self, rows: isize) {
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let mut top = None;
        if let (Some(chat), Some((mut at, row))) = (&self.chat, blocks.locate(self.transcript.top)) {
            let look = self.look();
            let height = |blocks: &mut Blocks, at: usize| built(chat, blocks, at, &look).rows.len() as isize;
            let mut row = row as isize + rows;
            while row < 0 && at > 0 {
                at -= 1;
                row += height(&mut blocks, at);
            }
            while at + 1 < blocks.len() && row >= height(&mut blocks, at) {
                row -= blocks.height(at) as isize;
                at += 1;
            }
            blocks.settle();
            top = Some(blocks.start(at) + row.max(0) as usize);
        }
        self.transcript.blocks = blocks;
        if let Some(top) = top {
            self.place_window(top);
        }
    }

    pub fn place_window(&mut self, offset: usize) {
        let visible = usize::from(self.layout.transcript);
        let view = &mut self.transcript;
        let last = view.blocks.total().saturating_sub(visible);
        view.top = offset.min(last);
        view.pinned = view.top >= last;
        view.anchor = (view.blocks.locate(view.top)).map(|(at, row)| (view.blocks.list()[at].key.clone(), row));
    }

    pub fn jump_message(&mut self, delta: isize) {
        self.lay_out_transcript();
        let top = self.transcript.top;
        let visible = usize::from(self.layout.transcript);
        let blocks = &self.transcript.blocks;
        let spans: Vec<Range<usize>> = (0..blocks.len())
            .filter(|&at| matches!(blocks.list()[at].key, Key::Turn(_)))
            .map(|at| blocks.start(at)..blocks.start(at) + blocks.height(at) - 1)
            .collect();
        let Some(chat) = &mut self.chat else {
            return;
        };
        let Some(marked) = chat.marked().filter(|&marked| marked < spans.len()) else {
            return;
        };
        let on_screen = |span: &Range<usize>| span.start < top + visible && span.end > top;
        let from = if on_screen(&spans[marked]) {
            marked
        } else {
            let after = (spans.iter()).position(|span| span.start > top).unwrap_or(spans.len());
            let anchor = after.saturating_sub(1);
            if delta < 0 && spans[anchor].start < top { anchor + 1 } else { anchor }
        };
        let next = from.saturating_add_signed(delta).min(spans.len() - 1);
        chat.set_mark(next);
        self.place_window(spans[next].start);
    }

    pub fn jump_end(&mut self, first: bool) {
        let Some(chat) = &mut self.chat else {
            return;
        };
        chat.mark = None;
        if first {
            chat.set_mark(0);
            self.lay_out_transcript();
            self.place_window(0);
        } else {
            self.transcript.pinned = true;
        }
    }

    fn scroll_end(&mut self, top: bool) {
        if top {
            self.lay_out_transcript();
            self.place_window(0);
        } else {
            self.transcript.pinned = true;
        }
    }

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

    pub fn shift_mark(&mut self, delta: isize) {
        self.jump_message(delta);
        if let Some(chat) = &mut self.chat
            && chat.selecting.is_some()
        {
            chat.tick_range();
        }
    }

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

    fn commit_search(&mut self) {
        let query = (self.search.take()).map(|editor| editor.text().to_owned()).unwrap_or_default();
        self.transcript.matches = self.find(&query);
        self.transcript.query = query;
        self.transcript.current = 0;
        self.place_match();
    }

    fn jump_match(&mut self, delta: isize) {
        let count = self.transcript.matches.len();
        if count == 0 {
            return;
        }
        let current = self.transcript.current as isize + delta;
        self.transcript.current = current.rem_euclid(count as isize) as usize;
        let query = self.transcript.query.clone();
        self.transcript.matches = self.find(&query);
        self.place_match();
    }

    pub fn docked_actions(&self, turn: &str) -> Vec<MessageAction> {
        (self.chat.as_ref()).map_or_else(Vec::new, |chat| chat.actions(turn))
    }

    fn dock_up(&mut self, docked: Docked) {
        if self.docked.is_none() && self.focus != Focus::Prompt {
            self.docked_return = self.focus;
        }
        self.docked = Some(docked);
        self.prompt_offset = 0;
        self.set_focus(Focus::Prompt);
    }

    pub fn close_docked(&mut self) {
        if self.docked.take().is_some() && self.focus == Focus::Prompt && self.quit_prompt.is_none() {
            self.set_focus(self.docked_return);
        }
    }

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

    pub fn docked_key(&mut self, key: &KeyEvent) -> bool {
        let plain = key.modifiers.is_empty();
        match self.docked.clone() {
            Some(Docked::Actions { turn, cursor }) => {
                let actions = self.docked_actions(&turn);
                match key.code {
                    KeyCode::Tab | KeyCode::Down | KeyCode::Up if plain && !actions.is_empty() => {
                        let count = actions.len();
                        let step = if key.code == KeyCode::Up { count - 1 } else { 1 };
                        self.docked = Some(Docked::Actions { turn, cursor: (cursor + step) % count });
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
