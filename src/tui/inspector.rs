use std::ops::Range;

use ashyo::context::{self, ItemizedPrompt, Overview, SkipReason};
use ashyo::runtime::{self, Answer, Preview};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::app::{Action, Command, Generate};
use super::board::LOADING;
use super::format::{self, clusters, wrap, wrap_ranges};
use super::frame::Footer;
use super::scroll::{box_columns, draw_rows, fitted, follow_row, moved};
use super::status::bar;
use super::surface::Answered;
use super::tabs;
use super::theme::{P, band, bold, fg};

const BAR_CELLS: usize = 24;

const VIEWS: [(View, &str); 3] =
    [(View::Overview, "Overview"), (View::Breakdown, "Breakdown"), (View::Prompt, "Prompt as sent")];

const MOVED_NOTE: &str =
    "Moved after it was generated. This is the context it was generated from, not its context now.";

#[cfg(test)]
thread_local! {
    pub static FITTED_PROMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

type Size = (u16, u16);

#[derive(Default)]
struct Rows {
    size: Option<Size>,
    lines: Vec<Line<'static>>,
    cursor: Option<usize>,
    ranges: Vec<Range<usize>>,
}

type Built = (Vec<Line<'static>>, Option<usize>, Vec<Range<usize>>);

impl Rows {
    fn fitted(window: Rect, build: impl FnMut(usize) -> Built) -> Rows {
        #[cfg(test)]
        FITTED_PROMPTS.with(|count| count.set(count.get() + 1));
        let (lines, cursor, ranges) = fitted(window, build, |(lines, _, ranges)| lines.len() + ranges.len());
        Rows { size: Some((window.width, window.height)), lines, cursor, ranges }
    }

    fn fits(&self, window: Rect) -> bool {
        self.size == Some((window.width, window.height))
    }

    fn total(&self) -> usize {
        self.lines.len() + self.ranges.len()
    }

    fn draw(&self, buffer: &mut Buffer, window: Rect, artifact: &str, offset: usize) -> usize {
        draw_rows(buffer, window, self.total(), offset, |row| match row.checked_sub(self.lines.len()) {
            Some(at) => Line::raw(&artifact[self.ranges[at].clone()]),
            None => self.lines[row].clone(),
        })
    }
}

fn wrapped(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    (wrap(text, width).into_iter()).map(|line| Line::styled(line, style)).collect()
}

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

    pub fn awaits(&self, request: u64) -> bool {
        self.loading == Some(request)
    }

    pub fn answer(&mut self, answer: runtime::Result<Answer>) -> Answered {
        match answer {
            Ok(Answer::Inspection(inspection)) => {
                *self = Inspector::new(*inspection, self.generate.clone());
                Answered::Kept
            }
            Ok(_) => Answered::Kept,
            Err(e) => Answered::Closed(e),
        }
    }

    pub fn name(&self) -> &'static str {
        "Prompt inspector"
    }

    pub fn footer(&self) -> Footer {
        let keys = if self.loading.is_some() { "esc: cancel" } else { "enter: send, esc: cancel" };
        Footer::keys(keys)
    }

    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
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

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Overview,
    Breakdown,
    Prompt,
}

pub struct Itemization {
    pub itemization: context::Itemization,
    pub view: View,
    pub offset: usize,
    pub cursor: usize,
    follow: bool,
    pub expanded: Vec<bool>,
    selection: Option<((usize, usize), (usize, usize))>,
    rows: Rows,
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
            selection: None,
            rows: Rows::default(),
        }
    }

    fn prompt(&self) -> Option<&ItemizedPrompt> {
        self.itemization.prompt.as_ref().filter(|prompt| !prompt.items.is_empty())
    }

    fn items(&self) -> &[context::Item] {
        self.prompt().map_or(&[], |prompt| &prompt.items)
    }

    fn available(&self, view: View) -> bool {
        match view {
            View::Overview => true,
            View::Breakdown => self.prompt().is_some(),
            View::Prompt => !self.artifact().is_empty(),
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
        self.offset = 0;
        self.selection = None;
        self.rows.size = None;
    }

    pub fn click_tab(&mut self, x: u16, window: Rect) -> Command {
        if let Some(at) = tabs::hit(tabs::split(window).0, &self.tabs(), self.current(), x) {
            self.show(at);
        }
        Command::None
    }

    pub fn name(&self) -> &'static str {
        "Prompt itemization"
    }

    pub fn footer(&self) -> Footer {
        let keys = match self.view {
            View::Breakdown => "enter: open, esc: close",
            _ => "esc: close",
        };
        Footer::keys(keys)
    }

    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let visible = visible.saturating_sub(1);
        match key.code {
            KeyCode::Esc => return Command::Back,
            KeyCode::Tab | KeyCode::BackTab => {
                let (at, count) = (self.current(), VIEWS.len());
                let step = if key.code == KeyCode::Tab { 1 } else { count - 1 };
                let next = (1..=count).map(|n| (at + n * step) % count).find(|&i| self.available(VIEWS[i].0));
                self.show(next.unwrap_or(at));
            }
            KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL && self.view == View::Prompt => {
                self.select_all();
            }
            KeyCode::Up | KeyCode::Down if self.view == View::Breakdown => {
                let last = self.items().len().saturating_sub(1);
                let cursor =
                    if key.code == KeyCode::Up { self.cursor.saturating_sub(1) } else { (self.cursor + 1).min(last) };
                if cursor != self.cursor {
                    self.rows.size = None;
                }
                self.cursor = cursor;
                self.follow = true;
            }
            KeyCode::Enter if self.view == View::Breakdown => {
                if let Some(open) = self.expanded.get_mut(self.cursor) {
                    *open = !*open;
                    self.rows.size = None;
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

    fn lines(&self, width: usize) -> Built {
        let status = self.itemization.status;
        let mut lines = wrapped(status.label(), width, bold(P.text));
        lines.extend(wrapped(status.description(), width, fg(P.muted)));
        if self.itemization.moved && self.itemization.prompt.is_some() {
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
        if !self.rows.fits(window) {
            self.rows = Rows::fitted(window, |width| self.lines(width.max(1)));
        }
    }

    fn artifact(&self) -> &str {
        self.prompt().map_or("", |prompt| &prompt.artifact)
    }

    fn selection(&self) -> Option<Range<usize>> {
        let (anchor, head) = self.selection.filter(|(anchor, head)| anchor != head)?;
        Some(anchor.0.min(head.0)..anchor.1.max(head.1))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|range| &self.artifact()[range])
    }

    pub fn clear(&mut self) {
        self.selection = None;
    }

    pub fn select_all(&mut self) {
        let end = self.artifact().len();
        self.selection = Some(((0, 0), (end, end)));
    }

    fn char_at(&mut self, x: u16, y: u16, window: Rect, clamped: bool) -> Option<(usize, usize)> {
        self.fit(window);
        let (top, total) = (self.rows.lines.len(), self.rows.total());
        let offset = self.offset.min(total.saturating_sub(usize::from(window.height)));
        let row = offset + usize::from(y.saturating_sub(window.y));
        let row = if clamped { row.clamp(top, total.saturating_sub(1)) } else { row };
        let range = self.rows.ranges.get(row.checked_sub(top)?)?;
        let column = usize::from(x.saturating_sub(window.x));
        let mut taken = 0;
        let found = clusters(&self.artifact()[range.clone()]).find(|&(_, cluster_width)| {
            taken += cluster_width;
            taken > column
        });
        Some(
            found.map_or((range.end, range.end), |(cluster, _)| {
                (range.start + cluster.start, range.start + cluster.end)
            }),
        )
    }

    pub fn select_at(&mut self, x: u16, y: u16, window: Rect) -> bool {
        let window = tabs::split(window).1;
        self.selection = None;
        if self.view != View::Prompt || !window.contains(Position::new(x, y)) {
            return false;
        }
        self.selection = self.char_at(x, y, window, false).map(|at| (at, at));
        self.selection.is_some()
    }

    pub fn extend_to(&mut self, x: u16, y: u16, window: Rect) {
        let window = tabs::split(window).1;
        let Some((anchor, _)) = self.selection else {
            return;
        };
        let y = if y >= window.bottom() {
            self.fit(window);
            let total = self.rows.total();
            self.offset = moved(self.offset, 1, usize::from(window.height), total);
            window.bottom().saturating_sub(1)
        } else if y < window.y {
            self.offset = self.offset.saturating_sub(1);
            window.y
        } else {
            y
        };
        if let Some(head) = self.char_at(x, y, window, true) {
            self.selection = Some((anchor, head));
        }
    }

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let (bar, window) = tabs::split(window);
        tabs::draw(buffer, bar, &self.tabs(), self.current());
        self.fit(window);
        let total = self.rows.total();
        if let Some(cursor) = self.rows.cursor.filter(|_| self.follow) {
            let visible = usize::from(window.height);
            self.offset = follow_row(self.offset, cursor, visible, total);
        }
        self.follow = false;
        self.offset = self.rows.draw(buffer, window, self.artifact(), self.offset);
        let Some(selected) = self.selection() else {
            return;
        };
        let artifact = self.artifact();
        let top = self.rows.lines.len();
        let text = usize::from(box_columns(window, total));
        for y in 0..usize::from(window.height) {
            let Some(range) = (self.offset + y).checked_sub(top).and_then(|at| self.rows.ranges.get(at)) else {
                continue;
            };
            let (start, end) =
                (selected.start.clamp(range.start, range.end), selected.end.clamp(range.start, range.end));
            let from = format::width(&artifact[range.start..start]).min(text);
            let to = format::width(&artifact[range.start..end]).min(text);
            if from < to {
                let cells = Rect::new(window.x + from as u16, window.y + y as u16, (to - from) as u16, 1);
                buffer.set_style(cells, Style::new().bg(P.selection));
            }
        }
    }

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
            let toggle = if open { "▼" } else { "▶" };
            let title = format!("{toggle} {} ", item.presentation.header);
            let room = width.saturating_sub(format::width(&title) + 1 + format::width(&estimate));
            let preview = if open { String::new() } else { format::truncate(&content.replace('\n', " "), room) };
            let used = format::width(&title) + format::width(&preview) + format::width(&estimate);
            let header = vec![
                Span::styled(title, Style::new().add_modifier(Modifier::BOLD)),
                Span::styled(preview, fg(P.muted)),
                Span::raw(" ".repeat(width.saturating_sub(used))),
                Span::raw(estimate),
            ];
            let mut header = Line::from(header);
            if index == self.cursor {
                cursor = lines.len();
                header = header.style(band());
            }
            lines.push(header);
            if open {
                let eviction = item.presentation.eviction.label();
                let provenance =
                    format!("{} · {eviction} · {}", item.origin(), item.candidate.provenance.trigger_label());
                for line in wrap(&provenance, width.saturating_sub(2)) {
                    lines.push(Line::styled(format!("  {line}"), fg(P.muted)));
                }
                for feed in &item.candidate.outlets {
                    for line in wrap(&feed.header(), width.saturating_sub(2)) {
                        lines.push(Line::styled(format!("  {line}"), fg(P.muted)));
                    }
                }
                for line in wrap(content, width.saturating_sub(2)) {
                    lines.push(Line::raw(format!("  {line}")));
                }
            }
        }
        (lines, cursor)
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

fn overview(prompt: &ItemizedPrompt, width: usize) -> Vec<Line<'static>> {
    let row = |label: &str, value: String| hanging(&format!("{label}: {value}"), label.len() + 2, width);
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
            lines.extend(row(label, value));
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
        lines.extend(row(&label, format!("{} tokens ({share:.0}%)", thousands(value))));
        for child in &category.children {
            lines.extend(row(&format!("  {}", child.kind.overview_label()), thousands(child.total as f64)));
        }
    }
    lines.push(Line::default());
    lines.push(Line::styled("Budget", bold(P.text)));
    let bolded = |line: Line<'static>| line.style(Style::new().add_modifier(Modifier::BOLD));
    if let Some(budget) = &prompt.budget
        && budget.budget.effective > 0
    {
        let percent = budget.used as f64 / budget.budget.effective as f64 * 100.0;
        let label = format!(" {percent:.0}%");
        let cells = width.saturating_sub(format::width(&label)).min(BAR_CELLS);
        let mut spans = bar(percent, cells);
        spans.push(Span::raw(label));
        lines.push(Line::from(spans));
    }
    lines.extend(row(Overview::LABEL, thousands(total)).into_iter().map(bolded));
    if let Some(budget) = &prompt.budget {
        let rows = budget.rows();
        for (index, budget_row) in rows.iter().enumerate() {
            let value = thousands(budget_row.value as f64);
            let value = match budget_row.of {
                Some(of) => format!("{value} of {}", thousands(of as f64)),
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
        let label = format!("{} ({})", run.kind.label(), run.count);
        lines.extend(row(&label, format!("{} tokens", thousands(run.estimate_sum as f64))));
        lines.extend(hanging(&format!("  {}", run.strategy.label()), usize::MAX, width));
        for entry in &run.entries {
            lines.extend(row(&format!("  {}", entry.header), format!("{} tokens", thousands(entry.estimate as f64))));
        }
    }
    let skipped = &snapshot.lore.skipped;
    if !skipped.is_empty() {
        lines.push(Line::styled(format!("Skipped lore entries ({})", skipped.len()), fg(P.muted)));
        for entry in skipped {
            let reason = match &entry.reason {
                SkipReason::OverBudget { budget } => {
                    format!("Over the lore budget ({} tokens)", thousands(*budget as f64))
                }
                SkipReason::DelayedUntilRecursion { level: ..=1 } => "Delayed until recursion".to_owned(),
                SkipReason::DelayedUntilRecursion { level } => format!("Delayed until recursion level {level}"),
                SkipReason::FailedRoll(roll) => format!("Failed its roll: {}", roll.label()),
                SkipReason::LostGroup { group, winner } => format!("Lost group “{group}” to “{winner}”"),
                SkipReason::OnCooldown { remaining: 1 } => "On cooldown, 1 more message".to_owned(),
                SkipReason::OnCooldown { remaining } => format!("On cooldown, {remaining} more messages"),
                SkipReason::Delayed { messages: 1 } => "Delayed until the chat holds 1 message".to_owned(),
                SkipReason::Delayed { messages } => {
                    format!("Delayed until the chat holds {} messages", thousands(*messages as f64))
                }
                SkipReason::OutletUnused { name } => format!("Outlet “{name}” is not used in the prompt"),
                SkipReason::NoOutletName => "No outlet name".to_owned(),
                SkipReason::ExamplesNotInPrompt => "The example messages are not in the prompt".to_owned(),
            };
            lines.extend(row(&format!("  {}", entry.header()), reason));
        }
    }
    lines
}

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
