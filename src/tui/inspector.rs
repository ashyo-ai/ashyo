//! The prompt inspector and itemization in a box, scrolled as the key help scrolls.

use ashyo::context::{self, ItemizedPrompt, Overview};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use strum::IntoStaticStr;

use super::app::{Action, Command, Generate};
use super::board::LOADING;
use super::format::{self, fitting, wrap};
use super::scroll::{draw_lines, follow_row};
use super::status::bar;
use super::theme::{P, band, bold, fg};

const BAR_CELLS: usize = 24;

fn wrapped(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    (wrap(text, width).into_iter()).map(|line| Line::styled(line, style)).collect()
}

/// The window less the blank and the bar.
fn text_width(window: Rect) -> usize {
    usize::from(window.width.saturating_sub(2)).max(1)
}

/// Up and down a row, pages a window, Home and End the whole way; none for any other key.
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

/// Held until sent or canceled; `loading` is the inspection awaited, title and artifact empty.
pub struct Inspector {
    /// The subtitle is the provider and the model.
    pub title: String,
    pub subtitle: String,
    pub artifact: String,
    pub generate: Generate,
    pub offset: usize,
    pub loading: Option<u64>,
}

impl Inspector {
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

    pub fn new(inspection: ItemizedPrompt, generate: Generate) -> Inspector {
        let inputs = &inspection.snapshot.inputs;
        let subtitle = [Some(inputs.provider.name().to_owned()), inputs.model.clone()]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        Inspector {
            title: format!("Prompt inspector: {}", inputs.protocol.label()),
            subtitle,
            artifact: inspection.artifact,
            generate,
            offset: 0,
            loading: None,
        }
    }

    /// The title dropped first when it does not fit, then the subtitle.
    pub fn title(&self, columns: usize) -> String {
        let keys = if self.loading.is_some() { "esc: cancel" } else { "enter: send, esc: cancel" };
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

    /// Enter sends the prompt once it is there, Esc cancels the generation.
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

    /// The loading row, muted, until the artifact is there.
    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        if self.loading.is_some() {
            buffer.set_line(window.x, window.y, &Line::styled(LOADING, fg(P.muted)), window.width);
            return;
        }
        let lines = wrapped(&self.artifact, text_width(window), Style::new());
        self.offset = draw_lines(buffer, window, &lines, self.offset);
    }
}

/// The itemization's tabs, by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
pub enum View {
    Overview,
    Breakdown,
    #[strum(serialize = "Prompt as sent")]
    Prompt,
}

impl View {
    fn name(self) -> &'static str {
        self.into()
    }
}

pub struct Itemization {
    pub itemization: context::Itemization,
    pub view: View,
    pub offset: usize,
    /// With `follow`, whether the window is to bring it into view.
    pub cursor: usize,
    follow: bool,
    pub expanded: Vec<bool>,
}

impl Itemization {
    pub fn new(itemization: context::Itemization) -> Itemization {
        let count = itemization.prompt.as_ref().map_or(0, |prompt| prompt.items.len());
        Itemization {
            itemization,
            view: View::Overview,
            offset: 0,
            cursor: 0,
            follow: false,
            expanded: vec![false; count],
        }
    }

    /// The prompt, when it itemizes anything.
    fn prompt(&self) -> Option<&ItemizedPrompt> {
        self.itemization.prompt.as_ref().filter(|prompt| !prompt.items.is_empty())
    }

    fn items(&self) -> &[context::Item] {
        self.prompt().map_or(&[], |prompt| &prompt.items)
    }

    /// In tab order; none when it itemizes nothing, Prompt as sent only when it holds the prompt.
    fn views(&self) -> Vec<View> {
        let Some(prompt) = self.prompt() else {
            return Vec::new();
        };
        let mut views = vec![View::Overview, View::Breakdown];
        if !prompt.artifact.is_empty() {
            views.push(View::Prompt);
        }
        views
    }

    /// The title dropped first when it does not fit.
    pub fn title(&self, columns: usize) -> String {
        let keys = match self.view {
            View::Breakdown => "enter: open, esc: close",
            _ => "esc: close",
        };
        if self.views().is_empty() {
            return fitting(columns, &[format!("Prompt itemization — {keys}"), keys.to_owned()]);
        }
        let view = self.view.name();
        fitting(columns, &[format!("Prompt itemization — {view} — {keys}"), format!("{view} — {keys}")])
    }

    /// Tab cycles views, Esc closes; in the breakdown ↑ ↓ move and Enter opens or folds the item.
    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let views = self.views();
        match key.code {
            KeyCode::Esc => return Command::Back,
            KeyCode::Tab if !views.is_empty() => {
                let at = views.iter().position(|view| *view == self.view).unwrap_or(0);
                self.view = views[(at + 1) % views.len()];
                self.offset = 0;
            }
            KeyCode::Up | KeyCode::Down if self.view == View::Breakdown => {
                let last = self.items().len().saturating_sub(1);
                self.cursor =
                    if key.code == KeyCode::Up { self.cursor.saturating_sub(1) } else { (self.cursor + 1).min(last) };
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

    /// Also the row the breakdown's highlighted item starts on.
    fn lines(&self, width: usize) -> (Vec<Line<'static>>, Option<usize>) {
        let status = self.itemization.status;
        let mut lines = wrapped(status.label(), width, bold(P.text));
        lines.extend(wrapped(status.description(), width, fg(P.muted)));
        lines.push(Line::default());
        let Some(prompt) = self.prompt() else {
            lines.push(Line::raw("Nothing to show for this message."));
            return (lines, None);
        };
        let mut cursor = None;
        match self.view {
            View::Overview => lines.extend(overview(prompt, width)),
            View::Breakdown => {
                let (breakdown, at) = self.breakdown(prompt, width);
                cursor = Some(lines.len() + at);
                lines.extend(breakdown);
            }
            View::Prompt => lines.extend(wrapped(&prompt.artifact, width, Style::new())),
        }
        (lines, cursor)
    }

    /// The breakdown's highlight is brought into view after it moved.
    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let (lines, cursor) = self.lines(text_width(window));
        if let Some(cursor) = cursor.filter(|_| self.follow) {
            let visible = usize::from(window.height);
            self.offset = follow_row(self.offset, cursor, visible, lines.len());
        }
        self.follow = false;
        self.offset = draw_lines(buffer, window, &lines, self.offset);
    }

    /// The breakdown: a header, a preview while folded, origin, eviction, trigger, and content once opened.
    fn breakdown(&self, prompt: &ItemizedPrompt, width: usize) -> (Vec<Line<'static>>, usize) {
        let mut lines = Vec::new();
        let mut cursor = 0;
        for (index, item) in prompt.items.iter().enumerate() {
            let open = self.expanded.get(index).copied().unwrap_or(false);
            let estimate = match item.candidate.estimate.value {
                Some(value) => format::count(value.max(0) as usize, "token"),
                None => "—".to_owned(),
            };
            let content = &item.candidate.content;
            let toggle = if open { "▾" } else { "▸" };
            let title = format!("{toggle} {} ", item.presentation.header);
            let estimate = format!(" · {estimate}");
            let room = width.saturating_sub(format::width(&title) + format::width(&estimate));
            let mut header = vec![Span::styled(title, Style::new().add_modifier(Modifier::BOLD))];
            if !open {
                let preview = format::truncate(&content.replace('\n', " "), room.min(80));
                header.push(Span::styled(preview, fg(P.muted)));
            }
            header.push(Span::raw(estimate));
            let mut header = Line::from(header);
            if index == self.cursor {
                cursor = lines.len();
                header = header.style(band());
            }
            lines.push(header);
            if open {
                let presentation = &item.presentation;
                lines.push(Line::styled(
                    format!(
                        "  {} · {} · {}",
                        presentation.origin.label(),
                        presentation.eviction.label(),
                        item.candidate.provenance.trigger.label(),
                    ),
                    fg(P.muted),
                ));
                for line in wrap(content, width.saturating_sub(2)) {
                    lines.push(Line::raw(format!("  {line}")));
                }
            }
        }
        (lines, cursor)
    }
}

/// The overview: sources, composition by category, and budget with its usage bar.
fn overview(prompt: &ItemizedPrompt, width: usize) -> Vec<Line<'static>> {
    let row = |label: &str, value: String| {
        Line::from(vec![Span::styled(format!("{label}: "), fg(P.muted)), Span::raw(value)])
    };
    let snapshot = &prompt.snapshot;
    let inputs = &snapshot.inputs;
    let mut lines = Vec::new();
    let model = inputs.model.clone().unwrap_or_default();
    let served_model = snapshot.served_model.clone().unwrap_or_default();
    let meta = [
        ("Request", snapshot.request_type.label().to_owned()),
        ("Provider", inputs.provider.label().to_owned()),
        ("Protocol", inputs.protocol.label().to_owned()),
        ("Model", model.clone()),
        ("Instruct template", inputs.instruct_template.clone().unwrap_or_default()),
        ("Served by", snapshot.served_provider.clone().unwrap_or_default()),
        ("Served model", if served_model == model { String::new() } else { served_model }),
        ("Persona", inputs.persona.clone()),
        ("Character", inputs.character.clone()),
        ("Generated", format::time(snapshot.time_created)),
    ];
    for (label, value) in meta {
        if !value.is_empty() {
            lines.push(row(label, value));
        }
    }
    let overview = &prompt.overview;
    let total = overview.total as f64;
    lines.push(Line::default());
    for category in &overview.categories {
        let label = match category.count {
            Some(count) if count > 0 => format!("{} ({count})", category.key.label()),
            _ => category.key.label().to_owned(),
        };
        let value = category.total as f64;
        let share = if total > 0.0 { value / total * 100.0 } else { 0.0 };
        lines.push(row(&label, format!("{} tokens ({share:.0}%)", thousands(value))));
        for child in &category.children {
            lines.push(row(&format!("  {}", child.kind.overview_label()), thousands(child.total as f64)));
        }
    }
    lines.push(Line::default());
    lines.push(Line::styled("Budget", bold(P.text)));
    let bolded = |line: Line<'static>| line.style(Style::new().add_modifier(Modifier::BOLD));
    if let Some(budget) = &prompt.budget
        && budget.budget.effective > 0
    {
        let used = budget.used as f64;
        let percent = used / budget.budget.effective as f64 * 100.0;
        let label = format!(" Used: {} tokens ({percent:.0}%)", thousands(used));
        let cells = width.saturating_sub(format::width(&label)).min(BAR_CELLS);
        let mut spans = bar(percent, cells);
        spans.push(Span::raw(label));
        lines.push(Line::from(spans));
    }
    lines.push(bolded(row(Overview::LABEL, thousands(total))));
    if let Some(budget) = &prompt.budget {
        let rows = budget.rows();
        for (index, budget_row) in rows.iter().enumerate() {
            let line = row(budget_row.label, thousands(budget_row.value as f64));
            lines.push(if index + 1 == rows.len() { bolded(line) } else { line });
        }
        if budget.over {
            lines.push(Line::styled("Over budget", bold(P.error)));
        }
    }
    for run in &snapshot.plan.rejected {
        let label = format!("{} ({})", run.kind.label(), run.count);
        lines.push(row(&label, format!("{} tokens", thousands(run.estimate_sum as f64))));
        lines.push(Line::styled(format!("  {}", run.strategy.label()), fg(P.muted)));
    }
    lines
}

/// Rounded, thousands separated by commas.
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
