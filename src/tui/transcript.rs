use std::collections::{HashMap, VecDeque};
use std::ops::Range;

use ashyo::config::{ColorScheme, Ui};
use ashyo::runtime::Direction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use uuid::Uuid;

use super::app::{Action, App, Asked, End, Focus, MessageMenu, Selection};
use super::chat::{Blocks, Chat, Content, Key, Look, Match, MessageAction, Page, Row, Rows};
use super::editor::copying;
use super::format::{self, width};
use super::markdown::Code;
use super::popup::{self, Outcome, Popup};
use super::scroll::follow_row;
use super::search::Search;
use super::session::Session;
use super::surface::Surface;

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
    revised: u64,
    edit: Option<Editing>,
    mark: Option<(usize, usize)>,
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

fn action_labels(chat: &Chat, turns: &[Uuid]) -> Vec<String> {
    chat.actions(turns).iter().map(|action| action.label().to_owned()).collect()
}

fn marked_end(rows: &Rows) -> usize {
    let lead = rows.drawn.iter().take_while(|row| !row.marked).count();
    lead + rows.drawn[lead..].iter().take_while(|row| row.marked).count()
}

fn built(chat: &Chat, blocks: &mut Blocks, at: usize, look: &Look) -> Rows {
    let rows = chat.block_rows(&blocks.list()[at], look);
    blocks.measure(at, rows.drawn.len());
    rows
}

impl Session {
    pub fn lay_out(&mut self, look: &Look, visible: usize) {
        let (chat, view, selection) = (&self.chat, &mut self.transcript, &mut self.selection);
        let blocks = &mut view.blocks;
        let hint = blocks.locate(view.top).map_or(0, |(at, _)| at);
        let was = (view.anchor.as_ref()).and_then(|(key, row)| Some((blocks.place(key, hint)?, *row)));
        let raised = blocks.raised();
        let next = chat.arrange(blocks, look);
        let raised = blocks.raised() - raised;
        let (hint, was) = (hint + raised, was.map(|(at, row)| (at + raised, row)));
        let (at, row) = match next {
            Some(next) => {
                let place = anchored(blocks, &next, view.anchor.as_ref(), hint);
                blocks.adopt(next);
                place
            }
            None => match (view.anchor.as_ref(), was, blocks.len().checked_sub(1)) {
                (Some((key, _)), Some((was, row)), Some(last)) if blocks.place(key, hint).is_none() => {
                    let at = was.min(last);
                    (at, row.min(blocks.height(at).saturating_sub(1)))
                }
                _ => anchored(blocks, blocks, view.anchor.as_ref(), hint),
            },
        };
        let mut kept = true;
        for end in [&mut selection.anchor, &mut selection.head].into_iter().flatten() {
            match blocks.place(&end.key, end.at + raised) {
                Some(at) => end.at = at,
                None => kept = false,
            }
        }
        if !kept {
            *selection = Selection::default();
        }
        view.anchor = blocks.list().get(at).map(|block| (block.key, row));
        view.top = match view.anchor {
            Some(_) if !view.pinned => blocks.start(at) + row,
            _ => blocks.total().saturating_sub(visible),
        };
    }

    pub fn follow(&mut self, look: &Look, visible: usize) {
        let (chat, view) = (&self.chat, &mut self.transcript);
        view.follow = false;
        let blocks = &mut view.blocks;
        let edited = chat.edit.as_ref().and_then(|edit| chat.place(edit.turn)).map(|turn| (turn, true));
        let marked = chat.marked().map(|turn| (turn, false));
        let mut top = None;
        for (turn, edited) in edited.into_iter().chain(marked) {
            let Some(at) = chat.block_at(blocks, turn) else {
                continue;
            };
            let rows = built(chat, blocks, at, look);
            blocks.settle();
            let (start, total, offset) = (blocks.start(at), blocks.total(), view.top);
            if !edited {
                let end = start + marked_end(&rows);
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
        if let Some(top) = top {
            self.place_window(top, look, visible);
        }
    }

    fn shown(&self, look: &Look, visible: usize, scheme: ColorScheme) -> Option<Shown> {
        let Session { chat, transcript: view, .. } = self;
        if chat.live.is_some() {
            return None;
        }
        let edit =
            chat.edit.as_ref().map(|edit| (edit.editor.changed(), edit.editor.cursor(), edit.editor.selection()));
        Some(Shown {
            revised: chat.revised(),
            edit,
            mark: chat.selection(),
            blocks: view.blocks.version(),
            visible,
            place: (view.anchor, view.top, view.pinned),
            width: look.width,
            page: look.page,
            focused: look.focused,
            ui: look.ui.clone(),
            scheme,
            zone: format::zone(),
            query: view.query.clone(),
            current: view.matches.get(view.current).copied(),
        })
    }

    fn highlighted(&self, shown: Vec<(Spot, Row)>) -> Vec<Drawn> {
        let Session { chat, transcript: view, .. } = self;
        let current = view.matches.get(view.current);
        let mut line: Option<(Spot, String, Vec<Range<usize>>)> = None;
        let mut drawn = Vec::with_capacity(shown.len());
        for (spot, row) in shown {
            let Some(content) = row.content.as_ref().filter(|_| !view.query.is_empty()) else {
                drawn.push((spot, row, Vec::new()));
                continue;
            };
            let at = (spot.0, content.line);
            let block = &view.blocks.list()[at.0];
            let (_, said, found) = match line.take() {
                Some(kept) if kept.0 == at => line.insert(kept),
                _ => {
                    let said = chat.rendered_line(block, at.1).unwrap_or_default();
                    let found = matches(&said, &view.query);
                    line.insert((at, said, found))
                }
            };
            let here =
                current.is_some_and(|(_, message, line)| *line == at.1 && chat.message_id(block) == Some(*message));
            let lit = lit(content, said, found, here);
            drawn.push((spot, row, lit));
        }
        drawn
    }

    pub fn kept(&self, look: &Look, visible: usize, scheme: ColorScheme) -> Option<&[Drawn]> {
        let (shown, rows) = self.kept.as_ref()?;
        (self.shown(look, visible, scheme).as_ref() == Some(shown)).then_some(rows)
    }

    pub fn window(&mut self, look: &Look, visible: usize, scheme: ColorScheme) -> Vec<Drawn> {
        if let Some(rows) = self.kept(look, visible, scheme) {
            return rows.to_vec();
        }
        let (chat, view) = (&self.chat, &mut self.transcript);
        let blocks = &mut view.blocks;
        let mut shown = VecDeque::new();
        let mut first = None;
        if blocks.len() > 0 && visible > 0 {
            let (pinned, count) = (view.pinned, blocks.len());
            let (mut at, row) =
                if pinned { (count - 1, usize::MAX) } else { blocks.locate(view.top).unwrap_or((0, 0)) };
            let mut above = built(chat, blocks, at, look).drawn;
            let mut row = row.min(above.len());
            if !pinned {
                row = row.min(above.len().saturating_sub(1));
            }
            shown.extend(above.drain(row..).enumerate().map(|(n, each)| ((at, row + n), each)));
            let mut next = at;
            while shown.len() < visible && next + 1 < count {
                next += 1;
                let rows = built(chat, blocks, next, look).drawn;
                shown.extend(rows.into_iter().enumerate().map(|(n, each)| ((next, n), each)));
            }
            while shown.len() < visible {
                if let Some(each) = above.pop() {
                    row -= 1;
                    shown.push_front(((at, row), each));
                } else if at > 0 {
                    at -= 1;
                    above = built(chat, blocks, at, look).drawn;
                    row = above.len();
                } else {
                    break;
                }
            }
            first = Some((at, row));
        }
        blocks.settle();
        view.anchor = first.map(|(at, row)| (blocks.list()[at].key, row));
        view.top = first.map_or(0, |(at, row)| blocks.start(at) + row);
        shown.truncate(visible);
        let drawn = self.highlighted(shown.into());
        self.kept = self.shown(look, visible, scheme).map(|key| (key, drawn.clone()));
        drawn
    }

    fn place_match(&mut self, look: &Look, visible: usize) {
        let (chat, view) = (&self.chat, &mut self.transcript);
        let Some(&(turn, _, line)) = view.matches.get(view.current) else {
            return;
        };
        let Some(at) = chat.place(turn).and_then(|turn| chat.block_at(&view.blocks, turn)) else {
            return;
        };
        let rows = built(chat, &mut view.blocks, at, look);
        view.blocks.settle();
        let Some(first) = rows.drawn.iter().position(|row| row.content.as_ref().is_some_and(|said| said.line == line))
        else {
            return;
        };
        let row = view.blocks.start(at) + first;
        self.place_window(row, look, visible);
    }

    pub fn scroll(&mut self, rows: isize, look: &Look, visible: usize) {
        let (chat, blocks) = (&self.chat, &mut self.transcript.blocks);
        let Some((mut at, row)) = blocks.locate(self.transcript.top) else {
            return;
        };
        let height = |blocks: &mut Blocks, at: usize| built(chat, blocks, at, look).drawn.len() as isize;
        let mut row = row as isize + rows;
        while row < 0 && at > 0 {
            at -= 1;
            row += height(blocks, at);
        }
        while at + 1 < blocks.len() && row >= height(blocks, at) {
            row -= blocks.height(at) as isize;
            at += 1;
        }
        blocks.settle();
        let top = blocks.start(at) + row.max(0) as usize;
        self.place_window(top, look, visible);
    }

    pub fn place_window(&mut self, offset: usize, look: &Look, visible: usize) {
        let (chat, view) = (&self.chat, &mut self.transcript);
        let blocks = &mut view.blocks;
        if let Some((mut at, row)) = blocks.locate(offset) {
            let mut covered = built(chat, blocks, at, look).drawn.len().saturating_sub(row);
            while covered < visible && at + 1 < blocks.len() {
                at += 1;
                covered += built(chat, blocks, at, look).drawn.len();
            }
            blocks.settle();
        }
        let last = blocks.total().saturating_sub(visible);
        view.top = offset.min(last);
        view.pinned = view.top >= last;
        view.anchor = blocks.locate(view.top).map(|(at, row)| (blocks.list()[at].key, row));
    }

    pub fn show_marked(&mut self, look: &Look, visible: usize) {
        let Some(turn) = self.chat.marked() else {
            return;
        };
        let blocks = &self.transcript.blocks;
        if let Some(at) = self.chat.block_at(blocks, turn) {
            let start = blocks.start(at);
            self.place_window(start, look, visible);
        }
    }

    pub fn selection_bounds(&self) -> Option<(Point, Point)> {
        let spot = |end: &Option<End>| end.as_ref().map(|end| (end.at, end.row, end.column));
        let (a, b) = (spot(&self.selection.anchor)?, spot(&self.selection.head)?);
        Some(if b < a { (b, a) } else { (a, b) })
    }

    fn bring_into_view(&mut self, turn: usize, look: &Look, visible: usize) {
        let (chat, view) = (&self.chat, &mut self.transcript);
        let Some(at) = chat.block_at(&view.blocks, turn) else {
            return;
        };
        let rows = built(chat, &mut view.blocks, at, look);
        view.blocks.settle();
        let start = view.blocks.start(at);
        let end = start + marked_end(&rows);
        if start < view.top || end > view.top + visible {
            self.place_window(start.saturating_sub(visible / 4), look, visible);
        }
    }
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

    pub fn session(&mut self) -> Option<(&mut Session, Look<'_>, usize)> {
        let Look { width, page, focused, now, .. } = self.look();
        let visible = usize::from(self.layout.transcript);
        Some((self.shown.as_mut()?, Look { width, page, focused, now, ui: &self.ui }, visible))
    }

    fn laid_out(&mut self) -> Option<(&mut Session, Look<'_>, usize)> {
        let (session, look, visible) = self.session()?;
        session.lay_out(&look, visible);
        Some((session, look, visible))
    }

    fn find(&mut self, query: &str) {
        let Some((session, look, visible)) = self.session() else {
            return;
        };
        if !query.is_empty() {
            session.lay_out(&look, visible);
        }
        let Session { chat, transcript: view, .. } = session;
        view.found = chat.stamp(look.ui);
        view.matches = if query.is_empty() { Vec::new() } else { chat.found(query, look.ui) };
    }

    fn step_from(&self, delta: isize) -> usize {
        let Some(Session { chat, transcript: view, .. }) = &self.shown else {
            return 0;
        };
        let (top, visible) = (view.top, usize::from(self.layout.transcript));
        let blocks = &view.blocks;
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
        self.chat()?.turns.len().checked_sub(1)
    }

    fn jump_message(&mut self, delta: isize) {
        self.laid_out();
        let from = self.step_from(delta);
        let (Some(last), Some((session, look, visible))) = (self.last_turn(), self.session()) else {
            return;
        };
        let next = from.saturating_add_signed(delta).min(last);
        session.chat.mark = Some(next);
        session.bring_into_view(next, &look, visible);
    }

    pub fn goto_message(&mut self, turn: Option<usize>) {
        self.set_focus(Focus::Transcript);
        let Some((session, look, visible)) = self.laid_out() else {
            return;
        };
        session.transcript.follow = false;
        session.chat.mark = turn.or(session.chat.turns.len().checked_sub(1));
        match turn {
            Some(turn) => session.bring_into_view(turn, &look, visible),
            None => session.transcript.pinned = true,
        }
    }

    fn goto_context_marker(&mut self) {
        if let Some(turn) = self.chat().and_then(|chat| chat.context_marker(&self.ui)) {
            self.goto_message(Some(turn));
        }
    }

    fn select(&mut self, delta: isize) {
        self.laid_out();
        let from = self.step_from(delta);
        let (Some(last), Some(chat)) = (self.last_turn(), self.chat_mut()) else {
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
        self.laid_out();
        let visible = usize::from(self.layout.transcript);
        let (Some(last), Some(Session { chat, transcript, .. })) = (self.last_turn(), &self.shown) else {
            return;
        };
        let blocks = &transcript.blocks;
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
        self.laid_out();
        if let Some(last) = self.last_turn() {
            self.reveal(if first { 0 } else { last });
        }
    }

    pub fn mark_at(&mut self, y: u16) {
        let Some(Session { chat, transcript, .. }) = &mut self.shown else {
            return;
        };
        let blocks = &transcript.blocks;
        let row = transcript.top + usize::from(y);
        let Some((at, _)) = blocks.locate(row).filter(|_| row < blocks.total()) else {
            return;
        };
        let block = &blocks.list()[at];
        let Key::Turn(_) = &block.key else {
            return;
        };
        if chat.edit.is_some() {
            return;
        }
        chat.anchor = None;
        chat.mark = Some(chat.turn_at(block));
    }

    fn reveal(&mut self, mark: usize) {
        let Some((session, look, visible)) = self.session() else {
            return;
        };
        session.chat.mark = Some(mark);
        session.follow(&look, visible);
    }

    pub fn jump_end(&mut self, first: bool) {
        let Some(chat) = self.chat_mut() else {
            return;
        };
        match (chat.anchor, &chat.edit) {
            (Some(_), None) => return self.extend_to(first),
            (None, _) if chat.mark.is_some() => {
                chat.mark = chat.turns.len().checked_sub(1).map(|last| if first { 0 } else { last });
            }
            _ => {}
        }
        self.scroll_end(first);
    }

    fn scroll_end(&mut self, top: bool) {
        if top {
            if let Some((session, look, visible)) = self.laid_out() {
                session.place_window(0, &look, visible);
            }
        } else if let Some(view) = self.transcript_mut() {
            view.pinned = true;
        }
    }

    pub fn transcript_key(&mut self, key: KeyEvent) {
        let Some(chat) = self.chat_mut() else {
            return;
        };
        if copying(&key) {
            if let Some(text) = chat.copied() {
                self.copy_out(&text);
            }
            return;
        }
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
                self.search = Some(Search::default());
                return;
            }
            KeyCode::Char('n') => return self.jump_match(1),
            KeyCode::Char('N') => return self.jump_match(-1),
            KeyCode::Char('c') => return self.goto_context_marker(),
            KeyCode::Left if !live => chat.swipe(Direction::Left),
            KeyCode::Right if !live => chat.swipe(Direction::Right),
            KeyCode::Tab | KeyCode::BackTab => return self.open_actions(),
            KeyCode::Char(' ') => return self.toggle_reasoning(),
            KeyCode::Char('e') if !live => return self.edit_marked(),
            KeyCode::Char('i') => chat.itemize_selected(),
            KeyCode::Char('h') if !live => chat.toggle_hidden(),
            KeyCode::Char('-') if !live => chat.move_selected(true),
            KeyCode::Char('+') if !live => chat.move_selected(false),
            KeyCode::Delete if !live => return self.delete_marked(),
            _ => return,
        };
        self.run(command);
    }

    pub fn search_key(&mut self, key: KeyEvent) {
        let Some(search) = &mut self.search else {
            return;
        };
        match key.code {
            KeyCode::Esc if key.modifiers.is_empty() => self.search = None,
            KeyCode::Enter if key.modifiers.is_empty() => self.commit_search(),
            KeyCode::Char('v') if key.modifiers == KeyModifiers::CONTROL => self.paste_key(),
            _ => {
                search.edit(key);
            }
        }
    }

    fn commit_search(&mut self) {
        let query = (self.search.take()).map(|search| search.text().to_owned()).unwrap_or_default();
        if let Some(Surface::Logs(logs)) = self.boxes.last_mut() {
            return logs.find(query);
        }
        self.find(&query);
        let Some((session, look, visible)) = self.session() else {
            return;
        };
        (session.transcript.query, session.transcript.current) = (query, 0);
        session.place_match(&look, visible);
    }

    fn jump_match(&mut self, delta: isize) {
        let Some(view) = self.transcript().filter(|view| !view.query.is_empty()) else {
            return;
        };
        let stamp = self.chat().and_then(|chat| chat.stamp(&self.ui));
        if stamp.is_none() || stamp != view.found {
            let query = view.query.clone();
            self.find(&query);
        }
        let Some((session, look, visible)) =
            self.session().filter(|(session, ..)| !session.transcript.matches.is_empty())
        else {
            return;
        };
        let view = &mut session.transcript;
        let current = view.current as isize + delta;
        view.current = current.rem_euclid(view.matches.len() as isize) as usize;
        session.place_match(&look, visible);
    }

    pub fn relist_menu(&mut self) {
        let Some(Session { chat, menu, .. }) = &mut self.shown else {
            return;
        };
        let Some(turns) = menu.as_ref().map(|menu| &menu.turns) else {
            return;
        };
        let labels = action_labels(chat, turns);
        let asked = menu.as_ref().is_some_and(|menu| menu.pending.is_some()) && chat.actionable(turns);
        match menu {
            _ if labels.is_empty() && !asked => *menu = None,
            Some(menu) if menu.pending.is_none() => {
                menu.popup.cursor = menu.popup.cursor.min(labels.len() - 1);
                menu.popup.items = labels;
            }
            _ => {}
        }
    }

    fn selected(&self) -> Vec<Uuid> {
        self.chat().map_or_else(Vec::new, Chat::selected)
    }

    fn open_actions(&mut self) {
        let turns = self.selected();
        let Some(Session { chat, menu, .. }) = &mut self.shown else {
            return;
        };
        let labels = action_labels(chat, &turns);
        if !labels.is_empty() {
            *menu = Some(MessageMenu { turns, popup: Popup::menu(labels), pending: None });
        }
    }

    fn toggle_reasoning(&mut self) {
        if let Some(Session { chat, .. }) = &mut self.shown {
            chat.toggle_reasoning(&self.ui);
        }
    }

    fn edit_marked(&mut self) {
        if let Some(Session { chat, transcript, .. }) = &mut self.shown
            && chat.edit_selected()
        {
            transcript.follow = true;
        }
    }

    fn delete_marked(&mut self) {
        let turns = self.selected();
        let Some(Session { menu, .. }) = &mut self.shown else {
            return;
        };
        let popup = match turns.len() {
            0 => return,
            1 => Popup::confirm("Delete?", None),
            count => Popup::confirm(format!("Delete {}?", format::count(count, "message")), None),
        };
        let asked = Asked::Confirm(Action::DeleteTurns(turns.clone()));
        *menu = Some(MessageMenu { turns, popup, pending: Some((asked, None)) });
    }

    fn confirm(&mut self, turns: Vec<Uuid>, back: Option<usize>) {
        let Some(Session { chat, menu, .. }) = &mut self.shown else {
            return;
        };
        if let Some(confirmed) = chat.confirmed(&turns) {
            let popup = Popup::confirm("Delete?", None);
            *menu = Some(MessageMenu { turns, popup, pending: Some((Asked::Confirm(confirmed), back)) });
        }
    }

    fn copy_code(&mut self, turns: Vec<Uuid>, back: usize) {
        let Some(Session { chat, menu, .. }) = &mut self.shown else {
            return;
        };
        let mut codes = chat.code(&turns);
        if codes.len() < 2 {
            *menu = None;
            if let Some(code) = codes.pop() {
                self.perform(Action::Copy(code.text));
            }
            return;
        }
        let popup = Popup::choice("Copy code", None, codes.iter().map(Code::row).collect());
        let texts = codes.into_iter().map(|code| code.text).collect();
        *menu = Some(MessageMenu { turns, popup, pending: Some((Asked::Code(texts), Some(back))) });
    }

    pub fn menu_key(&mut self, key: KeyEvent) {
        let Some(Session { chat, menu: open, .. }) = &mut self.shown else {
            return;
        };
        let Some(menu) = open else {
            return;
        };
        match (menu.popup.handle_key(key), menu.pending.take()) {
            (Outcome::None | Outcome::Gave(_), pending) => menu.pending = pending,
            (Outcome::Back, Some((_, Some(back)))) => {
                let turns = menu.turns.clone();
                let labels = action_labels(chat, &turns);
                let cursor = back.min(labels.len().saturating_sub(1));
                let popup = Popup { cursor, ..Popup::menu(labels) };
                *open = (!popup.items.is_empty()).then_some(MessageMenu { turns, popup, pending: None });
            }
            (Outcome::Chose(popup::DELETE), Some((Asked::Confirm(action), _))) => {
                *open = None;
                self.perform(action);
            }
            (Outcome::Chose(index), Some((Asked::Code(mut texts), _))) if index < texts.len() => {
                *open = None;
                self.perform(Action::Copy(texts.swap_remove(index)));
            }
            (Outcome::Back, _) | (Outcome::Chose(_), Some(_)) => *open = None,
            (Outcome::Chose(index), None) => {
                let turns = menu.turns.clone();
                match chat.actions(&turns).get(index) {
                    Some(&action) => self.run_action(turns, action, index),
                    None => *open = None,
                }
            }
        }
    }

    fn run_action(&mut self, turns: Vec<Uuid>, action: MessageAction, index: usize) {
        if action == MessageAction::DeleteSwipe {
            return self.confirm(turns, Some(index));
        }
        if action == MessageAction::CopyCode {
            return self.copy_code(turns, index);
        }
        let Some(Session { chat, menu, .. }) = &mut self.shown else {
            return;
        };
        let command = chat.act(&turns, action);
        *menu = None;
        self.run(command);
    }

    pub fn edit_key(&mut self, key: &KeyEvent) -> bool {
        let width = self.transcript_width();
        let Some(Session { chat, transcript, .. }) = &mut self.shown else {
            return false;
        };
        let column = chat.column(&self.ui);
        let Some(edit) = &mut chat.edit else {
            return false;
        };
        edit.editor.set_width(width.saturating_sub(column).max(1));
        match chat.edit_key(*key) {
            Some(command) => {
                transcript.follow = true;
                self.run(command);
                true
            }
            None => false,
        }
    }
}
