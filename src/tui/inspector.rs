use std::borrow::Cow;

use ashyo::context::{self, EvictionStrategy, ItemizedPrompt, Overview, SkipReason};
use ashyo::runtime::{self, Answer, Preview, Runtime};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::app::{Action, Command, Generate};
use super::board::LOADING;
use super::format::{self, wrap, wrap_ranges};
use super::frame::Footer;
use super::reader::{Built, Reader, Rows, scrolled};
use super::scroll::{PAD, follow_row};
use super::status::percent_of;
use super::surface::{Answered, Pane};
use super::tabs;
use super::theme::{P, bold, fg, highlight};

const BAR_CELLS: usize = 24;

const VIEWS: [(View, &str); 3] =
    [(View::Overview, "Overview"), (View::Breakdown, "Breakdown"), (View::Prompt, "Prompt as sent")];

const MOVED_NOTE: &str =
    "Moved after it was generated. This is the context it was generated from, not its context now.";

fn wrapped(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    (wrap(text, width).into_iter()).map(|line| Line::styled(line, style)).collect()
}

pub struct Inspector {
    pub preview: Option<Box<Preview>>,
    pub generate: Generate,
    pub offset: usize,
    pub loading: Option<u64>,
    rows: Rows,
}

impl Inspector {
    pub fn loading(generate: Generate, request: u64) -> Inspector {
        Inspector { preview: None, generate, offset: 0, loading: Some(request), rows: Rows::default() }
    }

    pub fn new(preview: Preview, generate: Generate) -> Inspector {
        Inspector { preview: Some(Box::new(preview)), generate, offset: 0, loading: None, rows: Rows::default() }
    }
}

impl Pane for Inspector {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed("Prompt inspector")
    }

    fn footer(&self) -> Footer {
        let keys = if self.loading.is_some() { "esc: cancel" } else { "enter: send, esc: cancel" };
        Footer::keys(keys)
    }

    fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        if self.loading.is_some() {
            buffer.set_line(window.x, window.y, &Line::styled(LOADING, fg(P.muted)), window.width);
            return;
        }
        let artifact = self.preview.as_ref().map_or("", |preview| preview.prompt.artifact.as_str());
        if !self.rows.fits(window) {
            self.rows = Rows::fitted(window, |width| (Vec::new(), None, wrap_ranges(artifact, width)));
        }
        self.offset = self.rows.draw(buffer, window, artifact, self.offset);
    }

    fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        match key.code {
            KeyCode::Enter => match &self.preview {
                Some(preview) => Command::Do(Action::Previewed(self.generate.clone(), preview.clone())),
                None => Command::None,
            },
            KeyCode::Esc => Command::Back,
            _ => {
                if let Some(offset) = scrolled(self.offset, key, visible) {
                    self.offset = offset;
                }
                Command::None
            }
        }
    }

    fn wheel(&mut self, _x: u16, _y: u16, rows: isize, _window: Rect) {
        self.offset = self.offset.saturating_add_signed(rows);
    }

    fn awaits(&self, request: u64) -> bool {
        self.loading == Some(request)
    }

    fn answer(&mut self, _runtime: &Runtime, answer: runtime::Result<Answer>) -> Answered {
        match answer {
            Ok(Answer::Inspection(inspection)) => {
                *self = Inspector::new(*inspection, self.generate.clone());
                Answered::Kept
            }
            Ok(_) => Answered::Kept,
            Err(e) => Answered::Closed(e),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Overview,
    Breakdown,
    Prompt,
}

pub struct Itemization {
    pub inspected: context::Itemization,
    pub view: View,
    pub reader: Reader,
    pub cursor: usize,
    follow: bool,
    pub expanded: Vec<bool>,
}

fn prompted(itemization: &context::Itemization) -> Option<&ItemizedPrompt> {
    itemization.prompt.as_ref().filter(|prompt| !prompt.items.is_empty())
}

fn artifact(itemization: &context::Itemization) -> &str {
    prompted(itemization).map_or("", |prompt| &prompt.artifact)
}

impl Itemization {
    pub fn new(itemization: context::Itemization) -> Itemization {
        let count = itemization.prompt.as_ref().map_or(0, |prompt| prompt.items.len());
        Itemization {
            inspected: itemization,
            view: View::Overview,
            reader: Reader::default(),
            cursor: 0,
            follow: false,
            expanded: vec![false; count],
        }
    }

    fn prompt(&self) -> Option<&ItemizedPrompt> {
        prompted(&self.inspected)
    }

    fn items(&self) -> &[context::Item] {
        self.prompt().map_or(&[], |prompt| &prompt.items)
    }

    fn available(&self, view: View) -> bool {
        match view {
            View::Overview => true,
            View::Breakdown => self.prompt().is_some(),
            View::Prompt => !artifact(&self.inspected).is_empty(),
        }
    }

    fn tabs(&self) -> Vec<(&'static str, bool)> {
        VIEWS.iter().map(|&(view, label)| (label, self.available(view))).collect()
    }

    fn current(&self) -> usize {
        VIEWS.iter().position(|&(view, _)| view == self.view).unwrap_or(0)
    }

    fn show(&mut self, at: usize) {
        if at == self.current() {
            return;
        }
        self.view = VIEWS[at].0;
        self.reader = Reader::default();
    }

    fn lines(&self, width: usize) -> Built {
        let status = self.inspected.status;
        let mut lines = wrapped(status.label(), width, bold(P.text));
        lines.extend(wrapped(status.description(), width, fg(P.muted)));
        if self.inspected.moved && self.inspected.prompt.is_some() {
            lines.extend(wrapped(MOVED_NOTE, width, fg(P.muted)));
        }
        lines.push(Line::default());
        let Some(prompt) = self.prompt() else {
            lines.push(Line::raw("Nothing to show for this message."));
            return (lines, None, Vec::new());
        };
        let mut cursor = None;
        let mut rows = Vec::new();
        match self.view {
            View::Overview => lines.extend(overview(prompt, width)),
            View::Breakdown => {
                let (breakdown, at) = self.breakdown(prompt, width);
                cursor = Some(lines.len() + at);
                lines.extend(breakdown);
            }
            View::Prompt => rows = wrap_ranges(&prompt.artifact, width),
        }
        (lines, cursor, rows)
    }

    fn fit(&mut self, window: Rect) {
        if !self.reader.rows.fits(window) {
            self.reader.rows = Rows::fitted(window, |width| self.lines(width.max(1)));
        }
        let (visible, total) = (usize::from(window.height), self.reader.rows.total());
        if let (true, Some(cursor)) = (std::mem::take(&mut self.follow), self.reader.rows.cursor) {
            self.reader.offset = follow_row(self.reader.offset, cursor, visible, total);
        }
        self.reader.offset = self.reader.offset.min(total.saturating_sub(visible));
    }

    pub fn select_all(&mut self) {
        self.reader.select_all(artifact(&self.inspected));
    }

    fn breakdown(&self, prompt: &ItemizedPrompt, width: usize) -> (Vec<Line<'static>>, usize) {
        let (width, pad) = (width.saturating_sub(usize::from(2 * PAD)), " ".repeat(usize::from(PAD)));
        let mut lines = Vec::new();
        let mut cursor = 0;
        for (index, item) in prompt.items.iter().enumerate() {
            let open = self.expanded.get(index).copied().unwrap_or(false);
            let mut estimate = match item.candidate.estimate.value {
                Some(value) => format::count(value.max(0) as usize, "token"),
                None => "—".to_owned(),
            };
            let content = &item.candidate.content;
            let toggle = if open { "▼" } else { "▶" };
            let mut title = format!("{toggle} {} ", item.presentation.header);
            title.truncate(format::fitting(&title, width));
            estimate.truncate(format::fitting(&estimate, width - format::width(&title)));
            let room = width.saturating_sub(format::width(&title) + 1 + format::width(&estimate));
            let preview = if open { String::new() } else { format::truncate(&content.replace('\n', " "), room) };
            let used = format::width(&title) + format::width(&preview) + format::width(&estimate);
            let header = vec![
                Span::raw(pad.clone()),
                Span::styled(title, Style::new().add_modifier(Modifier::BOLD)),
                Span::styled(preview, fg(P.muted)),
                Span::raw(" ".repeat(width.saturating_sub(used))),
                Span::raw(format!("{estimate}{pad}")),
            ];
            let mut header = Line::from(header);
            if index == self.cursor {
                cursor = lines.len();
                header.spans.iter_mut().for_each(|span| span.style = span.style.patch(highlight()));
            }
            lines.push(header);
            if open {
                let eviction = item.presentation.eviction.label();
                let provenance =
                    format!("{} · {eviction} · {}", item.origin(), item.candidate.provenance.trigger_label());
                for line in wrap(&provenance, width.saturating_sub(2)) {
                    lines.push(Line::styled(format!("{pad}  {line}"), fg(P.muted)));
                }
                for line in wrap(content, width.saturating_sub(2)) {
                    lines.push(Line::raw(format!("{pad}  {line}")));
                }
            }
        }
        (lines, cursor)
    }
}

impl Pane for Itemization {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed("Prompt itemization")
    }

    fn footer(&self) -> Footer {
        let keys = match self.view {
            View::Breakdown => "enter: open, esc: close",
            _ => "esc: close",
        };
        Footer::keys(keys)
    }

    fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let (bar, window) = tabs::split(window);
        tabs::draw(buffer, bar, &self.tabs(), self.current());
        self.fit(window);
        let artifact = artifact(&self.inspected);
        self.reader.rows.draw(buffer, window, artifact, self.reader.offset);
        self.reader.paint_selection(buffer, window, artifact);
    }

    fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let visible = visible.saturating_sub(1);
        match key.code {
            KeyCode::Esc => return Command::Back,
            KeyCode::Tab if key.modifiers.is_empty() => self.show(tabs::next(&self.tabs(), self.current())),
            KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL && self.view == View::Prompt => {
                self.select_all();
            }
            KeyCode::Up | KeyCode::Down if self.view == View::Breakdown => {
                let last = self.items().len().saturating_sub(1);
                let cursor =
                    if key.code == KeyCode::Up { self.cursor.saturating_sub(1) } else { (self.cursor + 1).min(last) };
                if cursor != self.cursor {
                    self.reader.rows.stale();
                }
                self.cursor = cursor;
                self.follow = true;
            }
            KeyCode::Enter if self.view == View::Breakdown => {
                if let Some(open) = self.expanded.get_mut(self.cursor) {
                    *open = !*open;
                    self.reader.rows.stale();
                }
            }
            _ => {
                if let Some(offset) = scrolled(self.reader.offset, key, visible) {
                    self.reader.offset = offset;
                }
            }
        }
        Command::None
    }

    fn text(&self) -> Option<&str> {
        self.reader.selected(artifact(&self.inspected))
    }

    fn clear_selection(&mut self) {
        self.reader.clear();
    }

    fn wheel(&mut self, _x: u16, _y: u16, rows: isize, window: Rect) {
        self.fit(tabs::split(window).1);
        self.reader.offset = self.reader.offset.saturating_add_signed(rows);
    }

    fn click(&mut self, x: u16, y: u16, window: Rect) -> (bool, Command) {
        let (bar, window) = tabs::split(window);
        self.reader.clear();
        let dragging = if self.view == View::Prompt {
            self.fit(window);
            self.reader.select_at(artifact(&self.inspected), x, y, window)
        } else {
            false
        };
        if let Some(at) = tabs::hit(bar, &self.tabs(), self.current(), x, y) {
            self.show(at);
        }
        (dragging, Command::None)
    }

    fn drag_to(&mut self, x: u16, y: u16, window: Rect) {
        let window = tabs::split(window).1;
        self.fit(window);
        self.reader.extend_to(artifact(&self.inspected), x, y, window);
    }
}

fn hanging(text: &str, muted: usize, width: usize) -> Vec<Line<'static>> {
    let hang = text.len() - text.trim_start_matches(' ').len() + 2;
    let first = wrap_ranges(text, width).swap_remove(0);
    let rest = text.len() - text[first.end..].trim_start_matches(' ').len();
    let more = wrap_ranges(&text[rest..], width.saturating_sub(hang)).into_iter().filter(|range| !range.is_empty());
    (std::iter::once(first).chain(more.map(|range| range.start + rest..range.end + rest)).enumerate())
        .map(|(index, range)| {
            let cut = muted.clamp(range.start, range.end);
            let indent = " ".repeat(if index == 0 { 0 } else { hang });
            let label = Span::styled(text[range.start..cut].to_owned(), fg(P.muted));
            Line::from(vec![Span::raw(indent), label, Span::raw(text[cut..range.end].to_owned())])
        })
        .collect()
}

#[expect(clippy::cast_precision_loss)]
fn overview(prompt: &ItemizedPrompt, width: usize) -> Vec<Line<'static>> {
    let row = |label: &str, value: String| hanging(&format!("{label}: {value}"), label.len() + 2, width);
    let snapshot = &prompt.snapshot;
    let inputs = &snapshot.inputs;
    let mut lines = Vec::new();
    let model = inputs.model.clone().unwrap_or_default();
    let served_model = snapshot.served_model.clone().unwrap_or_default();
    let meta = [
        ("Request", <&str>::from(snapshot.request_type).to_owned()),
        ("Provider", inputs.provider.label().to_owned()),
        ("Protocol", inputs.protocol.label().to_owned()),
        ("Model", model.clone()),
        ("Instruct template", inputs.instruct.as_ref().map(|template| template.name.clone()).unwrap_or_default()),
        ("Served by", snapshot.served_provider.clone().unwrap_or_default()),
        ("Served model", if served_model == model { String::new() } else { served_model }),
        ("Persona", inputs.persona.clone()),
        ("Character", inputs.character.clone()),
        ("Generated", format::time(snapshot.time_created)),
    ];
    for (label, value) in meta {
        if !value.is_empty() {
            lines.extend(row(label, value));
        }
    }
    let overview = &prompt.overview;
    lines.push(Line::default());
    for category in &overview.categories {
        let label = match category.count {
            Some(count) if count > 0 => format!("{} ({count})", category.key.label()),
            _ => category.key.label().to_owned(),
        };
        let share = percent_of(category.total, overview.total);
        lines.extend(row(&label, format!("{} tokens ({share:.0}%)", category.total)));
        for child in &category.children {
            lines.extend(row(&format!("  {}", child.kind.overview_label()), child.total.to_string()));
        }
    }
    lines.push(Line::default());
    lines.push(Line::styled("Budget", bold(P.text)));
    let bolded = |line: Line<'static>| line.style(Style::new().add_modifier(Modifier::BOLD));
    if let Some(budget) = &prompt.budget
        && budget.limit > 0
    {
        let percent = percent_of(budget.used, budget.limit);
        let label = format!(" {percent:.0}%");
        let cells = width.saturating_sub(format::width(&label)).min(BAR_CELLS);
        let fill = percent.clamp(0.0, 100.0) / 100.0 * cells as f64;
        let full = fill as usize;
        let color = if percent < 50.0 {
            P.success
        } else if percent < 80.0 {
            P.accent
        } else {
            P.error
        };
        let mut spans = vec![Span::styled("█".repeat(full), fg(color))];
        let mut rail = cells - full;
        if full < cells {
            let eighths = (((fill - full as f64) * 8.0) as usize).clamp(1, 7);
            let part = ["▏", "▎", "▍", "▌", "▋", "▊", "▉"][eighths - 1];
            spans.push(Span::styled(part, fg(color).bg(P.border)));
            rail -= 1;
        }
        spans.push(Span::styled("░".repeat(rail), fg(P.border).bg(P.border)));
        spans.push(Span::raw(label));
        lines.push(Line::from(spans));
    }
    lines.extend(row(Overview::LABEL, overview.total.to_string()).into_iter().map(bolded));
    if let Some(budget) = &prompt.budget {
        let rows = budget.rows();
        for (index, budget_row) in rows.iter().enumerate() {
            let value = budget_row.value.to_string();
            let value = match budget_row.of {
                Some(of) => format!("{value} of {of}"),
                None => value,
            };
            let last = index + 1 == rows.len();
            lines.extend(row(budget_row.label, value).into_iter().map(|line| if last { bolded(line) } else { line }));
        }
        if budget.over {
            lines.push(Line::styled("Over budget", bold(P.error)));
        }
    }
    for run in &snapshot.plan.rejected {
        let heading = match run.strategy {
            EvictionStrategy::LastListedFirst => "Evicted lore entries",
            EvictionStrategy::BeforeAnyChatMessage | EvictionStrategy::OldestFirst => "Evicted messages",
        };
        let label = format!("{heading} ({})", run.count);
        lines.extend(row(&label, format!("{} tokens", run.estimate_sum)));
        lines.extend(hanging(&format!("  {}", run.strategy.label()), usize::MAX, width));
        for entry in &run.entries {
            lines.extend(row(&format!("  {}", entry.header), format!("{} tokens", entry.estimate)));
        }
    }
    let skipped = &snapshot.lore.skipped;
    if !skipped.is_empty() {
        lines.push(Line::styled(format!("Skipped lore entries ({})", skipped.len()), fg(P.muted)));
        for entry in skipped {
            let reason = match &entry.reason {
                SkipReason::OverBudget { budget } => format!("Over the lore budget ({budget} tokens)"),
                SkipReason::DelayedUntilRecursion { level: ..=1 } => "Delayed until recursion".to_owned(),
                SkipReason::DelayedUntilRecursion { level } => format!("Delayed until recursion level {level}"),
                SkipReason::FailedRoll(roll) => format!("Failed its roll: {}", roll.label()),
                SkipReason::LostGroup { group, winner } => format!("Lost group “{group}” to “{winner}”"),
                SkipReason::OnCooldown { remaining: 1 } => "On cooldown, 1 more message".to_owned(),
                SkipReason::OnCooldown { remaining } => format!("On cooldown, {remaining} more messages"),
                SkipReason::Delayed { messages: 1 } => "Delayed until the chat holds 1 message".to_owned(),
                SkipReason::Delayed { messages } => format!("Delayed until the chat holds {messages} messages"),
                SkipReason::ExamplesNotInPrompt => "The example messages are not in the prompt".to_owned(),
            };
            lines.extend(row(&format!("  {}", entry.header()), reason));
        }
    }
    lines
}
