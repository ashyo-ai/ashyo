use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ashyo::config::{Kind, carried_scripts};
use ashyo::runtime::{self, Answer, DialogState, Runtime, Saved};
use ashyo::text::series;
use ashyo::transcript::{Format, Include};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui_explorer::{File, FileExplorer, FileExplorerBuilder};

use super::app::{Action, Command};
use super::board::{LOADING, NAME_REQUIRED};
use super::format::{clusters, truncate, width};
use super::frame::Footer;
use super::popup::{Outcome, Popup};
use super::scroll::{MARKER_WIDTH, box_columns, drag_row, draw_empty, draw_window, follow_row, moved};
use super::surface::{Answered, Pane};
use super::theme::{P, band, bold, fg};

pub const IMPORT_KEYS: &str = "enter: open or pick, backspace: parent, alt+h: hidden files, esc: back";

pub const EXPORT_KEYS: &str =
    "enter: open or name, ctrl+s: save here, backspace: parent, alt+h: hidden files, esc: back";

pub const FILE_NAME: &str = "File name";

pub const NO_SLASH: &str = "A file name cannot hold \"/\".";

pub const NO_DOTS: &str = "A file name cannot be \".\" or \"..\".";

const PARENT: &str = "../";

const REPLACE: usize = 1;

const KEEP_SCRIPTS: usize = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatExport {
    pub chat: String,
    pub label: String,
    pub format: Format,
    pub include: Include,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Import,
    Export(Kind, String),
    ImportTranscript,
    ExportTranscript(ChatExport),
}

impl Pick {
    fn title(&self) -> &'static str {
        if self.exports() { "Export" } else { "Import" }
    }

    fn exports(&self) -> bool {
        matches!(self, Pick::Export(..) | Pick::ExportTranscript(_))
    }

    pub fn extensions(&self) -> &'static [&'static str] {
        match self {
            Pick::Import => &["json", "png"],
            Pick::Export(..) => &["json"],
            Pick::ImportTranscript => &["jsonl", "json"],
            Pick::ExportTranscript(transcript) => transcript.format.extensions(),
        }
    }

    fn suggested(&self) -> Option<String> {
        let (name, extension) = match self {
            Pick::Export(_, name) => (name, "json"),
            Pick::ExportTranscript(transcript) => (&transcript.label, transcript.format.extensions()[0]),
            Pick::Import | Pick::ImportTranscript => return None,
        };
        Some(format!("{}.{extension}", name.replace(['/', '\0'], "_")))
    }

    fn write(&self, runtime: &Runtime, path: &Path) -> runtime::Result<()> {
        match self {
            Pick::Export(kind, name) => runtime.export_item(*kind, name, path),
            Pick::ExportTranscript(ChatExport { chat, label, format, include }) => {
                runtime.export_transcript(chat, label, *format, *include, path)
            }
            Pick::Import | Pick::ImportTranscript => Ok(()),
        }
    }
}

fn lists(extensions: &[&str], file: &File) -> bool {
    let extension = file.path.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
    file.is_dir || extensions.iter().any(|listed| extension.eq_ignore_ascii_case(listed))
}

pub enum Asking {
    Name(Popup),
    Replace(Popup, PathBuf),
    Scripts(Popup, String, Vec<u8>),
}

impl Asking {
    pub fn popup(&self) -> &Popup {
        match self {
            Asking::Name(popup) | Asking::Replace(popup, _) | Asking::Scripts(popup, ..) => popup,
        }
    }

    fn popup_mut(&mut self) -> &mut Popup {
        match self {
            Asking::Name(popup) | Asking::Replace(popup, _) | Asking::Scripts(popup, ..) => popup,
        }
    }
}

fn asking_scripts(names: &[String]) -> Popup {
    let noun = if names.len() == 1 { "script" } else { "scripts" };
    let detail = format!("This card carries {} regex {noun}: {}.", names.len(), series(names));
    Popup::choice("Regex scripts", Some(detail), vec!["Leave out".to_owned(), "Keep".to_owned()])
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn naming(name: String) -> Asking {
    Asking::Name(Popup::field(FILE_NAME, name))
}

pub fn list(
    dir: PathBuf,
    fallback: Option<PathBuf>,
    hidden: bool,
    extensions: &'static [&'static str],
) -> impl FnOnce(&Runtime) -> runtime::Result<Answer> + Send + 'static {
    move |_| {
        let build = |dir: PathBuf| {
            (FileExplorerBuilder::default().working_dir(&dir).show_hidden(hidden))
                .filter_map(move |file| lists(extensions, &file).then_some(file))
                .build()
                .map(Box::new)
                .map_err(|error| (dir, error))
        };
        let listed = match (build(dir), fallback) {
            (Err(_), Some(fallback)) => build(fallback),
            (listed, _) => listed,
        };
        Ok(Answer::Listed(listed))
    }
}

fn body(path: &Path) -> runtime::Result<Vec<u8>> {
    if path.is_file() {
        fs::read(path).map_err(|error| runtime::Error::Io { path: path.to_owned(), error })
    } else {
        Err(runtime::Error::NoFile(path.to_owned()))
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
}

fn read(path: PathBuf) -> impl FnOnce(&Runtime) -> runtime::Result<Answer> + Send + 'static {
    move |_| Ok(Answer::Read(stem(&path), body(&path)))
}

fn import_transcript(path: PathBuf) -> impl FnOnce(&Runtime) -> runtime::Result<Answer> + Send + 'static {
    move |runtime| {
        let imported = body(&path).and_then(|body| runtime.import_transcript(&stem(&path), &body));
        Ok(Answer::Transcribed(imported))
    }
}

fn export(
    pick: Pick,
    path: PathBuf,
    replace: bool,
) -> impl FnOnce(&Runtime) -> runtime::Result<Answer> + Send + 'static {
    move |runtime| {
        let saved = if !replace && fs::symlink_metadata(&path).is_ok_and(|entry| !entry.is_dir()) {
            Saved::Exists(path)
        } else {
            match pick.write(runtime, &path) {
                Ok(()) => Saved::Written(path),
                Err(runtime::Error::Io { error, .. }) => Saved::Failed(path, error.to_string()),
                Err(error) => return Err(error),
            }
        };
        Ok(Answer::Saved(saved))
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
    pub asking: Option<Asking>,
    pub writing: bool,
    wanted: Option<PathBuf>,
}

impl Files {
    pub fn new(pick: Pick, state: DialogState, request: u64) -> Files {
        Files {
            pick,
            state,
            explorer: None,
            loading: Some(request),
            note: None,
            offset: 0,
            asking: None,
            writing: false,
            wanted: None,
        }
    }

    pub fn import(&mut self, runtime: &Runtime, stem: &str, body: &[u8], keep_scripts: bool) -> Answered {
        match runtime.import_item(stem, body, keep_scripts) {
            Ok(imported) => Answered::Imported(imported),
            Err(e) => self.refused(e),
        }
    }

    fn refused(&mut self, error: runtime::Error) -> Answered {
        if !error.is_refusal() {
            return Answered::Failed(error);
        }
        self.note = Some(error.to_string());
        Answered::Kept
    }

    fn listed(&mut self, listed: Result<Box<FileExplorer>, (PathBuf, io::Error)>) {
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
                self.explorer = Some(*explorer);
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

    fn go_to(&mut self, dir: PathBuf, hidden: bool, wanted: Option<PathBuf>) -> Command {
        self.wanted = wanted;
        Command::Do(Action::Browse(dir, hidden))
    }

    fn parent(&mut self, cwd: PathBuf) -> Command {
        match cwd.parent().map(Path::to_owned) {
            Some(parent) => self.go_to(parent, self.state.hidden, Some(cwd)),
            None => Command::None,
        }
    }

    pub fn browse(&mut self, runtime: &Runtime, dir: PathBuf, hidden: bool) -> u64 {
        let request = runtime.start_request("directory listing", list(dir, None, hidden, self.pick.extensions()));
        self.loading = Some(request);
        request
    }

    pub fn pick(&mut self, runtime: &Runtime, path: PathBuf) -> (u64, runtime::Result<()>) {
        self.state.directory = path.parent().map(Path::to_owned);
        self.writing = self.pick == Pick::ImportTranscript;
        let request = match self.pick {
            Pick::ImportTranscript => runtime.start_request("transcript import", import_transcript(path)),
            _ => runtime.start_request("file read", read(path)),
        };
        self.loading = Some(request);
        (request, runtime.save_file_dialog(&self.state))
    }

    pub fn save(&mut self, runtime: &Runtime, path: PathBuf, replace: bool) -> (u64, runtime::Result<()>) {
        self.state.directory = path.parent().map(Path::to_owned);
        self.writing = true;
        let request = runtime.start_request("export", export(self.pick.clone(), path, replace));
        self.loading = Some(request);
        (request, runtime.save_file_dialog(&self.state))
    }

    fn saved(&mut self, saved: Saved) -> Option<PathBuf> {
        match saved {
            Saved::Written(path) => return Some(path),
            Saved::Exists(path) => {
                let question = format!("Replace {}?", file_name(&path));
                let popup = Popup::choice(question, None, vec!["Keep".to_owned(), "Replace".to_owned()]);
                self.asking = Some(Asking::Replace(popup, path));
            }
            Saved::Failed(path, reason) => {
                self.asking = None;
                self.note = Some(format!("Cannot write {}: {reason}.", path.display()));
            }
        }
        None
    }

    fn chosen(&mut self, path: PathBuf) -> Command {
        if !self.pick.exports() {
            return Command::Do(Action::Pick(path));
        }
        self.asking = Some(naming(file_name(&path)));
        Command::None
    }

    fn asking_key(&mut self, key: KeyEvent, asking: Asking) -> Command {
        match asking {
            Asking::Name(mut popup) => {
                let command = match popup.handle_key(key) {
                    Outcome::Back => return Command::None,
                    Outcome::Gave(name) if name.trim().is_empty() => {
                        popup.error = Some(NAME_REQUIRED.to_owned());
                        Command::None
                    }
                    Outcome::Gave(name) if name.contains('/') => {
                        popup.error = Some(NO_SLASH.to_owned());
                        Command::None
                    }
                    Outcome::Gave(name) if name == "." || name == ".." => {
                        popup.error = Some(NO_DOTS.to_owned());
                        Command::None
                    }
                    Outcome::Gave(name) => (self.explorer.as_ref())
                        .map_or(Command::None, |explorer| Command::Do(Action::Save(explorer.cwd().join(name), false))),
                    Outcome::None | Outcome::Chose(_) => Command::None,
                };
                self.asking = Some(Asking::Name(popup));
                command
            }
            Asking::Replace(mut popup, path) => match popup.handle_key(key) {
                Outcome::Chose(REPLACE) => {
                    self.asking = Some(Asking::Replace(popup, path.clone()));
                    Command::Do(Action::Save(path, true))
                }
                Outcome::Chose(_) | Outcome::Back => {
                    self.asking = Some(naming(file_name(&path)));
                    Command::None
                }
                Outcome::None | Outcome::Gave(_) => {
                    self.asking = Some(Asking::Replace(popup, path));
                    Command::None
                }
            },
            Asking::Scripts(mut popup, stem, body) => match popup.handle_key(key) {
                Outcome::Chose(choice) => Command::Do(Action::ImportCard(stem, body, choice == KEEP_SCRIPTS)),
                Outcome::Back => Command::None,
                Outcome::None | Outcome::Gave(_) => {
                    self.asking = Some(Asking::Scripts(popup, stem, body));
                    Command::None
                }
            },
        }
    }

    pub fn scroll(&mut self, rows: isize, visible: usize) {
        if self.asking.is_some() {
            return;
        }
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

    fn render_listing(&mut self, buffer: &mut Buffer, window: Rect) -> u16 {
        let top = Rect { height: window.height.min(1), ..window };
        let list = Rect { y: top.bottom(), height: window.height - top.height, ..window };
        let Some(explorer) = &self.explorer else {
            if self.loading.is_some() {
                draw_empty(buffer, list, LOADING);
            }
            return top.y;
        };
        let columns = top.width.saturating_sub(MARKER_WIDTH);
        let path = heading(&explorer.cwd().display().to_string(), usize::from(columns));
        buffer.set_line(top.x + MARKER_WIDTH, top.y, &Line::styled(path, bold(P.text)), columns);
        if self.loading.is_some() && self.asking.is_none() {
            draw_empty(buffer, list, LOADING);
            return top.y;
        }
        let (files, at, visible) = (explorer.files(), explorer.selected_idx(), usize::from(list.height));
        let total = files.len();
        self.offset = follow_row(self.offset, at, visible, total);
        let text = usize::from(box_columns(list, total).saturating_sub(MARKER_WIDTH));
        let shown = &files[self.offset..(self.offset + visible).min(total)];
        let lines: Vec<Line> = shown.iter().map(|file| Line::raw(truncate(&file.name, text))).collect();
        let cursor = (at < total).then_some(at);
        draw_window(buffer, list, (&lines, total), self.offset, cursor, Some(band()), true);
        let row = cursor.and_then(|at| at.checked_sub(self.offset)).filter(|&row| row < visible);
        row.map_or(top.y, |row| list.y + row as u16)
    }
}

impl Pane for Files {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.pick.title())
    }

    fn footer(&self) -> Footer {
        let note = self.note.as_ref().map(|note| Line::styled(note.clone(), fg(P.error)));
        let keys = match &self.asking {
            Some(asking) => asking.popup().keys(),
            None if self.pick.exports() => EXPORT_KEYS,
            None => IMPORT_KEYS,
        };
        Footer { note, keys: keys.to_owned() }
    }

    fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let row = self.render_listing(buffer, window);
        if let Some(asking) = &mut self.asking {
            asking.popup_mut().draw(buffer, window, (window.x + MARKER_WIDTH, row));
        }
    }

    fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        if self.writing {
            return Command::None;
        }
        self.note = None;
        if let Some(asking) = self.asking.take() {
            return self.asking_key(key, asking);
        }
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
                Some(file) if file.is_dir => return self.go_to(file.path, self.state.hidden, None),
                Some(file) if key.code == KeyCode::Enter => return self.chosen(file.path),
                _ => {}
            },
            KeyCode::Char('s') if key.modifiers == KeyModifiers::CONTROL => {
                if let Some(name) = self.pick.suggested() {
                    self.asking = Some(naming(name));
                }
            }
            KeyCode::Left | KeyCode::Backspace => return self.parent(cwd),
            KeyCode::Char('h') if key.modifiers == KeyModifiers::ALT => {
                return self.go_to(cwd, !self.state.hidden, highlighted.map(|file| file.path));
            }
            _ => {}
        }
        Command::None
    }

    fn takes_text(&self) -> bool {
        matches!(self.asking, Some(Asking::Name(_)))
    }

    fn paste(&mut self, text: &str) -> bool {
        if let Some(Asking::Name(popup)) = &mut self.asking {
            popup.paste(text);
        }
        false
    }

    fn wheel(&mut self, _x: u16, _y: u16, rows: isize, window: Rect) -> Option<KeyEvent> {
        self.scroll(rows, usize::from(window.height));
        None
    }

    fn awaits(&self, request: u64) -> bool {
        self.loading == Some(request)
    }

    fn answer(&mut self, runtime: &Runtime, answer: runtime::Result<Answer>) -> Answered {
        (self.loading, self.writing) = (None, false);
        match answer {
            Ok(Answer::Listed(listed)) => {
                let hidden = self.state.hidden;
                self.listed(listed);
                if self.state.hidden != hidden
                    && let Err(e) = runtime.save_file_dialog(&self.state)
                {
                    return Answered::Failed(e);
                }
                Answered::Kept
            }
            Ok(Answer::Saved(saved)) => self.saved(saved).map_or(Answered::Kept, Answered::Exported),
            Ok(Answer::Transcribed(imported)) => imported.map_or_else(|e| self.refused(e), Answered::Transcribed),
            Ok(Answer::Read(stem, body)) => match body {
                Ok(body) => match carried_scripts(&body) {
                    names if names.is_empty() => self.import(runtime, &stem, &body, false),
                    names => {
                        self.asking = Some(Asking::Scripts(asking_scripts(&names), stem, body));
                        Answered::Kept
                    }
                },
                Err(e) => self.refused(e),
            },
            Ok(_) => Answered::Kept,
            Err(e) => Answered::Failed(e),
        }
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

    #[test]
    fn a_suggested_file_name_replaces_what_a_file_name_cannot_hold() {
        assert_eq!(Pick::Export(Kind::Persona, "a/b\0c".to_owned()).suggested().as_deref(), Some("a_b_c.json"));
    }
}
