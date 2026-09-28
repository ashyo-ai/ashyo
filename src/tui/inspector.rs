
use ashyo::chat::Timestamp;
use ashyo::config::{Protocol, ProviderKey};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Gauge, Paragraph, Tabs, Wrap};
use serde_json::Value;

use super::app::{Action, Command, Generate};
use super::field::{self, truncate};
use super::format;
use super::theme::P;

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

/// Scroll `scroll` by `key`, returning whether it moved.
fn scroll_key(scroll: &mut u16, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
        KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
        KeyCode::PageDown => *scroll = scroll.saturating_add(10),
        KeyCode::Home => *scroll = 0,
        _ => return false,
    }
    true
}

/// A prompt a generation would send, held until it is sent or canceled.
pub struct Inspector {
    pub title: String,
    pub subtitle: String,
    pub artifact: String,
    pub generate: Generate,
    pub scroll: u16,
}

impl Inspector {
    /// The inspection `json` of the prompt `generate` would send.
    pub fn new(json: &str, generate: Generate) -> Result<Inspector, String> {
        let inspection = parse(json)?;
        let title = match serde_json::from_value::<Protocol>(inspection["protocol"].clone()) {
            Ok(protocol) => format!("Prompt inspector: {}", protocol.label()),
            Err(_) => "Prompt inspector".to_owned(),
        };
        let provider = serde_json::from_value::<ProviderKey>(inspection["provider"].clone())
            .map_or_else(|_| text(&inspection["provider"]), |p| p.label().to_owned());
        let subtitle = [provider, text(&inspection["model"])]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        Ok(Inspector {
            title,
            subtitle,
            artifact: text(&inspection["artifact"]),
            generate,
            scroll: 0,
        })
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Command {
        match key.code {
            KeyCode::Enter => Command::Do(Action::Generate(self.generate.clone())),
            KeyCode::Esc | KeyCode::Char('q') => Command::Back,
            _ => {
                scroll_key(&mut self.scroll, key);
                Command::None
            }
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .title(format!(" {} ", self.title))
            .title(Line::from(format!(" {} ", self.subtitle)).right_aligned())
            .title_bottom(" Enter Send prompt · Esc Cancel generation ");
        frame.render_widget(
            Paragraph::new(self.artifact.as_str())
                .block(block)
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0)),
            area,
        );
    }
}

/// The tabs of an itemization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemizationTab {
    Overview,
    Breakdown,
    Prompt,
}

/// A generated message's itemization.
pub struct Itemization {
    pub itemization: Value,
    pub tab: ItemizationTab,
    pub scroll: u16,
    /// The selected item of the breakdown.
    pub cursor: usize,
    /// The items of the breakdown shown in full.
    pub expanded: Vec<bool>,
}

impl Itemization {
    pub fn new(json: &str) -> Result<Itemization, String> {
        let itemization = parse(json)?;
        let count = itemization["items"].as_array().map_or(0, Vec::len);
        Ok(Itemization {
            itemization,
            tab: ItemizationTab::Overview,
            scroll: 0,
            cursor: 0,
            expanded: vec![false; count],
        })
    }

    fn items(&self) -> &[Value] {
        self.itemization["items"]
            .as_array()
            .map_or(&[], Vec::as_slice)
    }

    fn has_artifact(&self) -> bool {
        !text(&self.itemization["artifact"]).is_empty()
    }

    fn tabs(&self) -> Vec<(ItemizationTab, &'static str)> {
        let mut tabs = vec![
            (ItemizationTab::Overview, "Overview"),
            (ItemizationTab::Breakdown, "Breakdown"),
        ];
        if self.has_artifact() {
            tabs.push((ItemizationTab::Prompt, "Prompt as sent"));
        }
        tabs
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Command {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Command::Back,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                let tabs = self.tabs();
                let index = tabs
                    .iter()
                    .position(|(tab, _)| *tab == self.tab)
                    .unwrap_or(0);
                let forward = matches!(key.code, KeyCode::Tab | KeyCode::Right);
                let next = if forward {
                    index + 1
                } else {
                    index + tabs.len() - 1
                };
                self.tab = tabs[next % tabs.len()].0;
                self.scroll = 0;
            }
            _ if self.tab == ItemizationTab::Breakdown => match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.cursor = (self.cursor + 1).min(self.items().len().saturating_sub(1));
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if let Some(open) = self.expanded.get_mut(self.cursor) {
                        *open = !*open;
                    }
                }
                _ => {}
            },
            _ => {
                scroll_key(&mut self.scroll, key);
            }
        }
        Command::None
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let it = &self.itemization;
        let block = Block::bordered()
            .title(" Prompt itemization ")
            .title_bottom(" Tab switch tab · Esc Close ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [status, tabs_area, body] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(inner);
        frame.render_widget(
            Paragraph::new(Text::from(vec![
                Line::from(text(&it["status_label"])).bold(),
                Line::from(text(&it["status_description"])).fg(P.muted),
            ]))
            .wrap(Wrap { trim: false }),
            status,
        );
        if self.items().is_empty() {
            frame.render_widget(Line::from("Nothing to show for this message."), tabs_area);
            return;
        }
        let tabs = self.tabs();
        let selected = tabs.iter().position(|(tab, _)| *tab == self.tab);
        frame.render_widget(
            Tabs::new(tabs.iter().map(|(_, title)| *title))
                .select(selected)
                .highlight_style(Style::new().reversed()),
            tabs_area,
        );
        match self.tab {
            ItemizationTab::Overview => self.render_overview(frame, body),
            ItemizationTab::Breakdown => self.render_breakdown(frame, body),
            ItemizationTab::Prompt => frame.render_widget(
                Paragraph::new(text(&it["artifact"]))
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll, 0)),
                body,
            ),
        }
    }

    fn render_overview(&self, frame: &mut Frame, area: Rect) {
        let it = &self.itemization;
        let row = |label: &str, value: String| {
            Line::from(vec![format!("{label}: ").fg(P.muted), value.into()])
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
        let gauge_height = if effective > 0.0 { 1 } else { 0 };
        lines.push(Line::default());
        lines.push(Line::from("Budget").bold());
        lines.push(row(&text(&overview["label"]), thousands(total)).bold());
        for budget_row in rows {
            let line = row(
                &text(&budget_row["label"]),
                thousands(budget_row["value"].as_f64().unwrap_or(0.0)),
            );
            lines.push(if budget_row["key"] == "remaining" {
                line.bold()
            } else {
                line
            });
        }
        if budget["over"].as_bool() == Some(true) {
            lines.push(Line::from("Over budget").fg(P.error).bold());
        }
        for rejection in it["rejected"].as_array().into_iter().flatten() {
            let label = format!(
                "{} ({})",
                text(&rejection["kind_label"]),
                rejection["count"].as_u64().unwrap_or(0)
            );
            let tokens = rejection["estimate_sum"].as_f64().unwrap_or(0.0);
            lines.push(row(&label, format!("{} tokens", thousands(tokens))));
            lines.push(Line::from(format!("  {}", text(&rejection["policy_label"]))).fg(P.muted));
        }
        let [gauge_area, lines_area] =
            Layout::vertical([Constraint::Length(gauge_height), Constraint::Fill(1)]).areas(area);
        if effective > 0.0 {
            let used = budget["used"].as_f64().unwrap_or(total);
            let ratio = (used / effective).clamp(0.0, 1.0);
            let style = if budget["over"].as_bool() == Some(true) {
                Style::new().fg(P.error)
            } else {
                Style::new().fg(P.success)
            };
            frame.render_widget(
                Gauge::default()
                    .ratio(ratio)
                    .gauge_style(style)
                    .label(format!(
                        "Used: {} tokens ({:.0}%)",
                        thousands(used),
                        used / effective * 100.0
                    )),
                gauge_area,
            );
        }
        frame.render_widget(
            Paragraph::new(Text::from(lines)).scroll((self.scroll, 0)),
            lines_area,
        );
    }

    fn render_breakdown(&self, frame: &mut Frame, area: Rect) {
        let width = area.width as usize;
        let entries = (self.items().iter().enumerate())
            .map(|(index, item)| {
                let open = self.expanded.get(index).copied().unwrap_or(false);
                let estimate = match item["estimate"]["value"].as_f64() {
                    Some(value) => {
                        let value = value.round() as usize;
                        format::count(value, "token")
                    }
                    None => "—".to_owned(),
                };
                let content = text(&item["content"]);
                let toggle = if open { "▾" } else { "▸" };
                let mut header = Line::from(vec![
                    format!("{toggle} {} ", text(&item["header"])).bold(),
                    truncate(&content).fg(P.muted),
                    format!(" · {estimate}").into(),
                ]);
                if index == self.cursor {
                    header = header.reversed();
                }
                let mut lines = vec![header];
                if open {
                    lines.push(
                        Line::from(format!(
                            "  {} · {}",
                            text(&item["origin_label"]),
                            text(&item["eviction_label"])
                        ))
                        .fg(P.muted),
                    );
                    lines.extend(
                        format::wrap(&content, width.saturating_sub(2))
                            .into_iter()
                            .map(|line| Line::from(format!("  {line}"))),
                    );
                }
                lines
            })
            .collect();
        field::render_entries(frame, area, entries, Some(self.cursor), Block::new());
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
