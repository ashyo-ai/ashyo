use std::collections::{HashMap, VecDeque};
use std::ops::Range;

use ashyo::config::{ColorScheme, Ui};
use ashyo::runtime::Direction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::app::{App, Focus, MessageMenu, Selection};
use super::chat::{Blocks, Chat, Content, Key, Look, Match, MessageAction, Page, Row, Rows};
use super::editor::Editor;
use super::format::{self, width};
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

pub fn fold_into(out: &mut String, text: &str) {
    if text.contains('Σ') {
        out.extend(text.chars().flat_map(char::to_lowercase));
    } else {
        out.push_str(&text.to_lowercase());
    }
}

pub fn folded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    fold_into(&mut out, text);
    out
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

#[cfg(test)]
thread_local! {
    pub static LIT_LINES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
    (old.range(was + 1..).chain(old.range(..was).rev()))
        .find_map(|block| places.get(&block.key))
        .map_or((0, 0), |&at| (at, 0))
}

pub type Spot = (usize, usize);

pub type Point = (usize, usize, usize);

type Editing = (u64, usize, Option<Range<usize>>);

#[derive(PartialEq)]
pub struct Shown {
    chat: String,
    revised: u64,
    edit: Option<Editing>,
    mark: Option<(usize, usize)>,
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
    query: String,
    current: Option<Match>,
}

pub type Lit = (Range<usize>, bool);

pub type Drawn = (Spot, Row, Vec<Lit>);

pub type Kept = (Shown, Vec<Drawn>);

fn lit(content: &Content, said: &str, found: &[Range<usize>], here: bool) -> Vec<Lit> {
    let range = &content.range;
    let column = |at: usize, end: bool| {
        let shown = content.lead + said.get(range.start..at).map_or(0, width);
        match content.cut {
            Some(cut) if shown > cut => (cut + usize::from(end), true),
            _ => (shown, false),
        }
    };
    let mut lit = Vec::new();
    for (n, found) in found.iter().enumerate() {
        let (start, end) = (found.start.max(range.start), found.end.min(range.end));
        if start >= end {
            continue;
        }
        let ((from, _), (to, cut)) = (column(start, false), column(end, true));
        lit.push((from..to, n == 0 && here));
        if cut {
            break;
        }
    }
    lit
}

fn turn_above(blocks: &Blocks, block: usize) -> Option<usize> {
    let list = blocks.list();
    (0..=block).rev().find(|&at| matches!(list[at].key, Key::Turn(_)))
}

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
        let raised = blocks.raised();
        let next = match &self.chat {
            Some(chat) => chat.arrange(&mut blocks, &self.look()),
            None => Some(Blocks::default()),
        };
        let raised = blocks.raised() - raised;
        let (hint, was) = (hint + raised, was.map(|(at, row)| (at + raised, row)));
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
            match blocks.place(&end.key, end.at + raised) {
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
                let Some(at) = chat.block_at(&blocks, turn) else {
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
        let chat = self.chat.as_ref().filter(|chat| chat.live.is_none())?;
        let (view, look) = (&self.transcript, self.look());
        let edit =
            chat.edit.as_ref().map(|edit| (edit.editor.changed(), edit.editor.cursor(), edit.editor.selection()));
        Some(Shown {
            chat: chat.id.clone(),
            revised: chat.revised(),
            edit,
            mark: chat.selection(),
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
            query: view.query.clone(),
            current: view.matches.get(view.current).cloned(),
        })
    }

    pub fn kept(&self, visible: usize) -> Option<&[Drawn]> {
        let (shown, rows) = self.kept.as_ref()?;
        (self.shown(visible).as_ref() == Some(shown)).then_some(rows)
    }

    fn highlighted(&self, shown: Vec<(Spot, Row)>) -> Vec<Drawn> {
        let view = &self.transcript;
        let current = view.matches.get(view.current);
        let mut line: Option<(Spot, String, Vec<Range<usize>>)> = None;
        let mut drawn = Vec::with_capacity(shown.len());
        for (spot, row) in shown {
            let content = row.content.as_ref().filter(|_| !view.query.is_empty());
            let (Some(chat), Some(content)) = (&self.chat, content) else {
                drawn.push((spot, row, Vec::new()));
                continue;
            };
            let at = (spot.0, content.line);
            let block = &view.blocks.list()[at.0];
            let (_, said, found) = match line.take() {
                Some(kept) if kept.0 == at => line.insert(kept),
                _ => {
                    #[cfg(test)]
                    LIT_LINES.with(|count| count.set(count.get() + 1));
                    let said = chat.rendered_line(block, at.1).unwrap_or_default();
                    let found = matches(&said, &view.query);
                    line.insert((at, said, found))
                }
            };
            let here = current
                .is_some_and(|(_, message, line)| *line == at.1 && chat.message_id(block) == Some(message.as_str()));
            let lit = lit(content, said, found, here);
            drawn.push((spot, row, lit));
        }
        drawn
    }

    pub fn window(&mut self, visible: usize) -> Vec<Drawn> {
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
        let shown = self.highlighted(shown.into());
        self.kept = self.shown(visible).map(|key| (key, shown.clone()));
        shown
    }

    fn find(&mut self, query: &str) {
        self.transcript.found = self.chat.as_ref().and_then(|chat| chat.stamp(&self.ui));
        self.transcript.matches = if query.is_empty() {
            Vec::new()
        } else {
            self.lay_out_transcript();
            (self.chat.as_ref()).map_or_else(Vec::new, |chat| chat.found(query, &self.ui))
        };
    }

    fn place_match(&mut self) {
        let Some((turn, _, line)) = self.transcript.matches.get(self.transcript.current) else {
            return;
        };
        let line = *line;
        let place = |chat: &Chat| chat.block_at(&self.transcript.blocks, chat.place(turn)?);
        let Some(at) = self.chat.as_ref().and_then(place) else {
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

    fn step_from(&self, delta: isize) -> usize {
        let Some(chat) = &self.chat else {
            return 0;
        };
        let (top, visible) = (self.transcript.top, usize::from(self.layout.transcript));
        let blocks = &self.transcript.blocks;
        let shown = |at: usize| {
            let start = blocks.start(at);
            start < top + visible && start + blocks.height(at) - 1 > top
        };
        if let Some(marked) = chat.marked().filter(|&marked| chat.block_at(blocks, marked).is_some_and(shown)) {
            return marked;
        }
        let (above, _) = blocks.locate(top).unwrap_or_default();
        let at = turn_above(blocks, above);
        at.map_or(0, |at| chat.turn_at(&blocks.list()[at]) + usize::from(delta < 0 && blocks.start(at) < top))
    }

    fn last_turn(&self) -> Option<usize> {
        self.chat.as_ref()?.turns().len().checked_sub(1)
    }

    fn jump_message(&mut self, delta: isize) {
        self.lay_out_transcript();
        let from = self.step_from(delta);
        let (Some(last), Some(chat)) = (self.last_turn(), &mut self.chat) else {
            return;
        };
        let next = from.saturating_add_signed(delta).min(last);
        chat.mark = Some(next);
        self.bring_into_view(next);
    }

    fn bring_into_view(&mut self, turn: usize) {
        let visible = usize::from(self.layout.transcript);
        let mut blocks = std::mem::take(&mut self.transcript.blocks);
        let mut span = None;
        if let Some((chat, at)) = self.chat.as_ref().and_then(|chat| Some((chat, chat.block_at(&blocks, turn)?))) {
            let rows = built(chat, &mut blocks, at, &self.look());
            blocks.settle();
            let start = blocks.start(at);
            span = Some((start, start + rows.rows.iter().take_while(|row| row.marked).count()));
        }
        self.transcript.blocks = blocks;
        let top = self.transcript.top;
        if let Some((start, _)) = span.filter(|&(start, end)| start < top || end > top + visible) {
            self.place_window(start.saturating_sub(visible / 4));
        }
    }

    fn select(&mut self, delta: isize) {
        self.lay_out_transcript();
        let from = self.step_from(delta);
        let (Some(last), Some(chat)) = (self.last_turn(), &mut self.chat) else {
            return;
        };
        let (anchor, from) = match (chat.anchor, chat.marked()) {
            (Some(anchor), Some(mark)) => (anchor, mark),
            _ => (from.min(last), from),
        };
        chat.anchor = Some(anchor);
        self.reveal(from.saturating_add_signed(delta).min(last));
    }

    pub fn page_mark(&mut self, up: bool) {
        self.lay_out_transcript();
        let visible = usize::from(self.layout.transcript);
        let blocks = &self.transcript.blocks;
        let (Some(last), Some(chat)) = (self.last_turn(), self.chat.as_ref()) else {
            return;
        };
        let Some((mark, start)) =
            chat.marked().and_then(|mark| Some((mark, blocks.start(chat.block_at(blocks, mark)?))))
        else {
            return;
        };
        let row = if up { start.saturating_sub(visible) } else { start + visible };
        let above = blocks.locate(row).and_then(|(at, _)| turn_above(blocks, at));
        let held = above.map_or(0, |at| chat.turn_at(&blocks.list()[at]));
        self.reveal(if up { held.min(mark.saturating_sub(1)) } else { held.max(mark + 1).min(last) });
    }

    fn extend_to(&mut self, first: bool) {
        self.lay_out_transcript();
        if let Some(last) = self.last_turn() {
            self.reveal(if first { 0 } else { last });
        }
    }

    pub fn mark_at(&mut self, y: u16) {
        let blocks = &self.transcript.blocks;
        let row = self.transcript.top + usize::from(y);
        let Some((at, _)) = blocks.locate(row).filter(|_| row < blocks.total()) else {
            return;
        };
        let block = &blocks.list()[at];
        let (Key::Turn(_), Some(chat)) = (&block.key, &mut self.chat) else {
            return;
        };
        if chat.edit.is_some() {
            return;
        }
        chat.anchor = None;
        chat.mark = Some(chat.turn_at(block));
    }

    fn reveal(&mut self, mark: usize) {
        if let Some(chat) = &mut self.chat {
            chat.mark = Some(mark);
        }
        self.follow(usize::from(self.layout.transcript));
    }

    pub fn jump_end(&mut self, first: bool) {
        let Some(chat) = &mut self.chat else {
            return;
        };
        match (chat.anchor, &chat.edit) {
            (Some(_), None) => return self.extend_to(first),
            (None, _) if chat.mark.is_some() => {
                chat.mark = chat.turns().len().checked_sub(1).map(|last| if first { 0 } else { last });
            }
            _ => {}
        }
        self.scroll_end(first);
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
        let (live, loading, ranging) = (chat.busy(), chat.partial(), chat.anchor.is_some());
        let bare = key.modifiers.is_empty();
        let command = match key.code {
            KeyCode::Up | KeyCode::Down if key.modifiers == KeyModifiers::SHIFT || (bare && ranging) => {
                return self.select(if key.code == KeyCode::Up { -1 } else { 1 });
            }
            KeyCode::Up if bare => return self.jump_message(-1),
            KeyCode::Down if bare => return self.jump_message(1),
            KeyCode::Home | KeyCode::End if bare && ranging => return self.extend_to(key.code == KeyCode::Home),
            KeyCode::Home if bare => return self.scroll_end(true),
            KeyCode::End if bare => return self.scroll_end(false),
            KeyCode::Char('/' | 'n' | 'N') if loading => return,
            KeyCode::Char('/') => {
                self.search = Some(Editor::default());
                return;
            }
            KeyCode::Char('n') => return self.jump_match(1),
            KeyCode::Char('N') => return self.jump_match(-1),
            KeyCode::Left if !live => chat.swipe(Direction::Left),
            KeyCode::Right if !live => chat.swipe(Direction::Right),
            KeyCode::Tab | KeyCode::BackTab => return self.open_actions(),
            KeyCode::Delete if !live => return self.delete_marked(),
            _ => return,
        };
        self.run(command);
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

    pub fn docked_actions(&self, turns: &[String]) -> Vec<MessageAction> {
        (self.chat.as_ref()).map_or_else(Vec::new, |chat| chat.actions(turns))
    }

    fn action_labels(&self, turns: &[String]) -> Vec<String> {
        self.docked_actions(turns).iter().map(|action| action.label().to_owned()).collect()
    }

    pub fn relist_menu(&mut self) {
        let Some(turns) = self.menu.as_ref().map(|menu| menu.turns.clone()) else {
            return;
        };
        let labels = self.action_labels(&turns);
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
        if let Some(at) = self.chat.as_ref().and_then(|chat| chat.block_at(blocks, turn)) {
            self.place_window(blocks.start(at));
        }
    }

    fn selected(&self) -> Vec<String> {
        self.chat.as_ref().map_or_else(Vec::new, Chat::selected)
    }

    fn open_actions(&mut self) {
        let turns = self.selected();
        let labels = self.action_labels(&turns);
        if !labels.is_empty() {
            self.menu = Some(MessageMenu { turns, popup: Popup::menu(labels), pending: None });
        }
    }

    fn delete_marked(&mut self) {
        self.confirm_deletion(self.selected(), MessageAction::Delete, None);
    }

    fn confirm_deletion(&mut self, turns: Vec<String>, action: MessageAction, back: Option<usize>) {
        if let Some(deletion) = self.chat.as_ref().and_then(|chat| chat.deletion(&turns, action)) {
            let title = match turns.len() {
                1 => "Delete?".to_owned(),
                count => format!("Delete {}?", format::count(count, "message")),
            };
            let popup = Popup::confirm(title, None);
            self.menu = Some(MessageMenu { turns, popup, pending: Some((deletion, back)) });
        }
    }

    pub fn menu_key(&mut self, key: KeyEvent) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        match (menu.popup.handle_key(key), menu.pending.take()) {
            (Outcome::None | Outcome::Gave(_), pending) => menu.pending = pending,
            (Outcome::Back, Some((_, Some(back)))) => {
                let turns = menu.turns.clone();
                let labels = self.action_labels(&turns);
                let cursor = back.min(labels.len().saturating_sub(1));
                let popup = Popup { cursor, ..Popup::menu(labels) };
                self.menu = (!popup.items.is_empty()).then_some(MessageMenu { turns, popup, pending: None });
            }
            (Outcome::Chose(popup::DELETE), Some((action, _))) => {
                self.menu = None;
                self.perform(action);
            }
            (Outcome::Back, _) | (Outcome::Chose(_), Some(_)) => self.menu = None,
            (Outcome::Chose(index), None) => {
                let turns = menu.turns.clone();
                match self.docked_actions(&turns).get(index) {
                    Some(&action) => self.run_action(turns, action, index),
                    None => self.menu = None,
                }
            }
        }
    }

    fn run_action(&mut self, turns: Vec<String>, action: MessageAction, index: usize) {
        if matches!(action, MessageAction::Delete | MessageAction::DeleteSwipe) {
            return self.confirm_deletion(turns, action, Some(index));
        }
        let Some(chat) = &mut self.chat else {
            return;
        };
        let command = chat.act(&turns, action);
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
}
