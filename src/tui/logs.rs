use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use ashyo::runtime::{self, Answer, Runtime};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{BorderType, Widget};
use tui_logger::{TuiLoggerSmartWidget, TuiWidgetEvent, TuiWidgetState};

use super::app::{Action, Command};
use super::board::LOADING;
use super::format::{wrap, wrap_ranges, wrap_words};
use super::frame::Footer;
use super::reader::{Reader, Rows, scrolled};
use super::surface::{Answered, Pane, wheel_key};
use super::tabs;
use super::theme::{P, band, fg};
use super::transcript::matches;
use crate::logging::LOG_FILE;

const LINES: usize = 10_000;

const CHUNK: u64 = 1 << 16;

pub const OFF: &str = "Logging is off; set ASHYO_LOG to turn it on.";

pub const CUT: &str = "Showing the last 10,000 lines of ashyo.log.";

pub const SESSION_KEYS: &str = "↑↓: target, ←→: level shown, f: this target only, space: hide targets set to off, \
                                h: hide the target list, pgup/pgdn: scroll back";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Session,
    File,
}

const TABS: [(Tab, &str); 2] = [(Tab::Session, "This session"), (Tab::File, "Log file")];

fn tail(path: &Path, limit: usize) -> io::Result<(String, bool)> {
    let mut file = File::open(path)?;
    let size = file.seek(SeekFrom::End(0))?;
    let mut chunks = Vec::new();
    let (mut at, mut breaks, mut cut) = (size, 0, false);
    while at > 0 && !cut {
        let from = at.saturating_sub(CHUNK);
        let mut chunk = vec![0; (at - from) as usize];
        file.seek(SeekFrom::Start(from))?;
        file.read_exact(&mut chunk)?;
        let mut kept = 0;
        for (i, &byte) in chunk.iter().enumerate().rev() {
            if byte == b'\n' && from + i as u64 + 1 < size {
                breaks += 1;
                if breaks == limit {
                    (kept, cut) = (i + 1, true);
                    break;
                }
            }
        }
        chunk.drain(..kept);
        chunks.push(chunk);
        at = from;
    }
    chunks.reverse();
    let mut bytes = chunks.concat();
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    let text = String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
    Ok((text, cut))
}

fn note(buffer: &mut Buffer, window: Rect, text: &str, color: Color) {
    let lines = wrap_words(text, usize::from(window.width));
    for (y, line) in lines.into_iter().take(usize::from(window.height)).enumerate() {
        buffer.set_line(window.x, window.y + y as u16, &Line::styled(line, fg(color)), window.width);
    }
}

pub struct Logs {
    tab: Tab,
    on: bool,
    state: Arc<TuiWidgetState>,
    scrolled: bool,
    loading: Option<u64>,
    failure: Option<String>,
    text: String,
    cut: bool,
    reader: Reader,
    query: String,
    matches: Vec<Range<usize>>,
    current: usize,
    reveal: Option<usize>,
}

impl Logs {
    pub fn new(state: Arc<TuiWidgetState>, on: bool) -> Logs {
        state.transition(TuiWidgetEvent::EscapeKey);
        Logs {
            tab: Tab::Session,
            on,
            state,
            scrolled: false,
            loading: None,
            failure: None,
            text: String::new(),
            cut: false,
            reader: Reader::default(),
            query: String::new(),
            matches: Vec::new(),
            current: 0,
            reveal: None,
        }
    }

    fn tabs() -> Vec<(&'static str, bool)> {
        TABS.iter().map(|&(_, label)| (label, true)).collect()
    }

    fn current_tab(&self) -> usize {
        TABS.iter().position(|&(tab, _)| tab == self.tab).unwrap_or(0)
    }

    fn show(&mut self, at: usize) -> Command {
        self.tab = TABS[at].0;
        self.reader.clear();
        match self.tab {
            Tab::File if self.on => Command::Do(Action::ReadLogFile),
            _ => Command::None,
        }
    }

    pub fn read(&mut self, runtime: &Runtime) -> u64 {
        let request = runtime.start_request("log file read", |runtime| {
            let path = runtime.data_dir().join(LOG_FILE);
            match tail(&path, LINES) {
                Ok((text, cut)) => Ok(Answer::Tail { text, cut }),
                Err(error) => Err(runtime::Error::Io { path, error }),
            }
        });
        (self.loading, self.failure) = (Some(request), None);
        (self.text, self.cut, self.matches) = (String::new(), false, Vec::new());
        self.reader = Reader::default();
        request
    }

    pub fn find(&mut self, query: String) {
        self.matches = matches(&self.text, &query);
        self.query = query;
        self.current = 0;
        self.reveal = self.matches.first().map(|found| found.start);
    }

    fn jump(&mut self, delta: isize) {
        if self.matches.is_empty() {
            return;
        }
        self.current = (self.current as isize + delta).rem_euclid(self.matches.len() as isize) as usize;
        self.reveal = Some(self.matches[self.current].start);
    }

    fn session_key(&mut self, key: KeyEvent) {
        if !key.modifiers.is_empty() {
            return;
        }
        let event = match key.code {
            KeyCode::Up => TuiWidgetEvent::UpKey,
            KeyCode::Down => TuiWidgetEvent::DownKey,
            KeyCode::Left => TuiWidgetEvent::LeftKey,
            KeyCode::Right => TuiWidgetEvent::RightKey,
            KeyCode::Char('f') => TuiWidgetEvent::FocusKey,
            KeyCode::Char(' ') => TuiWidgetEvent::SpaceKey,
            KeyCode::Char('h') => TuiWidgetEvent::HideKey,
            KeyCode::PageUp => {
                self.scrolled = true;
                TuiWidgetEvent::PrevPageKey
            }
            KeyCode::PageDown => TuiWidgetEvent::NextPageKey,
            _ => return,
        };
        self.state.transition(event);
    }

    fn file_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        match key.code {
            KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => self.reader.select_all(&self.text),
            _ if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {}
            KeyCode::Char('/') if !self.text.is_empty() => return Command::Do(Action::Find),
            KeyCode::Char('n') => self.jump(1),
            KeyCode::Char('N') => self.jump(-1),
            _ => {
                if let Some(offset) = scrolled(self.reader.offset, key, visible) {
                    self.reader.offset = offset;
                }
            }
        }
        Command::None
    }

    fn fit(&mut self, window: Rect) {
        if !self.reader.rows.fits(window) {
            let build = |width| {
                let cut = if self.cut { wrap(CUT, width) } else { Vec::new() };
                (
                    cut.into_iter().map(|line| Line::styled(line, fg(P.muted))).collect(),
                    None,
                    wrap_ranges(&self.text, width),
                )
            };
            self.reader.rows = Rows::fitted(window, build);
        }
    }

    fn render_session(&self, buffer: &mut Buffer, window: Rect) {
        TuiLoggerSmartWidget::default()
            .title_target("Targets")
            .title_log("Records")
            .border_type(BorderType::Rounded)
            .border_style(fg(P.border))
            .style(fg(P.text))
            .highlight_style(band())
            .style_show(Style::new().bg(P.accent).fg(P.on_accent))
            .style_hide(fg(P.muted))
            .style_error(fg(P.error))
            .style_warn(fg(P.warning))
            .style_info(fg(P.text))
            .style_debug(fg(P.dim))
            .style_trace(fg(P.muted))
            .output_separator(' ')
            .output_file(false)
            .output_line(false)
            .state(&self.state)
            .render(window, buffer);
    }

    fn render_file(&mut self, buffer: &mut Buffer, window: Rect) {
        if self.loading.is_some() {
            return note(buffer, window, LOADING, P.muted);
        }
        if let Some(failure) = &self.failure {
            return note(buffer, window, failure, P.error);
        }
        self.fit(window);
        if let Some(at) = self.reveal.take() {
            let row = self.reader.rows.ranges.partition_point(|range| range.end <= at);
            self.reader.offset = self.reader.rows.lines.len() + row;
        }
        self.reader.draw(buffer, window, &self.text);
        let shown = self.reader.shown(window);
        let first = self.matches.partition_point(|found| found.end <= shown.start);
        for (at, found) in self.matches.iter().enumerate().skip(first) {
            if found.start >= shown.end {
                break;
            }
            let style = if at == self.current {
                Style::new().bg(P.accent).fg(P.on_accent).add_modifier(Modifier::BOLD)
            } else {
                Style::new().bg(P.search).fg(P.search_text)
            };
            self.reader.paint(buffer, window, &self.text, found.clone(), style);
        }
        self.reader.paint_selection(buffer, window, &self.text);
    }
}

impl Pane for Logs {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed("Log viewer")
    }

    fn footer(&self) -> Footer {
        match self.tab {
            Tab::Session if self.on => {
                let keys = if self.scrolled { "esc: leave scrollback" } else { "esc: close" };
                Footer { note: Some(Line::raw(SESSION_KEYS)), keys: keys.to_owned() }
            }
            Tab::File if !self.text.is_empty() => Footer::keys("/: find, n/N: next/previous match, esc: close"),
            _ => Footer::keys("esc: close"),
        }
    }

    fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let (bar, window) = tabs::split(window);
        tabs::draw(buffer, bar, &Logs::tabs(), self.current_tab());
        match self.tab {
            _ if !self.on => note(buffer, window, OFF, P.muted),
            Tab::Session => self.render_session(buffer, window),
            Tab::File => self.render_file(buffer, window),
        }
    }

    fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        match key.code {
            KeyCode::Esc if self.tab == Tab::Session && self.scrolled => {
                self.scrolled = false;
                self.state.transition(TuiWidgetEvent::EscapeKey);
            }
            KeyCode::Esc => return Command::Back,
            KeyCode::Tab | KeyCode::BackTab => return self.show(1 - self.current_tab()),
            _ if !self.on => {}
            _ if self.tab == Tab::Session => self.session_key(key),
            _ => return self.file_key(key, visible.saturating_sub(1)),
        }
        Command::None
    }

    fn text(&self) -> Option<&str> {
        self.reader.selected(&self.text)
    }

    fn clear_selection(&mut self) {
        self.reader.clear();
    }

    fn wheel(&mut self, _x: u16, _y: u16, rows: isize, _window: Rect) -> Option<KeyEvent> {
        (self.tab == Tab::File).then(|| wheel_key(rows))
    }

    fn click(&mut self, x: u16, y: u16, window: Rect) -> (bool, Command) {
        let (bar, window) = tabs::split(window);
        self.reader.clear();
        let dragging = if self.tab == Tab::File {
            self.fit(window);
            self.reader.select_at(&self.text, x, y, window)
        } else {
            false
        };
        let command = match tabs::hit(bar, &Logs::tabs(), self.current_tab(), x, y) {
            Some(at) => self.show(at),
            None => Command::None,
        };
        (dragging, command)
    }

    fn drag_to(&mut self, x: u16, y: u16, window: Rect) {
        let window = tabs::split(window).1;
        if self.tab == Tab::File {
            self.fit(window);
            self.reader.extend_to(&self.text, x, y, window);
        }
    }

    fn awaits(&self, request: u64) -> bool {
        self.loading == Some(request)
    }

    fn answer(&mut self, _runtime: &Runtime, answer: runtime::Result<Answer>) -> Answered {
        let failed = |reason: &dyn std::fmt::Display| Some(format!("Could not read {LOG_FILE}: {reason}"));
        (self.text, self.cut, self.failure) = match answer {
            Ok(Answer::Tail { text, cut }) => (text, cut, None),
            Ok(_) => return Answered::Kept,
            Err(runtime::Error::Io { error, .. }) => (String::new(), false, failed(&error)),
            Err(error) => (String::new(), false, failed(&error)),
        };
        self.loading = None;
        self.reader = Reader::default();
        self.reader.offset = usize::MAX;
        self.reveal = None;
        self.matches = matches(&self.text, &self.query);
        if self.current >= self.matches.len() {
            self.current = 0;
        }
        Answered::Kept
    }
}
