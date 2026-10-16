use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use ashyo::chat::{Role, SYSTEM_NAME, Timestamp};
use ashyo::config::{MessageTimingDisplay, ReasoningDisplay, Ui};
use ashyo::runtime::{self, Branching, Direction, Runtime};
use ashyo::view::{BranchView, ChatView, ContextUsage, Loading, MessageView, ModelView, TurnView};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::app::{Action, Command, Failure, Generate, Live, Report};
use super::editor::Editor;
use super::format::{self, wrap_ranges};
use super::markdown::{self, Changed, Fenced, Flags, Rendering};
use super::theme::{P, bold, fg};
use super::transcript::{fold_into, folded};
use super::tree::Kept;

pub const EDIT_HINT: &str = "editing (enter: save, esc: cancel)";

#[cfg(test)]
thread_local! {
    pub static WRAPPED_BODIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static WRAPPED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static LAID_BLOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static RENUMBERED_TURNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static ESTIMATED_BODIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static SEARCHED_TURNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static BUILT_BLOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

static VERSIONS: AtomicU64 = AtomicU64::new(0);

static JOBS: AtomicU64 = AtomicU64::new(0);

const CHANGES: usize = 64;

const ORIGIN: usize = usize::MAX / 2;

fn replace_range<T>(deque: &mut VecDeque<T>, range: Range<usize>, laid: Vec<T>) -> Vec<T> {
    if laid.len() == range.len() {
        return range.zip(laid).map(|(at, each)| std::mem::replace(&mut deque[at], each)).collect();
    }
    let at = range.start;
    let removed = deque.drain(range).collect();
    let after = deque.len() - at;
    if at <= after {
        deque.rotate_left(at);
        for each in laid.into_iter().rev() {
            deque.push_front(each);
        }
        deque.rotate_right(at);
    } else {
        deque.rotate_right(after);
        deque.extend(laid);
        deque.rotate_left(after);
    }
    removed
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub line: Line<'static>,
    pub source: Option<Source>,
    pub marked: bool,
    pub content: Option<Content>,
    pub x: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    pub line: usize,
    pub range: Range<usize>,
    pub lead: usize,
    pub cut: Option<usize>,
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
    pub fences: Vec<Vec<Fenced>>,
    pub cursor: Option<usize>,
    counted: Option<usize>,
}

impl Rows {
    fn push(&mut self, line: Line<'static>) {
        self.rows.push(Row { line, source: None, marked: false, content: None, x: None });
    }

    fn text(&mut self, text: String, indent: usize, width: usize, style: Style) {
        let index = self.texts.len();
        for range in wrap_ranges(&text, width.saturating_sub(indent)) {
            let shown = format!("{}{}", " ".repeat(indent), &text[range.clone()]);
            self.rows.push(Row {
                line: Line::styled(shown, style),
                source: Some(Source { text: index, range, indent, rendered: None }),
                marked: false,
                content: None,
                x: None,
            });
        }
        self.texts.push(text);
        self.fences.push(Vec::new());
    }

    fn body(&mut self, wrapped: &Wrapped, text: &str, rendering: &Rendering) {
        if let Some(counted) = &mut self.counted {
            *counted += wrapped.rows.len();
            return;
        }
        let index = self.texts.len();
        self.rows.extend(wrapped.rows.iter().cloned().map(|mut row| {
            if let Some(source) = &mut row.source {
                source.text = index;
            }
            row
        }));
        self.texts.push(text.to_owned());
        self.fences.push(rendering.fences());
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

struct Wrap<'a> {
    text: &'a str,
    indent: usize,
    width: usize,
    page: Option<Page>,
    searched: bool,
}

#[derive(Default)]
struct Wrapped {
    rows: Vec<Row>,
    starts: Vec<usize>,
    lines: Vec<usize>,
    stale: Option<Changed>,
}

type Mapped = Option<Range<usize>>;

fn sourced(cells: &[(usize, Mapped)], row: usize, last: bool, line: &Range<usize>) -> Range<usize> {
    let first = cells.iter().find_map(|(_, said)| said.clone());
    let final_ = cells.iter().rev().find_map(|(_, said)| said.clone());
    let start = match first {
        Some(said) if row > 0 => said.start,
        _ => line.start,
    };
    let end = match final_ {
        Some(said) if !last => said.end,
        _ => line.end,
    };
    start..end.max(start)
}

fn word_start(said: &str, kept: usize) -> usize {
    let head = &said[..kept];
    let paragraph = head.rfind('\n').map_or(0, |at| at + 1);
    let words = &head[paragraph..];
    match words.rfind(' ') {
        Some(space) if !words[..space].trim_start_matches(' ').is_empty() => paragraph + space + 1,
        _ => paragraph,
    }
}

impl Wrapped {
    fn stale(&mut self, change: Changed) {
        self.stale = Some(self.stale.map_or(change, |was| was.min(change)));
    }

    fn wrap(&mut self, lines: &[&markdown::Line], wrap: &Wrap) {
        let from = match self.stale.take() {
            Some(change) => self.forget(lines, change, wrap),
            None => (self.lines.len(), 0, 0),
        };
        if from.0 >= lines.len() {
            return;
        }
        #[cfg(test)]
        WRAPPED_BODIES.with(|count| count.set(count.get() + 1));
        let placed = figures(&lines[from.0..], wrap.indent, wrap.width, wrap.page);
        for (n, (line, placed)) in lines[from.0..].iter().zip(placed).enumerate() {
            let (at, resume) = (from.0 + n, if n == 0 { (from.1, from.2) } else { (0, 0) });
            if resume.1 == 0 {
                self.lines.push(self.rows.len());
            }
            self.line(wrap, (at, line), placed, resume);
        }
    }

    fn forget(&mut self, lines: &[&markdown::Line], change: Changed, wrap: &Wrap) -> (usize, usize, usize) {
        let line = change.line.min(self.lines.len()).min(lines.len());
        let mut first = line;
        while first > 0 && wrap.page.is_some() && lines[first - 1].cut {
            first -= 1;
        }
        let begin = self.lines.get(first).copied().unwrap_or(self.rows.len());
        let keep = match lines.get(line) {
            Some(said) if first == line && line < self.lines.len() && change.kept > 0 && !said.cut && !said.rule => {
                let valid = said.source.as_ref().is_some_and(|source| wrap.text.get(source.clone()).is_some());
                let end = self.lines.get(line + 1).copied().unwrap_or(self.rows.len());
                let word = word_start(&said.text(), change.kept);
                let before = self.starts[begin..end].iter().take_while(|&&start| start < word).count();
                if self.rows[begin].source.is_some() == valid { before.saturating_sub(1) } else { 0 }
            }
            _ => 0,
        };
        let resume = if keep > 0 { self.starts[begin + keep] } else { 0 };
        self.rows.truncate(begin + keep);
        self.starts.truncate(begin + keep);
        self.lines.truncate(first + usize::from(keep > 0));
        (first, resume, keep)
    }

    fn push(&mut self, row: Row, start: usize) {
        #[cfg(test)]
        WRAPPED_ROWS.with(|count| count.set(count.get() + 1));
        self.rows.push(row);
        self.starts.push(start);
    }

    fn grown(&mut self, held: usize, line: &Range<usize>) {
        let begin = self.rows.len() - held;
        for (row, each) in self.rows[begin..].iter_mut().enumerate() {
            if let Some(Source { range, rendered: Some(rendered), .. }) = &mut each.source {
                rendered.line = line.clone();
                *range = sourced(&rendered.cells, row, false, line);
            }
        }
    }

    fn line(
        &mut self,
        wrap: &Wrap,
        (at, line): (usize, &markdown::Line),
        placed: Option<(usize, usize)>,
        (from, held): (usize, usize),
    ) {
        let said = line.text();
        let lead = line.lead_width();
        let (indent, filled, room, x) = match (placed, wrap.page) {
            (Some((left, wide)), Some(page)) => {
                let edge = page.screen.saturating_sub(2 + left);
                (0, wide.min(edge), edge, Some(left))
            }
            _ => (wrap.indent, wrap.width, wrap.width, None),
        };
        let columns = filled.saturating_sub(indent + lead);
        let margin = Span::raw(" ".repeat(indent));
        let source = line.source.clone().filter(|source| wrap.text.get(source.clone()).is_some());
        if line.rule {
            let mut spans = vec![margin];
            spans.extend(line.lead.iter().cloned());
            spans.push(Span::styled("─".repeat(columns), fg(P.border)));
            let row = Row { line: Line::from(spans), source: None, marked: false, content: None, x: None };
            return self.push(row, 0);
        }
        if let Some(source) = source.as_ref().filter(|_| held > 0) {
            self.grown(held, source);
        }
        let skipped = said[..from].chars().count();
        let chars: Vec<(usize, char)> = said[from..].char_indices().map(|(at, c)| (from + at, c)).collect();
        let room = room.saturating_sub(indent + lead);
        let cut = (line.cut && format::width(&said) > room).then_some(room);
        let ranges: Vec<Range<usize>> = if line.cut {
            std::iter::once(0..said.len()).collect()
        } else {
            wrap_ranges(&said[from..], columns).into_iter().map(|range| from + range.start..from + range.end).collect()
        };
        let last = held + ranges.len().saturating_sub(1);
        let mut next = 0;
        for (row, range) in (held..).zip(ranges) {
            let begin = next + chars[next..].partition_point(|&(at, _)| at < range.start);
            next = begin + chars[begin..].partition_point(|&(at, _)| at < range.end);
            let mapped = |at: usize| (skipped + at).min(line.map.len());
            let (row_chars, row_map) = (&chars[begin..next], &line.map[mapped(begin)..mapped(next)]);
            let mut spans = vec![margin.clone()];
            spans.extend(if row == 0 { &line.lead } else { &line.hang }.iter().cloned());
            let start = format::spans_width(&spans);
            let fit =
                range.start + cut.map_or(range.len(), |room| fitting(&said[range.clone()], room.saturating_sub(1)));
            let kept = row_chars.partition_point(|&(at, _)| at < fit);
            let end = row_chars.get(kept).map_or(range.end, |&(at, _)| at);
            let mut shown = slice(&line.spans, range.start..end);
            let ellipsis = cut.filter(|&room| room > 0).map(|room| {
                let style = line.fill.map_or(fg(P.border), |fill| Style::new().bg(fill));
                let taken = format::spans_width(&shown);
                shown.push(Span::styled(" ".repeat(room - 1 - taken), style));
                shown.push(Span::styled("…", style));
                (start + room - 1, room - taken)
            });
            let content = wrap.searched.then(|| Content {
                line: at,
                range: range.clone(),
                lead: start,
                cut: ellipsis.map(|(column, _)| column),
            });
            let taken = format::spans_width(&shown);
            spans.extend(shown);
            if let Some(fill) = line.fill {
                let pad = columns.saturating_sub(taken);
                spans.push(Span::styled(" ".repeat(pad), Style::new().bg(fill)));
            }
            let source = source.as_ref().map(|line_source| {
                let mut cells: Vec<(usize, Mapped)> = Vec::new();
                let mut member = 0;
                for (cluster, cluster_width) in format::clusters(&said[range.start..end]) {
                    if member >= row_map.len() {
                        break;
                    }
                    let count = said[range.start + cluster.start..range.start + cluster.end].chars().count();
                    let mut spots = (member..member + count).filter_map(|i| {
                        let at = (*row_map.get(i)?)?;
                        Some(at..at + row_chars[i].1.len_utf8())
                    });
                    member += count;
                    let spot =
                        spots.next().map(|first| first.start..spots.next_back().map_or(first.end, |last| last.end));
                    cells.push((cluster_width, spot));
                }
                if let Some((_, width)) = ellipsis {
                    let rest = row_map.get(kept..).unwrap_or_default().iter().find_map(|said| *said);
                    cells.push((width, Some(rest.unwrap_or(line_source.end)..line_source.end)));
                }
                Source {
                    text: 0,
                    range: sourced(&cells, row, row == last, line_source),
                    indent: indent + lead,
                    rendered: Some(Rendered { cells, line: line_source.clone() }),
                }
            });
            self.push(Row { line: Line::from(spans), source, marked: false, content, x }, range.start);
        }
    }
}

fn figures(lines: &[&markdown::Line], indent: usize, width: usize, page: Option<Page>) -> Vec<Option<(usize, usize)>> {
    let mut placed = vec![None; lines.len()];
    let Some(page) = page else {
        return placed;
    };
    let mut at = 0;
    while at < lines.len() {
        let end = at + lines[at..].iter().take_while(|line| line.cut).count();
        let wide = (lines[at..end].iter()).map(|line| line.lead_width() + format::width(&line.text())).max();
        if let Some(wide) = wide.filter(|&wide| indent + wide > width) {
            let left = (page.screen.saturating_sub(wide) / 2).max(2);
            placed[at..end].fill(Some((left, wide)));
        }
        at = end + 1;
    }
    placed
}

fn fitting(text: &str, room: usize) -> usize {
    let mut taken = 0;
    format::clusters(text)
        .find(|&(_, cluster_width)| {
            taken += cluster_width;
            taken > room
        })
        .map_or(text.len(), |(cluster, _)| cluster.start)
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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Note(usize),
    Turn(String),
    Live,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub key: Key,
    pub at: usize,
    number: usize,
    last: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Basis {
    reshaped: u64,
    width: usize,
    page: Option<Page>,
    ui: Ui,
    column: usize,
}

impl Basis {
    fn resized(&self, next: &Basis) -> bool {
        Basis { width: next.width, page: next.page, ..self.clone() } == *next
    }
}

#[derive(Debug, Clone)]
struct Size {
    rows: usize,
    bodies: Vec<(usize, Arc<Profile>)>,
}

impl Size {
    fn height(&self, width: usize) -> usize {
        self.rows
            + (self.bodies.iter())
                .map(|(indent, profile)| profile.estimate(width.saturating_sub(*indent)))
                .sum::<usize>()
    }
}

type Height = (usize, Option<Size>);

type Streamed = Option<(Generate, bool, bool)>;

type Edited = Option<(String, bool)>;

pub type Match = (String, String, usize);

#[derive(Debug, Clone, PartialEq)]
pub struct Stamp {
    chat: String,
    revised: u64,
    flags: Flags,
    live: Streamed,
    edit: Edited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Splice {
    from: usize,
    gone: usize,
    laid: usize,
}

impl Splice {
    fn then(self, next: Splice) -> Splice {
        let end = (self.from + self.laid).max(next.from + next.gone);
        let from = self.from.min(next.from);
        Splice { from, gone: end - self.laid + self.gone - from, laid: end - next.gone + next.laid - from }
    }

    fn moved(self, at: usize) -> Option<usize> {
        match at {
            at if at < self.from => Some(at),
            at if at >= self.from + self.gone => Some(at - self.gone + self.laid),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Change {
    Turn(usize),
    Tail(usize),
    Raise(usize),
    Splice(Splice),
    Open,
}

type Reused = VecDeque<(usize, Block, Height)>;

#[derive(Debug, Clone, Default)]
pub struct Blocks {
    list: VecDeque<Block>,
    heights: VecDeque<usize>,
    sizes: VecDeque<Option<Size>>,
    starts: VecDeque<usize>,
    stale: Option<usize>,
    basis: Option<Basis>,
    remeasured: Vec<usize>,
    revised: u64,
    last: Option<usize>,
    live: Streamed,
    edit: Edited,
    version: u64,
    raised: usize,
}

impl Blocks {
    fn touch(&mut self) {
        self.version = VERSIONS.fetch_add(1, Ordering::Relaxed) + 1;
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    fn put(&mut self, at: usize, block: Block, (height, size): Height, remeasured: bool) {
        self.touch();
        self.remeasured.retain(|&each| each != at);
        if remeasured {
            self.remeasured.push(at);
        }
        if at < self.list.len() {
            self.list[at] = block;
            self.sizes[at] = size;
            self.measure(at, height);
        } else {
            self.unsettle(at);
            self.list.push_back(block);
            self.heights.push_back(height);
            self.sizes.push_back(size);
        }
    }

    fn raise(&mut self, laid: Vec<(Block, Height, bool)>, last: Option<usize>, room: usize) {
        self.touch();
        let count = laid.len();
        let room = count + room;
        self.list.reserve(room);
        self.heights.reserve(room);
        self.sizes.reserve(room);
        self.starts.reserve(room);
        self.raised += count;
        self.last = last;
        for at in &mut self.remeasured {
            *at += count;
        }
        self.stale = self.stale.map(|from| from + count);
        for (at, (block, (height, size), remeasured)) in laid.into_iter().enumerate().rev() {
            if remeasured {
                self.remeasured.push(at);
            }
            if let Some(&first) = self.starts.front() {
                self.starts.push_front(first - height);
            }
            self.list.push_front(block);
            self.heights.push_front(height);
            self.sizes.push_front(size);
        }
        if self.starts.is_empty() {
            self.unsettle(0);
        }
    }

    pub fn raised(&self) -> usize {
        self.raised
    }

    fn replace(&mut self, range: Range<usize>, laid: Vec<(Block, Height, bool)>) {
        self.touch();
        let (start, end, count) = (range.start, range.end, laid.len());
        self.remeasured.retain(|at| !range.contains(at));
        for at in self.remeasured.iter_mut().filter(|at| **at >= end) {
            *at = *at - (end - start) + count;
        }
        let mut list = Vec::with_capacity(count);
        let (mut heights, mut sizes) = (Vec::with_capacity(count), Vec::with_capacity(count));
        for (offset, (block, (height, size), remeasured)) in laid.into_iter().enumerate() {
            if remeasured {
                self.remeasured.push(start + offset);
            }
            list.push(block);
            heights.push(height);
            sizes.push(size);
        }
        replace_range(&mut self.list, range.clone(), list);
        replace_range(&mut self.heights, range.clone(), heights);
        replace_range(&mut self.sizes, range, sizes);
        self.unsettle(start);
    }

    fn cut(&mut self, at: usize) -> Vec<(Block, Height)> {
        if at >= self.list.len() {
            return Vec::new();
        }
        self.touch();
        let (list, heights, sizes) = (self.list.split_off(at), self.heights.split_off(at), self.sizes.split_off(at));
        self.remeasured.retain(|&each| each < at);
        self.unsettle(at);
        list.into_iter().zip(heights.into_iter().zip(sizes)).collect()
    }

    fn unsettle(&mut self, at: usize) {
        self.stale = Some(self.stale.map_or(at, |from| from.min(at)));
    }

    pub fn list(&self) -> &VecDeque<Block> {
        &self.list
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn height(&self, at: usize) -> usize {
        self.heights[at]
    }

    pub fn start(&self, at: usize) -> usize {
        self.starts[at] - self.starts[0]
    }

    pub fn total(&self) -> usize {
        self.starts.back().map_or(0, |last| last - self.starts[0])
    }

    pub fn position(&self, key: &Key) -> Option<usize> {
        self.list.iter().position(|block| block.key == *key)
    }

    pub fn place(&self, key: &Key, hint: usize) -> Option<usize> {
        if self.list.get(hint).is_some_and(|block| block.key == *key) { Some(hint) } else { self.position(key) }
    }

    fn turn(&self, at: usize) -> Option<usize> {
        let first = self.list.iter().find_map(|block| matches!(block.key, Key::Turn(_)).then_some(block.at))?;
        let from = at.checked_sub(first)?.min(self.list.len());
        (self.list.range(from..))
            .position(|block| matches!(block.key, Key::Turn(_)) && block.at >= at)
            .map(|offset| from + offset)
            .filter(|&found| self.list[found].at == at)
    }

    pub fn locate(&self, row: usize) -> Option<(usize, usize)> {
        let last = self.list.len().checked_sub(1)?;
        let first = self.starts[0];
        let at = self.starts.partition_point(|&start| start - first <= row).saturating_sub(1).min(last);
        Some((at, row.saturating_sub(self.start(at)).min(self.heights[at].saturating_sub(1))))
    }

    pub fn measure(&mut self, at: usize, height: usize) {
        if self.heights[at] != height {
            self.touch();
            self.heights[at] = height;
            self.unsettle(at);
        }
    }

    pub fn settle(&mut self) {
        let Some(from) = self.stale.take() else {
            return;
        };
        self.starts.truncate(from + 1);
        if self.starts.is_empty() {
            self.starts.push_back(ORIGIN);
        }
        let mut total = self.starts[from];
        for height in self.heights.range(from..) {
            total += height;
            self.starts.push_back(total);
        }
    }

    pub fn rename(&mut self, renamed: &HashMap<String, String>) {
        self.touch();
        for block in &mut self.list {
            rename(&mut block.key, renamed);
        }
    }

    pub fn adopt(&mut self, mut next: Blocks) {
        let same = self.heights.iter().zip(&next.heights).take_while(|(old, new)| old == new).count();
        next.starts = std::mem::take(&mut self.starts);
        next.stale = Some(self.stale.map_or(same, |from| from.min(same)));
        *self = next;
        self.settle();
    }
}

pub fn rename(key: &mut Key, renamed: &HashMap<String, String>) {
    if let Key::Turn(id) = key
        && let Some(copy) = renamed.get(id)
    {
        id.clone_from(copy);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub x: usize,
    pub measure: usize,
    pub screen: usize,
}

pub struct Look<'a> {
    pub width: usize,
    pub page: Option<Page>,
    pub focused: bool,
    pub now: Instant,
    pub ui: &'a Ui,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    revision: u64,
    width: usize,
    page: Option<Page>,
    column: usize,
    markdown: bool,
    dialogue: bool,
    code: bool,
}

impl Shape {
    fn new(revision: u64, look: &Look, column: usize) -> Shape {
        Shape {
            revision,
            width: look.width,
            page: look.page,
            column,
            markdown: look.ui.render_markdown,
            dialogue: look.ui.highlight_dialogue,
            code: look.ui.highlight_code_syntax,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Sizing {
    shape: Shape,
    ui: Ui,
    open: Option<bool>,
}

impl Sizing {
    fn new(look: &Look, column: usize, open: Option<bool>) -> Sizing {
        Sizing { shape: Shape::new(0, look, column), ui: look.ui.clone(), open }
    }
}

type Profiled = (String, bool, usize, Arc<Profile>);

pub struct Batch {
    pub chat: String,
    job: u64,
    turns: Vec<TurnView>,
    loading: Option<Loading>,
    sizing: Sizing,
    laid: Vec<Height>,
    bodies: Vec<Profiled>,
}

impl Batch {
    pub fn estimate(&mut self) {
        let Sizing { shape, ui, open } = &self.sizing;
        let (shape, open) = (*shape, opened(*open, false, ui));
        let look = Look { width: shape.width, page: shape.page, focused: false, now: Instant::now(), ui };
        let mut bodies = Vec::new();
        let laid = (self.turns.iter())
            .map(|turn| {
                let said = turn.message.as_ref().map_or("", |message| message.id.as_str());
                spaced(card_size(turn, &look, (shape, open), (None, false), |(_, reasoning), text, indent| {
                    let profile = Arc::new(Profile::new(0, text));
                    let height = profile.estimate(shape.width.saturating_sub(indent));
                    bodies.push((said.to_owned(), reasoning, height, Arc::clone(&profile)));
                    (height, profile)
                }))
            })
            .collect();
        (self.laid, self.bodies) = (laid, bodies);
    }
}

fn opened(open: Option<bool>, last: bool, ui: &Ui) -> bool {
    let by_display = match ui.reasoning_display {
        ReasoningDisplay::AlwaysExpanded => true,
        ReasoningDisplay::AlwaysCollapsed => false,
        ReasoningDisplay::LastExpanded => last,
    };
    open.unwrap_or(by_display)
}

fn spaced((height, size): Height) -> Height {
    (height + 1, size.map(|size| Size { rows: size.rows + 1, ..size }))
}

fn card_size(
    turn: &TurnView,
    look: &Look,
    (shape, open): (Shape, bool),
    (edit, swipe): (Option<&Edit>, bool),
    mut body: impl FnMut(Which, &str, usize) -> (usize, Arc<Profile>),
) -> Height {
    let Some(message) = &turn.message else {
        return (1, Some(Size { rows: 1, bodies: Vec::new() }));
    };
    let (width, column) = (look.width, shape.column);
    let model = message.model.as_ref();
    let durations = model.map_or((0.0, 0.0), |m| (m.content_duration, m.reasoning_duration));
    let mut rows = 1;
    if look.ui.message_timing_display == MessageTimingDisplay::UnderHeader && measured(durations).is_some() {
        rows += 5 + usize::from(generation_tokens(model).is_some());
    }
    let editing_reasoning = edit.filter(|edit| edit.reasoning);
    let id = Some(message.id.as_str());
    let reasoning = model.map_or("", |model| model.reasoning.as_str());
    let mut height = 0;
    let mut bodies = Vec::new();
    let mut add = |which: Which, text: &str, indent: usize| {
        let (rows, profile) = body(which, text, indent);
        height += rows;
        bodies.push((indent, profile));
    };
    if !reasoning.is_empty() {
        rows += 1;
        if open && editing_reasoning.is_none() {
            add((id, true), reasoning, column + 2);
        }
    }
    if let Some(edit) = editing_reasoning {
        rows += field_height(edit, width, column);
    }
    match edit.filter(|edit| !edit.reasoning) {
        Some(edit) => rows += field_height(edit, width, column),
        None if !blank(&message.content) => add((id, false), &message.content, column),
        None => {}
    }
    if swipe {
        rows += 1;
    }
    (rows + height, edit.is_none().then_some(Size { rows, bodies }))
}

struct Body {
    shape: Shape,
    height: usize,
    rendering: Option<Rendering>,
    rows: Option<Wrapped>,
    profile: Option<Arc<Profile>>,
}

#[derive(Default)]
struct Held {
    slots: [Option<Body>; 2],
    searched: Option<Box<Searched>>,
}

type Version = (u64, usize, bool, bool);

struct Searched {
    version: Version,
    folded: Folded,
}

enum Folded {
    Source(Box<str>),
    Lines(Box<str>, Box<[u32]>),
}

fn unmarked(text: &str) -> bool {
    !text.bytes().any(|byte| matches!(byte, b'*' | b'_' | b'`' | b'[' | b']' | b'<' | b'&' | b'\\' | b'~' | b'|'))
}

fn stripped(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn folded_lines(rendering: &Rendering) -> (String, Vec<u32>) {
    let mut text = String::new();
    let mut starts = Vec::new();
    for line in rendering.lines() {
        if !starts.is_empty() {
            text.push('\n');
        }
        starts.push(text.len() as u32);
        for span in &line.spans {
            fold_into(&mut text, &span.content);
        }
    }
    (text, starts)
}

fn lines_holding(text: &str, starts: &[u32], needle: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    let mut at = 0;
    while let Some(offset) = text[at..].find(needle) {
        let start = at + offset;
        let line = starts.partition_point(|&each| each as usize <= start) - 1;
        let end = starts.get(line + 1).map_or(text.len(), |&next| next as usize - 1);
        if start + needle.len() <= end {
            lines.push(line);
            at = (end + 1).min(text.len());
        } else {
            at = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    lines
}

impl Held {
    fn search(&mut self, said: &Said, version: Version, flags: Flags, (needle, bare): (&str, &str)) -> Vec<usize> {
        if said.streaming {
            let (text, starts) = self.fold_lines(said, flags);
            return lines_holding(&text, &starts, needle);
        }
        let kept = self.searched.as_deref().filter(|searched| searched.version == version);
        match kept.map(|searched| &searched.folded) {
            Some(Folded::Lines(text, starts)) => return lines_holding(text, starts, needle),
            Some(Folded::Source(source)) if !source.contains(bare) => return Vec::new(),
            Some(Folded::Source(_)) => {}
            None if unmarked(said.text) => {
                let source = stripped(&folded(said.text));
                if !source.contains(bare) {
                    self.searched = Some(Box::new(Searched { version, folded: Folded::Source(source.into()) }));
                    return Vec::new();
                }
            }
            None => {}
        }
        let (text, starts) = self.fold_lines(said, flags);
        let lines = lines_holding(&text, &starts, needle);
        self.searched = Some(Box::new(Searched { version, folded: Folded::Lines(text.into(), starts.into()) }));
        lines
    }

    fn fold_lines(&mut self, said: &Said, flags: Flags) -> (String, Vec<u32>) {
        if let Some(Body { rendering: rendering @ Some(_), rows, .. }) = &mut self.slots[0] {
            return folded_lines(rendered(rendering, rows, said, flags));
        }
        let flags = Flags { code: false, ..flags };
        let mut rendering = Rendering::new(flags, said.base);
        rendering.update(said.text, said.base, flags, said.streaming);
        folded_lines(&rendering)
    }
}

#[derive(Debug)]
struct Profile {
    revision: u64,
    bytes: usize,
    lines: usize,
    long: Vec<u32>,
}

impl Profile {
    fn new(revision: u64, text: &str) -> Profile {
        #[cfg(test)]
        ESTIMATED_BODIES.with(|count| count.set(count.get() + 1));
        let mut lines = 0;
        let mut long = Vec::new();
        for line in text.split('\n') {
            lines += 1;
            let chars = line.chars().count();
            if chars > 1 {
                long.push(chars as u32);
            }
        }
        long.sort_unstable_by(|a, b| b.cmp(a));
        Profile { revision, bytes: text.len(), lines, long }
    }

    fn fits(&self, revision: u64, text: &str) -> bool {
        self.revision == revision && self.bytes == text.len()
    }

    fn estimate(&self, columns: usize) -> usize {
        let columns = columns.max(1);
        let wrapped = self.long.iter().map(|&chars| chars as usize).take_while(|&chars| chars > columns);
        self.lines + wrapped.map(|chars| chars.div_ceil(columns) - 1).sum::<usize>()
    }
}

type Which<'a> = (Option<&'a str>, bool);

fn rendered<'a>(
    rendering: &'a mut Option<Rendering>,
    wrapped: &mut Option<Wrapped>,
    said: &Said,
    flags: Flags,
) -> &'a Rendering {
    let rendering = rendering.get_or_insert_with(|| Rendering::new(flags, said.base));
    if let Some(change) = rendering.update(said.text, said.base, flags, said.streaming)
        && let Some(wrapped) = wrapped
    {
        wrapped.stale(change);
    }
    rendering
}

fn same(old: &TurnView, new: &TurnView) -> bool {
    (old.enabled, old.active_message, old.message_count) == (new.enabled, new.active_message, new.message_count)
        && old.message == new.message
}

fn alike(old: &TurnView, copy: &mut TurnView) -> bool {
    let name =
        |turn: &mut TurnView, id: String| turn.message.as_mut().map(|message| std::mem::replace(&mut message.id, id));
    let original = old.message.as_ref().map_or_else(String::new, |message| message.id.clone());
    let id = name(copy, original);
    let alike = same(old, copy);
    if let Some(id) = id {
        name(copy, id);
    }
    alike
}

fn field_height(edit: &Edit, width: usize, column: usize) -> usize {
    edit.editor.layout(width.saturating_sub(edit.indent(column)).max(1)).len() + 1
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
    pub fn indent(&self, column: usize) -> usize {
        column + if self.reasoning { 2 } else { 0 }
    }
}

pub struct Chat {
    pub id: String,
    pub view: ChatView,
    pub character: String,
    pub mark: Option<usize>,
    pub anchor: Option<usize>,
    pub inspector: bool,
    pub open: Option<bool>,
    pub edit: Option<Edit>,
    pub pending: Option<(u64, Branching)>,
    pub notes: Vec<Note>,
    pub refresh_failed: Option<String>,
    pub status: Status,
    pub live: Option<Live>,
    pub failed: Option<(String, Failure)>,
    misnumbered: bool,
    bodies: RefCell<HashMap<String, Held>>,
    preview: RefCell<[Option<Body>; 2]>,
    revisions: HashMap<String, u64>,
    revised: u64,
    reshaped: u64,
    changes: Vec<(u64, Change)>,
    applied: Cell<u64>,
    numbered: usize,
    places: HashMap<String, usize>,
    base: usize,
    sent: VecDeque<(u64, Option<String>)>,
    prepared: RefCell<Vec<(u64, Sizing, Vec<Height>)>>,
    pub tree: Option<Kept>,
}

fn blank(text: &str) -> bool {
    text.trim().is_empty()
}

fn numbered<'a>(turns: impl IntoIterator<Item = &'a TurnView>) -> usize {
    turns.into_iter().filter(|turn| turn.message.is_some()).count()
}

impl Chat {
    pub fn open(runtime: &Runtime, id: String) -> runtime::Result<Chat> {
        let view = runtime.chat_view(&id)?;
        Chat::viewed(runtime, id, view)
    }

    pub fn viewed(runtime: &Runtime, id: String, view: ChatView) -> runtime::Result<Chat> {
        let mut chat = Chat {
            id,
            misnumbered: false,
            view,
            character: String::new(),
            mark: None,
            anchor: None,
            inspector: false,
            open: None,
            edit: None,
            pending: None,
            notes: Vec::new(),
            refresh_failed: None,
            status: Status::default(),
            live: None,
            failed: None,
            bodies: RefCell::default(),
            preview: RefCell::default(),
            revisions: HashMap::new(),
            revised: 0,
            reshaped: 0,
            changes: Vec::new(),
            applied: Cell::new(0),
            numbered: 0,
            places: HashMap::new(),
            base: ORIGIN,
            sent: VecDeque::new(),
            prepared: RefCell::default(),
            tree: None,
        };
        chat.reindex();
        chat.refresh(runtime)?;
        Ok(chat)
    }

    pub fn refresh(&mut self, runtime: &Runtime) -> runtime::Result<()> {
        #[cfg(test)]
        super::app::REFRESHED_CHATS.with(|count| count.set(count.get() + 1));
        let status = runtime.chat_status(&self.id)?;
        self.status = Status {
            participants: format!("{} / {}", status.persona, status.character),
            provider: status.provider.map(|key| key.name().to_owned()),
            model: status.model,
            usage: runtime.context_usage(&self.id).ok(),
        };
        self.character = status.character;
        self.view.can_continue = status.can_continue;
        Ok(())
    }

    pub fn name(&self) -> &str {
        self.view.name.as_deref().unwrap_or(&self.status.participants)
    }

    pub fn sync(&mut self, runtime: &Runtime, look: &Look) -> Option<Batch> {
        let top = match self.sent.back() {
            Some((_, top)) => top.clone(),
            None => self.turns().front().map(|turn| turn.id.clone()),
        };
        let loaded = runtime.load_view(&self.id, top.as_deref())?;
        if loaded.turns.is_empty() && self.sent.is_empty() {
            self.loaded(loaded.loading);
            return None;
        }
        let job = JOBS.fetch_add(1, Ordering::Relaxed);
        self.sent.push_back((job, loaded.turns.first().map(|turn| turn.id.clone()).or(top)));
        Some(Batch {
            chat: self.id.clone(),
            job,
            turns: loaded.turns,
            loading: loaded.loading,
            sizing: Sizing::new(look, self.column(look.ui), self.open),
            laid: Vec::new(),
            bodies: Vec::new(),
        })
    }

    pub fn merge(&mut self, batch: Batch) -> bool {
        if self.sent.front().is_none_or(|&(job, _)| job != batch.job) {
            return false;
        }
        self.sent.pop_front();
        let Batch { turns, loading, sizing, laid, bodies, .. } = batch;
        let room = turns.len() + if let Some(Loading::Path(read, total)) = loading { total - read } else { 0 };
        self.view.turns.reserve(room);
        self.places.reserve(room);
        let shape = sizing.shape;
        let held = self.bodies.get_mut();
        held.reserve(room);
        for (said, reasoning, height, profile) in bodies {
            let slot = &mut held.entry(said).or_default().slots[usize::from(reasoning)];
            if slot.is_none() {
                *slot = Some(Body { shape, height, rendering: None, rows: None, profile: Some(profile) });
            }
        }
        if !turns.is_empty() {
            let prepared = (laid.len() == turns.len()).then_some((sizing, laid));
            self.raise(turns, prepared);
        }
        self.loaded(loading);
        true
    }

    fn loaded(&mut self, loading: Option<Loading>) {
        self.view.loading = loading;
        let path = !matches!(loading, Some(Loading::Path(..)));
        if path && (self.view.above > 0 || self.misnumbered) {
            (self.view.above, self.misnumbered) = (0, false);
            self.reshape();
        }
    }

    fn raise(&mut self, turns: Vec<TurnView>, prepared: Option<(Sizing, Vec<Height>)>) {
        let count = turns.len();
        let numbered = numbered(&turns);
        self.misnumbered |= numbered > self.view.above;
        self.view.above = self.view.above.saturating_sub(numbered);
        self.numbered += numbered;
        let empty = self.view.turns.is_empty();
        self.base -= count;
        for (at, turn) in turns.into_iter().enumerate().rev() {
            self.places.insert(turn.id.clone(), self.base + at);
            self.view.turns.push_front(turn);
        }
        self.mark = self.mark.map(|mark| mark + count);
        self.anchor = self.anchor.map(|anchor| anchor + count);
        for note in &mut self.notes {
            note.after += count;
        }
        for (_, change) in &mut self.changes {
            match change {
                Change::Turn(at) | Change::Tail(at) => *at += count,
                Change::Splice(splice) => splice.from += count,
                Change::Raise(_) | Change::Open => {}
            }
        }
        if empty {
            self.reshape();
        } else {
            self.change(Change::Raise(count));
            if let Some((sizing, laid)) = prepared {
                self.prepared.get_mut().push((self.revised, sizing, laid));
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.live.is_some() || self.pending.is_some() || self.partial()
    }

    pub fn partial(&self) -> bool {
        matches!(self.view.loading, Some(Loading::Path(..))) || self.failed.is_some()
    }

    pub fn loading(&self) -> bool {
        self.view.loading.is_some() || self.failed.is_some()
    }

    pub fn failure_notice(&self) -> Option<String> {
        let (notice, _) = self.failed.as_ref()?;
        let waiting = match (self.live.is_some(), self.edit.is_some()) {
            (true, false) => " The chat will close when the reply finishes.",
            (false, true) => " The chat will close when you save or cancel the edit.",
            (true, true) => " The chat will close when the reply finishes and you save or cancel the edit.",
            (false, false) => "",
        };
        Some(format!("{notice}{waiting}"))
    }

    pub fn reproject(&mut self, runtime: &Runtime) -> runtime::Result<()> {
        let ChatView { name, temporary, can_continue, turns: mut fresh, above, loading } =
            runtime.chat_view(&self.id)?;
        let old = &self.view.turns;
        let prefix = old.iter().zip(&fresh).take_while(|(old, new)| old.id == new.id).count();
        let pairs = old.range(prefix..).rev().zip(fresh.range(prefix..).rev());
        let suffix = pairs.take_while(|(old, new)| old.id == new.id).count();
        let shifted = fresh.split_off(fresh.len() - suffix);
        let middle = fresh.split_off(prefix);
        let gone = old.len() - suffix - prefix;
        let changed: Vec<String> = {
            let was: HashMap<&str, &TurnView> =
                old.range(prefix..prefix + gone).map(|turn| (turn.id.as_str(), turn)).collect();
            (middle.iter())
                .filter(|turn| was.get(turn.id.as_str()).is_none_or(|old| !same(old, turn)))
                .map(|turn| turn.id.clone())
                .collect()
        };
        let count = middle.len();
        let removed = self.splice(prefix, gone, middle.into());
        self.forget(removed, prefix..prefix + count);
        for id in &changed {
            self.revise(id);
        }
        for turn in fresh.into_iter().chain(shifted) {
            if !same(&self.view.turns[turn.index], &turn) {
                self.put_in_place(turn);
            }
        }
        (self.view.name, self.view.temporary, self.view.can_continue, self.view.loading) =
            (name, temporary, can_continue, loading);
        if self.view.above != above {
            self.view.above = above;
            self.reshape();
        }
        self.bound_notes();
        Ok(())
    }

    fn revise(&mut self, turn: &str) {
        self.revised += 1;
        self.revisions.insert(turn.to_owned(), self.revised);
    }

    fn splice(&mut self, from: usize, gone: usize, laid: Vec<TurnView>) -> Vec<TurnView> {
        let (before, count) = (self.view.turns.len(), laid.len());
        let removed = replace_range(&mut self.view.turns, from..from + gone, laid);
        self.numbered = self.numbered + numbered(self.view.turns.range(from..from + count)) - numbered(&removed);
        for turn in &removed {
            self.places.remove(&turn.id);
        }
        let end = if count == gone { from + count } else { self.view.turns.len() };
        let (turns, places) = (&self.view.turns, &mut self.places);
        for (at, turn) in (from..end).zip(turns.range(from..end)) {
            #[cfg(test)]
            RENUMBERED_TURNS.with(|count| count.set(count.get() + 1));
            match places.get_mut(&turn.id) {
                Some(place) => *place = self.base + at,
                None => drop(places.insert(turn.id.clone(), self.base + at)),
            }
        }
        let spliced = match from.checked_sub(1).filter(|_| from + gone == before) {
            Some(above) => Splice { from: above, gone: gone + 1, laid: count + 1 },
            None => Splice { from, gone, laid: count },
        };
        self.spliced(spliced);
        removed
    }

    fn forget(&mut self, removed: Vec<TurnView>, kept: Range<usize>) {
        let shown = || self.view.turns.range(kept.clone());
        let turns: HashSet<&str> = shown().map(|turn| turn.id.as_str()).collect();
        let said: HashSet<&str> = shown().filter_map(|turn| Some(turn.message.as_ref()?.id.as_str())).collect();
        let bodies = self.bodies.get_mut();
        for turn in removed {
            if !turns.contains(turn.id.as_str()) {
                self.revisions.remove(&turn.id);
            }
            if let Some(message) = turn.message.filter(|message| !said.contains(message.id.as_str())) {
                bodies.remove(&message.id);
            }
        }
    }

    pub fn place(&self, id: &str) -> Option<usize> {
        self.places.get(id).map(|at| at - self.base)
    }

    fn find(&self, id: &str) -> Option<&TurnView> {
        self.turns().get(self.place(id)?)
    }

    pub fn turns(&self) -> &VecDeque<TurnView> {
        &self.view.turns
    }

    pub fn block_at(&self, blocks: &Blocks, turn: usize) -> Option<usize> {
        blocks.turn(self.base + turn)
    }

    pub fn turn_at(&self, block: &Block) -> usize {
        block.at - self.base
    }

    pub fn note(&mut self, report: Report) {
        let turns = self.turns();
        let after = match self.live.as_ref().map(|live| &live.generate) {
            Some(Generate::Send(_) | Generate::Sysgen(_)) => turns.len() + 1,
            Some(Generate::Swipe(id) | Generate::Continue(id)) => self.place(id).map_or(turns.len(), |at| at + 1),
            None => turns.len(),
        };
        self.note_at(after, report);
    }

    pub(super) fn note_at(&mut self, after: usize, report: Report) {
        self.notes.push(Note { after, report });
        self.change(Change::Tail(after));
    }

    pub fn bound_notes(&mut self) {
        let bound = self.bound();
        let mut moved = false;
        for note in self.notes.iter_mut().filter(|note| note.after > bound) {
            (note.after, moved) = (bound, true);
        }
        if moved {
            self.change(Change::Tail(bound));
        }
    }

    fn bound(&self) -> usize {
        self.turns().len() + usize::from(self.sending())
    }

    fn sending(&self) -> bool {
        self.live.as_ref().is_some_and(|live| matches!(live.generate, Generate::Send(_) | Generate::Sysgen(_)))
    }

    pub fn put(&mut self, turn: TurnView) -> HashMap<String, String> {
        if let Some(was) = turn.was.clone().filter(|was| *was != turn.id && self.place(was).is_some()) {
            return self.put_copy(&was, turn);
        }
        self.put_view(turn);
        HashMap::new()
    }

    fn put_copy(&mut self, was: &str, copy: TurnView) -> HashMap<String, String> {
        let at = self.place(was).expect("the replaced turn is shown");
        let id = copy.id.clone();
        let mut renamed = HashMap::from([(was.to_owned(), id.clone())]);
        let shown = &mut self.view.turns[at];
        shown.id.clone_from(&id);
        if let (Some(said), Some(message)) = (&mut shown.message, &copy.message)
            && shown.active_message == copy.active_message
        {
            renamed.insert(said.id.clone(), message.id.clone());
            if let Some(body) = self.bodies.get_mut().remove(&said.id) {
                self.bodies.get_mut().insert(message.id.clone(), body);
            }
            said.id.clone_from(&message.id);
        }
        if let Some(revision) = self.revisions.remove(was) {
            self.revisions.insert(id.clone(), revision);
        }
        if let Some(edit) = self.edit.as_mut().filter(|edit| edit.turn == was) {
            edit.turn.clone_from(&id);
            if let Some(message) = renamed.get(&edit.message) {
                edit.message.clone_from(message);
            }
        }
        if let Some(live) = &mut self.live
            && let Generate::Swipe(turn) | Generate::Continue(turn) = &mut live.generate
            && turn == was
        {
            turn.clone_from(&id);
        }
        self.places.remove(was);
        self.places.insert(id, self.base + at);
        self.put_in_place(TurnView { index: at, was: None, ..copy });
        renamed
    }

    fn put_view(&mut self, turn: TurnView) {
        let at = turn.index;
        match self.place(&turn.id) {
            Some(was) if was == at => self.put_in_place(turn),
            None if at == self.turns().len() => self.append(turn),
            was => {
                let old = was.and_then(|was| self.splice(was, 1, Vec::new()).pop());
                if old.as_ref().is_none_or(|old| !same(old, &turn)) {
                    self.revise(&turn.id);
                }
                let said = |turn: &TurnView| turn.message.as_ref().map(|message| message.id.clone());
                if let Some(was) = old.as_ref().and_then(said).filter(|was| said(&turn).as_ref() != Some(was)) {
                    self.bodies.get_mut().remove(&was);
                }
                self.splice(at.min(self.view.turns.len()), 0, vec![turn]);
            }
        }
    }

    fn put_in_place(&mut self, turn: TurnView) {
        let at = turn.index;
        let old = std::mem::replace(&mut self.view.turns[at], turn);
        let new = &self.view.turns[at];
        let (was, now) = (old.message.as_ref().map(|m| m.id.clone()), new.message.as_ref().map(|m| m.id.clone()));
        if !same(&old, new) {
            self.revise(&old.id);
        }
        if let Some(was) = was.as_ref().filter(|&was| now.as_ref() != Some(was)) {
            self.bodies.get_mut().remove(was);
        }
        if was.is_some() == now.is_some() {
            self.change(Change::Turn(at));
        } else {
            self.numbered = self.numbered + usize::from(now.is_some()) - usize::from(was.is_some());
            self.change(Change::Tail(at));
        }
    }

    fn append(&mut self, turn: TurnView) {
        let at = turn.index;
        let id = turn.id.clone();
        self.numbered += usize::from(turn.message.is_some());
        self.places.insert(id.clone(), self.base + at);
        self.view.turns.push_back(turn);
        self.revise(&id);
        self.change(Change::Tail(at.saturating_sub(1)));
    }

    fn change(&mut self, change: Change) {
        let applied = self.changes.partition_point(|&(revision, _)| revision <= self.applied.get());
        self.changes.drain(..applied);
        self.revised += 1;
        self.changes.push((self.revised, change));
        if self.changes.len() > CHANGES {
            self.reshape();
        }
    }

    fn spliced(&mut self, splice: Splice) {
        let applied = self.changes.partition_point(|&(revision, _)| revision <= self.applied.get());
        self.changes.drain(..applied);
        let mut merged = splice;
        self.changes.retain_mut(|(_, change)| {
            match change {
                Change::Splice(earlier) => {
                    merged = earlier.then(merged);
                    return false;
                }
                Change::Turn(at) => match splice.moved(*at) {
                    Some(moved) => *at = moved,
                    None => return false,
                },
                Change::Tail(at) => *at = splice.moved(*at).unwrap_or(splice.from),
                Change::Raise(_) | Change::Open => {}
            }
            true
        });
        self.change(Change::Splice(merged));
    }

    fn reshape(&mut self) {
        self.revised += 1;
        self.reshaped = self.revised;
        self.changes.clear();
    }

    pub fn replace(&mut self, turn: TurnView) {
        if self.place(&turn.id).is_some() {
            self.put(turn);
        }
    }

    pub fn remove(&mut self, id: &str) {
        if let Some(at) = self.place(id) {
            let removed = self.splice(at, 1, Vec::new());
            self.forget(removed, 0..0);
        }
        if self.edit.as_ref().is_some_and(|edit| edit.turn == id) {
            self.edit = None;
        }
    }

    pub fn branched(&mut self, branch: BranchView) -> HashMap<String, String> {
        let id = |at: Option<usize>| at.and_then(|at| self.turns().get(at)).map(|turn| turn.id.clone());
        let (first, anchor, mark) = (self.selection().map(|(first, _)| first), id(self.anchor), id(self.marked()));
        let (from, before) = (branch.from.min(self.view.turns.len()), self.view.turns.len());
        if self.edit.as_ref().is_some_and(|edit| self.place(&edit.turn).is_some_and(|at| at >= from)) {
            self.edit = None;
        }
        let mut copies = branch.copies;
        let pairs = copies.iter().rev().zip(self.view.turns.range(from..).rev());
        let suffix = pairs.take_while(|((original, copy), old)| copy.id == *original && old.id == *original).count();
        let shifted = copies.split_off(copies.len() - suffix);
        let gone = before - suffix - from;
        let found: Vec<(Option<String>, bool)> = {
            let olds: HashMap<&str, &TurnView> =
                self.view.turns.range(from..from + gone).map(|turn| (turn.id.as_str(), turn)).collect();
            (copies.iter_mut())
                .map(|(original, copy)| {
                    let old = olds.get(original.as_str());
                    let said = old.and_then(|old| Some(old.message.as_ref()?.id.clone()));
                    (said, old.is_some_and(|old| alike(old, copy)))
                })
                .collect()
        };
        let mut renamed = HashMap::new();
        for ((original, copy), (said, alike)) in copies.iter().zip(found) {
            let body = said.as_ref().and_then(|said| self.bodies.get_mut().remove(said));
            let revision = self.revisions.remove(original);
            if alike {
                if let (Some(said), Some(message)) = (said, &copy.message)
                    && said != message.id
                {
                    renamed.insert(said, message.id.clone());
                }
                if let (Some(body), Some(message)) = (body, &copy.message) {
                    self.bodies.get_mut().insert(message.id.clone(), body);
                }
                if let Some(revision) = revision {
                    self.revisions.insert(copy.id.clone(), revision);
                }
            } else {
                self.revise(&copy.id);
            }
            if *original != copy.id {
                renamed.insert(original.clone(), copy.id.clone());
            }
        }
        let count = copies.len();
        let removed = self.splice(from, gone, copies.into_iter().map(|(_, copy)| copy).collect());
        self.forget(removed, from..from + count);
        for (_, turn) in shifted {
            if !same(&self.view.turns[turn.index], &turn) {
                self.put_in_place(turn);
            }
        }
        let place = |id: String| self.place(renamed.get(&id).unwrap_or(&id));
        match (anchor.map(place), mark.map(place)) {
            (anchor @ (Some(Some(_)) | None), Some(Some(at))) => {
                (self.anchor, self.mark) = (anchor.flatten(), Some(at))
            }
            (_, Some(None)) | (Some(None), _) => (self.anchor, self.mark) = (None, first),
            _ => {}
        }
        renamed
    }

    fn reindex(&mut self) {
        (self.numbered, self.base) = (0, ORIGIN);
        self.places.clear();
        for (at, turn) in self.view.turns.iter().enumerate() {
            #[cfg(test)]
            RENUMBERED_TURNS.with(|count| count.set(count.get() + 1));
            self.numbered += usize::from(turn.message.is_some());
            self.places.insert(turn.id.clone(), ORIGIN + at);
        }
        self.reshape();
    }

    pub fn revised(&self) -> u64 {
        self.revised
    }

    pub fn marked(&self) -> Option<usize> {
        let last = self.turns().len().checked_sub(1)?;
        self.mark.map(|mark| mark.min(last))
    }

    pub fn reset_mark(&mut self, focused: bool) {
        self.anchor = None;
        self.mark = self.turns().len().checked_sub(1).filter(|_| focused);
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let mark = self.marked()?;
        let anchor = self.anchor.map_or(mark, |anchor| anchor.min(self.turns().len() - 1));
        Some((anchor.min(mark), anchor.max(mark)))
    }

    pub fn selected(&self) -> Vec<String> {
        let Some((first, last)) = self.selection() else {
            return Vec::new();
        };
        self.turns().range(first..=last).map(|turn| turn.id.clone()).collect()
    }

    pub fn append_delta(
        &mut self,
        turn_id: &str,
        (content, reasoning): (&str, &str),
        (content_duration, reasoning_duration): (f64, f64),
        received: Option<Timestamp>,
    ) {
        let at = self.place(turn_id);
        let Some(message) = at.and_then(|at| self.view.turns[at].message.as_mut()) else {
            return;
        };
        Arc::make_mut(&mut message.content).push_str(content);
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
        self.change(Change::Open);
    }

    fn swipeable(&self) -> Option<&TurnView> {
        self.turns().back().filter(|turn| turn.message.as_ref().is_some_and(|m| m.role == Role::Assistant))
    }

    fn continuable(&self, turn: &TurnView) -> bool {
        self.view.can_continue
            && self.turns().back().is_some_and(|last| last.id == turn.id)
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

    fn find_all(&self, turns: &[String]) -> Vec<(usize, &TurnView)> {
        turns.iter().filter_map(|id| self.place(id).map(|at| (at, &self.turns()[at]))).collect()
    }

    pub fn actions(&self, turns: &[String]) -> Vec<MessageAction> {
        let found = self.find_all(turns);
        let (Some(&(first, turn)), Some(&(last, _))) = (found.first(), found.last()) else {
            return Vec::new();
        };
        let single = turn.message.as_ref().filter(|_| found.len() == 1);
        let itemized = single.is_some_and(|message| message.role == Role::Assistant || message.generated);
        let itemized = itemized && !self.loading();
        if self.busy() {
            return if itemized { vec![MessageAction::Itemization] } else { Vec::new() };
        }
        let enabled = found.iter().all(|(_, turn)| turn.enabled);
        let mut actions = vec![MessageAction::Toggle(enabled), MessageAction::Delete];
        if first > 0 {
            actions.push(MessageAction::MoveUp);
        }
        if last + 1 < self.turns().len() {
            actions.push(MessageAction::MoveDown);
        }
        let Some(message) = single else {
            return actions;
        };
        actions.push(MessageAction::Edit);
        if message.model.is_some() {
            actions.push(MessageAction::EditReasoning);
        }
        if itemized {
            actions.push(MessageAction::Itemization);
        }
        if self.swipeable().is_some_and(|tail| tail.id == turn.id) {
            if turn.message_count > 1 {
                actions.push(MessageAction::DeleteSwipe);
            }
            if self.continuable(turn) {
                actions.push(MessageAction::Continue);
            }
        }
        actions
    }

    pub fn act(&mut self, turns: &[String], action: MessageAction) -> Command {
        let found = self.find_all(turns);
        let Some(&(index, turn)) = found.first() else {
            return Command::None;
        };
        let id = turn.id.clone();
        let message = turn.message.as_ref().map(|message| message.id.clone());
        let ids: Vec<String> = found.iter().map(|(_, turn)| turn.id.clone()).collect();
        match action {
            MessageAction::Toggle(enabled) => Command::Do(Action::SetTurnsEnabled(ids, !enabled)),
            MessageAction::MoveUp => Command::Do(Action::MoveTurns(ids, index.saturating_sub(1))),
            MessageAction::MoveDown => Command::Do(Action::MoveTurns(ids, index + 1)),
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
            MessageAction::Continue => self.generate(Generate::Continue(id)),
            MessageAction::Delete | MessageAction::DeleteSwipe => Command::None,
        }
    }

    pub fn deletion(&self, turns: &[String], action: MessageAction) -> Option<Action> {
        match (&self.find_all(turns)[..], action) {
            ([(_, turn)], MessageAction::DeleteSwipe) => {
                (turn.message.as_ref()).map(|message| Action::DeleteMessage(turn.id.clone(), message.id.clone()))
            }
            (found @ [_, ..], MessageAction::Delete) => {
                Some(Action::DeleteTurns(found.iter().map(|(_, turn)| turn.id.clone()).collect()))
            }
            _ => None,
        }
    }

    fn start_edit(&mut self, turn_id: &str, reasoning: bool) {
        let Some(message) = self.find(turn_id).and_then(|turn| turn.message.as_ref()) else {
            return;
        };
        let text = if reasoning {
            message.model.as_ref().map_or_else(String::new, |model| model.reasoning.clone())
        } else {
            message.content.to_string()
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
                let (turn, message) = (edit.turn.clone(), edit.message.clone());
                Some(Command::Do(if edit.reasoning {
                    Action::EditReasoning(turn, message, text)
                } else {
                    Action::EditMessage(turn, message, text)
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

    pub fn composer_key(&self, key: KeyEvent, text: &str) -> Option<Command> {
        let live = self.busy();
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

    fn swiping(&self, turn: &str) -> Option<&Live> {
        self.live.as_ref().filter(|live| matches!(&live.generate, Generate::Swipe(id) if id == turn))
    }

    fn streams(&self, turn: &str) -> bool {
        self.live.as_ref().is_some_and(|live| match &live.generate {
            Generate::Swipe(id) | Generate::Continue(id) => id == turn,
            Generate::Send(_) | Generate::Sysgen(_) => false,
        })
    }

    fn sent_reasoning(&self) -> Option<usize> {
        let live = self.live.as_ref();
        let sending = live.filter(|live| self.sending() && live.turn.is_some());
        sending.filter(|live| !live.reasoning.is_empty()).map(|_| self.turns().len())
    }

    fn reasoned(&self, at: usize) -> bool {
        let turn = &self.turns()[at];
        match self.swiping(&turn.id) {
            Some(live) => !live.reasoning.is_empty(),
            None => (turn.message.as_ref())
                .and_then(|message| message.model.as_ref())
                .is_some_and(|model| !model.reasoning.is_empty()),
        }
    }

    fn last_reasoning(&self) -> Option<usize> {
        self.sent_reasoning().or_else(|| (0..self.turns().len()).rev().find(|&at| self.reasoned(at)))
    }

    fn relast(
        &self,
        (old, lost): (Option<usize>, Option<usize>),
        touched: &[usize],
        fresh: &[Range<usize>],
    ) -> Option<usize> {
        if let Some(at) = self.sent_reasoning() {
            return Some(at);
        }
        let within = |at: usize| fresh.iter().find(|range| range.contains(&at)).map(|range| range.start);
        let found = (fresh.iter()).filter_map(|range| range.clone().rev().find(|&at| self.reasoned(at))).max();
        let found = found.max(touched.iter().copied().filter(|&at| within(at).is_none() && self.reasoned(at)).max());
        let lost = lost.or_else(|| within(old?));
        match (old, lost) {
            (_, Some(start)) if found.is_some_and(|found| found >= start) => found,
            (_, Some(_)) => self.last_reasoning(),
            (None, None) => found,
            (Some(at), None) if at >= self.turns().len() => self.last_reasoning(),
            (Some(at), None) if self.reasoned(at) => found.max(Some(at)),
            (Some(at), None) if found.is_some_and(|found| found > at) => found,
            (Some(_), None) => self.last_reasoning(),
        }
    }

    pub fn stamp(&self, ui: &Ui) -> Option<Stamp> {
        if self.live.as_ref().is_some_and(|live| matches!(live.generate, Generate::Continue(_))) {
            return None;
        }
        let (chat, flags) = (self.id.clone(), Flags::new(ui));
        Some(Stamp { chat, revised: self.revised, flags, live: self.streamed(), edit: self.edited() })
    }

    pub fn found(&self, query: &str, ui: &Ui) -> Vec<Match> {
        let needle = folded(query);
        if needle.is_empty() {
            return Vec::new();
        }
        let bare = stripped(&needle);
        let flags = Flags::new(ui);
        let mut bodies = self.bodies.borrow_mut();
        let mut found = Vec::new();
        for turn in self.turns() {
            #[cfg(test)]
            SEARCHED_TURNS.with(|count| count.set(count.get() + 1));
            let Some(message) = &turn.message else {
                continue;
            };
            let edited = self.edit.as_ref().is_some_and(|edit| edit.turn == turn.id && !edit.reasoning);
            if edited || self.swiping(&turn.id).is_some() || blank(&message.content) {
                continue;
            }
            let streaming = self.streams(&turn.id);
            let said =
                Said { which: (Some(&message.id), false), text: &message.content, streaming, base: Style::new() };
            let revision = self.revisions.get(&turn.id).copied().unwrap_or(0);
            let version = (revision, said.text.len(), flags.markdown, flags.dialogue);
            if !bodies.contains_key(&message.id) {
                bodies.insert(message.id.clone(), Held::default());
            }
            let held = bodies.get_mut(&message.id).expect("the entry was just made");
            for line in held.search(&said, version, flags, (&needle, &bare)) {
                found.push((turn.id.clone(), message.id.clone(), line));
            }
        }
        found
    }

    fn basis(&self, look: &Look) -> Basis {
        Basis {
            reshaped: self.reshaped,
            width: look.width,
            page: look.page,
            ui: look.ui.clone(),
            column: self.column(look.ui),
        }
    }

    fn streamed(&self) -> Streamed {
        self.live.as_ref().map(|live| {
            let generate = match &live.generate {
                Generate::Send(_) => Generate::Send(String::new()),
                Generate::Sysgen(_) => Generate::Sysgen(String::new()),
                streamed => streamed.clone(),
            };
            (generate, live.turn.is_some(), live.reasoning.is_empty())
        })
    }

    fn edited(&self) -> Edited {
        self.edit.as_ref().map(|edit| (edit.turn.clone(), edit.reasoning))
    }

    fn remeasured(&self, key: &Key) -> bool {
        match key {
            Key::Live => true,
            Key::Turn(id) => self.streams(id) || self.edit.as_ref().is_some_and(|edit| edit.turn == *id),
            Key::Note(_) | Key::Empty => false,
        }
    }

    pub fn arrange(&self, blocks: &mut Blocks, look: &Look) -> Option<Blocks> {
        self.raise_blocks(blocks, look);
        let basis = self.basis(look);
        let column = self.column(look.ui);
        if blocks.basis.as_ref() != Some(&basis) {
            if !blocks.basis.as_ref().is_some_and(|old| old.resized(&basis)) {
                let blocks = self.blocks(look);
                self.applied.set(blocks.revised);
                return Some(blocks);
            }
            self.rescale(blocks, look, column);
            blocks.basis = Some(basis);
        }
        self.amend(blocks, look);
        for n in 0..blocks.remeasured.len() {
            let at = blocks.remeasured[n];
            let (height, _) = self.height(&blocks.list[at], look, column);
            blocks.measure(at, height);
        }
        blocks.settle();
        None
    }

    fn raise_blocks(&self, blocks: &mut Blocks, look: &Look) {
        let mut prepared = std::mem::take(&mut *self.prepared.borrow_mut());
        let raises: Vec<(u64, usize)> = (self.changes.iter())
            .filter_map(|&(revision, change)| match change {
                Change::Raise(count) if revision > blocks.revised => Some((revision, count)),
                _ => None,
            })
            .collect();
        let count = raises.iter().map(|&(_, count)| count).sum();
        if count == 0 || blocks.basis.is_none() {
            return;
        }
        let column = self.column(look.ui);
        let sizing = Sizing::new(look, column, self.open);
        let mut heights = Vec::with_capacity(count);
        for &(revision, raised) in raises.iter().rev() {
            match prepared.iter().position(|(at, kept, _)| *at == revision && *kept == sizing) {
                Some(found) => heights.extend(prepared.swap_remove(found).2.into_iter().map(Some)),
                None => heights.resize_with(heights.len() + raised, || None),
            }
        }
        let last = blocks.last.map(|at| at + count).or_else(|| (0..count).rev().find(|&at| self.reasoned(at)));
        let mut number = self.view.above;
        let laid = (self.turns().range(..count).zip(heights).enumerate())
            .map(|(at, (turn, height))| {
                number += usize::from(turn.message.is_some());
                let block =
                    Block { key: Key::Turn(turn.id.clone()), at: self.base + at, number, last: last == Some(at) };
                match height.filter(|_| !block.last && !self.remeasured(&block.key)) {
                    Some(height) => (block, height, false),
                    None => self.laid(block, look, column),
                }
            })
            .collect();
        let room = if let Some(Loading::Path(read, total)) = self.view.loading { total - read } else { 0 };
        blocks.raise(laid, last, room);
    }

    fn rescale(&self, blocks: &mut Blocks, look: &Look, column: usize) {
        for at in 0..blocks.len() {
            let height = match &blocks.sizes[at] {
                Some(size) => size.height(look.width),
                None if blocks.remeasured.contains(&at) => continue,
                None => self.height(&blocks.list[at], look, column).0,
            };
            blocks.measure(at, height);
        }
    }

    fn amend(&self, blocks: &mut Blocks, look: &Look) {
        let (live, edit) = (self.streamed(), self.edited());
        if blocks.revised == self.revised && blocks.live == live && blocks.edit == edit {
            return;
        }
        let len = self.turns().len();
        let mut touched = Vec::new();
        let mut tail: Option<usize> = None;
        let (mut splice, mut open) = (None, false);
        let mut cut = |at: usize| tail = Some(tail.map_or(at, |from| from.min(at)));
        for &(revision, change) in &self.changes {
            match change {
                _ if revision <= blocks.revised => {}
                Change::Turn(at) => touched.push(at),
                Change::Tail(at) => cut(at),
                Change::Raise(_) => {}
                Change::Splice(found) => splice = Some(found),
                Change::Open => open = true,
            }
        }
        if blocks.live != live {
            for (generate, _, _) in [&blocks.live, &live].into_iter().flatten() {
                cut(match generate {
                    Generate::Send(_) | Generate::Sysgen(_) => len,
                    Generate::Swipe(id) | Generate::Continue(id) => self.place(id).unwrap_or(len),
                });
            }
            if live.is_none() {
                *self.preview.borrow_mut() = Default::default();
            }
        }
        if blocks.edit != edit {
            for (id, _) in [&blocks.edit, &edit].into_iter().flatten() {
                touched.extend(self.place(id));
            }
        }
        let relaid = tail;
        let (mut was, mut lost) = (blocks.last, None);
        if let Some(splice) = splice {
            (was, lost) = match blocks.last.map(|at| splice.moved(at)) {
                Some(None) => (None, Some(splice.from)),
                moved => (moved.flatten(), None),
            };
        }
        let shifted = (splice.filter(|splice| relaid.is_none_or(|at| at > splice.from)))
            .and_then(|splice| Some((splice, self.shifts(blocks, splice)?)));
        let mut fresh = Vec::new();
        let lowest = match (splice, shifted) {
            (Some(splice), Some(_)) => {
                fresh.push(splice.from..splice.from + splice.laid);
                Some(len)
            }
            (Some(splice), None) => Some(splice.from),
            _ => None,
        };
        tail = tail.into_iter().chain(lowest).min();
        let from = tail.unwrap_or(len);
        fresh.push(from..len);
        let last = self.relast((was, lost), &touched, &fresh);
        if let Some(last) = last.filter(|_| open) {
            touched.extend((0..len.min(last + 1)).filter(|&at| self.reasoned(at)));
        }
        if last != was {
            touched.extend(was.into_iter().chain(last));
        }
        touched.sort_unstable();
        touched.dedup();
        blocks.last = last;
        let column = self.column(look.ui);
        if let Some((splice, start)) = shifted {
            self.shift(blocks, splice, start, look, column);
        }
        for at in touched.iter().copied().filter(|at| !fresh.iter().any(|range| range.contains(at))) {
            let (Some(place), Some(turn)) = (self.block_at(blocks, at), self.turns().get(at)) else {
                continue;
            };
            let number = blocks.list[place].number;
            let block = Block { key: Key::Turn(turn.id.clone()), at: self.base + at, number, last: last == Some(at) };
            self.lay(blocks, place, block, look, column);
        }
        if tail.is_some() {
            let bound = self.bound();
            let after = |i: usize| self.notes.get(i).map_or(0, |note| note.after.min(bound));
            let mut kept = blocks.len();
            while kept > 0
                && match &blocks.list[kept - 1] {
                    Block { key: Key::Turn(_), at, .. } => *at >= self.base + from,
                    Block { key: Key::Note(i), .. } => after(*i) >= from,
                    _ => true,
                }
            {
                kept -= 1;
            }
            let number = (blocks.list.range(..kept).rev())
                .find(|block| matches!(block.key, Key::Turn(_)))
                .map_or(self.view.above, |block| block.number);
            let removed = blocks.cut(kept);
            let reused = match splice.filter(|_| shifted.is_none()) {
                Some(splice) => {
                    let (start, end) = (splice.from + splice.laid, relaid.unwrap_or(usize::MAX));
                    let moved = |block: &Block| match block.key {
                        Key::Turn(_) => splice.moved(self.turn_at(block)).filter(|&at| at >= start && at < end),
                        _ => None,
                    };
                    (removed.into_iter())
                        .filter_map(|(block, height)| Some((moved(&block)?, block, height)))
                        .filter(|(at, ..)| touched.binary_search(at).is_err())
                        .collect()
                }
                None => Reused::new(),
            };
            self.fill(blocks, from, number, look, reused);
        }
        (blocks.revised, blocks.live, blocks.edit) = (self.revised, live, edit);
        self.applied.set(self.revised);
    }

    fn shifts(&self, blocks: &Blocks, splice: Splice) -> Option<usize> {
        let (len, bound) = (self.turns().len(), self.bound());
        if self.notes.iter().any(|note| (splice.from..len).contains(&note.after.min(bound))) {
            return None;
        }
        let before = len - splice.laid + splice.gone;
        let start = match splice.from.checked_sub(1) {
            Some(above) => self.block_at(blocks, above)? + 1,
            None => 0,
        };
        let end = start + before - splice.from;
        let turn = |index: usize, at: usize| {
            blocks.list.get(index).is_some_and(|block| matches!(block.key, Key::Turn(_)) && block.at == self.base + at)
        };
        (end == start || (turn(start, splice.from) && turn(end - 1, before - 1))).then_some(start)
    }

    fn shift(&self, blocks: &mut Blocks, splice: Splice, start: usize, look: &Look, column: usize) {
        let turns = self.turns();
        let before = turns.len() - splice.laid + splice.gone;
        let above = start.checked_sub(1).map(|at| &blocks.list[at]);
        let number =
            above.filter(|block| matches!(block.key, Key::Turn(_))).map_or(self.view.above, |block| block.number);
        let ended = splice.gone.checked_sub(1).map_or(number, |gone| blocks.list[start + gone].number);
        let (last, mut next) = (blocks.last, number);
        let laid = (splice.from..splice.from + splice.laid)
            .map(|at| {
                let turn = &turns[at];
                next += usize::from(turn.message.is_some());
                let block =
                    Block { key: Key::Turn(turn.id.clone()), at: self.base + at, number: next, last: last == Some(at) };
                self.laid(block, look, column)
            })
            .collect();
        blocks.replace(start..start + splice.gone, laid);
        let moved = start + splice.laid..start + splice.laid + before - splice.from - splice.gone;
        for block in blocks.list.range_mut(moved) {
            block.at = block.at - splice.gone + splice.laid;
            block.number = block.number - ended + next;
        }
    }

    pub fn blocks(&self, look: &Look) -> Blocks {
        if self.live.is_none() {
            *self.preview.borrow_mut() = Default::default();
        }
        self.prepared.borrow_mut().clear();
        let mut blocks = Blocks {
            basis: Some(self.basis(look)),
            revised: self.revised,
            last: self.last_reasoning(),
            live: self.streamed(),
            edit: self.edited(),
            ..Blocks::default()
        };
        self.fill(&mut blocks, 0, self.view.above, look, Reused::new());
        blocks
    }

    fn laid(&self, block: Block, look: &Look, column: usize) -> (Block, Height, bool) {
        #[cfg(test)]
        LAID_BLOCKS.with(|count| count.set(count.get() + 1));
        let height = self.height(&block, look, column);
        let remeasured = self.remeasured(&block.key);
        (block, height, remeasured)
    }

    fn lay(&self, blocks: &mut Blocks, at: usize, block: Block, look: &Look, column: usize) {
        let (block, height, remeasured) = self.laid(block, look, column);
        blocks.put(at, block, height, remeasured);
    }

    fn fill(&self, blocks: &mut Blocks, from: usize, mut number: usize, look: &Look, mut reused: Reused) {
        let turns = self.turns();
        let last = blocks.last;
        let bound = self.bound();
        let mut notes: Vec<(usize, usize)> = (self.notes.iter().enumerate())
            .map(|(i, note)| (note.after.min(bound), i))
            .filter(|&(after, _)| after >= from)
            .collect();
        notes.sort_unstable();
        let mut notes = notes.into_iter().peekable();
        let column = self.column(look.ui);
        let add = |blocks: &mut Blocks, block: Block| self.lay(blocks, blocks.len(), block, look, column);
        for at in from..=turns.len() {
            while let Some((_, i)) = notes.next_if(|&(after, _)| after == at) {
                add(blocks, Block { key: Key::Note(i), at: i, number: 0, last: false });
            }
            let Some(turn) = turns.get(at) else {
                break;
            };
            number += usize::from(turn.message.is_some());
            let last = last == Some(at);
            while reused.pop_front_if(|(was, ..)| *was < at).is_some() {}
            let kept = |(was, block, _): &mut (usize, Block, Height)| {
                *was == at && block.last == last && matches!(&block.key, Key::Turn(id) if *id == turn.id)
            };
            match reused.pop_front_if(kept) {
                Some((_, block, height)) => {
                    let block = Block { at: self.base + at, number, ..block };
                    let remeasured = self.remeasured(&block.key);
                    blocks.put(blocks.len(), block, height, remeasured);
                }
                None => add(blocks, Block { key: Key::Turn(turn.id.clone()), at: self.base + at, number, last }),
            }
        }
        if self.sending() {
            let at = turns.len();
            add(blocks, Block { key: Key::Live, at: self.base + at, number: number + 1, last: last == Some(at) });
            for (_, i) in notes {
                add(blocks, Block { key: Key::Note(i), at: i, number: 0, last: false });
            }
        }
        if turns.is_empty() && self.live.is_none() {
            add(blocks, Block { key: Key::Empty, at: 0, number: 0, last: false });
        }
    }

    pub fn column(&self, ui: &Ui) -> usize {
        if !ui.show_message_indices {
            return 0;
        }
        let highest = self.view.above + self.numbered + usize::from(self.sending());
        format!("#{highest} ").len()
    }

    fn index(&self, ui: &Ui, number: usize, column: usize) -> Option<Span<'static>> {
        let width = column.saturating_sub(1);
        ui.show_message_indices.then(|| Span::styled(format!("{:>width$} ", format!("#{number}")), fg(P.muted)))
    }

    fn height(&self, block: &Block, look: &Look, column: usize) -> Height {
        let fixed = |rows: usize| (rows, Some(Size { rows, bodies: Vec::new() }));
        match &block.key {
            Key::Turn(id) if !self.streams(id) => match self.block_turn(block) {
                Some(turn) => spaced(self.card_height(turn, block.last, look, column)),
                None => fixed(1),
            },
            Key::Empty => fixed(1),
            _ => {
                let rows = self.built(block, look, Rows { counted: Some(0), ..Rows::default() });
                (rows.rows.len() + rows.counted.unwrap_or(0), None)
            }
        }
    }

    pub fn message_id(&self, block: &Block) -> Option<&str> {
        Some(self.block_turn(block)?.message.as_ref()?.id.as_str())
    }

    pub fn rendered_line(&self, block: &Block, line: usize) -> Option<String> {
        let bodies = self.bodies.borrow();
        let rendering = bodies.get(self.message_id(block)?)?.slots[0].as_ref()?.rendering.as_ref()?;
        rendering.line(line).map(|line| line.text())
    }

    fn block_turn(&self, block: &Block) -> Option<&TurnView> {
        let Key::Turn(id) = &block.key else {
            return None;
        };
        let placed = block.at.checked_sub(self.base).and_then(|at| self.turns().get(at));
        placed.filter(|turn| turn.id == *id).or_else(|| self.find(id))
    }

    pub fn block_rows(&self, block: &Block, look: &Look) -> Rows {
        #[cfg(test)]
        BUILT_BLOCKS.with(|count| count.set(count.get() + 1));
        self.built(block, look, Rows::default())
    }

    fn built(&self, block: &Block, look: &Look, mut rows: Rows) -> Rows {
        let column = self.column(look.ui);
        match &block.key {
            Key::Note(i) => {
                if let Some(note) = self.notes.get(*i) {
                    note_rows(&mut rows, &note.report, look.page.map_or(look.width, |page| page.measure));
                    rows.push(Line::default());
                }
            }
            Key::Empty => rows.push(Line::styled("No messages yet.", fg(P.muted))),
            Key::Live => {
                if let Some(live) = &self.live {
                    self.live_card(&mut rows, live, block, look, column);
                    if self.notes.iter().any(|note| note.after >= self.bound()) {
                        rows.push(Line::default());
                    }
                }
            }
            Key::Turn(_) => {
                let Some(turn) = self.block_turn(block) else {
                    return rows;
                };
                let swiping = self.swiping(&turn.id);
                let shown = swiping.and_then(|live| live.turn.as_ref()).unwrap_or(turn);
                let card = Card { turn: shown, number: block.number, swiping, look, last: block.last, column };
                self.card(&mut rows, &card);
                let at = self.place(&turn.id);
                if self.selection().zip(at).is_some_and(|((first, last), at)| (first..=last).contains(&at)) {
                    for row in &mut rows.rows {
                        row.marked = true;
                    }
                }
                rows.push(Line::default());
            }
        }
        if matches!(block.key, Key::Note(_) | Key::Empty) {
            for row in &mut rows.rows {
                row.x = look.page.map(|page| page.x);
            }
        }
        rows
    }

    fn live_card(&self, rows: &mut Rows, live: &Live, block: &Block, look: &Look, column: usize) {
        if let Some(turn) = &live.turn {
            let card = Card { turn, number: block.number, swiping: Some(live), look, last: block.last, column };
            return self.card(rows, &card);
        }
        let mut header = Vec::new();
        header.extend(self.index(look.ui, block.number, column));
        header.push(match live.generate {
            Generate::Sysgen(_) => Span::styled(SYSTEM_NAME, bold(P.system)),
            _ => Span::styled(self.character.clone(), bold(P.assistant)),
        });
        rows.push(Line::from(header));
        let text = live_text(live, look.now);
        let said = Said { which: (None, false), text: &text, streaming: live.received, base: Style::new() };
        self.body(rows, said, self.shape("", look, column), Flags::new(look.ui));
    }

    fn shape(&self, turn: &str, look: &Look, column: usize) -> Shape {
        Shape::new(self.revisions.get(turn).copied().unwrap_or(0), look, column)
    }

    fn card_shape(&self, turn: &str, last: bool, look: &Look, column: usize) -> (Shape, bool) {
        let editing_reasoning = self.edit.as_ref().is_some_and(|edit| edit.turn == turn && edit.reasoning);
        (self.shape(turn, look, column), opened(self.open, last, look.ui) || editing_reasoning)
    }

    fn with_body<R>(&self, (id, reasoning): Which, f: impl FnOnce(&mut Option<Body>) -> R) -> R {
        let slot = usize::from(reasoning);
        let Some(id) = id else {
            return f(&mut self.preview.borrow_mut()[slot]);
        };
        let mut bodies = self.bodies.borrow_mut();
        if !bodies.contains_key(id) {
            bodies.insert(id.to_owned(), Default::default());
        }
        let entry = bodies.get_mut(id).expect("the entry was just made");
        f(&mut entry.slots[slot])
    }

    fn body_height(&self, which: Which, shape: Shape, text: &str, indent: usize) -> (usize, Arc<Profile>) {
        self.with_body(which, |slot| {
            let kept = slot.take();
            let profile = (kept.as_ref().and_then(|body| body.profile.clone()))
                .filter(|profile| profile.fits(shape.revision, text))
                .unwrap_or_else(|| Arc::new(Profile::new(shape.revision, text)));
            let body = match kept {
                Some(body) if body.shape == shape => Body { profile: Some(profile.clone()), ..body },
                kept => Body {
                    shape,
                    height: profile.estimate(shape.width.saturating_sub(indent)),
                    rendering: kept.and_then(|body| body.rendering),
                    rows: None,
                    profile: Some(profile.clone()),
                },
            };
            let height = body.height;
            *slot = Some(body);
            (height, profile)
        })
    }

    fn card_height(&self, turn: &TurnView, last: bool, look: &Look, column: usize) -> Height {
        let edit = self.edit.as_ref().filter(|edit| edit.turn == turn.id);
        let swipe = self.swipeable().is_some_and(|tail| tail.id == turn.id);
        let (shape, open) = self.card_shape(&turn.id, last, look, column);
        card_size(turn, look, (shape, open), (edit, swipe), |which, text, indent| {
            self.body_height(which, shape, text, indent)
        })
    }

    fn render(&self, rows: &mut Rows, said: Said, shape: Shape, indent: usize, flags: Flags) {
        self.with_body(said.which, |slot| {
            let body =
                slot.get_or_insert_with(|| Body { shape, height: 0, rendering: None, rows: None, profile: None });
            let Body { shape: kept, height, rendering, rows: wrapped, .. } = body;
            if *kept != shape {
                *kept = shape;
                *wrapped = None;
            }
            let rendering = rendered(rendering, wrapped, &said, flags);
            let searched = said.which.0.is_some() && !said.which.1;
            let wrap = Wrap { text: said.text, indent, width: shape.width, page: shape.page, searched };
            let wrapped = wrapped.get_or_insert_with(Wrapped::default);
            wrapped.wrap(&rendering.lines(), &wrap);
            *height = wrapped.rows.len();
            rows.body(wrapped, said.text, rendering);
        });
    }

    fn body(&self, rows: &mut Rows, said: Said, shape: Shape, flags: Flags) {
        if blank(said.text) {
            return;
        }
        if said.which.0.is_none() && !said.streaming {
            rows.text(said.text.to_owned(), shape.column, shape.width, said.base);
            return;
        }
        self.render(rows, said, shape, shape.column, flags);
    }

    fn card(&self, rows: &mut Rows, card: &Card) {
        let Card { turn, number, swiping, look, last, column } = *card;
        let Look { width, focused, now, ui, .. } = *look;
        let flags = Flags::new(ui);
        let Some(message) = &turn.message else {
            rows.push(Line::styled("(no message)", fg(P.muted)));
            return;
        };
        let edit = self.edit.as_ref().filter(|edit| edit.turn == turn.id);
        let role_style = match message.role {
            Role::User => bold(P.user),
            Role::Assistant => bold(P.assistant),
            Role::System => bold(P.system),
        };
        let mut header = Vec::new();
        let apart = |header: &Vec<Span<'static>>| if header.is_empty() { "" } else { " · " };
        header.extend(self.index(ui, number, column));
        if !message.participant.is_empty() {
            header.push(Span::styled(message.participant.clone(), role_style));
        }
        if ui.show_message_timestamps {
            let time = format::time(message.time_modified.unwrap_or(message.time_created));
            header.push(Span::styled(format!("{}{time}", apart(&header)), fg(P.muted)));
        }
        if let Some(model) = &message.model
            && let (Some(provider), Some(name)) = (&model.provider, &model.model)
        {
            let piece = format!("{}{provider} · {name}", apart(&header));
            header.push(Span::styled(piece, fg(P.muted)));
        }
        let (content, reasoning, durations, received) = match swiping {
            Some(live) => (
                live_text(live, now),
                live.reasoning.as_str(),
                (live.content_duration, live.reasoning_duration),
                live.reply_received_time,
            ),
            None => {
                let model = message.model.as_ref();
                (
                    Cow::Borrowed(message.content.as_str()),
                    model.map_or("", |model| model.reasoning.as_str()),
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
        if message.time_modified.is_some() {
            header.push(Span::styled(format!("{}edited", apart(&header)), fg(P.muted)));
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
                rows.push(Line::styled(format!("{}{line}", " ".repeat(column)), fg(P.dim)));
            }
        }
        let continued = Generate::Continue(turn.id.clone());
        let streaming = match swiping {
            Some(live) => live.received,
            None => self.live.as_ref().is_some_and(|live| live.generate == continued),
        };
        let id = swiping.is_none().then_some(message.id.as_str());
        let editing_reasoning = edit.filter(|edit| edit.reasoning);
        let (shape, open) = self.card_shape(&turn.id, last, look, column);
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
            let toggle = if open { "▼" } else { "▶" };
            let toggle = format!("{}{toggle} {summary}", " ".repeat(column));
            rows.push(Line::styled(toggle, fg(P.muted).add_modifier(Modifier::ITALIC)));
            if open && editing_reasoning.is_none() {
                let said = Said {
                    which: (id, true),
                    text: reasoning,
                    streaming: swiping.is_some() || streaming,
                    base: fg(P.muted),
                };
                self.render(rows, said, shape, column + 2, flags);
            }
        }
        if let Some(edit) = editing_reasoning {
            rows.field(edit, edit.indent(column), width, focused);
        }
        match edit.filter(|edit| !edit.reasoning) {
            Some(edit) => rows.field(edit, edit.indent(column), width, focused),
            None => {
                let said = Said { which: (id, false), text: &content, streaming, base: Style::new() };
                self.body(rows, said, shape, flags);
            }
        }
        if self.swipeable().is_some_and(|tail| tail.id == turn.id) {
            let (active, count) = match swiping {
                Some(live) if live.turn.is_none() => (turn.message_count + 1, turn.message_count + 1),
                _ => (turn.active_message.map_or(0, |a| a + 1), turn.message_count),
            };
            rows.push(Line::styled(format!("{}‹ {active}/{count} ›", " ".repeat(column)), fg(P.muted)));
        }
    }
}

#[derive(Clone, Copy)]
struct Card<'a> {
    turn: &'a TurnView,
    number: usize,
    swiping: Option<&'a Live>,
    look: &'a Look<'a>,
    last: bool,
    column: usize,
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
    which: Which<'a>,
    text: &'a str,
    streaming: bool,
    base: Style,
}

fn live_text(live: &Live, now: Instant) -> Cow<'_, str> {
    if live.received {
        return Cow::Borrowed(&live.content);
    }
    let seconds = now.saturating_duration_since(live.started).as_secs();
    Cow::Owned(match seconds {
        0..3 => String::new(),
        3..8 => format!("Waiting for model... ({seconds}s)"),
        8..30 => format!("Still waiting for first response... ({seconds}s)"),
        _ => format!("Provider is taking unusually long... ({seconds}s)"),
    })
}

fn note_rows(rows: &mut Rows, report: &Report, width: usize) {
    match report {
        Report::Failure(message) => {
            rows.text(format!("error: {message}"), 0, width, fg(P.error));
        }
        Report::Notice(_) => {}
    }
}
