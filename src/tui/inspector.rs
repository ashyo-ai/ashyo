
use ashyo::chat::Timestamp;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use super::app::{Action, Command, Generate};
use super::board::LOADING;
use super::format::{self, fitting, wrap};
use super::scroll::{follow_row, scrollbar};
use super::status::bar;
use super::theme::{P, band, bold, fg};

/// The cells the itemization's budget bar takes at most.
const BAR_CELLS: usize = 24;

/// `value`'s text: a string as itself, else its JSON.
fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn parse(json: &str) -> Result<Value, String> {
    serde_json::from_str(json).map_err(|error| error.to_string())
}

/// `text` wrapped to `width`, a line a row.
fn wrapped(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    (wrap(text, width).into_iter())
        .map(|line| Line::styled(line, style))
        .collect()
}

/// Draw `lines` in `window` from `offset`, clamped so the window stays on them, the bar in its
/// last column; returns the offset drawn at.
fn draw_lines(buffer: &mut Buffer, window: Rect, lines: &[Line], offset: usize) -> usize {
    let visible = usize::from(window.height);
    let offset = offset.min(lines.len().saturating_sub(visible));
    let text = window.width.saturating_sub(2);
    for (i, line) in lines.iter().skip(offset).take(visible).enumerate() {
        buffer.set_line(window.x, window.y + i as u16, line, text);
    }
    scrollbar(buffer, window, offset, lines.len());
    offset
}

/// The columns a box's window gives its text: the window less the blank and the bar.
fn text_width(window: Rect) -> usize {
    usize::from(window.width.saturating_sub(2)).max(1)
}

/// A scroll key for a window of `visible` rows: up and down a row, the pages a window, Home and
/// End the whole way; none for any other key.
fn scrolled(offset: usize, key: KeyEvent, visible: usize) -> Option<usize> {
    let page = visible.max(1) as isize;
    let rows = match key.code {
        KeyCode::Up => -1,
        KeyCode::Down => 1,
        KeyCode::PageUp => -page,
        KeyCode::PageDown => page,
        KeyCode::Home => return Some(0),
        KeyCode::End => return Some(usize::MAX),
        _ => return None,
    };
    Some(offset.saturating_add_signed(rows))
}

/// A prompt a generation would send, held until it is sent or canceled; while `loading`, the
/// number of the inspection it waits for, its title and artifact empty.
pub struct Inspector {
    pub title: String,
    pub subtitle: String,
    pub artifact: String,
    pub generate: Generate,
    /// The window's first row.
    pub offset: usize,
    pub loading: Option<u64>,
}

impl Inspector {
    /// The inspector of the prompt `generate` would send, waiting for the inspection numbered
    /// `request`.
    pub fn loading(generate: Generate, request: u64) -> Inspector {
        Inspector {
            title: "Prompt inspector".to_owned(),
            subtitle: String::new(),
            artifact: String::new(),
            generate,
            offset: 0,
            loading: Some(request),
        }
    }

    /// The inspection `json` of the prompt `generate` would send.
    pub fn new(json: &str, generate: Generate) -> Result<Inspector, String> {
        let inspection = parse(json)?;
        let title = match inspection["kind"].as_str() {
            Some("chat_completions_messages") => "Prompt inspector: Chat Completions",
            Some("text_completions_prompt") => "Prompt inspector: Text Completions",
            _ => "Prompt inspector",
        };
        let subtitle = [text(&inspection["provider"]), text(&inspection["model"])]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        Ok(Inspector {
            title: title.to_owned(),
            subtitle,
            artifact: text(&inspection["artifact"]),
            generate,
            offset: 0,
            loading: None,
        })
    }

    pub fn title(&self, columns: usize) -> String {
        let keys = if self.loading.is_some() {
            "esc: cancel"
        } else {
            "enter: send, esc: cancel"
        };
        let mut candidates = Vec::new();
        if self.subtitle.is_empty() {
            candidates.push(format!("{} — {keys}", self.title));
        } else {
            candidates.push(format!("{} — {} — {keys}", self.title, self.subtitle));
            candidates.push(format!("{} — {keys}", self.subtitle));
        }
        candidates.push(keys.to_owned());
        fitting(columns, &candidates)
    }

    /// Enter sends the prompt once it is there, Esc cancels the generation, and the scroll keys
    /// scroll a window of `visible` rows.
    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        match key.code {
            KeyCode::Enter if self.loading.is_some() => Command::None,
            KeyCode::Enter => Command::Do(Action::Generate(self.generate.clone())),
            KeyCode::Esc => Command::Back,
            _ => {
                if let Some(offset) = scrolled(self.offset, key, visible) {
                    self.offset = offset;
                }
                Command::None
            }
        }
    }

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        if self.loading.is_some() {
            buffer.set_line(
                window.x,
                window.y,
                &Line::styled(LOADING, fg(P.muted)),
                window.width,
            );
            return;
        }
        let lines = wrapped(&self.artifact, text_width(window), Style::new());
        self.offset = draw_lines(buffer, window, &lines, self.offset);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Overview,
    Breakdown,
    Prompt,
}

impl View {
    fn name(self) -> &'static str {
        match self {
            View::Overview => "Overview",
            View::Breakdown => "Breakdown",
            View::Prompt => "Prompt as sent",
        }
    }
}

/// A generated message's itemization.
pub struct Itemization {
    pub itemization: Value,
    pub view: View,
    /// The window's first row.
    pub offset: usize,
    /// The highlighted item of the breakdown, and whether the window is to bring it into view.
    pub cursor: usize,
    follow: bool,
    /// The items of the breakdown shown in full.
    pub expanded: Vec<bool>,
}

impl Itemization {
    pub fn new(json: &str) -> Result<Itemization, String> {
        let itemization = parse(json)?;
        let count = itemization["items"].as_array().map_or(0, Vec::len);
        Ok(Itemization {
            itemization,
            view: View::Overview,
            offset: 0,
            cursor: 0,
            follow: false,
            expanded: vec![false; count],
        })
    }

    fn items(&self) -> &[Value] {
        self.itemization["items"]
            .as_array()
            .map_or(&[], Vec::as_slice)
    }

    fn views(&self) -> Vec<View> {
        if self.items().is_empty() {
            return Vec::new();
        }
        let mut views = vec![View::Overview, View::Breakdown];
        if !text(&self.itemization["artifact"]).is_empty() {
            views.push(View::Prompt);
        }
        views
    }

    pub fn title(&self, columns: usize) -> String {
        let keys = match self.view {
            View::Breakdown => "enter: open, esc: close",
            _ => "esc: close",
        };
        if self.views().is_empty() {
            return fitting(
                columns,
                &[format!("Prompt itemization — {keys}"), keys.to_owned()],
            );
        }
        let view = self.view.name();
        fitting(
            columns,
            &[
                format!("Prompt itemization — {view} — {keys}"),
                format!("{view} — {keys}"),
            ],
        )
    }

    /// Tab shows the next view, Esc closes; in the breakdown up and down move the highlight and
    /// Enter opens its item or folds it; the scroll keys scroll a window of `visible` rows.
    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let views = self.views();
        match key.code {
            KeyCode::Esc => return Command::Back,
            KeyCode::Tab if !views.is_empty() => {
                let at = views
                    .iter()
                    .position(|view| *view == self.view)
                    .unwrap_or(0);
                self.view = views[(at + 1) % views.len()];
                self.offset = 0;
            }
            KeyCode::Up | KeyCode::Down if self.view == View::Breakdown => {
                let last = self.items().len().saturating_sub(1);
                self.cursor = if key.code == KeyCode::Up {
                    self.cursor.saturating_sub(1)
                } else {
                    (self.cursor + 1).min(last)
                };
                self.follow = true;
            }
            KeyCode::Enter if self.view == View::Breakdown => {
                if let Some(open) = self.expanded.get_mut(self.cursor) {
                    *open = !*open;
                }
            }
            _ => {
                if let Some(offset) = scrolled(self.offset, key, visible) {
                    self.offset = offset;
                }
            }
        }
        Command::None
    }

    /// Its status over the view shown, wrapped to `width`, and the row the breakdown's
    /// highlighted item starts on.
    fn lines(&self, width: usize) -> (Vec<Line<'static>>, Option<usize>) {
        let it = &self.itemization;
        let mut lines = wrapped(&text(&it["status_label"]), width, bold(P.text));
        lines.extend(wrapped(
            &text(&it["status_description"]),
            width,
            fg(P.muted),
        ));
        lines.push(Line::default());
        if self.views().is_empty() {
            lines.push(Line::raw("Nothing to show for this message."));
            return (lines, None);
        }
        let mut cursor = None;
        match self.view {
            View::Overview => lines.extend(self.overview(width)),
            View::Breakdown => {
                let (breakdown, at) = self.breakdown(width);
                cursor = Some(lines.len() + at);
                lines.extend(breakdown);
            }
            View::Prompt => lines.extend(wrapped(&text(&it["artifact"]), width, Style::new())),
        }
        (lines, cursor)
    }

    /// The view in `window`, scrolled, the breakdown's highlight brought into view after it
    /// moved.
    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let (lines, cursor) = self.lines(text_width(window));
        if let Some(cursor) = cursor.filter(|_| self.follow) {
            let visible = usize::from(window.height);
            self.offset = follow_row(self.offset, cursor, visible, lines.len());
        }
        self.follow = false;
        self.offset = draw_lines(buffer, window, &lines, self.offset);
    }

    fn overview(&self, width: usize) -> Vec<Line<'static>> {
        let it = &self.itemization;
        let row = |label: &str, value: String| {
            Line::from(vec![
                Span::styled(format!("{label}: "), fg(P.muted)),
                Span::raw(value),
            ])
        };
        let mut lines = Vec::new();
        let model = text(&it["model"]);
        let served_model = text(&it["served_model"]);
        let generated = (it["time_created"].as_str())
            .and_then(|time| time.parse().ok())
            .map(|time| format::time(Timestamp(time)))
            .unwrap_or_default();
        let meta = [
            ("Request", text(&it["request_type_label"])),
            ("Provider", text(&it["provider_label"])),
            ("Protocol", text(&it["protocol_label"])),
            ("Model", model.clone()),
            ("Instruct template", text(&it["instruct_template_name"])),
            ("Served by", text(&it["served_provider"])),
            (
                "Served model",
                if served_model == model {
                    String::new()
                } else {
                    served_model
                },
            ),
            ("Persona", text(&it["persona_name"])),
            ("Character", text(&it["character_name"])),
            ("Generated", generated),
        ];
        for (label, value) in meta {
            if !value.is_empty() {
                lines.push(row(label, value));
            }
        }
        let overview = &it["overview"];
        let total = overview["total"].as_f64().unwrap_or(0.0);
        lines.push(Line::default());
        for category in overview["categories"].as_array().into_iter().flatten() {
            let label = text(&category["label"]);
            let label = match category["count"].as_u64() {
                Some(count) if count > 0 => format!("{label} ({count})"),
                _ => label,
            };
            let value = category["total"].as_f64().unwrap_or(0.0);
            let share = if total > 0.0 {
                value / total * 100.0
            } else {
                0.0
            };
            lines.push(row(
                &label,
                format!("{} tokens ({share:.0}%)", thousands(value)),
            ));
            for child in category["children"].as_array().into_iter().flatten() {
                let value = child["total"].as_f64().unwrap_or(0.0);
                lines.push(row(
                    &format!("  {}", text(&child["label"])),
                    thousands(value),
                ));
            }
        }
        let budget = &it["budget"];
        let rows = budget["rows"].as_array().map_or(&[][..], Vec::as_slice);
        let effective = (rows.iter())
            .find(|row| row["key"] == "effective")
            .and_then(|row| row["value"].as_f64())
            .unwrap_or(0.0);
        lines.push(Line::default());
        lines.push(Line::styled("Budget", bold(P.text)));
        if effective > 0.0 {
            let used = budget["used"].as_f64().unwrap_or(total);
            let percent = used / effective * 100.0;
            let label = format!(" Used: {} tokens ({percent:.0}%)", thousands(used));
            let cells = width.saturating_sub(format::width(&label)).min(BAR_CELLS);
            let mut spans = bar(percent, cells);
            spans.push(Span::raw(label));
            lines.push(Line::from(spans));
        }
        let bolded = |line: Line<'static>| line.style(Style::new().add_modifier(Modifier::BOLD));
        lines.push(bolded(row(&text(&overview["label"]), thousands(total))));
        for budget_row in rows {
            let line = row(
                &text(&budget_row["label"]),
                thousands(budget_row["value"].as_f64().unwrap_or(0.0)),
            );
            lines.push(if budget_row["key"] == "remaining" {
                bolded(line)
            } else {
                line
            });
        }
        if budget["over"].as_bool() == Some(true) {
            lines.push(Line::styled("Over budget", bold(P.error)));
        }
        for rejection in it["rejected"].as_array().into_iter().flatten() {
            let label = format!(
                "{} ({})",
                text(&rejection["kind_label"]),
                rejection["count"].as_u64().unwrap_or(0)
            );
            let tokens = rejection["estimate_sum"].as_f64().unwrap_or(0.0);
            lines.push(row(&label, format!("{} tokens", thousands(tokens))));
            lines.push(Line::styled(
                format!("  {}", text(&rejection["policy_label"])),
                fg(P.muted),
            ));
        }
        lines
    }

    fn breakdown(&self, width: usize) -> (Vec<Line<'static>>, usize) {
        let mut lines = Vec::new();
        let mut cursor = 0;
        for (index, item) in self.items().iter().enumerate() {
            let open = self.expanded.get(index).copied().unwrap_or(false);
            let estimate = match item["estimate"]["value"].as_f64() {
                Some(value) => format::count(value.round() as usize, "token"),
                None => "—".to_owned(),
            };
            let content = text(&item["content"]);
            let toggle = if open { "▾" } else { "▸" };
            let mut header = vec![Span::styled(
                format!("{toggle} {} ", text(&item["header"])),
                Style::new().add_modifier(Modifier::BOLD),
            )];
            if !open {
                let preview = format::truncate(&content.replace('\n', " "), 80);
                header.push(Span::styled(preview, fg(P.muted)));
            }
            header.push(Span::raw(format!(" · {estimate}")));
            let mut header = Line::from(header);
            if index == self.cursor {
                cursor = lines.len();
                header = header.style(band());
            }
            lines.push(header);
            if open {
                lines.push(Line::styled(
                    format!(
                        "  {} · {}",
                        text(&item["origin_label"]),
                        text(&item["eviction_label"])
                    ),
                    fg(P.muted),
                ));
                for line in wrap(&content, width.saturating_sub(2)) {
                    lines.push(Line::raw(format!("  {line}")));
                }
            }
        }
        (lines, cursor)
    }
}

/// `value` rounded, its thousands separated by commas.
fn thousands(value: f64) -> String {
    let digits = (value.round() as i64).abs().to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if value < 0.0 {
        out.insert(0, '-');
    }
    out
}
