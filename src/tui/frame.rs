
use ashyo::config::ColorScheme;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::app::{App, Docked, Focus, Surface};
use super::commands::{COMMANDS, argument_hint};
use super::completion::{LIMIT, LOADING_MODELS, NO_MODELS, Source};
use super::format::{truncate, width, wrap_words};
use super::scroll::{follow_row, scrollbar};
use super::theme::{self, P, band, bold, fg};
use super::transcript::{DELETE_KEYS, DELETE_QUESTION, line_text, matches};
use super::{keyshelp, status};

/// The smallest terminal the frame is drawn on.
pub const MIN_WIDTH: u16 = 24;
pub const MIN_HEIGHT: u16 = 12;

/// The rows the transcript keeps whatever else takes rows.
const MIN_TRANSCRIPT_ROWS: i32 = 5;
/// The share of the rows a docked prompt takes at most.
const PROMPT_CAP: f64 = 0.40;
/// The rows the composer's text takes at most before it scrolls.
const COMPOSER_MAX_ROWS: i32 = 5;
/// The composer's two rules.
const COMPOSER_CHROME: i32 = 2;
/// The columns left of the composer's text: the `❯` on its first row, blanks after.
const COMPOSER_GUTTER: u16 = 2;
/// The columns left of the transcript's text: its mark, and a blank.
const TRANSCRIPT_GUTTER: u16 = 2;

/// What the quit prompt asks, and its keys.
pub const QUIT_QUESTION: &str = "A generation is running. Quit anyway? [y/N]";
const QUIT_KEYS: &str = "  y: quit   n / esc: keep working";

/// The spinner the activity row turns, a frame every 120 milliseconds.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// The rows each part of the frame takes, top to bottom.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Layout {
    pub transcript: u16,
    /// The activity row and the blank over it, while a generation runs.
    pub activity: u16,
    /// The docked prompt: its rule, its content, and its keys.
    pub prompt: u16,
    pub prompt_content: u16,
    /// The composer's text rows, between its rules.
    pub body: u16,
    pub dock: u16,
}

impl Layout {
    /// Lay out a terminal of `height` rows: the status row, the activity row's two while
    /// `active`, a docked prompt of `prompt` chrome and content rows capped at 40% and never
    /// taking the transcript's five, the composer's `text` rows up to five, and the dock's `rows`
    /// up to its limit in what is left.
    pub fn new(
        height: u16,
        active: bool,
        prompt: Option<(u16, usize)>,
        text: usize,
        rows: usize,
    ) -> Layout {
        let height = i32::from(height);
        let activity = if active { 2 } else { 0 };
        let mut avail = height - 1 - activity;
        let mut layout = Layout {
            activity: activity as u16,
            ..Layout::default()
        };
        if let Some((chrome, content)) = prompt {
            let chrome = i32::from(chrome);
            let cap = ((f64::from(height) * PROMPT_CAP) as i32)
                .min(avail - MIN_TRANSCRIPT_ROWS - (COMPOSER_CHROME + 1));
            let rows = (chrome + content as i32).clamp(chrome, chrome.max(cap));
            layout.prompt = rows as u16;
            layout.prompt_content = (rows - chrome) as u16;
        }
        avail -= i32::from(layout.prompt);
        let cap = COMPOSER_MAX_ROWS.min(avail - MIN_TRANSCRIPT_ROWS - COMPOSER_CHROME);
        let body = (text as i32).clamp(1, cap.max(1));
        layout.body = body as u16;
        let composer = body + COMPOSER_CHROME;
        let room = height - 1 - i32::from(layout.prompt) - composer - MIN_TRANSCRIPT_ROWS;
        if rows > 0 && room >= 1 {
            layout.dock = rows.min(LIMIT).min(room as usize) as u16;
        }
        layout.transcript = (avail - composer - i32::from(layout.dock)).max(0) as u16;
        layout
    }

    pub fn prompt_top(&self) -> u16 {
        self.transcript + self.activity
    }

    pub fn composer_top(&self) -> u16 {
        self.prompt_top() + self.prompt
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

/// The box a surface is drawn in: three quarters of the screen, centered, never smaller than a
/// title and a row need nor larger than the screen. Returns its border's rectangle, one column
/// in from each side, and within it, one column of padding in, its title row and its window,
/// under the title and a blank row.
pub fn box_areas(screen: Rect) -> (Rect, Rect, Rect) {
    let (w, h) = (screen.width, screen.height);
    let width = (w * 3 / 4).clamp(24, 24.max(w.saturating_sub(2)));
    let height = (h * 3 / 4).clamp(6, 6.max(h.saturating_sub(2)));
    let x = w.saturating_sub(width) / 2;
    let y = h.saturating_sub(height) / 2;
    let border = Rect::new(x + 1, y, width.saturating_sub(2), height).intersection(screen);
    let content = Rect::new(
        border.x + 2,
        border.y + 1,
        border.width.saturating_sub(4),
        border.height.saturating_sub(2),
    );
    let title = Rect {
        height: 1,
        ..content
    };
    let window = Rect {
        y: content.y + 2,
        height: content.height.saturating_sub(2),
        ..content
    };
    (border, title, window)
}

/// `line` put at `x`, `y`, cut to `columns`.
fn put(buffer: &mut Buffer, x: u16, y: u16, line: &Line, columns: u16) {
    buffer.set_line(x, y, line, columns);
}

impl App {
    /// The scheme the screen is drawn in: the one the color scheme list highlights while it is
    /// up, else the preferences'.
    pub fn scheme(&self) -> ColorScheme {
        let previewed = match self.boxes.last() {
            Some(Surface::Settings(settings)) => settings.previewed_scheme(),
            _ => None,
        };
        previewed.unwrap_or(self.ui.color_scheme)
    }

    /// Whether the terminal is too small to draw the frame on, and input is held.
    pub fn too_small(&self) -> bool {
        self.size.0 < MIN_WIDTH || self.size.1 < MIN_HEIGHT
    }

    /// The columns the transcript's and the composer's text take: the width less the scrollbar,
    /// the blank before it, and the gutter.
    pub fn text_width(&self) -> usize {
        usize::from(self.size.0.saturating_sub(2 + COMPOSER_GUTTER))
    }

    /// The docked prompt's content, wrapped to its width: the quit prompt's question over
    /// whatever else is docked, the deletion's question, and nothing for the actions, which are
    /// all rows.
    pub fn prompt_lines(&self) -> Vec<String> {
        let question = match &self.docked {
            _ if self.quit_prompt.is_some() => QUIT_QUESTION,
            Some(Docked::Delete(_)) => DELETE_QUESTION,
            _ => return Vec::new(),
        };
        wrap_words(question, usize::from(self.size.0.saturating_sub(2)))
    }

    /// The docked prompt's rows under its content: its keys, or one row an action.
    fn prompt_footer(&self) -> Vec<Line<'static>> {
        let keys = match &self.docked {
            _ if self.quit_prompt.is_some() => QUIT_KEYS,
            Some(Docked::Delete(_)) => DELETE_KEYS,
            Some(Docked::Actions { turn, cursor }) => {
                return (self.docked_actions(turn).iter().enumerate())
                    .map(|(i, action)| {
                        if i == *cursor {
                            Line::from(vec![
                                Span::styled("❯ ", bold(P.accent)),
                                Span::raw(action.label()),
                            ])
                        } else {
                            Line::raw(format!("  {}", action.label()))
                        }
                    })
                    .collect();
            }
            None => return Vec::new(),
        };
        vec![Line::raw(keys)]
    }

    /// The rows the composer takes: its text's, or the two rows selecting turns reads.
    fn composer_text_rows(&self) -> usize {
        match self.chat.as_ref().and_then(|chat| chat.selection_lines()) {
            Some(_) => 2,
            None => self.composer.editor.rows(self.text_width()),
        }
    }

    /// The layout of the frame as it stands, the dock given `dock` rows.
    fn layout_with(&self, dock: usize) -> Layout {
        let prompt = self.docked_prompt().then(|| {
            let chrome = 1 + self.prompt_footer().len() as u16;
            (chrome, self.prompt_lines().len())
        });
        Layout::new(
            self.size.1,
            self.live().is_some(),
            prompt,
            self.composer_text_rows(),
            dock,
        )
    }

    /// The rows a dock opening now would have: none when the terminal has no room for one.
    pub fn dock_room(&self) -> usize {
        let layout = self.layout_with(0);
        let taken = 1 + layout.prompt + layout.composer_rows() + MIN_TRANSCRIPT_ROWS as u16;
        usize::from(self.size.1.saturating_sub(taken)).min(LIMIT)
    }

    /// Lay the frame out for its size and what it holds, closing a dock it has no room for.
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

    /// Draw the frame on `frame`, laid out for its size, in the scheme shown, every cell
    /// painted in its base first.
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
                line.spans
                    .splice(0..0, [Span::styled("find", fg(P.accent)), Span::raw(" / ")]);
                line
            }
            None => status::line(self.chat.as_ref(), self.notice.as_ref(), area.width.into()),
        };
        put(
            frame.buffer_mut(),
            0,
            self.layout.status_top(),
            &status,
            area.width,
        );
        self.render_box(frame);
    }

    /// A notice naming each dimension that is short, centered both ways.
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
        let text = format!(
            "Terminal too small: need at least {}. Please resize.",
            short.join(" and ")
        );
        let lines: Vec<Line> = wrap_words(&text, w.into())
            .into_iter()
            .map(|line| Line::styled(line, fg(P.error)).alignment(Alignment::Center))
            .collect();
        let top = h.saturating_sub(lines.len() as u16) / 2;
        let rect = Rect::new(0, top, w, h - top).intersection(area);
        frame.render_widget(Paragraph::new(lines), rect);
    }

    /// The shown chat's transcript; nothing while no chat is shown.
    fn render_transcript(&mut self, frame: &mut Frame) {
        let (w, _) = self.size;
        let visible = usize::from(self.layout.transcript);
        let region = Rect::new(0, 0, w, self.layout.transcript);
        let Some(chat) = &self.chat else {
            self.transcript.rows = Default::default();
            return;
        };
        let focused = self.focus == Focus::Transcript;
        let rows = chat.rows(self.text_width(), focused, self.now(), &self.ui);
        let total = rows.rows.len();
        let last = total.saturating_sub(visible);
        let text = self.text_width() as u16;
        let (start, end) = self.selection_bounds();
        let view = &mut self.transcript;
        if view.follow {
            view.follow = false;
            let marked = rows.rows.iter().position(|row| row.marked);
            if let Some(cursor) = rows.cursor {
                view.offset = follow_row(view.offset, cursor, visible, total);
                view.pinned = view.offset >= last;
            } else if let Some(start) = marked {
                let end = start
                    + rows.rows[start..]
                        .iter()
                        .take_while(|row| row.marked)
                        .count();
                view.offset = if end - start > visible {
                    start
                } else {
                    view.offset.min(start).max(end.saturating_sub(visible))
                };
                view.pinned = view.offset >= last;
            }
        }
        if view.pinned {
            view.offset = last;
        }
        view.offset = view.offset.min(last);
        view.matches = super::transcript::find(&rows, &view.query);
        if view.current >= view.matches.len() {
            view.current = 0;
        }
        let current = view.matches.get(view.current).copied();
        let buffer = frame.buffer_mut();
        for (i, row) in rows.rows.iter().skip(view.offset).take(visible).enumerate() {
            let y = i as u16;
            if focused && row.marked {
                buffer[(0, y)].set_symbol("┃").set_style(fg(P.accent));
            }
            put(buffer, TRANSCRIPT_GUTTER, y, &row.line, text);
            let index = view.offset + i;
            let shown = line_text(&row.line);
            for (n, found) in matches(&shown, &view.query).into_iter().enumerate() {
                let from = width(&shown[..found.start]).min(usize::from(text)) as u16;
                let to = width(&shown[..found.end]).min(usize::from(text)) as u16;
                let style = if n == 0 && current == Some(index) {
                    Style::new()
                        .bg(P.selected_bg)
                        .fg(P.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().bg(P.selected_bg).fg(P.text)
                };
                let cells = Rect::new(TRANSCRIPT_GUTTER + from, y, to - from, 1);
                buffer.set_style(cells, style);
            }
            if self.selection.on && row.source.is_some() && (start.0..=end.0).contains(&index) {
                let row_width = width(&row.line.to_string());
                let from = if index == start.0 { start.1 } else { 0 };
                let to = if index == end.0 { end.1 + 1 } else { row_width };
                let to = to.min(row_width).min(usize::from(text));
                if from < to {
                    let cells =
                        Rect::new(TRANSCRIPT_GUTTER + from as u16, y, (to - from) as u16, 1);
                    buffer.set_style(cells, Style::new().bg(P.selection));
                }
            }
        }
        scrollbar(
            buffer,
            Rect {
                height: self.layout.transcript,
                ..region
            },
            view.offset,
            total,
        );
        view.rows = rows;
    }

    /// The selection's ends, the earlier first.
    pub fn selection_bounds(&self) -> ((usize, usize), (usize, usize)) {
        let (a, b) = (self.selection.anchor, self.selection.head);
        if b < a { (b, a) } else { (a, b) }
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
        put(frame.buffer_mut(), 0, y, &line, self.size.0);
    }

    /// A rule the width of the screen at row `y`.
    fn rule(&self, buffer: &mut Buffer, y: u16) {
        let rule = Line::styled("─".repeat(self.size.0.into()), fg(P.border));
        put(buffer, 0, y, &rule, self.size.0);
    }

    /// The docked prompt: a bare rule, the question in its window, and its keys; or the rule and
    /// the actions, one a row, the highlighted one behind the `❯` on the band.
    fn render_prompt(&mut self, frame: &mut Frame) {
        if !self.docked_prompt() {
            return;
        }
        let (w, _) = self.size;
        let top = self.layout.prompt_top();
        let buffer = frame.buffer_mut();
        self.rule(buffer, top);
        let lines = self.prompt_lines();
        let visible = usize::from(self.layout.prompt_content);
        self.prompt_offset = self.prompt_offset.min(lines.len().saturating_sub(visible));
        for (i, line) in lines
            .iter()
            .skip(self.prompt_offset)
            .take(visible)
            .enumerate()
        {
            put(
                buffer,
                0,
                top + 1 + i as u16,
                &Line::raw(line.as_str()),
                w - 2,
            );
        }
        let window = Rect::new(0, top + 1, w, self.layout.prompt_content);
        scrollbar(buffer, window, self.prompt_offset, lines.len());
        let footer = top + 1 + self.layout.prompt_content;
        let chosen = match &self.docked {
            Some(Docked::Actions { cursor, .. }) if self.quit_prompt.is_none() => Some(*cursor),
            _ => None,
        };
        for (i, line) in self.prompt_footer().iter().enumerate() {
            let y = footer + i as u16;
            if chosen == Some(i) {
                buffer.set_style(Rect::new(0, y, w, 1), band());
            }
            put(buffer, 0, y, line, w);
        }
    }

    /// The composer: its text between two rules behind the `❯` gutter, the argument hint after
    /// the cursor, and its bar once the text is taller than its window.
    fn render_composer(&mut self, frame: &mut Frame) {
        let (w, _) = self.size;
        let top = self.layout.composer_top();
        let body = usize::from(self.layout.body);
        let text = self.text_width();
        let buffer = frame.buffer_mut();
        self.rule(buffer, top);
        self.rule(buffer, top + 1 + self.layout.body);
        if let Some(lines) = self.chat.as_ref().and_then(|chat| chat.selection_lines()) {
            for (i, line) in lines.iter().take(body).enumerate() {
                put(
                    buffer,
                    COMPOSER_GUTTER,
                    top + 1 + i as u16,
                    line,
                    text as u16,
                );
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
        for (i, range) in rows
            .iter()
            .skip(self.composer_offset)
            .take(body)
            .enumerate()
        {
            let y = top + 1 + i as u16;
            if self.composer_offset + i == 0 {
                let color = if focused { P.accent } else { P.muted };
                put(
                    buffer,
                    0,
                    y,
                    &Line::styled("❯ ", fg(color)),
                    COMPOSER_GUTTER,
                );
            }
            let mut line = editor.row(range.clone(), focused);
            if let Some(hint) = &hint
                && self.composer_offset + i == cursor
            {
                line.spans.push(Span::styled(hint.clone(), fg(P.muted)));
            }
            // The blank before the bar holds the cursor past a row the text fills.
            put(buffer, COMPOSER_GUTTER, y, &line, text as u16 + 1);
        }
        let window = Rect::new(0, top + 1, w, self.layout.body);
        scrollbar(buffer, window, self.composer_offset, rows.len());
    }

    /// The dock under the composer: each row's label, its description beside it, muted but on
    /// the highlighted row, and its tail right-aligned at the end in a column as wide as the
    /// widest, muted on every row; the highlighted row behind the `❯` on the band. A model
    /// picker listing nothing says so, muted, and one still loading says that.
    fn render_dock(&self, frame: &mut Frame) {
        let Some(dock) = &self.dock else {
            return;
        };
        let (w, _) = self.size;
        let top = self.layout.dock_top();
        let visible = usize::from(self.layout.dock);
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
        for (i, row) in dock.rows.iter().enumerate().skip(dock.offset).take(visible) {
            let y = top + (i - dock.offset) as u16;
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
                let taken: usize = spans.iter().map(|span| width(&span.content)).sum();
                let tail = format!("{:>tail_width$}", row.tail);
                spans.push(Span::raw(
                    " ".repeat((text - tail_width).saturating_sub(taken)),
                ));
                spans.push(Span::styled(tail, fg(P.muted)));
            }
            if chosen {
                buffer.set_style(Rect::new(0, y, w - 1, 1), band());
                put(buffer, 0, y, &Line::styled("❯ ", bold(P.accent)), 2);
            }
            put(buffer, 2, y, &Line::from(spans), text as u16);
        }
        scrollbar(
            buffer,
            Rect::new(0, top, w, self.layout.dock),
            dock.offset,
            dock.rows.len(),
        );
    }

    /// The top box: its rounded border, its bold title, and the surface in its window.
    fn render_box(&mut self, frame: &mut Frame) {
        let screen = frame.area();
        let (border, title, window) = box_areas(screen);
        let enhanced = self.keyboard_enhanced;
        let inspector = self.chat.as_ref().is_some_and(|chat| chat.inspector);
        let Some(surface) = self.boxes.last_mut() else {
            return;
        };
        let cleared = Rect {
            x: border.x.saturating_sub(1),
            width: border.width + 2,
            ..border
        }
        .intersection(screen);
        frame.render_widget(Clear, cleared);
        frame.buffer_mut().set_style(cleared, theme::screen());
        frame.render_widget(
            Block::bordered()
                .border_set(border::ROUNDED)
                .border_style(fg(P.border_accent)),
            border,
        );
        let heading = match surface {
            Surface::Keys(offset) => {
                let width = usize::from(window.width.saturating_sub(2));
                let lines = keyshelp::lines(width, enhanced, inspector);
                let visible = usize::from(window.height);
                *offset = (*offset).min(lines.len().saturating_sub(visible));
                let buffer = frame.buffer_mut();
                for (i, line) in lines.iter().skip(*offset).take(visible).enumerate() {
                    let line = Line::raw(line.as_str());
                    put(
                        buffer,
                        window.x,
                        window.y + i as u16,
                        &line,
                        window.width - 2,
                    );
                }
                scrollbar(buffer, window, *offset, lines.len());
                if lines.len() > visible {
                    "keys — ↑↓ scroll, esc: close"
                } else {
                    "keys — esc: close"
                }
            }
            Surface::Settings(settings) => {
                settings.render(frame.buffer_mut(), window);
                &settings.title(title.width.into())
            }
            Surface::Library(library) => {
                library.render(frame.buffer_mut(), window);
                &library.title(title.width.into())
            }
            Surface::Inspector(inspector) => {
                inspector.render(frame.buffer_mut(), window);
                &inspector.title(title.width.into())
            }
            Surface::Itemization(itemization) => {
                itemization.render(frame.buffer_mut(), window);
                &itemization.title(title.width.into())
            }
            Surface::Picker(picker) => {
                picker.render(frame.buffer_mut(), window);
                &picker.title(title.width.into())
            }
            Surface::Tree(tree) => {
                tree.render(frame.buffer_mut(), window);
                &tree.title(title.width.into())
            }
        };
        let heading = truncate(heading, title.width.into());
        let style = bold(P.text).add_modifier(Modifier::BOLD);
        put(
            frame.buffer_mut(),
            title.x,
            title.y,
            &Line::styled(heading, style),
            title.width,
        );
    }
}
