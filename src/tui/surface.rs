use std::borrow::Cow;
use std::path::PathBuf;

use ashyo::config::{ColorScheme, ImportedItem, Kind, Ui};
use ashyo::runtime::{self, Answer, Runtime};
use ashyo::transcript::Include;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::app::{Command, tree_view};
use super::board::{Board, Choosing, Mode};
use super::chat::Chat;
use super::field::Field;
use super::files::Files;
use super::frame::Footer;
use super::inspector::{Inspector, Itemization};
use super::logs::Logs;
use super::picker::{Entry, Picker};
use super::settings::Login;
use super::tree::{Kept, Tree};

pub enum Surface {
    Board(Box<Board>),
    Inspector(Inspector),
    Itemization(Box<Itemization>),
    Logs(Box<Logs>),
    Picker(Picker),
    Tree(Box<Tree>),
    Files(Box<Files>),
}

pub enum Answered {
    Kept,
    Failed(runtime::Error),
    Closed(runtime::Error),
    Exported(PathBuf),
    Transcribed(runtime::Imported),
    Imported(ImportedItem),
}

fn kept(result: runtime::Result<()>) -> Answered {
    result.map_or_else(Answered::Failed, |()| Answered::Kept)
}

impl Surface {
    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Surface::Board(board) => board.name(),
            Surface::Inspector(inspector) => Cow::Borrowed(inspector.name()),
            Surface::Itemization(itemization) => Cow::Borrowed(itemization.name()),
            Surface::Logs(logs) => Cow::Borrowed(logs.name()),
            Surface::Picker(picker) => Cow::Borrowed(picker.name()),
            Surface::Tree(tree) => Cow::Borrowed(tree.name()),
            Surface::Files(files) => Cow::Borrowed(files.name()),
        }
    }

    pub fn footer(&self) -> Footer {
        match self {
            Surface::Board(board) => board.footer(),
            Surface::Inspector(inspector) => inspector.footer(),
            Surface::Itemization(itemization) => itemization.footer(),
            Surface::Logs(logs) => logs.footer(),
            Surface::Picker(picker) => picker.footer(),
            Surface::Tree(tree) => tree.footer(),
            Surface::Files(files) => files.footer(),
        }
    }

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        match self {
            Surface::Board(board) => board.render(buffer, window),
            Surface::Inspector(inspector) => inspector.render(buffer, window),
            Surface::Itemization(itemization) => itemization.render(buffer, window),
            Surface::Logs(logs) => logs.render(buffer, window),
            Surface::Picker(picker) => picker.render(buffer, window),
            Surface::Tree(tree) => tree.render(buffer, window),
            Surface::Files(files) => files.render(buffer, window),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        match self {
            Surface::Board(board) => board.handle_key(key, visible),
            Surface::Inspector(inspector) => inspector.handle_key(key, visible),
            Surface::Itemization(itemization) => itemization.handle_key(key, visible),
            Surface::Logs(logs) => logs.handle_key(key, visible),
            Surface::Picker(picker) => picker.handle_key(key, visible),
            Surface::Tree(tree) => tree.handle_key(key, visible),
            Surface::Files(files) => files.handle_key(key, visible),
        }
    }

    pub fn takes_text(&self) -> bool {
        match self {
            Surface::Board(board) => board.takes_text(),
            Surface::Picker(picker) => picker.takes_text(),
            Surface::Tree(tree) => tree.takes_text(),
            Surface::Files(files) => files.takes_text(),
            _ => false,
        }
    }

    pub fn takes_input(&self) -> bool {
        match self {
            Surface::Board(board) => board.takes_input(),
            Surface::Picker(picker) => picker.takes_input(),
            Surface::Tree(tree) => tree.popup().is_some(),
            _ => false,
        }
    }

    pub fn paste(&mut self, text: &str) -> bool {
        match self {
            Surface::Board(board) => board.paste(text),
            Surface::Picker(picker) => picker.paste(text),
            Surface::Tree(tree) => {
                tree.paste(text);
                return true;
            }
            Surface::Files(files) => files.paste(text),
            _ => {}
        }
        false
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Surface::Itemization(itemization) => itemization.selected_text(),
            Surface::Logs(logs) => logs.selected_text(),
            Surface::Board(board) => board.selected_text(),
            _ => None,
        }
    }

    pub fn clear_selection(&mut self) {
        match self {
            Surface::Itemization(itemization) => itemization.clear(),
            Surface::Logs(logs) => logs.clear(),
            Surface::Board(board) => board.clear_selection(),
            _ => {}
        }
    }

    pub fn cut(&mut self) -> Option<String> {
        match self {
            Surface::Board(board) => board.cut(),
            _ => None,
        }
    }

    pub fn wheel(&mut self, x: u16, y: u16, rows: isize, window: Rect) -> Option<KeyEvent> {
        let visible = usize::from(window.height);
        match self {
            Surface::Board(board) => board.wheel(x, y, rows, window),
            Surface::Picker(picker) => picker.scroll(rows, visible),
            Surface::Tree(tree) => tree.scroll(rows, visible),
            Surface::Files(files) => files.scroll(rows, visible),
            Surface::Logs(logs) if !logs.scrolls() => {}
            _ => return Some(KeyEvent::from(if rows < 0 { KeyCode::Up } else { KeyCode::Down })),
        }
        None
    }

    pub fn click(&mut self, x: u16, y: u16, window: Rect) -> (bool, Command) {
        let tab_row = y == window.y;
        match self {
            Surface::Itemization(itemization) => {
                let dragging = itemization.select_at(x, y, window);
                (dragging, if tab_row { itemization.click_tab(x, window) } else { Command::None })
            }
            Surface::Logs(logs) => {
                let dragging = logs.select_at(x, y, window);
                (dragging, if tab_row { logs.click_tab(x, window) } else { Command::None })
            }
            Surface::Tree(tree) if tab_row => (false, tree.click_tab(x, window)),
            Surface::Board(board) => (board.click(x, y), Command::None),
            _ => (false, Command::None),
        }
    }

    pub fn drag_to(&mut self, x: u16, y: u16, window: Rect) {
        match self {
            Surface::Itemization(itemization) => itemization.extend_to(x, y, window),
            Surface::Logs(logs) => logs.extend_to(x, y, window),
            Surface::Board(board) => board.drag(x, y),
            _ => {}
        }
    }

    #[cfg(test)]
    pub fn popup(&self) -> Option<&super::popup::Popup> {
        match self {
            Surface::Board(board) => board.popup(),
            Surface::Picker(picker) => picker.popup(),
            Surface::Tree(tree) => tree.popup(),
            Surface::Files(files) => files.asking.as_ref().map(super::files::Asking::popup),
            _ => None,
        }
    }

    pub fn refuse(&mut self, text: &str) -> bool {
        match self {
            Surface::Board(board) => board.refuse(text),
            Surface::Picker(picker) => picker.refuse(text),
            Surface::Tree(tree) => tree.refuse(text),
            _ => false,
        }
    }

    pub fn tick(&mut self, runtime: &Runtime) {
        match self {
            Surface::Board(board) => board.tick(runtime),
            Surface::Picker(picker) => picker.saving = runtime.saving(),
            _ => {}
        }
    }

    pub fn notice(&self) -> Option<&'static str> {
        match self {
            Surface::Board(board) => board.notice,
            _ => None,
        }
    }

    pub fn scheme(&self) -> Option<ColorScheme> {
        match self {
            Surface::Board(board) => board.previewed_scheme(),
            _ => None,
        }
    }

    pub fn refresh(
        &mut self,
        runtime: &Runtime,
        chat: Option<&Chat>,
        entries: Option<&(Vec<Entry>, Vec<Entry>)>,
        ui: &Ui,
    ) -> runtime::Result<()> {
        match self {
            Surface::Board(board) => board.refresh(runtime),
            Surface::Picker(picker) => {
                if let Some((open, disk)) = entries {
                    picker.refresh(open.clone(), disk.clone(), ui);
                }
                Ok(())
            }
            Surface::Tree(tree) => match chat {
                Some(chat) => runtime.tree_revision(&chat.id).and_then(|built| {
                    if built != tree.built {
                        tree.refresh(tree_view(runtime, &chat.id)?);
                        tree.built = built;
                    }
                    Ok(())
                }),
                None => Ok(()),
            },
            Surface::Inspector(_) | Surface::Itemization(_) | Surface::Logs(_) | Surface::Files(_) => Ok(()),
        }
    }

    pub fn put_away(self) -> Option<Kept> {
        match self {
            Surface::Tree(tree) => Some(tree.kept()),
            _ => None,
        }
    }

    pub fn list_loading(&mut self, choosing: Choosing, request: u64) {
        if let Surface::Board(board) = self {
            board.list_loading(choosing, request);
        }
    }

    pub fn list_accounts(&mut self, field: Field, accounts: Vec<String>) {
        if let Surface::Board(board) = self {
            board.list_accounts(field, accounts);
        }
    }

    pub fn settle(&mut self, asking: impl Fn(&Mode) -> bool) {
        if let Surface::Board(board) = self {
            board.settle(asking);
        }
    }

    pub fn open_entry(&mut self, added: usize, lore: bool) {
        match self {
            Surface::Board(board) if lore => board.open_entry(added),
            Surface::Board(board) => board.open_text(Some("text"), String::new()),
            _ => {}
        }
    }

    pub fn dirty(&self, kind: Kind) -> bool {
        match self {
            Surface::Board(board) => board.content.dirty(kind),
            _ => false,
        }
    }

    pub fn ask_switch(&mut self, kind: Kind, name: Option<String>) {
        if let Surface::Board(board) = self {
            board.ask_switch(kind, name);
        }
    }

    pub fn show_login(&mut self, login: Option<&Login>) {
        if let Surface::Board(board) = self {
            board.show_login(login);
        }
    }

    pub fn testing(&mut self) -> Option<&mut Option<u64>> {
        match self {
            Surface::Board(board) => board.content.testing(),
            _ => None,
        }
    }

    pub fn logging_out(&mut self) -> Option<&mut Option<u64>> {
        match self {
            Surface::Board(board) => board.content.logging_out(),
            _ => None,
        }
    }

    pub fn tested(&mut self, request: u64, verdict: &Result<(), String>) {
        if let Surface::Board(board) = self {
            board.tested(request, verdict);
        }
    }

    pub fn show(&mut self, kind: Kind, name: String) {
        if let Surface::Board(board) = self {
            board.show(kind, name);
        }
    }

    pub fn renamed(&mut self, kind: Kind, new_name: String) {
        if let Surface::Board(board) = self {
            board.renamed(kind, new_name);
        }
    }

    pub fn reveal(&mut self, kind: Kind, name: String) {
        if let Surface::Board(board) = self {
            board.reveal(kind, name);
        }
    }

    pub fn ask_format(&mut self, include: Include, loading: &[String]) {
        if let Surface::Picker(picker) = self {
            picker.ask_format(include, loading);
        }
    }

    pub fn browse(&mut self, runtime: &Runtime, dir: PathBuf, hidden: bool) -> Option<u64> {
        match self {
            Surface::Files(files) => Some(files.browse(runtime, dir, hidden)),
            _ => None,
        }
    }

    pub fn pick(&mut self, runtime: &Runtime, path: PathBuf) -> Option<(u64, runtime::Result<()>)> {
        match self {
            Surface::Files(files) => Some(files.pick(runtime, path)),
            _ => None,
        }
    }

    pub fn save(&mut self, runtime: &Runtime, path: PathBuf, replace: bool) -> Option<(u64, runtime::Result<()>)> {
        match self {
            Surface::Files(files) => Some(files.save(runtime, path, replace)),
            _ => None,
        }
    }

    pub fn import(&mut self, runtime: &Runtime, stem: &str, body: &[u8], keep_scripts: bool) -> Option<Answered> {
        match self {
            Surface::Files(files) => Some(files.import(runtime, stem, body, keep_scripts)),
            _ => None,
        }
    }

    pub fn awaits(&self, request: u64) -> bool {
        match self {
            Surface::Board(board) => board.awaits(request),
            Surface::Inspector(inspector) => inspector.awaits(request),
            Surface::Tree(tree) => tree.awaits(request),
            Surface::Files(files) => files.awaits(request),
            Surface::Logs(logs) => logs.awaits(request),
            Surface::Itemization(_) | Surface::Picker(_) => false,
        }
    }

    pub fn answer(&mut self, runtime: &Runtime, answer: runtime::Result<Answer>) -> Answered {
        match self {
            Surface::Board(board) => kept(board.answer(answer)),
            Surface::Inspector(inspector) => inspector.answer(answer),
            Surface::Tree(tree) => {
                tree.answered(match answer {
                    Ok(Answer::Searched(rows)) => rows,
                    _ => None,
                });
                Answered::Kept
            }
            Surface::Files(files) => files.answer(runtime, answer),
            Surface::Logs(logs) => {
                logs.answer(answer);
                Answered::Kept
            }
            Surface::Itemization(_) | Surface::Picker(_) => Answered::Kept,
        }
    }
}
