use ashyo::config::{ColorScheme, Ui};
use ashyo::view::Loading;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::app::{App, Focus, Report, Selection};
use super::chat::Page;
use super::commands::{COMMANDS, argument_hint};
use super::completion::{Dock, LIMIT, LOADING_MODELS, Source, no_models};
use super::format::{cut, spans_width, truncate, width, wrap_words};
use super::scroll::{draw_list, draw_rows, follow_row, scrollbar};
use super::status;
use super::surface::Surface;
use super::tabs;
use super::theme::{self, P, band, bold, fg};

pub const MIN_WIDTH: u16 = 24;
pub const MIN_HEIGHT: u16 = 12;

const MIN_TRANSCRIPT_ROWS: i32 = 5;
const PROMPT_CAP: f64 = 0.40;
const COMPOSER_CHROME: i32 = 2;
const COMPOSER_GUTTER: u16 = 2;
const TRANSCRIPT_GUTTER: u16 = 2;
const NOTE_ROWS: usize = 2;

pub const QUIT_QUESTION: &str = "A generation is running. Quit anyway? [y/N]";
pub const EDIT_QUIT_QUESTION: &str = "A message edit is open. Quit anyway? [y/N]";
pub const BOTH_QUIT_QUESTION: &str = "A generation is running and a message edit is open. Quit anyway? [y/N]";
const QUIT_KEYS: &str = "  y: quit   n / esc: keep working";

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Layout {
    pub transcript: u16,
    pub gap: u16,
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
        let cap = (height / 2 - COMPOSER_CHROME).min(avail - MIN_TRANSCRIPT_ROWS - COMPOSER_CHROME);
        let body = (text as i32).clamp(1, cap.max(1));
        layout.body = body as u16;
        let composer = body + COMPOSER_CHROME;
        let room = avail - composer - MIN_TRANSCRIPT_ROWS;
        if rows > 0 && room >= 1 {
            layout.dock = rows.min(LIMIT).min(room as usize) as u16;
        }
        layout.transcript = (avail - composer - i32::from(layout.dock)).max(0) as u16;
        layout
    }

    pub fn prompt_top(&self) -> u16 {
        self.transcript + self.gap + self.activity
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

pub fn box_areas(screen: Rect, below: u16) -> (Rect, Rect, Rect) {
    let w = screen.width;
    let width = (w * 3 / 4).clamp(24, 24.max(w.saturating_sub(2)));
    let x = w.saturating_sub(width) / 2;
    let border = Rect::new(x + 1, 1, width.saturating_sub(2), below.saturating_sub(1)).intersection(screen);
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
        let wrapped = cut(wrap_words(&note.to_string(), width), room, width);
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
        buffer.set_line(area.x, area.y + i as u16, line, area.width);
    }
}

impl App {
    pub fn scheme(&self) -> ColorScheme {
        (self.boxes.last().and_then(|surface| surface.board()?.previewed_scheme())).unwrap_or(self.ui.color_scheme)
    }

    pub fn too_small(&self) -> bool {
        self.size.0 < MIN_WIDTH || self.size.1 < MIN_HEIGHT
    }

    pub fn text_width(&self) -> usize {
        text_width(self.size.0)
    }

    fn column(&self) -> u16 {
        self.chat().map_or(0, |chat| chat.column(&self.ui)) as u16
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
        if !self.quit_prompt {
            return Vec::new();
        }
        let question = match (self.streaming(), self.editing()) {
            (true, true) => BOTH_QUIT_QUESTION,
            (false, true) => EDIT_QUIT_QUESTION,
            _ => QUIT_QUESTION,
        };
        wrap_words(question, usize::from(self.size.0.saturating_sub(2)))
    }

    fn prompt_footer(&self) -> Vec<Line<'static>> {
        if !self.quit_prompt {
            return Vec::new();
        }
        vec![Line::raw(QUIT_KEYS)]
    }

    pub fn aside(&self) -> Option<Line<'static>> {
        let resting = self.boxes.iter().find_map(|surface| surface.board()?.notice);
        let (text, color) = match (&self.notice, resting) {
            (Some(Report::Failure(message)), _) => (message.clone(), P.error),
            (Some(Report::Notice(message)), _) => (message.clone(), P.muted),
            (None, Some(notice)) => (notice.to_owned(), P.muted),
            (None, None) => {
                let chat = self.chat()?;
                let count = |turns: usize| status::count(turns as i64);
                match (chat.failure_notice(), chat.loading) {
                    (Some(failure), _) => (failure, P.error),
                    (None, Some(Loading::Path(read, total))) => {
                        (format!("loading {}/{} messages", count(read), count(total)), P.muted)
                    }
                    (None, Some(Loading::Branches)) => ("loading other branches".to_owned(), P.muted),
                    (None, None) => return None,
                }
            }
        };
        let row = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ");
        Some(Line::styled(truncate(&row, self.text_width()), fg(color)))
    }

    pub fn transcript_rows(&self) -> usize {
        usize::from(self.layout_with(0).transcript).max(1)
    }

    pub fn box_areas(&self) -> (Rect, Rect, Rect) {
        let layout = self.layout;
        let below = if layout.activity > 0 { layout.prompt_top() - 1 } else { layout.composer_top().saturating_sub(1) };
        box_areas(self.frame_area(), below)
    }

    fn layout_with(&self, dock: usize) -> Layout {
        let prompt = self.quit_prompt.then(|| {
            let chrome = 1 + self.prompt_footer().len() as u16;
            (chrome, self.prompt_lines().len())
        });
        let (refused, composer) = (self.aside().is_some(), self.composer.editor.rows(self.text_width()));
        let mut layout = Layout::new(self.size.1, self.live().is_some(), prompt, refused, composer, dock);
        if !self.boxes.is_empty() {
            layout.gap = layout.body - 1;
            layout.body = 1;
        }
        layout
    }

    pub fn dock_room(&self) -> usize {
        usize::from(self.layout_with(LIMIT).dock)
    }

    pub fn lay_out(&mut self) {
        let width = self.text_width();
        self.composer.editor.set_width(width);
        let rows = self.dock.as_ref().map_or(0, Dock::height);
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
            if let Some(session) = &mut self.shown {
                session.selection = Selection::default();
            }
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
        let status = status::line(self.shown.as_ref(), self.flashed(), area.width.into());
        frame.buffer_mut().set_line(0, self.layout.status_top(), &status, area.width);
        self.render_box(frame);
        self.render_search(frame);
    }

    pub fn search_line(&self) -> Option<(Rect, Rect)> {
        let (taken, line) = if let Some(Surface::Logs(logs)) = self.boxes.last() {
            let (bar, window) = tabs::split(self.box_content().0);
            let line = Rect { width: logs.columns(window), height: window.height.min(1), ..window };
            (bar.union(line), line)
        } else {
            let rows = self.layout.transcript.min(1);
            let line = Rect::new(self.transcript_left(), 0, self.transcript_width() as u16, rows);
            (Rect::new(0, 0, self.size.0, rows), line)
        };
        (line.height > 0).then_some((taken, line))
    }

    fn render_search(&mut self, frame: &mut Frame) {
        let Some((taken, line)) = self.search_line() else {
            self.search = None;
            return;
        };
        let Some(search) = &mut self.search else {
            return;
        };
        let cleared =
            Rect { y: line.y, height: 1, width: (line.right() - taken.x).max(taken.width.saturating_sub(1)), ..taken };
        frame.render_widget(Clear, cleared);
        let buffer = frame.buffer_mut();
        buffer.set_style(cleared, theme::screen());
        search.line(buffer, line);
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
        let region = Rect::new(0, 0, w, self.layout.transcript);
        let scheme = self.scheme();
        let Some((session, look, visible)) = self.session() else {
            let waiting = match (self.saving.first(), self.opening.last()) {
                (Some((_, name)), _) => Some(format!("Saving {name}…")),
                (None, Some((_, name))) => Some(format!("Opening {name}…")),
                (None, None) => None,
            };
            if let Some(text) = waiting {
                let line = Line::styled(text, fg(P.muted));
                frame.buffer_mut().set_line(self.transcript_x(), 0, &line, w.saturating_sub(self.transcript_x()));
            }
            return;
        };
        let view = &mut session.transcript;
        if view.current >= view.matches.len() {
            view.current = 0;
        }
        let follow = view.follow;
        session.lay_out(&look, visible);
        if follow {
            session.follow(&look, visible);
        }
        let mut shown = session.window(&look, visible, scheme);
        if session.confirmation.is_some() && !shown.iter().any(|(_, row, _)| row.marked) {
            session.show_marked(&look, visible);
            shown = session.window(&look, visible, scheme);
        }
        let bounds = session.selection_bounds().filter(|_| session.selection.on);
        let (top, total) = (session.transcript.top, session.transcript.blocks.total());
        let focused = self.focus == Focus::Transcript;
        let left = self.transcript_left();
        let bar = left - TRANSCRIPT_GUTTER;
        let text = self.transcript_width() as u16;
        let buffer = frame.buffer_mut();
        for (i, (spot, row, lit)) in shown.iter().enumerate() {
            let y = i as u16;
            if focused && row.marked && row.x.is_none_or(|x| x as u16 > bar) {
                buffer[(bar, y)].set_symbol("┃").set_style(fg(P.accent));
            }
            let origin = row.x.map_or(left, |x| x as u16);
            let text = if row.x.is_some() { w.saturating_sub(2 + origin) } else { text };
            buffer.set_line(origin, y, &row.line, text);
            for (columns, here) in lit {
                let style = if *here {
                    Style::new().bg(P.accent).fg(P.on_accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().bg(P.search).fg(P.search_text)
                };
                let clip = |column: usize| column.min(usize::from(text)) as u16;
                let (from, to) = (clip(columns.start), clip(columns.end));
                buffer.set_style(Rect::new(origin + from, y, to - from, 1), style);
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
        scrollbar(buffer, Rect { height: self.layout.transcript, ..region }, top, total);
        let anchor = shown.iter().position(|(_, row, _)| row.marked);
        let asked = self.shown.as_mut().and_then(|session| session.confirmation.as_mut());
        if let (Some(asked), Some(y)) = (asked, anchor) {
            asked.popup.draw(buffer, region, (left, y as u16));
        }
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
        let y = self.layout.prompt_top() - 1;
        let x = self.reading().map_or(0, |page| page.x as u16);
        frame.buffer_mut().set_line(x, y, &line, self.size.0 - x);
    }

    fn rule(&self, buffer: &mut Buffer, y: u16) {
        let rule = Line::styled("─".repeat(self.size.0.into()), fg(P.border));
        buffer.set_line(0, y, &rule, self.size.0);
    }

    fn render_prompt(&mut self, frame: &mut Frame) {
        if !self.quit_prompt {
            return;
        }
        let (w, _) = self.size;
        let top = self.layout.prompt_top();
        let buffer = frame.buffer_mut();
        self.rule(buffer, top);
        let prompt = self.prompt_lines();
        let lines: Vec<Line> = prompt.iter().map(|line| Line::raw(line.as_str())).collect();
        let window = Rect::new(0, top + 1, w, self.layout.prompt_content);
        self.prompt_offset = draw_rows(buffer, window, lines.len(), self.prompt_offset, |row| lines[row].clone());
        let footer = top + 1 + self.layout.prompt_content;
        for (i, line) in self.prompt_footer().iter().enumerate() {
            buffer.set_line(0, footer + i as u16, line, w);
        }
    }

    fn render_composer(&mut self, frame: &mut Frame) {
        let (w, _) = self.size;
        let top = self.layout.composer_top();
        let body = usize::from(self.layout.body);
        let text = self.text_width();
        let buffer = frame.buffer_mut();
        if let Some(line) = self.aside() {
            buffer.set_line(COMPOSER_GUTTER, self.layout.refusal_top(), &line, text as u16);
        }
        self.notice_drawn = true;
        self.rule(buffer, top);
        self.rule(buffer, top + 1 + self.layout.body);
        let focused = self.focus == Focus::Composer;
        let editor = &self.composer.editor;
        let rows = editor.layout(text);
        let cursor = editor.cursor_row(text);
        let offset = follow_row(self.composer_offset, cursor, body, rows.len());
        if self.boxes.is_empty() {
            self.composer_offset = offset;
        }
        let hint = (self.dock.is_none() && editor.cursor() == editor.text().len())
            .then(|| argument_hint(COMMANDS, editor.text()))
            .flatten();
        for (i, range) in rows.iter().skip(offset).take(body).enumerate() {
            let y = top + 1 + i as u16;
            if offset + i == 0 {
                let color = if focused { P.accent } else { P.muted };
                buffer.set_line(0, y, &Line::styled("❯ ", fg(color)), COMPOSER_GUTTER);
            }
            let mut line = editor.row(range.clone(), focused);
            if let Some(hint) = &hint
                && offset + i == cursor
            {
                line.spans.push(Span::styled(hint.clone(), fg(P.muted)));
            }
            buffer.set_line(COMPOSER_GUTTER, y, &line, text as u16 + 1);
        }
        let window = Rect::new(0, top + 1, w, self.layout.body);
        scrollbar(buffer, window, offset, rows.len());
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
                Source::Loading(..) => LOADING_MODELS.to_owned(),
                _ => no_models(self.composer.text()),
            };
            buffer.set_line(2, top, &Line::styled(why, fg(P.muted)), text as u16);
            return;
        }
        let tails: Vec<String> = dock.rows.iter().map(|row| row.tail_within(text)).collect();
        let tail_width = tails.iter().map(|tail| width(tail)).max().unwrap_or(0);
        let tail_column = if tail_width > 0 { gap + tail_width } else { 0 };
        let names = dock.rows.iter().map(|row| width(&row.label));
        let name_width = (names.max().unwrap_or(0)).min(text.saturating_sub(tail_column).max(1));
        let description_width = text.saturating_sub(name_width + gap + tail_column);
        let lines: Vec<Line> = (dock.rows.iter().zip(tails).enumerate())
            .map(|(i, (row, tail))| {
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
                    let tail = format!("{tail:>tail_width$}");
                    spans.push(Span::raw(" ".repeat(text.saturating_sub(tail_width + taken))));
                    spans.push(Span::styled(tail, fg(P.muted)));
                }
                Line::from(spans)
            })
            .collect();
        let area = Rect::new(0, top, w, self.layout.dock);
        draw_list(buffer, area, &lines, dock.offset, Some(dock.cursor), Some(band()), false);
    }

    pub fn box_content(&self) -> (Rect, Rect) {
        let window = self.box_areas().2;
        match self.boxes.last().map(|surface| surface.footer()) {
            Some(footer) => box_window(&footer, window),
            None => (window, Rect { y: window.bottom(), height: 0, ..window }),
        }
    }

    fn render_box(&mut self, frame: &mut Frame) {
        let screen = frame.area();
        let (border, title, window) = self.box_areas();
        let Some(footer) = self.boxes.last().map(|surface| surface.footer()) else {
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
        frame.buffer_mut().set_line(border.x, border.y + 2, &line, border.width);
        let buffer = frame.buffer_mut();
        surface.render(buffer, content);
        draw_footer(buffer, &footer, below);
        let name = truncate(&surface.name(), title.width.into());
        let style = bold(P.text).add_modifier(Modifier::BOLD);
        buffer.set_line(title.x, title.y, &Line::styled(name, style), title.width);
    }
}
