use std::ops::Range;

use ashyo::config::{ColorScheme, Ui};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::app::{App, End, Focus, Report, Surface};
use super::chat::Page;
use super::commands::{COMMANDS, argument_hint};
use super::completion::{LIMIT, LOADING_MODELS, NO_MODELS, Source};
use super::format::{spans_width, truncate, width, wrap_words};
use super::scroll::{draw_lines, draw_list, follow_row, scrollbar};
use super::status;
use super::theme::{self, P, band, bold, fg};
use super::transcript::{Point, Spot, matches};

pub const MIN_WIDTH: u16 = 24;
pub const MIN_HEIGHT: u16 = 12;

const MIN_TRANSCRIPT_ROWS: i32 = 5;
const PROMPT_CAP: f64 = 0.40;
const COMPOSER_MAX_ROWS: i32 = 5;
const COMPOSER_CHROME: i32 = 2;
const COMPOSER_GUTTER: u16 = 2;
const TRANSCRIPT_GUTTER: u16 = 2;
const NOTE_ROWS: usize = 2;

pub const QUIT_QUESTION: &str = "A generation is running. Quit anyway? [y/N]";
const QUIT_KEYS: &str = "  y: quit   n / esc: keep working";

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Layout {
    pub transcript: u16,
    pub activity: u16,
    pub prompt: u16,
    pub prompt_content: u16,
    pub refusal: u16,
    pub body: u16,
    pub dock: u16,
}

impl Layout {
    pub fn new(
        height: u16,
        active: bool,
        prompt: Option<(u16, usize)>,
        refused: bool,
        text: usize,
        rows: usize,
    ) -> Layout {
        let height = i32::from(height);
        let activity = if active { 2 } else { 0 };
        let refusal = i32::from(refused);
        let mut avail = height - 1 - activity - refusal;
        let mut layout = Layout { activity: activity as u16, refusal: refusal as u16, ..Layout::default() };
        if let Some((chrome, content)) = prompt {
            let chrome = i32::from(chrome);
            let cap =
                ((f64::from(height) * PROMPT_CAP) as i32).min(avail - MIN_TRANSCRIPT_ROWS - (COMPOSER_CHROME + 1));
            let rows = (chrome + content as i32).clamp(chrome, chrome.max(cap));
            layout.prompt = rows as u16;
            layout.prompt_content = (rows - chrome) as u16;
        }
        avail -= i32::from(layout.prompt);
        let cap = COMPOSER_MAX_ROWS.min(avail - MIN_TRANSCRIPT_ROWS - COMPOSER_CHROME);
        let body = (text as i32).clamp(1, cap.max(1));
        layout.body = body as u16;
        let composer = body + COMPOSER_CHROME;
        let room = height - 1 - i32::from(layout.prompt) - refusal - composer - MIN_TRANSCRIPT_ROWS;
        if rows > 0 && room >= 1 {
            layout.dock = rows.min(LIMIT).min(room as usize) as u16;
        }
        layout.transcript = (avail - composer - i32::from(layout.dock)).max(0) as u16;
        layout
    }

    pub fn prompt_top(&self) -> u16 {
        self.transcript + self.activity
    }

    pub fn refusal_top(&self) -> u16 {
        self.prompt_top() + self.prompt
    }

    pub fn composer_top(&self) -> u16 {
        self.refusal_top() + self.refusal
    }

    pub fn composer_rows(&self) -> u16 {
        self.body + COMPOSER_CHROME as u16
    }

    pub fn dock_top(&self) -> u16 {
        self.composer_top() + self.composer_rows()
    }

    pub fn status_top(&self) -> u16 {
        self.dock_top() + self.dock
    }
}

pub fn box_areas(screen: Rect, notice: u16) -> (Rect, Rect, Rect) {
    let w = screen.width;
    let width = (w * 3 / 4).clamp(24, 24.max(w.saturating_sub(2)));
    let x = w.saturating_sub(width) / 2;
    let border = Rect::new(x + 1, 1, width.saturating_sub(2), notice.saturating_sub(2)).intersection(screen);
    let content =
        Rect::new(border.x + 2, border.y + 1, border.width.saturating_sub(4), border.height.saturating_sub(2));
    let title = Rect { height: 1, ..content };
    let window = Rect { y: content.y + 2, height: content.height.saturating_sub(2), ..content };
    (border, title, window)
}

fn text_width(screen: u16) -> usize {
    usize::from(screen.saturating_sub(2 + COMPOSER_GUTTER))
}

pub fn page_at(screen: u16, ui: &Ui, column: u16) -> Option<Page> {
    let measure = usize::from(ui.reading_format.measure()?);
    let screen = usize::from(screen);
    let x = usize::from(TRANSCRIPT_GUTTER + column).max(screen.saturating_sub(measure) / 2);
    (x + measure <= screen.saturating_sub(2)).then_some(Page { x, measure, screen })
}

pub fn width_at(screen: u16, ui: &Ui, column: u16) -> usize {
    page_at(screen, ui, column).map_or(text_width(screen), |page| usize::from(column) + page.measure)
}

fn put(buffer: &mut Buffer, x: u16, y: u16, line: &Line, columns: u16) {
    buffer.set_line(x, y, line, columns);
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Footer {
    pub note: Option<Line<'static>>,
    pub keys: String,
}

impl Footer {
    pub fn keys(keys: impl Into<String>) -> Footer {
        Footer { keys: keys.into(), ..Footer::default() }
    }
}

fn footer_lines(footer: &Footer, columns: u16, rows: usize) -> Vec<Line<'static>> {
    let width = usize::from(columns);
    let mut lines = vec![Line::styled("─".repeat(width), fg(P.border))];
    if let Some(note) = &footer.note {
        let room = rows.saturating_sub(lines.len() + 1).min(NOTE_ROWS);
        let mut wrapped = wrap_words(&note.to_string(), width);
        if wrapped.len() > room && room > 0 {
            let rest = wrapped.split_off(room - 1).join(" ");
            wrapped.push(truncate(&rest, width));
        }
        wrapped.truncate(room);
        lines.extend(wrapped.into_iter().map(|row| Line::styled(row, note.style)));
    }
    lines.push(Line::styled(truncate(&footer.keys, width), fg(P.muted)));
    lines
}

pub fn box_window(footer: &Footer, window: Rect) -> (Rect, Rect) {
    let rows = footer_lines(footer, window.width, usize::from(window.height.saturating_sub(1))).len();
    let height = (rows as u16).min(window.height);
    let content = Rect { height: window.height - height, ..window };
    (content, Rect { y: content.bottom(), height, ..window })
}

fn draw_footer(buffer: &mut Buffer, footer: &Footer, area: Rect) {
    let lines = footer_lines(footer, area.width, usize::from(area.height));
    for (i, line) in lines.iter().take(usize::from(area.height)).enumerate() {
        put(buffer, area.x, area.y + i as u16, line, area.width);
    }
}

impl App {
    pub fn scheme(&self) -> ColorScheme {
        let previewed = match self.boxes.last() {
            Some(Surface::Settings(settings)) => settings.previewed_scheme(),
            _ => None,
        };
        previewed.unwrap_or(self.ui.color_scheme)
    }

    pub fn too_small(&self) -> bool {
        self.size.0 < MIN_WIDTH || self.size.1 < MIN_HEIGHT
    }

    pub fn text_width(&self) -> usize {
        text_width(self.size.0)
    }

    fn column(&self) -> u16 {
        self.chat.as_ref().map_or(0, |chat| chat.column(&self.ui)) as u16
    }

    pub fn reading(&self) -> Option<Page> {
        page_at(self.size.0, &self.ui, self.column())
    }

    pub fn transcript_x(&self) -> u16 {
        self.reading().map_or(TRANSCRIPT_GUTTER + self.column(), |page| page.x as u16)
    }

    pub fn transcript_left(&self) -> u16 {
        self.transcript_x() - self.column()
    }

    pub fn transcript_width(&self) -> usize {
        width_at(self.size.0, &self.ui, self.column())
    }

    pub fn prompt_lines(&self) -> Vec<String> {
        if self.quit_prompt.is_none() {
            return Vec::new();
        }
        wrap_words(QUIT_QUESTION, usize::from(self.size.0.saturating_sub(2)))
    }

    fn prompt_footer(&self) -> Vec<Line<'static>> {
        if self.quit_prompt.is_none() {
            return Vec::new();
        }
        vec![Line::raw(QUIT_KEYS)]
    }

    fn composer_text_rows(&self) -> usize {
        match self.chat.as_ref().and_then(|chat| chat.selection_lines()) {
            Some(_) => 2,
            None => self.composer.editor.rows(self.text_width()),
        }
    }

    pub fn aside(&self) -> Option<Line<'static>> {
        let (text, color) = match (&self.refusal, &self.notice) {
            (Some(refusal), _) => (refusal.clone(), P.error),
            (None, Some(Report::Failure(message))) => (message.clone(), P.error),
            (None, Some(Report::Notice(message))) => (message.clone(), P.muted),
            (None, None) => {
                let (read, total) = self.chat.as_ref()?.view.loading?;
                let count = |turns: usize| status::count(turns as i64);
                (format!("loading {}/{} messages", count(read), count(total)), P.muted)
            }
        };
        Some(Line::styled(truncate(&text, self.text_width()), fg(color)))
    }

    pub fn transcript_rows(&self) -> usize {
        usize::from(self.layout_with(0).transcript).max(1)
    }

    pub fn box_areas(&self) -> (Rect, Rect, Rect) {
        box_areas(self.frame_area(), self.layout.composer_top().saturating_sub(1))
    }

    fn layout_with(&self, dock: usize) -> Layout {
        let prompt = self.docked_prompt().then(|| {
            let chrome = 1 + self.prompt_footer().len() as u16;
            (chrome, self.prompt_lines().len())
        });
        let refused = self.aside().is_some();
        Layout::new(self.size.1, self.live().is_some(), prompt, refused, self.composer_text_rows(), dock)
    }

    pub fn dock_room(&self) -> usize {
        let layout = self.layout_with(0);
        let taken = 1 + layout.prompt + layout.refusal + layout.composer_rows() + MIN_TRANSCRIPT_ROWS as u16;
        usize::from(self.size.1.saturating_sub(taken)).min(LIMIT)
    }

    pub fn lay_out(&mut self) {
        let width = self.text_width();
        self.composer.editor.set_width(width);
        let rows = self.dock.as_ref().map_or(0, |dock| dock.height());
        self.layout = self.layout_with(rows);
        if self.dock.is_some() && self.layout.dock == 0 {
            self.dock = None;
            self.layout = self.layout_with(0);
        }
        if let Some(dock) = &mut self.dock {
            let visible = usize::from(self.layout.dock);
            dock.offset = dock.offset.min(dock.rows.len().saturating_sub(visible));
        }
    }

    pub fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        theme::show(self.scheme());
        frame.buffer_mut().set_style(area, theme::screen());
        if (area.width, area.height) != self.size {
            self.size = (area.width, area.height);
            self.selection = Default::default();
        }
        if self.too_small() {
            return self.render_resize(frame);
        }
        self.lay_out();
        self.render_transcript(frame);
        self.render_activity(frame);
        self.render_prompt(frame);
        self.render_composer(frame);
        self.render_dock(frame);
        let status = match &self.search {
            Some(editor) => {
                let mut line = editor.row(0..editor.text().len(), true);
                line.spans.splice(0..0, [Span::styled("find", fg(P.accent)), Span::raw(" / ")]);
                line
            }
            None => status::line(self.chat.as_ref(), area.width.into()),
        };
        put(frame.buffer_mut(), 0, self.layout.status_top(), &status, area.width);
        self.render_box(frame);
    }

    fn render_resize(&self, frame: &mut Frame) {
        let area = frame.area();
        let (w, h) = self.size;
        let mut short = Vec::new();
        if h < MIN_HEIGHT {
            short.push(format!("{MIN_HEIGHT} rows (have {h})"));
        }
        if w < MIN_WIDTH {
            short.push(format!("{MIN_WIDTH} columns (have {w})"));
        }
        let text = format!("Terminal too small: need at least {}. Please resize.", short.join(" and "));
        let lines: Vec<Line> = wrap_words(&text, w.into())
            .into_iter()
            .map(|line| Line::styled(line, fg(P.error)).alignment(Alignment::Center))
            .collect();
        let top = h.saturating_sub(lines.len() as u16) / 2;
        let rect = Rect::new(0, top, w, h - top).intersection(area);
        frame.render_widget(Paragraph::new(lines), rect);
    }

    fn render_transcript(&mut self, frame: &mut Frame) {
        let (w, _) = self.size;
        let visible = usize::from(self.layout.transcript);
        let region = Rect::new(0, 0, w, self.layout.transcript);
        if self.chat.is_none() {
            self.transcript.blocks = Default::default();
            let waiting = match (self.saving.first(), self.opening.last()) {
                (Some((_, name)), _) => Some(format!("Saving {name}…")),
                (None, Some((_, name))) => Some(format!("Opening {name}…")),
                (None, None) => None,
            };
            if let Some(text) = waiting {
                let line = Line::styled(text, fg(P.muted));
                put(frame.buffer_mut(), self.transcript_x(), 0, &line, w.saturating_sub(self.transcript_x()));
            }
            return;
        }
        self.lay_out_transcript();
        if self.transcript.follow {
            self.follow(visible);
        }
        let mut shown = self.window(visible);
        if self.menu.is_some() && !shown.iter().any(|(_, row)| row.marked) {
            self.show_marked();
            shown = self.window(visible);
        }
        let focused = self.focus == Focus::Transcript;
        let left = self.transcript_left();
        let bar = left - TRANSCRIPT_GUTTER;
        let text = self.transcript_width() as u16;
        let bounds = self.selection_bounds().filter(|_| self.selection.on);
        if self.transcript.current >= self.transcript.matches.len() {
            self.transcript.current = 0;
        }
        let current = self.transcript.matches.get(self.transcript.current);
        let mut line: Option<(Spot, String, Vec<Range<usize>>)> = None;
        let view = &self.transcript;
        let buffer = frame.buffer_mut();
        for (i, (spot, row)) in shown.iter().enumerate() {
            let y = i as u16;
            if focused && row.marked && row.x.is_none_or(|x| x as u16 > bar) {
                buffer[(bar, y)].set_symbol("┃").set_style(fg(P.accent));
            }
            let origin = row.x.map_or(left, |x| x as u16);
            let text = if row.x.is_some() { w.saturating_sub(2 + origin) } else { text };
            put(buffer, origin, y, &row.line, text);
            if let (Some(chat), Some(content)) = (&self.chat, row.content.as_ref().filter(|_| !view.query.is_empty())) {
                let at = (spot.0, content.line);
                let (_, said, found) = match line.take() {
                    Some(kept) if kept.0 == at => line.insert(kept),
                    _ => {
                        let said = chat.rendered_line(&view.blocks.list()[at.0], at.1).unwrap_or_default();
                        let found = matches(&said, &view.query);
                        line.insert((at, said, found))
                    }
                };
                let here = current.is_some_and(|(_, message, line)| {
                    *line == at.1 && chat.message_id(&view.blocks.list()[at.0]) == Some(message.as_str())
                });
                let range = &content.range;
                let column = |at: usize, end: bool| {
                    let shown = content.lead + said.get(range.start..at).map_or(0, width);
                    let (shown, cut) = match content.cut {
                        Some(cut) if shown > cut => (cut + usize::from(end), true),
                        _ => (shown, false),
                    };
                    (shown.min(usize::from(text)) as u16, cut)
                };
                for (n, found) in found.iter().enumerate() {
                    let (start, end) = (found.start.max(range.start), found.end.min(range.end));
                    if start >= end {
                        continue;
                    }
                    let style = if n == 0 && here {
                        Style::new().bg(P.accent).fg(P.on_accent).add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().bg(P.search).fg(P.search_text)
                    };
                    let ((from, _), (to, cut)) = (column(start, false), column(end, true));
                    buffer.set_style(Rect::new(origin + from, y, to - from, 1), style);
                    if cut {
                        break;
                    }
                }
            }
            if let (Some((start, end)), Some(source)) = (bounds, &row.source)
                && ((start.0, start.1)..=(end.0, end.1)).contains(spot)
            {
                let row_width = width(&row.line.to_string());
                let from = if *spot == (start.0, start.1) { start.2 } else { 0 }.max(source.indent);
                let to = if *spot == (end.0, end.1) { end.2 + 1 } else { row_width };
                let to = to.min(row_width).min(usize::from(text));
                if from < to {
                    let cells = Rect::new(origin + from as u16, y, (to - from) as u16, 1);
                    buffer.set_style(cells, Style::new().bg(P.selection));
                }
            }
        }
        scrollbar(buffer, Rect { height: self.layout.transcript, ..region }, view.top, view.blocks.total());
        let anchor = shown.iter().position(|(_, row)| row.marked);
        if let (Some(menu), Some(y)) = (&mut self.menu, anchor) {
            menu.popup.draw(buffer, region, (left, y as u16));
        }
    }

    pub fn selection_bounds(&self) -> Option<(Point, Point)> {
        let spot = |end: &Option<End>| end.as_ref().map(|end| (end.at, end.row, end.column));
        let (a, b) = (spot(&self.selection.anchor)?, spot(&self.selection.head)?);
        Some(if b < a { (b, a) } else { (a, b) })
    }

    fn render_activity(&self, frame: &mut Frame) {
        let Some(live) = self.live() else {
            return;
        };
        let elapsed = self.now().saturating_duration_since(live.started);
        let spinner = SPINNER[(elapsed.as_millis() / 120) as usize % SPINNER.len()];
        let seconds = elapsed.as_secs();
        let time = match seconds {
            0..60 => format!("{seconds}s"),
            60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
            _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
        };
        let line = Line::from(vec![
            Span::styled(spinner, bold(P.accent)),
            Span::raw(" "),
            Span::styled(format!("Generating… {time}"), fg(P.muted)),
        ]);
        let y = self.layout.transcript + 1;
        let x = self.reading().map_or(0, |page| page.x as u16);
        put(frame.buffer_mut(), x, y, &line, self.size.0 - x);
    }

    fn rule(&self, buffer: &mut Buffer, y: u16) {
        let rule = Line::styled("─".repeat(self.size.0.into()), fg(P.border));
        put(buffer, 0, y, &rule, self.size.0);
    }

    fn render_prompt(&mut self, frame: &mut Frame) {
        if !self.docked_prompt() {
            return;
        }
        let (w, _) = self.size;
        let top = self.layout.prompt_top();
        let buffer = frame.buffer_mut();
        self.rule(buffer, top);
        let prompt = self.prompt_lines();
        let lines: Vec<Line> = prompt.iter().map(|line| Line::raw(line.as_str())).collect();
        let window = Rect::new(0, top + 1, w, self.layout.prompt_content);
        self.prompt_offset = draw_lines(buffer, window, &lines, self.prompt_offset);
        let footer = top + 1 + self.layout.prompt_content;
        for (i, line) in self.prompt_footer().iter().enumerate() {
            put(buffer, 0, footer + i as u16, line, w);
        }
    }

    fn render_composer(&mut self, frame: &mut Frame) {
        let (w, _) = self.size;
        let top = self.layout.composer_top();
        let body = usize::from(self.layout.body);
        let text = self.text_width();
        let buffer = frame.buffer_mut();
        if let Some(line) = self.aside() {
            put(buffer, COMPOSER_GUTTER, self.layout.refusal_top(), &line, text as u16);
        }
        self.rule(buffer, top);
        self.rule(buffer, top + 1 + self.layout.body);
        if let Some(lines) = self.chat.as_ref().and_then(|chat| chat.selection_lines()) {
            for (i, line) in lines.iter().take(body).enumerate() {
                put(buffer, COMPOSER_GUTTER, top + 1 + i as u16, line, text as u16);
            }
            return;
        }
        let focused = self.focus == Focus::Composer;
        let editor = &self.composer.editor;
        let rows = editor.layout(text);
        let cursor = editor.cursor_row(text);
        self.composer_offset = follow_row(self.composer_offset, cursor, body, rows.len());
        let hint = (self.dock.is_none() && editor.cursor() == editor.text().len())
            .then(|| argument_hint(COMMANDS, editor.text()))
            .flatten();
        for (i, range) in rows.iter().skip(self.composer_offset).take(body).enumerate() {
            let y = top + 1 + i as u16;
            if self.composer_offset + i == 0 {
                let color = if focused { P.accent } else { P.muted };
                put(buffer, 0, y, &Line::styled("❯ ", fg(color)), COMPOSER_GUTTER);
            }
            let mut line = editor.row(range.clone(), focused);
            if let Some(hint) = &hint
                && self.composer_offset + i == cursor
            {
                line.spans.push(Span::styled(hint.clone(), fg(P.muted)));
            }
            put(buffer, COMPOSER_GUTTER, y, &line, text as u16 + 1);
        }
        let window = Rect::new(0, top + 1, w, self.layout.body);
        scrollbar(buffer, window, self.composer_offset, rows.len());
    }

    fn render_dock(&self, frame: &mut Frame) {
        let Some(dock) = &self.dock else {
            return;
        };
        let (w, _) = self.size;
        let top = self.layout.dock_top();
        let text = usize::from(w.saturating_sub(4));
        let gap = 2;
        let buffer = frame.buffer_mut();
        if dock.rows.is_empty() {
            let why = match dock.source {
                Source::Loading(..) => LOADING_MODELS,
                _ => NO_MODELS,
            };
            put(buffer, 2, top, &Line::styled(why, fg(P.muted)), text as u16);
            return;
        }
        let tail_width = dock.rows.iter().map(|row| width(&row.tail)).max();
        let tail_width = tail_width.unwrap_or(0);
        let tail_column = if tail_width > 0 { gap + tail_width } else { 0 };
        let names = dock.rows.iter().map(|row| width(&row.label));
        let name_width = (names.max().unwrap_or(0)).min(text.saturating_sub(tail_column).max(1));
        let description_width = text.saturating_sub(name_width + gap + tail_column);
        let lines: Vec<Line> = (dock.rows.iter().enumerate())
            .map(|(i, row)| {
                let chosen = i == dock.cursor;
                let name = truncate(&row.label, name_width);
                let pad = " ".repeat(name_width.saturating_sub(width(&name)));
                let mut spans = vec![Span::raw(format!("{name}{pad}"))];
                if !row.description.is_empty() && description_width >= 12 {
                    let description = truncate(&row.description, description_width);
                    let style = if chosen { Style::new() } else { fg(P.muted) };
                    spans.push(Span::raw(" ".repeat(gap)));
                    spans.push(Span::styled(description, style));
                }
                if tail_column > 0 {
                    let taken = spans_width(&spans);
                    let tail = format!("{:>tail_width$}", row.tail);
                    spans.push(Span::raw(" ".repeat((text - tail_width).saturating_sub(taken))));
                    spans.push(Span::styled(tail, fg(P.muted)));
                }
                Line::from(spans)
            })
            .collect();
        let area = Rect::new(0, top, w, self.layout.dock);
        draw_list(buffer, area, &lines, dock.offset, Some(dock.cursor), Some(band()), false);
    }

    fn box_footer(&self) -> Option<Footer> {
        Some(match self.boxes.last()? {
            Surface::Settings(settings) => settings.footer(),
            Surface::Library(library) => library.footer(),
            Surface::Inspector(inspector) => inspector.footer(),
            Surface::Itemization(itemization) => itemization.footer(),
            Surface::Picker(picker) => picker.footer(),
            Surface::Tree(tree) => tree.footer(),
            Surface::Files(files) => files.footer(),
        })
    }

    pub fn box_content(&self) -> (Rect, Rect) {
        let window = self.box_areas().2;
        match self.box_footer() {
            Some(footer) => box_window(&footer, window),
            None => (window, Rect { y: window.bottom(), height: 0, ..window }),
        }
    }

    fn render_box(&mut self, frame: &mut Frame) {
        let screen = frame.area();
        let (border, title, window) = self.box_areas();
        let Some(footer) = self.box_footer() else {
            return;
        };
        let (content, below) = box_window(&footer, window);
        let Some(surface) = self.boxes.last_mut() else {
            return;
        };
        let cleared = Rect { x: border.x.saturating_sub(1), width: border.width + 2, ..border }.intersection(screen);
        frame.render_widget(Clear, cleared);
        frame.buffer_mut().set_style(cleared, theme::screen());
        frame.render_widget(Block::bordered().border_set(border::ROUNDED).border_style(fg(P.border_accent)), border);
        let inner = usize::from(border.width.saturating_sub(2));
        let line = Line::styled(format!("├{}┤", "─".repeat(inner)), fg(P.border_accent));
        put(frame.buffer_mut(), border.x, border.y + 2, &line, border.width);
        let buffer = frame.buffer_mut();
        let picker_name;
        let name = match surface {
            Surface::Settings(settings) => {
                settings.render(buffer, content);
                settings.name()
            }
            Surface::Library(library) => {
                library.render(buffer, content);
                library.name()
            }
            Surface::Inspector(inspector) => {
                inspector.render(buffer, content);
                inspector.name()
            }
            Surface::Itemization(itemization) => {
                itemization.render(buffer, content);
                itemization.name()
            }
            Surface::Picker(picker) => {
                picker.render(buffer, content);
                picker_name = picker.name();
                picker_name.as_str()
            }
            Surface::Tree(tree) => {
                tree.render(buffer, content);
                tree.name()
            }
            Surface::Files(files) => {
                files.render(buffer, content);
                files.name()
            }
        };
        draw_footer(buffer, &footer, below);
        let name = truncate(name, title.width.into());
        let style = bold(P.text).add_modifier(Modifier::BOLD);
        put(buffer, title.x, title.y, &Line::styled(name, style), title.width);
    }
}
