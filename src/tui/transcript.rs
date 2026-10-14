use std::collections::{HashMap, VecDeque};
use std::ops::Range;

use ashyo::config::{ColorScheme, Ui};
use ashyo::runtime::Direction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::app::{App, Focus, MessageMenu, Selection};
use super::chat::{Blocks, Chat, Key, Look, MessageAction, Page, Row, Rows};
use super::editor::Editor;
use super::popup::{self, Outcome, Popup};
use super::scroll::follow_row;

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

fn plain(key: &KeyEvent) -> bool {
    !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn anchored(old: &Blocks, new: &Blocks, anchor: Option<&(Key, usize)>, hint: usize) -> (usize, usize) {
    let Some((key, row)) = anchor else {
        return (0, 0);
    };
    if let Some(at) = new.place(key, hint) {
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

pub type Point = (usize, usize, usize);

#[derive(PartialEq)]
pub struct Shown {
    chat: String,
    revised: u64,
    mark: Option<usize>,
    selecting: Option<usize>,
    open: Option<bool>,
    notes: usize,
    blocks: u64,
    visible: usize,
    place: (Option<(Key, usize)>, usize, bool),
    width: usize,
    page: Option<Page>,
    focused: bool,
    ui: Ui,
    scheme: ColorScheme,
    zone: jiff::tz::TimeZone,
}

pub type Kept = (Shown, Vec<(Spot, Row)>);

fn built(chat: &Chat, blocks: &mut Blocks, at: usize, look: &Look) -> Rows {
    let rows = chat.block_rows(&blocks.list()[at], look);
    blocks.measure(at, rows.rows.len());
    rows
}

impl App {
    pub fn look(&self) -> Look<'_> {
        Look {
            width: self.transcript_width(),
            page: self.reading(),
            focused: self.focus == Focus::Transcript,
            now: self.now(),
            ui: &self.ui,
        }
    }

    pub fn lay_out_transcript(&mut self) {
        let visible = usize::from(self.layout.transcript);
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let hint = blocks.locate(self.transcript.top).map_or(0, |(at, _)| at);
        let was = (self.transcript.anchor.as_ref()).and_then(|(key, row)| Some((blocks.place(key, hint)?, *row)));
        let next = match &self.chat {
            Some(chat) => chat.arrange(&mut blocks, &self.look()),
            None => Some(Blocks::default()),
        };
        let view = &mut self.transcript;
        let (at, row) = match next {
            Some(next) => {
                let place = anchored(&blocks, &next, view.anchor.as_ref(), hint);
                blocks.adopt(next);
                place
            }
            None => match (view.anchor.as_ref(), was, blocks.len().checked_sub(1)) {
                (Some((key, _)), Some((was, row)), Some(last)) if blocks.place(key, hint).is_none() => {
                    let at = was.min(last);
                    (at, row.min(blocks.height(at).saturating_sub(1)))
                }
                _ => anchored(&blocks, &blocks, view.anchor.as_ref(), hint),
            },
        };
        let mut kept = true;
        for end in [&mut self.selection.anchor, &mut self.selection.head].into_iter().flatten() {
            match blocks.place(&end.key, end.at) {
                Some(at) => end.at = at,
                None => kept = false,
            }
        }
        if !kept {
            self.selection = Selection::default();
        }
        view.anchor = blocks.list().get(at).map(|block| (block.key.clone(), row));
        view.top = match view.anchor {
            Some(_) if !view.pinned => blocks.start(at) + row,
            _ => blocks.total().saturating_sub(visible),
        };
        view.blocks = blocks;
    }

    pub fn follow(&mut self, visible: usize) {
        self.transcript.follow = false;
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let mut top = None;
        if let Some(chat) = &self.chat {
            let look = self.look();
            let edited = chat.edit.as_ref().and_then(|edit| chat.place(&edit.turn)).map(|turn| (turn, true));
            let marked = chat.marked().map(|turn| (turn, false));
            for (turn, edited) in edited.into_iter().chain(marked) {
                let Some(at) = blocks.turn(turn) else {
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

    fn shown(&self, visible: usize) -> Option<Shown> {
        let chat = self.chat.as_ref().filter(|chat| chat.live.is_none() && chat.edit.is_none())?;
        let (view, look) = (&self.transcript, self.look());
        Some(Shown {
            chat: chat.id.clone(),
            revised: chat.revised(),
            mark: chat.marked(),
            selecting: chat.selecting.as_ref().map(|selecting| selecting.ticked.len()),
            open: chat.open,
            notes: chat.notes.len(),
            blocks: view.blocks.version(),
            visible,
            place: (view.anchor.clone(), view.top, view.pinned),
            width: look.width,
            page: look.page,
            focused: look.focused,
            ui: self.ui.clone(),
            scheme: self.scheme(),
            zone: jiff::tz::TimeZone::system(),
        })
    }

    pub fn kept(&self, visible: usize) -> Option<&[(Spot, Row)]> {
        let (shown, rows) = self.kept.as_ref()?;
        (self.shown(visible).as_ref() == Some(shown)).then_some(rows)
    }

    pub fn window(&mut self, visible: usize) -> Vec<(Spot, Row)> {
        if let Some(rows) = self.kept(visible) {
            return rows.to_vec();
        }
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
        let shown: Vec<(Spot, Row)> = shown.into();
        self.kept = self.shown(visible).map(|key| (key, shown.clone()));
        shown
    }

    fn find(&mut self, query: &str) {
        self.transcript.found = self.chat.as_ref().and_then(|chat| chat.stamp(&self.ui));
        self.transcript.matches = if query.is_empty() {
            Vec::new()
        } else {
            self.lay_out_transcript();
            (self.chat.as_ref()).map_or_else(Vec::new, |chat| chat.found(query, &self.look()))
        };
    }

    fn place_match(&mut self) {
        let Some((turn, _, line)) = self.transcript.matches.get(self.transcript.current) else {
            return;
        };
        let line = *line;
        let place = self.chat.as_ref().and_then(|chat| chat.place(turn));
        let Some(at) = place.and_then(|index| self.transcript.blocks.turn(index)) else {
            return;
        };
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let mut row = None;
        if let Some(chat) = &self.chat {
            let rows = built(chat, &mut blocks, at, &self.look());
            blocks.settle();
            let first = rows.rows.iter().position(|row| row.content.as_ref().is_some_and(|said| said.line == line));
            row = first.map(|row| blocks.start(at) + row);
        }
        self.transcript.blocks = blocks;
        if let Some(row) = row {
            self.place_window(row);
        }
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
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        if let (Some(chat), Some((mut at, row))) = (&self.chat, blocks.locate(offset)) {
            let look = self.look();
            let mut covered = built(chat, &mut blocks, at, &look).rows.len().saturating_sub(row);
            while covered < visible && at + 1 < blocks.len() {
                at += 1;
                covered += built(chat, &mut blocks, at, &look).rows.len();
            }
            blocks.settle();
        }
        let last = blocks.total().saturating_sub(visible);
        let view = &mut self.transcript;
        view.top = offset.min(last);
        view.pinned = view.top >= last;
        view.anchor = blocks.locate(view.top).map(|(at, row)| (blocks.list()[at].key.clone(), row));
        view.blocks = blocks;
    }

    pub fn jump_message(&mut self, delta: isize) {
        self.lay_out_transcript();
        let top = self.transcript.top;
        let visible = usize::from(self.layout.transcript);
        let blocks = &self.transcript.blocks;
        let Some(chat) = &mut self.chat else {
            return;
        };
        let Some((marked, at)) = chat.marked().and_then(|marked| Some((marked, blocks.turn(marked)?))) else {
            return;
        };
        let start = blocks.start(at);
        let from = if start < top + visible && start + blocks.height(at) - 1 > top {
            marked
        } else {
            let (above, _) = blocks.locate(top).unwrap_or_default();
            let list = blocks.list();
            let anchor = (0..=above).rev().find(|&at| matches!(list[at].key, Key::Turn(_)));
            anchor.map_or(0, |at| list[at].at + usize::from(delta < 0 && blocks.start(at) < top))
        };
        let next = from.saturating_add_signed(delta).min(chat.turns().len() - 1);
        chat.set_mark(next);
        if let Some(start) = blocks.turn(next).map(|at| blocks.start(at)) {
            self.place_window(start);
        }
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
        let (live, loading) = (chat.busy(), chat.view.loading.is_some());
        let command = match key.code {
            KeyCode::Up => return self.scroll_transcript(-1),
            KeyCode::Down => return self.scroll_transcript(1),
            KeyCode::Home | KeyCode::Char('g') => return self.scroll_end(true),
            KeyCode::End | KeyCode::Char('G') => return self.scroll_end(false),
            KeyCode::Char('/' | 'n' | 'N') if loading => return,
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
            KeyCode::Enter if selecting && live => return,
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
        self.find(&query);
        self.transcript.query = query;
        self.transcript.current = 0;
        self.place_match();
    }

    fn jump_match(&mut self, delta: isize) {
        if self.transcript.query.is_empty() {
            return;
        }
        let stamp = self.chat.as_ref().and_then(|chat| chat.stamp(&self.ui));
        if stamp.is_none() || stamp != self.transcript.found {
            let query = self.transcript.query.clone();
            self.find(&query);
        }
        let count = self.transcript.matches.len();
        if count == 0 {
            return;
        }
        let current = self.transcript.current as isize + delta;
        self.transcript.current = current.rem_euclid(count as isize) as usize;
        self.place_match();
    }

    pub fn docked_actions(&self, turn: &str) -> Vec<MessageAction> {
        (self.chat.as_ref()).map_or_else(Vec::new, |chat| chat.actions(turn))
    }

    fn action_labels(&self, turn: &str) -> Vec<String> {
        self.docked_actions(turn).iter().map(|action| action.label().to_owned()).collect()
    }

    pub fn relist_menu(&mut self) {
        let Some(turn) = self.menu.as_ref().map(|menu| menu.turn.clone()) else {
            return;
        };
        let labels = self.action_labels(&turn);
        match &mut self.menu {
            _ if labels.is_empty() => self.menu = None,
            Some(menu) if menu.pending.is_none() => {
                menu.popup.cursor = menu.popup.cursor.min(labels.len() - 1);
                menu.popup.items = labels;
            }
            _ => {}
        }
    }

    pub fn show_marked(&mut self) {
        let Some(turn) = self.chat.as_ref().and_then(|chat| chat.marked()) else {
            return;
        };
        let blocks = &self.transcript.blocks;
        if let Some(at) = blocks.turn(turn) {
            self.place_window(blocks.start(at));
        }
    }

    fn open_actions(&mut self) {
        let Some(turn) = self.chat.as_ref().and_then(|chat| chat.marked_turn()).map(|turn| turn.id.clone()) else {
            return;
        };
        let labels = self.action_labels(&turn);
        if !labels.is_empty() {
            self.menu = Some(MessageMenu { turn, popup: Popup::menu(labels), pending: None });
        }
    }

    pub fn menu_key(&mut self, key: KeyEvent) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        match (menu.popup.handle_key(key), menu.pending.take()) {
            (Outcome::None | Outcome::Gave(_), pending) => menu.pending = pending,
            (Outcome::Back, Some((_, back))) => {
                let turn = menu.turn.clone();
                let labels = self.action_labels(&turn);
                let cursor = back.min(labels.len().saturating_sub(1));
                let popup = Popup { cursor, ..Popup::menu(labels) };
                self.menu = (!popup.items.is_empty()).then_some(MessageMenu { turn, popup, pending: None });
            }
            (Outcome::Chose(popup::DELETE), Some((action, _))) => {
                self.menu = None;
                self.perform(action);
            }
            (Outcome::Back, None) | (Outcome::Chose(_), Some(_)) => self.menu = None,
            (Outcome::Chose(index), None) => {
                let turn = menu.turn.clone();
                match self.docked_actions(&turn).get(index) {
                    Some(&action) => self.run_action(&turn, action, index),
                    None => self.menu = None,
                }
            }
        }
    }

    fn run_action(&mut self, turn: &str, action: MessageAction, index: usize) {
        let Some(chat) = &mut self.chat else {
            return;
        };
        if matches!(action, MessageAction::Delete | MessageAction::DeleteSwipe) {
            if let (Some(deletion), Some(menu)) = (chat.deletion(turn, action), &mut self.menu) {
                menu.popup = Popup::confirm("Delete?", None);
                menu.pending = Some((deletion, index));
            }
            return;
        }
        let command = chat.act(turn, action);
        self.menu = None;
        if matches!(action, MessageAction::Edit | MessageAction::EditReasoning) {
            self.set_focus(Focus::Transcript);
            self.transcript.follow = true;
        }
        self.run(command);
    }

    pub fn edit_key(&mut self, key: &KeyEvent) -> bool {
        let width = self.transcript_width();
        let column = self.chat.as_ref().map(|chat| chat.column(&self.ui));
        let (Some(chat), Some(column)) = (&mut self.chat, column) else {
            return false;
        };
        let Some(edit) = &mut chat.edit else {
            return false;
        };
        let indent = edit.indent(column);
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
        self.menu = None;
        self.set_focus(Focus::Transcript);
    }
}
