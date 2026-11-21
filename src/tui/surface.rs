use std::borrow::Cow;
use std::ops::{Deref, DerefMut};

use ashyo::config::{ImportedItem, Ui};
use ashyo::runtime::{self, Answer, Runtime};
use crossterm::event::KeyEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::path::PathBuf;

use super::app::Command;
use super::board::Board;
use super::chat::Chat;
use super::files::Files;
use super::frame::Footer;
use super::inspector::{Inspector, Itemization};
use super::logs::Logs;
use super::models::Models;
use super::picker::{Entry, Picker};
use super::tree::Tree;

pub enum Surface {
    Board(Box<Board>),
    Inspector(Inspector),
    Itemization(Box<Itemization>),
    Logs(Box<Logs>),
    Models(Models),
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

pub trait Pane {
    fn name(&self) -> Cow<'_, str>;

    fn footer(&self) -> Footer;

    fn render(&mut self, buffer: &mut Buffer, window: Rect);

    fn handle_key(&mut self, key: KeyEvent, window: Rect) -> Command;

    fn reads_clipboard(&self) -> bool {
        false
    }

    fn takes_input(&self) -> bool {
        false
    }

    fn paste(&mut self, _text: &str) -> bool {
        false
    }

    fn text(&self) -> Option<&str> {
        None
    }

    fn clear_selection(&mut self) {}

    fn scroll(&mut self, _rows: isize, _visible: usize) {}

    fn wheel(&mut self, _x: u16, _y: u16, rows: isize, window: Rect) {
        self.scroll(rows, usize::from(window.height));
    }

    fn click(&mut self, _x: u16, _y: u16, _window: Rect) -> (bool, Command) {
        (false, Command::None)
    }

    fn drag_to(&mut self, _x: u16, _y: u16, _window: Rect) {}

    fn refuse(&mut self, _text: &str) -> bool {
        false
    }

    fn tick(&mut self, _runtime: &Runtime) {}

    fn awaits(&self, _request: u64) -> bool {
        false
    }

    fn answer(&mut self, _runtime: &Runtime, _answer: runtime::Result<Answer>) -> Answered {
        Answered::Kept
    }
}

impl Deref for Surface {
    type Target = dyn Pane;

    fn deref(&self) -> &Self::Target {
        match self {
            Surface::Board(board) => &**board,
            Surface::Inspector(inspector) => inspector,
            Surface::Itemization(itemization) => &**itemization,
            Surface::Logs(logs) => &**logs,
            Surface::Models(models) => models,
            Surface::Picker(picker) => picker,
            Surface::Tree(tree) => &**tree,
            Surface::Files(files) => &**files,
        }
    }
}

impl DerefMut for Surface {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Surface::Board(board) => &mut **board,
            Surface::Inspector(inspector) => inspector,
            Surface::Itemization(itemization) => &mut **itemization,
            Surface::Logs(logs) => &mut **logs,
            Surface::Models(models) => models,
            Surface::Picker(picker) => picker,
            Surface::Tree(tree) => &mut **tree,
            Surface::Files(files) => &mut **files,
        }
    }
}

impl Surface {
    pub fn board(&self) -> Option<&Board> {
        if let Surface::Board(board) = self { Some(board) } else { None }
    }

    pub fn board_mut(&mut self) -> Option<&mut Board> {
        if let Surface::Board(board) = self { Some(board) } else { None }
    }

    pub fn serves_chat(&self) -> bool {
        match self {
            Surface::Board(board) => board.content.chat_id().is_some(),
            Surface::Inspector(_) | Surface::Itemization(_) | Surface::Models(_) | Surface::Tree(_) => true,
            Surface::Files(_) | Surface::Logs(_) | Surface::Picker(_) => false,
        }
    }

    pub fn refresh(
        &mut self,
        runtime: &Runtime,
        chat: Option<&Chat>,
        entries: Option<&(Vec<Entry>, Vec<Entry>)>,
        ui: &Ui,
    ) -> runtime::Result<()> {
        match (self, chat, entries) {
            (Surface::Board(board), ..) => board.refresh(runtime),
            (Surface::Picker(picker), _, Some((open, disk))) => {
                picker.refresh(open.clone(), disk.clone(), ui);
                Ok(())
            }
            (Surface::Tree(tree), Some(chat), _) => runtime.tree_revision(&chat.id).and_then(|built| {
                if built != tree.built {
                    tree.refresh(runtime.tree_view(&chat.id)?);
                    tree.built = built;
                }
                Ok(())
            }),
            _ => Ok(()),
        }
    }
}
