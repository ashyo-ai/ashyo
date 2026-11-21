use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;

use ashyo::config::LogLevel;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use log::Level;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::Line;

use super::app::Command;
use super::format::{self, wrap_ranges, wrap_words};
use super::frame::Footer;
use super::reader::{Reader, Rows, scrolled};
use super::surface::Pane;
use super::tabs;
use super::theme::{P, fg};
use crate::logging::{self, Kept, Logging};

pub const OFF: &str = "Logging is off; set Log level in Settings to turn it on.";

pub const NO_RECORDS: &str = "No records at this level yet.";

const TABS: [(&str, bool); 5] = [("Error", true), ("Warn", true), ("Info", true), ("Debug", true), ("Trace", true)];

const LEVEL_AT: usize = "12:00:00am ".len();

pub fn line(kept: &Kept) -> String {
    let time = kept.time.to_zoned(format::zone()).strftime("%I:%M:%S%P");
    format!("{time} {:<5} {} {}", kept.level, kept.target, kept.message)
}

fn color(level: Level) -> Color {
    match level {
        Level::Error => P.error,
        Level::Warn => P.warning,
        Level::Info => P.text,
        Level::Debug => P.dim,
        Level::Trace => P.muted,
    }
}

fn wrapped(text: &str, from: usize, width: usize) -> Vec<Range<usize>> {
    if from == text.len() {
        return Vec::new();
    }
    wrap_ranges(&text[from..], width).into_iter().map(|row| row.start + from..row.end + from).collect()
}

fn note(buffer: &mut Buffer, window: Rect, text: &str) {
    let lines = wrap_words(text, usize::from(window.width));
    for (y, line) in lines.into_iter().take(usize::from(window.height)).enumerate() {
        buffer.set_line(window.x, window.y + y as u16, &Line::styled(line, fg(P.muted)), window.width);
    }
}

pub struct Logs {
    logging: Option<Logging>,
    level: Option<Level>,
    reader: Reader,
    text: String,
    records: VecDeque<(u64, usize, Level)>,
    next: u64,
    height: usize,
}

impl Logs {
    pub fn new(logging: Option<Logging>, level: LogLevel) -> Logs {
        let level = logging::filter(level).to_level();
        let (reader, text, records) = (Reader::default(), String::new(), VecDeque::new());
        Logs { logging, level, reader, text, records, next: 0, height: 0 }
    }

    fn show(&mut self, at: usize) {
        self.level = Level::iter().nth(at);
        (self.reader, self.text, self.records, self.next) = (Reader::default(), String::new(), VecDeque::new(), 0);
    }

    fn live(&self) -> usize {
        self.records.front().map_or(self.text.len(), |&(_, start, _)| start)
    }

    fn fit(&mut self, window: Rect) {
        let (Some(logging), Some(level)) = (&self.logging, self.level) else {
            return;
        };
        let (width, visible) = (usize::from(window.width), usize::from(window.height));
        let end = self.reader.offset >= self.reader.rows.total().saturating_sub(self.height);
        self.height = visible;
        if !self.reader.rows.fits(window) {
            let (text, live) = (&self.text, self.live());
            self.reader.rows = Rows::fitted(window, |width| (Vec::new(), None, wrapped(text, live, width)));
        }
        let (text, rows, records) = (&mut self.text, &mut self.reader.rows.ranges, &mut self.records);
        let gone = logging.since(&mut self.next, |at, kept| {
            if kept.level <= level {
                if !text.is_empty() {
                    text.push('\n');
                }
                let start = text.len();
                text.push_str(&line(kept));
                rows.extend(wrapped(text, start, width));
                records.push_back((at, start, kept.level));
            }
        });
        while records.front().is_some_and(|&(at, ..)| at < gone) {
            records.pop_front();
        }
        let live = self.live();
        let rows = &mut self.reader.rows.ranges;
        let dropped = rows.iter().take_while(|row| row.start < live).count();
        rows.drain(..dropped);
        let cut = if 2 * live > self.text.len() { live } else { 0 };
        if cut > 0 {
            self.text.drain(..cut);
            for row in rows.iter_mut() {
                *row = row.start - cut..row.end - cut;
            }
            for record in &mut self.records {
                record.1 -= cut;
            }
        }
        self.reader.rebase(live, cut);
        let total = self.reader.rows.total();
        self.reader.offset =
            if end { total.saturating_sub(visible) } else { self.reader.offset.saturating_sub(dropped) };
    }
}

impl Pane for Logs {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed("Log viewer")
    }

    fn footer(&self) -> Footer {
        Footer::keys("esc: close")
    }

    fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let Some(level) = self.level else {
            return note(buffer, window, OFF);
        };
        let (bar, window) = tabs::split(window);
        tabs::draw(buffer, bar, &TABS, level as usize - 1);
        self.fit(window);
        if self.records.is_empty() {
            return note(buffer, window, NO_RECORDS);
        }
        self.reader.offset = self.reader.rows.draw(buffer, window, &self.text, self.reader.offset);
        let shown = self.reader.shown(window);
        let first = self.records.partition_point(|&(_, start, _)| start <= shown.start).saturating_sub(1);
        for &(_, start, level) in self.records.range(first..).take_while(|&&(_, start, _)| start < shown.end) {
            let at = start + LEVEL_AT;
            self.reader.paint(buffer, window, &self.text, at..at + level.as_str().len(), fg(color(level)));
        }
        self.reader.paint_selection(buffer, window, &self.text);
    }

    fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        match key.code {
            KeyCode::Esc => return Command::Back,
            KeyCode::Tab if key.modifiers.is_empty() => {
                if let Some(level) = self.level {
                    self.show(tabs::next(&TABS, level as usize - 1));
                }
            }
            KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => self.reader.select_all(&self.text),
            _ => {
                if let Some(offset) = scrolled(self.reader.offset, key, visible.saturating_sub(1)) {
                    self.reader.offset = offset;
                }
            }
        }
        Command::None
    }

    fn text(&self) -> Option<&str> {
        self.reader.selected(&self.text)
    }

    fn clear_selection(&mut self) {
        self.reader.clear();
    }

    fn wheel(&mut self, _x: u16, _y: u16, rows: isize, _window: Rect) {
        self.reader.offset = self.reader.offset.saturating_add_signed(rows);
    }

    fn click(&mut self, x: u16, y: u16, window: Rect) -> (bool, Command) {
        let (bar, window) = tabs::split(window);
        self.fit(window);
        let dragging = self.reader.select_at(&self.text, x, y, window);
        if let Some(at) = self.level.and_then(|level| tabs::hit(bar, &TABS, level as usize - 1, x, y)) {
            self.show(at);
        }
        (dragging, Command::None)
    }

    fn drag_to(&mut self, x: u16, y: u16, window: Rect) {
        let window = tabs::split(window).1;
        self.fit(window);
        self.reader.extend_to(&self.text, x, y, window);
    }
}
