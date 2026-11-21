use std::borrow::Cow;

use ashyo::provider::Model;
use ashyo::runtime::{self, Answer, Runtime};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::Value;

use super::app::{Action, Command};
use super::completion::{Choice, LOADING_MODELS, no_models};
use super::field::Target;
use super::frame::Footer;
use super::scroll::{draw_empty, draw_window, follow_row, list_columns, row_at, scrolled};
use super::search::Search;
use super::surface::{Answered, Pane};
use super::theme::highlight;

pub struct Models {
    current: String,
    listed: Vec<Model>,
    rows: Vec<Choice<String>>,
    search: Search,
    cursor: usize,
    offset: usize,
    loading: Option<u64>,
}

impl Models {
    pub fn loading(current: String, request: u64) -> Models {
        let (listed, rows, search) = (Vec::new(), Vec::new(), Search::default());
        Models { current, listed, rows, search, cursor: 0, offset: 0, loading: Some(request) }
    }

    fn narrow(&mut self) {
        let text = self.search.text().trim().to_lowercase();
        let matches =
            |model: &&Model| model.id.to_lowercase().contains(&text) || model.name.to_lowercase().contains(&text);
        let without_id = |choice: Choice<String>| Choice { description: String::new(), ..choice };
        let rows = Choice::models(self.listed.iter().filter(matches), &self.current);
        self.rows = rows.into_iter().map(without_id).collect();
        (self.cursor, self.offset) = (0, 0);
    }
}

impl Pane for Models {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed("Models")
    }

    fn footer(&self) -> Footer {
        Footer::keys(match (self.rows.is_empty(), self.search.is_empty()) {
            (true, true) => "esc: close",
            (true, false) => "esc: clear",
            (false, true) => "enter: set, esc: close",
            (false, false) => "enter: set, esc: clear",
        })
    }

    fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let list = self.search.draw(buffer, window);
        if self.rows.is_empty() {
            let why = if self.loading.is_some() { LOADING_MODELS.to_owned() } else { no_models(self.search.text()) };
            return draw_empty(buffer, list, &why);
        }
        let (columns, visible) = (usize::from(list_columns(list)), usize::from(list.height));
        self.offset = follow_row(self.offset, self.cursor, visible, self.rows.len());
        let lines: Vec<Line> = self.rows.iter().skip(self.offset).take(visible).map(|row| row.line(columns)).collect();
        draw_window(buffer, list, &lines, self.offset, Some((self.cursor, highlight())));
    }

    fn handle_key(&mut self, key: KeyEvent, window: Rect) -> Command {
        let page = self.search.listed(usize::from(window.height)).max(1);
        match key.code {
            KeyCode::Esc if self.search.is_empty() => return Command::Back,
            KeyCode::Esc => {
                self.search.clear();
                self.narrow();
            }
            KeyCode::Up => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down => self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1)),
            KeyCode::PageUp => self.scroll(-(page as isize), page),
            KeyCode::PageDown => self.scroll(page as isize, page),
            KeyCode::Enter => {
                if let Some(row) = self.rows.get(self.cursor) {
                    return Command::Do(Action::Set(Target::Connection("model"), Value::String(row.value.clone())));
                }
            }
            _ => {
                if self.search.handle_key(key) == Some(true) {
                    self.narrow();
                }
            }
        }
        Command::None
    }

    fn paste(&mut self, text: &str) -> bool {
        self.search.paste(text);
        self.narrow();
        false
    }

    fn scroll(&mut self, rows: isize, visible: usize) {
        (self.offset, self.cursor) = scrolled(self.offset, self.cursor, rows, visible, self.rows.len());
    }

    fn wheel(&mut self, _x: u16, _y: u16, rows: isize, window: Rect) {
        self.scroll(rows, self.search.listed(usize::from(window.height)));
    }

    fn click(&mut self, x: u16, y: u16, window: Rect) -> (bool, Command) {
        let at = row_at(self.search.list(window), self.offset, x, y);
        self.cursor = at.filter(|&at| at < self.rows.len()).unwrap_or(self.cursor);
        (false, Command::None)
    }

    fn awaits(&self, request: u64) -> bool {
        self.loading == Some(request)
    }

    fn answer(&mut self, _runtime: &Runtime, answer: runtime::Result<Answer>) -> Answered {
        match answer {
            Ok(Answer::Models(models)) => {
                (self.listed, self.loading) = (models, None);
                self.narrow();
                self.cursor = self.rows.iter().position(|row| row.value == self.current).unwrap_or(0);
                Answered::Kept
            }
            Ok(_) => Answered::Kept,
            Err(error) => Answered::Closed(error),
        }
    }
}
