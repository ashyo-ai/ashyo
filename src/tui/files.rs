use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ashyo::runtime::{self, Answer, DialogState, Runtime, Worked};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui_explorer::{File, FileExplorer, FileExplorerBuilder};

use super::app::{Action, Command, Failure};
use super::board::LOADING;
use super::format::{clusters, truncate, width};
use super::frame::Footer;
use super::scroll::{MARKER_WIDTH, box_columns, drag_row, draw_empty, draw_window, follow_row, moved};
use super::theme::{P, band, bold, fg};

pub const KEYS: &str = "enter: open or pick, backspace: parent, alt+h: hidden files, esc: back";

const PARENT: &str = "../";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Card,
}

impl Pick {
    fn title(self) -> &'static str {
        match self {
            Pick::Card => "Import card",
        }
    }

    fn lists(self, file: &File) -> bool {
        let extension = file.path.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
        file.is_dir
            || match self {
                Pick::Card => ["json", "png"].iter().any(|listed| extension.eq_ignore_ascii_case(listed)),
            }
    }
}

pub struct Listed(Result<FileExplorer, (PathBuf, io::Error)>);

pub struct Read(pub Result<Vec<u8>, Failure>);

pub fn list(
    dir: PathBuf,
    fallback: Option<PathBuf>,
    hidden: bool,
    pick: Pick,
) -> impl FnOnce(&Runtime) -> runtime::Result<Answer> + Send + 'static {
    move |_| {
        let build = |dir: PathBuf| {
            (FileExplorerBuilder::default().working_dir(&dir).show_hidden(hidden))
                .filter_map(move |file| pick.lists(&file).then_some(file))
                .build()
                .map_err(|error| (dir, error))
        };
        let listed = match (build(dir), fallback) {
            (Err(_), Some(fallback)) => build(fallback),
            (listed, _) => listed,
        };
        Ok(Answer::Worked(Worked(Box::new(Listed(listed)))))
    }
}

pub fn read(path: PathBuf) -> impl FnOnce(&Runtime) -> runtime::Result<Answer> + Send + 'static {
    move |_| {
        let body = if path.is_file() {
            fs::read(&path).map_err(|error| runtime::Error::Io { path, error }.into())
        } else {
            Err(Failure::refusal(format!("No card file at {}.", path.display())))
        };
        Ok(Answer::Worked(Worked(Box::new(Read(body)))))
    }
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

fn first(files: &[File]) -> usize {
    usize::from(files.len() > 1 && files[0].name == PARENT)
}

fn heading(path: &str, columns: usize) -> String {
    if width(path) <= columns {
        return path.to_owned();
    }
    let room = columns.saturating_sub(1);
    let fits = |at: &usize| width(&path[*at..]) <= room;
    let at = (path.match_indices('/').map(|(at, _)| at).find(fits))
        .or_else(|| clusters(path).map(|(cluster, _)| cluster.start).find(fits))
        .unwrap_or(path.len());
    format!("…{}", &path[at..])
}

pub struct Files {
    pub pick: Pick,
    pub state: DialogState,
    pub explorer: Option<FileExplorer>,
    pub loading: Option<u64>,
    pub note: Option<String>,
    pub offset: usize,
    wanted: Option<PathBuf>,
}

impl Files {
    pub fn new(pick: Pick, state: DialogState, request: u64) -> Files {
        Files { pick, state, explorer: None, loading: Some(request), note: None, offset: 0, wanted: None }
    }

    pub fn awaits(&self, request: u64) -> bool {
        self.loading == Some(request)
    }

    pub fn listed(&mut self, Listed(listed): Listed) {
        let wanted = self.wanted.take();
        match listed {
            Ok(mut explorer) => {
                let files = explorer.files();
                let at = (wanted.and_then(|path| files.iter().position(|file| file.path == path)))
                    .unwrap_or_else(|| first(files));
                if at < files.len() {
                    explorer.set_selected_idx(at);
                }
                self.state.hidden = explorer.show_hidden();
                self.explorer = Some(explorer);
                self.offset = 0;
            }
            Err((dir, error)) => self.note = Some(format!("Cannot open {}: {error}.", dir.display())),
        }
    }

    fn select(&mut self, at: usize) {
        if let Some(explorer) = &mut self.explorer
            && at < explorer.files().len()
        {
            explorer.set_selected_idx(at);
        }
    }

    fn browse(&mut self, dir: PathBuf, hidden: bool, wanted: Option<PathBuf>) -> Command {
        self.wanted = wanted;
        Command::Do(Action::Browse(dir, hidden))
    }

    fn parent(&mut self, cwd: PathBuf) -> Command {
        match cwd.parent().map(Path::to_owned) {
            Some(parent) => self.browse(parent, self.state.hidden, Some(cwd)),
            None => Command::None,
        }
    }

    pub fn scroll(&mut self, rows: isize, visible: usize) {
        let Some(explorer) = self.explorer.as_mut().filter(|_| self.loading.is_none()) else {
            return;
        };
        let visible = visible.saturating_sub(1);
        let total = explorer.files().len();
        self.offset = moved(self.offset, rows, visible, total);
        if total > 0 {
            explorer.set_selected_idx(drag_row(explorer.selected_idx(), self.offset, visible, total));
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        self.note = None;
        if key.code == KeyCode::Esc {
            return Command::Back;
        }
        let Some(explorer) = self.explorer.as_ref().filter(|_| self.loading.is_none()) else {
            return Command::None;
        };
        let (at, total, cwd) = (explorer.selected_idx(), explorer.files().len(), explorer.cwd().clone());
        let highlighted = explorer.files().get(at).cloned();
        let page = visible.saturating_sub(1).max(1) as isize;
        match key.code {
            KeyCode::Up => self.select(at.saturating_sub(1)),
            KeyCode::Down => self.select(at + 1),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(total.saturating_sub(1)),
            KeyCode::PageUp => self.scroll(-page, visible),
            KeyCode::PageDown => self.scroll(page, visible),
            KeyCode::Enter | KeyCode::Right => match highlighted {
                Some(file) if file.name == PARENT => return self.parent(cwd),
                Some(file) if file.is_dir => return self.browse(file.path, self.state.hidden, None),
                Some(file) if key.code == KeyCode::Enter => return Command::Do(Action::Pick(file.path)),
                _ => {}
            },
            KeyCode::Left | KeyCode::Backspace => return self.parent(cwd),
            KeyCode::Char('h') if key.modifiers == KeyModifiers::ALT => {
                return self.browse(cwd, !self.state.hidden, highlighted.map(|file| file.path));
            }
            _ => {}
        }
        Command::None
    }

    pub fn name(&self) -> &'static str {
        self.pick.title()
    }

    pub fn footer(&self) -> Footer {
        let note = self.note.as_ref().map(|note| Line::styled(note.clone(), fg(P.error)));
        Footer { note, keys: KEYS.to_owned() }
    }

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let top = Rect { height: window.height.min(1), ..window };
        let list = Rect { y: top.bottom(), height: window.height - top.height, ..window };
        let Some(explorer) = &self.explorer else {
            if self.loading.is_some() {
                draw_empty(buffer, list, LOADING);
            }
            return;
        };
        let columns = top.width.saturating_sub(MARKER_WIDTH);
        let path = heading(&explorer.cwd().display().to_string(), usize::from(columns));
        buffer.set_line(top.x + MARKER_WIDTH, top.y, &Line::styled(path, bold(P.text)), columns);
        if self.loading.is_some() {
            draw_empty(buffer, list, LOADING);
            return;
        }
        let (files, at, visible) = (explorer.files(), explorer.selected_idx(), usize::from(list.height));
        let total = files.len();
        self.offset = follow_row(self.offset, at, visible, total);
        let text = usize::from(box_columns(list, total).saturating_sub(MARKER_WIDTH));
        let shown = &files[self.offset..(self.offset + visible).min(total)];
        let lines: Vec<Line> = shown.iter().map(|file| Line::raw(truncate(&file.name, text))).collect();
        let cursor = (at < total).then_some(at);
        draw_window(buffer, list, (&lines, total), self.offset, cursor, Some(band()), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_path_keeps_its_end_from_a_separator() {
        assert_eq!(heading("/home/ada/cards/fantasy", 30), "/home/ada/cards/fantasy");
        assert_eq!(heading("/home/ada/cards/fantasy", 16), "…/cards/fantasy");
        assert_eq!(heading("/home/ada/cards/fantasy", 9), "…/fantasy");
        assert_eq!(heading("/home/ada/cards/fantasy", 6), "…ntasy", "a name too long alone keeps its end");
    }
}
