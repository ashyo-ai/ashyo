
use ashyo::runtime::{CatalogEntry, Runtime};
use ashyo::view::{ChatList, ChatQuery, ChatSort};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use super::app::{Action, Command, Modal, Submit};
use super::format;
use super::theme::P;

/// How many chats a page holds.
const PAGE_SIZE: usize = 20;

/// The sorts, in the order `s` cycles them, with their labels.
const SORTS: [(ChatSort, &str); 6] = [
    (ChatSort::DisplayName, "Name"),
    (ChatSort::TimeCreated, "Created"),
    (ChatSort::TimeModified, "Modified"),
    (ChatSort::TurnCount, "Turns"),
    (ChatSort::Duration, "Duration"),
    (ChatSort::FileSize, "Size"),
];

pub struct Home {
    pub query: ChatQuery,
    pub list: ChatList,
    pub cursor: usize,
}

impl Home {
    pub fn new(runtime: &Runtime) -> Home {
        let mut home = Home {
            query: ChatQuery {
                page: 1,
                page_size: PAGE_SIZE,
                sort_by: ChatSort::TimeModified,
                ascending: false,
                query: String::new(),
            },
            list: ChatList {
                items: None,
                total: 0,
            },
            cursor: 0,
        };
        home.refresh(runtime);
        home
    }

    pub fn refresh(&mut self, runtime: &Runtime) {
        self.list = runtime.list_chats(&self.query);
        if self.list.items.is_none() && self.query.page > 1 {
            self.query.page = self.pages();
            self.list = runtime.list_chats(&self.query);
        }
        self.cursor = self.cursor.min(self.entries().len().saturating_sub(1));
    }

    pub fn entries(&self) -> &[CatalogEntry] {
        self.list.items.as_deref().unwrap_or_default()
    }

    fn selected(&self) -> Option<&CatalogEntry> {
        self.entries().get(self.cursor)
    }

    fn pages(&self) -> usize {
        self.list.total.div_ceil(PAGE_SIZE).max(1)
    }

    /// List the chats matching `query`, from the first page.
    pub fn search(&mut self, query: String) {
        self.query.query = query;
        self.query.page = 1;
        self.cursor = 0;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Command {
        let count = self.entries().len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(count.saturating_sub(1));
            }
            KeyCode::PageDown if self.query.page < self.pages() => {
                self.query.page += 1;
                self.cursor = 0;
                return Command::Refresh;
            }
            KeyCode::PageUp if self.query.page > 1 => {
                self.query.page -= 1;
                self.cursor = 0;
                return Command::Refresh;
            }
            KeyCode::Enter => {
                if let Some(entry) = self.selected() {
                    return Command::Do(Action::OpenChat(entry.meta.id.clone()));
                }
            }
            KeyCode::Char('n') => return Command::Do(Action::CreateChat),
            KeyCode::Char('t') => return Command::Do(Action::CreateTemporaryChat),
            KeyCode::Char('r') => {
                if let Some(entry) = self.selected() {
                    let name = entry.meta.name.clone().unwrap_or_default();
                    let submit = Submit::RenameChat(entry.meta.id.clone());
                    return Command::Modal(Modal::prompt("Rename chat", name, submit));
                }
            }
            KeyCode::Char('d') => {
                if let Some(entry) = self.selected() {
                    let action = Action::DeleteChat(entry.meta.id.clone());
                    return Command::Modal(Modal::Confirm {
                        text: "Delete?".to_owned(),
                        detail: Some(entry.display_name.clone()),
                        action,
                    });
                }
            }
            KeyCode::Char('/') => {
                let query = self.query.query.clone();
                return Command::Modal(Modal::prompt("Search chats", query, Submit::Search));
            }
            KeyCode::Char('s') => {
                let index = SORTS
                    .iter()
                    .position(|(sort, _)| *sort == self.query.sort_by);
                self.query.sort_by = SORTS[index.map_or(0, |index| (index + 1) % SORTS.len())].0;
                self.query.page = 1;
                return Command::Refresh;
            }
            KeyCode::Char('o') => {
                self.query.ascending = !self.query.ascending;
                self.query.page = 1;
                return Command::Refresh;
            }
            KeyCode::Char('L') => return Command::Do(Action::OpenLibrary),
            KeyCode::Char('q') | KeyCode::Esc => return Command::Quit,
            _ => {}
        }
        Command::None
    }

    /// How many chats are shown, of how many.
    fn summary(&self) -> String {
        let matching = if self.query.query.trim().is_empty() {
            ""
        } else {
            "matching "
        };
        let (shown, total) = (self.entries().len(), self.list.total);
        let noun = if total == 1 { "chat" } else { "chats" };
        let mut summary = if total == 0 {
            format!("No {matching}chats")
        } else if shown == total {
            format!("Showing all {total} {matching}{noun}")
        } else {
            format!("Showing {shown} of {total} {matching}{noun}")
        };
        if self.pages() > 1 {
            summary.push_str(&format!(" · page {} of {}", self.query.page, self.pages()));
        }
        summary
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let [main, details] =
            Layout::horizontal([Constraint::Fill(2), Constraint::Fill(1)]).areas(area);
        let [actions, controls, list] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Fill(1),
        ])
        .areas(main);
        frame.render_widget(Line::from("n New Chat · t Temporary Chat").bold(), actions);
        let sort = SORTS
            .iter()
            .find(|(sort, _)| *sort == self.query.sort_by)
            .map_or("", |(_, label)| label);
        let direction = if self.query.ascending {
            "Ascending"
        } else {
            "Descending"
        };
        let search = if self.query.query.is_empty() {
            "Search chats".to_owned()
        } else {
            self.query.query.clone()
        };
        frame.render_widget(
            Text::from(vec![
                Line::from(vec!["Chats ".bold(), self.summary().fg(P.muted)]),
                Line::from(format!("/ {search} · s {sort} · o {direction}")).fg(P.muted),
            ]),
            controls,
        );
        let items: Vec<ListItem> = self
            .entries()
            .iter()
            .map(|entry| {
                ListItem::new(Text::from(vec![
                    Line::from(entry.display_name.as_str()).bold(),
                    Line::from(entry.meta.last_message_excerpt.as_str()).fg(P.muted),
                ]))
            })
            .collect();
        let empty = items.is_empty();
        let list_widget = List::new(items).highlight_style(Style::new().reversed());
        let mut state = ListState::default().with_selected((!empty).then_some(self.cursor));
        frame.render_stateful_widget(list_widget, list, &mut state);
        frame.render_widget(self.details(), details);
    }

    /// The selected chat's details.
    fn details(&self) -> Paragraph<'_> {
        let block = Block::bordered().title("Details");
        let Some(entry) = self.selected() else {
            return Paragraph::new("Select a chat to view details.").block(block);
        };
        let meta = &entry.meta;
        let excerpt = if meta.last_message_excerpt.is_empty() {
            "No message excerpt."
        } else {
            meta.last_message_excerpt.as_str()
        };
        let persona = if meta.persona.is_empty() {
            "None"
        } else {
            meta.persona.as_str()
        };
        let row = |label: &str, value: String| {
            Line::from(vec![format!("{label}: ").fg(P.muted), value.into()])
        };
        Paragraph::new(Text::from(vec![
            Line::from("Selected chat").bold(),
            Line::from(entry.display_name.as_str()),
            Line::from(excerpt).fg(P.muted),
            Line::default(),
            row("Persona", persona.to_owned()),
            row("Character", meta.character.clone()),
            row("Turns", meta.turn_count.to_string()),
            row("Size", format::size(entry.file_size)),
            row("Created", format::time(meta.time_created)),
            row("Modified", format::maybe_time(meta.time_modified)),
            row("Duration", format::duration(meta.duration)),
        ]))
        .block(block)
        .wrap(Wrap { trim: false })
    }
}
